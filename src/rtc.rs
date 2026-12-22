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

use wasm_bindgen::closure::Closure;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    RtcConfiguration, RtcDataChannel, RtcDataChannelEvent, RtcIceGatheringState, RtcIceServer,
    RtcPeerConnection, RtcPeerConnectionIceEvent, RtcSdpType, RtcSessionDescriptionInit,
};

use crate::link;

/// A public STUN server, to discover what a device looks like from outside its
/// own network. Only this address ever learns the connection attempt: the
/// game itself travels directly between the two browsers once the channel is
/// open.
const STUN: &str = "stun:stun.l.google.com:19302";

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
        let channel = pc.create_data_channel(CHANNEL);
        wire_channel(&channel, &on_message, &on_open, &on_closed);
        Ok(Self {
            pc,
            channel: Rc::new(RefCell::new(Some(channel))),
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
        Ok(Self {
            pc,
            channel: Rc::new(RefCell::new(None)),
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
        link::encode(&sdp).ok_or_else(|| JsValue::from_str("the offer had no usable address"))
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
        link::encode(&sdp).ok_or_else(|| JsValue::from_str("the answer had no usable address"))
    }

    /// Give the host the joiner's answer code. The channel opens from there.
    pub async fn accept(&self, code: &str) -> Result<(), JsValue> {
        let endpoints =
            link::decode(code).ok_or_else(|| JsValue::from_str("not a connection code"))?;
        let sdp = link::sdp_for(&endpoints, true);
        let remote = RtcSessionDescriptionInit::new(RtcSdpType::Answer);
        remote.set_sdp(&sdp);
        JsFuture::from(self.pc.set_remote_description(&remote)).await?;
        Ok(())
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
    let server = RtcIceServer::new();
    server.set_urls_str(STUN);
    let configuration = RtcConfiguration::new();
    let servers = js_sys::Array::new();
    servers.push(&server);
    configuration.set_ice_servers(&servers);
    RtcPeerConnection::new_with_configuration(&configuration)
}
