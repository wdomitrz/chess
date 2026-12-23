//! The browser side of a direct link: one WebRTC peer connection and its data
//! channel, with the copy-paste exchange of connection codes wrapped around
//! it.
//!
//! Nothing about the *format* of a code lives here — that is
//! [`crate::link`], plain Rust and host-tested. This module only asks the
//! browser to gather candidates, hands the SDP to `link::encode`, and turns a
//! pasted code back into the minimal SDP the far side can open. Compiled only
//! for wasm32, like `ui`.

use std::cell::RefCell;
use std::rc::Rc;

use std::fmt::Write as _;

use wasm_bindgen::closure::Closure;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    RtcConfiguration, RtcDataChannel, RtcDataChannelEvent, RtcIceGatheringState, RtcIceServer,
    RtcPeerConnection, RtcPeerConnectionIceEvent, RtcSdpType, RtcSessionDescriptionInit,
};

use crate::link;

/// Public STUN servers, to discover what a device looks like from outside its
/// own network. Only these addresses ever learn the connection attempt: the
/// game itself travels directly between the two browsers once the channel is
/// open. Two servers, so one being unreachable still leaves a public
/// address — and a browser behind a different NAT can get one from each.
const STUN_SERVERS: [&str; 2] = [
    "stun:stun.l.google.com:19302",
    "stun:stun.cloudflare.com:3478",
];

/// How long to wait for ICE candidates before building the code from what
/// has arrived. Long enough for a STUN reply on a slow link, short enough
/// that a blocked STUN server does not stall the dialog.
const GATHER_WAIT_MS: i32 = 4_000;

/// The data channel's label. Any string opens a channel; this one says which
/// app the channel belongs to if the far side ever inspects it.
const CHANNEL: &str = "chess";

/// A peer connection in one of the two roles, plus the messages the page
/// hands it.
pub struct Transport {
    pc: RtcPeerConnection,
    /// The data channel, once there is one: the host makes it, the guest
    /// receives it in `ondatachannel`. It is shared with the event closures,
    /// which have no `&mut self` to write back through.
    channel: Rc<RefCell<Option<RtcDataChannel>>>,
    /// A short running log of what this connection has done — candidates
    /// gathered, state changes, failures — shown to the player as "Details"
    /// so a connection that will not come up can be reported without a
    /// browser console.
    log: Rc<RefCell<Vec<String>>>,
    on_message: Rc<dyn Fn(String)>,
    on_open: Rc<dyn Fn()>,
    on_closed: Rc<dyn Fn()>,
}

impl Transport {
    /// A host's peer connection: it creates the data channel itself, so the
    /// joiner receives one through `ondatachannel`.
    pub fn host(
        on_message: Rc<dyn Fn(String)>,
        on_open: Rc<dyn Fn()>,
        on_closed: Rc<dyn Fn()>,
    ) -> Result<Self, JsValue> {
        let pc = new_connection()?;
        let log = Rc::new(RefCell::new(Vec::new()));
        note(&log, "host: created");
        watch_connection(&pc, &log);
        let channel = pc.create_data_channel(CHANNEL);
        wire_channel(&channel, &on_message, &on_open, &on_closed);
        Ok(Self {
            pc,
            channel: Rc::new(RefCell::new(Some(channel))),
            log,
            on_message,
            on_open,
            on_closed,
        })
    }

    /// A joiner's peer connection: the data channel arrives from the host.
    pub fn guest(
        on_message: Rc<dyn Fn(String)>,
        on_open: Rc<dyn Fn()>,
        on_closed: Rc<dyn Fn()>,
    ) -> Result<Self, JsValue> {
        let pc = new_connection()?;
        let log = Rc::new(RefCell::new(Vec::new()));
        note(&log, "guest: created");
        watch_connection(&pc, &log);
        Ok(Self {
            pc,
            channel: Rc::new(RefCell::new(None)),
            log,
            on_message,
            on_open,
            on_closed,
        })
    }

    /// Start the offer on a host connection, wait for its candidates, and
    /// return the connection code to hand to the other player.
    pub async fn offer(&self) -> Result<String, JsValue> {
        let offer = JsFuture::from(self.pc.create_offer()).await?;
        // `createOffer` resolves to a plain `{type, sdp}` dictionary: there
        // is no class to `instanceof`, so the checked cast would refuse it.
        let description: RtcSessionDescriptionInit = offer.unchecked_into();
        JsFuture::from(self.pc.set_local_description(&description)).await?;
        let sdp = self.wait_for_candidates().await?;
        let code = link::encode(&sdp)
            .ok_or_else(|| JsValue::from_str("the offer had no usable address"))?;
        self.note(&format!("offer code made: {} chars", code.len()));
        Ok(code)
    }

    /// Take a host's code on a joiner connection and return the answer code to
    /// send back.
    pub async fn answer(&self, code: &str) -> Result<String, JsValue> {
        let endpoints =
            link::decode(code).ok_or_else(|| JsValue::from_str("not a connection code"))?;
        let sdp = link::sdp_for(&endpoints, false);
        // The offer's `setup:actpass` asks the answerer to choose, and the
        // rebuilt code carries its own side of that: the answer's
        // `setup:active` below makes this side the DTLS client.
        let remote = RtcSessionDescriptionInit::new(RtcSdpType::Offer);
        remote.set_sdp(&sdp);
        JsFuture::from(self.pc.set_remote_description(&remote)).await?;
        self.watch_incoming();
        let answer = JsFuture::from(self.pc.create_answer()).await?;
        let description: RtcSessionDescriptionInit = answer.unchecked_into();
        JsFuture::from(self.pc.set_local_description(&description)).await?;
        let sdp = self.wait_for_candidates().await?;
        // The offer left the host's host candidates out (see `sdp_for`:
        // they would have pruned this side's gathering and cost the answer
        // its public address). Gathering is done now, so hand them over:
        // the local path is back on the table alongside the STUN one.
        let hosts = link::host_candidates(&endpoints);
        self.note(&format!(
            "offer had {} candidates, {} host to add after",
            endpoints.candidates.len(),
            hosts.len()
        ));
        self.add_remote_candidates(&hosts).await;
        let code = link::encode(&sdp)
            .ok_or_else(|| JsValue::from_str("the answer had no usable address"))?;
        self.note(&format!("answer code made: {} chars", code.len()));
        Ok(code)
    }

    /// Add remote candidates the code carried but the rebuilt SDP withheld.
    ///
    /// Best effort: a candidate this browser refuses is not fatal — the
    /// connection falls back to the candidates the SDP did carry.
    async fn add_remote_candidates(&self, candidates: &[String]) {
        for candidate in candidates {
            let init = web_sys::RtcIceCandidateInit::new(candidate);
            init.set_sdp_mid(Some("0"));
            init.set_sdp_m_line_index(Some(0));
            let promise = self
                .pc
                .add_ice_candidate_with_opt_rtc_ice_candidate_init(Some(&init));
            match JsFuture::from(promise).await {
                Ok(_) => self.note(&format!("added remote: {}", describe_candidate(candidate))),
                Err(error) => self.note(&format!(
                    "add remote failed: {} ({:?})",
                    describe_candidate(candidate),
                    error
                )),
            }
        }
    }

    /// Give the host the joiner's answer code. The channel opens from there.
    pub async fn accept(&self, code: &str) -> Result<(), JsValue> {
        let endpoints =
            link::decode(code).ok_or_else(|| JsValue::from_str("not a connection code"))?;
        let sdp = link::sdp_for(&endpoints, true);
        let remote = RtcSessionDescriptionInit::new(RtcSdpType::Answer);
        remote.set_sdp(&sdp);
        JsFuture::from(self.pc.set_remote_description(&remote)).await?;
        self.note(&format!(
            "accepted answer: {} candidates",
            endpoints.candidates.len()
        ));
        Ok(())
    }

    /// What this connection has done so far, one line each, for the dialog's
    /// "Details" box. The player can copy it to report a connection that
    /// will not come up.
    #[must_use]
    pub fn details(&self) -> String {
        let log = self.log.borrow();
        let mut out = String::new();
        for line in log.iter() {
            out.push_str(line);
            out.push('\n');
        }
        out.push_str(&format!(
            "now: conn={:?} ice={:?} gather={:?}",
            self.pc.connection_state(),
            self.pc.ice_connection_state(),
            self.pc.ice_gathering_state()
        ));
        out
    }

    /// Append one line to the connection log.
    fn note(&self, line: &str) {
        note(&self.log, line);
    }

    /// The connection's current state as a word: `"connected"`, `"failed"`,
    /// `"disconnected"`, `"connecting"`, `"new"`, `"closed"` or `"unknown"`.
    /// The dialog reports a failure from this so a stuck attempt does not sit
    /// on "Connecting…" forever.
    #[must_use]
    pub fn connection_state(&self) -> &'static str {
        match self.pc.connection_state() {
            web_sys::RtcPeerConnectionState::Connected => "connected",
            web_sys::RtcPeerConnectionState::Failed => "failed",
            web_sys::RtcPeerConnectionState::Disconnected => "disconnected",
            web_sys::RtcPeerConnectionState::Connecting => "connecting",
            web_sys::RtcPeerConnectionState::New => "new",
            web_sys::RtcPeerConnectionState::Closed => "closed",
            _ => "unknown",
        }
    }

    /// A summary of ICE candidate pairs and their states, from the browser's
    /// own stats — which pair was tried, its state and how many requests it
    /// carried. A failed connection says here whether a pair ever got an
    /// answer (a NAT that will not let the packet back in) or was never
    /// formed (no addresses in common).
    ///
    /// Asynchronous; the dialog calls it and appends the lines to the log.
    pub async fn stats_summary(&self) -> String {
        let Ok(report) = JsFuture::from(self.pc.get_stats()).await else {
            return String::new();
        };
        let Ok(report) = report.dyn_into::<web_sys::RtcStatsReport>() else {
            return String::new();
        };
        // Every stat object, as a JSON object, keyed by its id.
        let mut objects: Vec<(String, js_sys::Object)> = Vec::new();
        let entries = report.entries();
        loop {
            let Ok(step) = entries.next() else {
                break;
            };
            if step.done() {
                break;
            }
            let pair = js_sys::Array::from(&step.value());
            let Some(id) = pair.get(0).as_string() else {
                continue;
            };
            if let Ok(object) = pair.get(1).dyn_into::<js_sys::Object>() {
                objects.push((id, object));
            }
        }
        let field = |object: &js_sys::Object, name: &str| -> String {
            js_sys::Reflect::get(object, &JsValue::from_str(name))
                .ok()
                .and_then(|value| value.as_string())
                .unwrap_or_default()
        };
        let number = |object: &js_sys::Object, name: &str| -> f64 {
            js_sys::Reflect::get(object, &JsValue::from_str(name))
                .ok()
                .and_then(|value| value.as_f64())
                .unwrap_or(0.0)
        };
        let find = |id: &str| {
            objects
                .iter()
                .find(|(key, _)| key == id)
                .map(|(_, object)| object)
        };
        let mut out = String::new();
        for (_, object) in &objects {
            if field(object, "type") != "candidate-pair" {
                continue;
            }
            let state = field(object, "state");
            let local =
                find(&field(object, "localCandidateId")).map_or_else(String::new, |candidate| {
                    format!(
                        "{} {}:{}",
                        field(candidate, "candidateType"),
                        field(candidate, "address"),
                        number(candidate, "port") as u32
                    )
                });
            let remote =
                find(&field(object, "remoteCandidateId")).map_or_else(String::new, |candidate| {
                    format!(
                        "{} {}:{}",
                        field(candidate, "candidateType"),
                        field(candidate, "address"),
                        number(candidate, "port") as u32
                    )
                });
            let _ = writeln!(
                out,
                "pair {state}: {local} -> {remote} (sent {}, recv {})",
                number(object, "requestsSent") as u32,
                number(object, "responsesReceived") as u32
            );
        }
        out
    }

    /// Send one message if the channel is open; `false` when there is nothing
    /// to send it on.
    pub fn send(&self, text: &str) -> bool {
        let channel = self.channel.borrow();
        let Some(channel) = channel.as_ref() else {
            return false;
        };
        if channel.ready_state() != web_sys::RtcDataChannelState::Open {
            return false;
        }
        channel.send_with_str(text).is_ok()
    }

    /// Hang up.
    pub fn close(&self) {
        if let Some(channel) = self.channel.borrow().as_ref() {
            channel.close();
        }
        self.pc.close();
    }

    /// Wait for ICE gathering to finish — or to stop producing candidates —
    /// and return the local SDP.
    ///
    /// A code must be self-contained, so every candidate has to be in it
    /// before it is shown. Gathering *complete* is the ideal signal, but a
    /// STUN server that never answers leaves the state on `gathering`
    /// indefinitely while the usable candidates are already in the
    /// description. So this also settles when the browser reports the end of
    /// candidates and, failing both, after a short wait with whatever was
    /// gathered: a code with a local address works with no STUN at all.
    async fn wait_for_candidates(&self) -> Result<String, JsValue> {
        if self.pc.ice_gathering_state() != RtcIceGatheringState::Complete {
            let pc = self.pc.clone();
            let promise = js_sys::Promise::new(&mut |resolve, _reject| {
                let done: Rc<dyn Fn()> = Rc::new(move || {
                    resolve.call0(&JsValue::NULL).ok();
                });
                let handler = Rc::clone(&done);
                let watched = pc.clone();
                let on_state = Closure::<dyn FnMut()>::new(move || {
                    if watched.ice_gathering_state() == RtcIceGatheringState::Complete {
                        handler();
                    }
                });
                pc.set_onicegatheringstatechange(Some(on_state.as_ref().unchecked_ref()));
                on_state.forget();
                // A browser that reports the end of its candidate list on the
                // candidate event too: the null candidate is that signal.
                let handler = Rc::clone(&done);
                let on_candidate = Closure::<dyn FnMut(RtcPeerConnectionIceEvent)>::new(
                    move |event: RtcPeerConnectionIceEvent| {
                        if event.candidate().is_none() {
                            handler();
                        }
                    },
                );
                pc.set_onicecandidate(Some(on_candidate.as_ref().unchecked_ref()));
                on_candidate.forget();
                // And never wait forever: whatever was gathered by now is
                // enough for a direct connection.
                let handler = Rc::clone(&done);
                let timeout = Closure::<dyn FnMut()>::new(move || handler());
                if let Some(window) = web_sys::window() {
                    let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
                        timeout.as_ref().unchecked_ref(),
                        GATHER_WAIT_MS,
                    );
                }
                timeout.forget();
                if pc.ice_gathering_state() == RtcIceGatheringState::Complete {
                    done();
                }
            });
            JsFuture::from(promise).await?;
        }
        self.pc
            .local_description()
            .map(|description| description.sdp())
            .ok_or_else(|| JsValue::from_str("no local description"))
    }

    /// Take the host's data channel when it arrives on a joiner connection.
    fn watch_incoming(&self) {
        let channel = Rc::clone(&self.channel);
        let on_message = Rc::clone(&self.on_message);
        let on_open = Rc::clone(&self.on_open);
        let on_closed = Rc::clone(&self.on_closed);
        let handler =
            Closure::<dyn FnMut(RtcDataChannelEvent)>::new(move |event: RtcDataChannelEvent| {
                let incoming = event.channel();
                wire_channel(&incoming, &on_message, &on_open, &on_closed);
                *channel.borrow_mut() = Some(incoming);
            });
        self.pc
            .set_ondatachannel(Some(handler.as_ref().unchecked_ref()));
        handler.forget();
    }
}

/// Wire a data channel's events to the page's handlers.
fn wire_channel(
    channel: &RtcDataChannel,
    on_message: &Rc<dyn Fn(String)>,
    on_open: &Rc<dyn Fn()>,
    on_closed: &Rc<dyn Fn()>,
) {
    let message_sink = Rc::clone(on_message);
    let message =
        Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |event: web_sys::MessageEvent| {
            if let Some(text) = event.data().as_string() {
                message_sink(text);
            }
        });
    channel.set_onmessage(Some(message.as_ref().unchecked_ref()));
    message.forget();

    let opened = Rc::clone(on_open);
    let on_open_closure = Closure::<dyn FnMut()>::new(move || opened());
    channel.set_onopen(Some(on_open_closure.as_ref().unchecked_ref()));
    on_open_closure.forget();

    let closed = Rc::clone(on_closed);
    let on_close_closure = Closure::<dyn FnMut()>::new(move || closed());
    channel.set_onclose(Some(on_close_closure.as_ref().unchecked_ref()));
    on_close_closure.forget();
}

/// A new peer connection with the one STUN server configured.
fn new_connection() -> Result<RtcPeerConnection, JsValue> {
    let configuration = RtcConfiguration::new();
    let servers = js_sys::Array::new();
    for stun in STUN_SERVERS {
        let server = RtcIceServer::new();
        server.set_urls_str(stun);
        servers.push(&server);
    }
    configuration.set_ice_servers(&servers);
    RtcPeerConnection::new_with_configuration(&configuration)
}

/// Append one line to a connection log (capped so a long session cannot
/// grow it without bound).
fn note(log: &Rc<RefCell<Vec<String>>>, line: &str) {
    let mut log = log.borrow_mut();
    if log.len() < 200 {
        log.push(line.to_owned());
    }
}

/// Log the peer connection's gathering and connection state changes, and
/// each candidate it gathers.
///
/// Listens with `addEventListener`, not the `on*` properties: the gather
/// wait in `wait_for_candidates` sets `onicecandidate` and
/// `onicegatheringstatechange` itself, and an `on*` logger would be
/// overwritten the moment a code is being made — which is how the first
/// report reached the user with no address lines at all.
fn watch_connection(pc: &RtcPeerConnection, log: &Rc<RefCell<Vec<String>>>) {
    let sink = Rc::clone(log);
    let watched = pc.clone();
    let gather = Closure::<dyn FnMut(web_sys::Event)>::new(move |_event: web_sys::Event| {
        note(
            &sink,
            &format!("gather: {:?}", watched.ice_gathering_state()),
        );
    });
    let _ = pc.add_event_listener_with_callback(
        "icegatheringstatechange",
        gather.as_ref().unchecked_ref(),
    );
    gather.forget();

    let sink = Rc::clone(log);
    let watched = pc.clone();
    let ice = Closure::<dyn FnMut(web_sys::Event)>::new(move |_event: web_sys::Event| {
        note(&sink, &format!("ice: {:?}", watched.ice_connection_state()));
    });
    let _ = pc
        .add_event_listener_with_callback("iceconnectionstatechange", ice.as_ref().unchecked_ref());
    ice.forget();

    let sink = Rc::clone(log);
    let watched = pc.clone();
    let conn = Closure::<dyn FnMut(web_sys::Event)>::new(move |_event: web_sys::Event| {
        note(&sink, &format!("conn: {:?}", watched.connection_state()));
    });
    let _ =
        pc.add_event_listener_with_callback("connectionstatechange", conn.as_ref().unchecked_ref());
    conn.forget();

    let sink = Rc::clone(log);
    let candidate = Closure::<dyn FnMut(RtcPeerConnectionIceEvent)>::new(
        move |event: RtcPeerConnectionIceEvent| {
            let line = match event.candidate() {
                Some(candidate) => describe_candidate(&candidate.candidate()),
                None => "candidates done".to_owned(),
            };
            note(&sink, &line);
        },
    );
    let _ = pc.add_event_listener_with_callback("icecandidate", candidate.as_ref().unchecked_ref());
    candidate.forget();
}

/// One gathered candidate as a readable line: `candidate v4 host 192.168.1.5:54321`
/// or `candidate v6 srflx [2001:db8::1]:46223` — the address, port and type,
/// which is what tells a stuck attempt whether the two were even on the
/// same kind of network.
fn describe_candidate(line: &str) -> String {
    let fields: Vec<&str> = line.split_whitespace().collect();
    if fields.len() < 8 {
        return format!("candidate: {line}");
    }
    let address = fields[4];
    let port = fields[5];
    let kind = fields[7];
    let family = if address.contains(':') { "v6" } else { "v4" };
    if address.contains(':') {
        format!("candidate {family} {kind} [{address}]:{port}")
    } else {
        format!("candidate {family} {kind} {address}:{port}")
    }
}
