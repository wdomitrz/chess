//! The browser side of the relay fallback: one MQTT-over-WebSocket session
//! to a public broker, carrying the packets of [`crate::relay`].
//!
//! A WebSocket to `wss://broker.hivemq.com:8884/mqtt` (or the second broker)
//! is ordinary HTTPS traffic — a phone on mobile data lets it through
//! whatever its carrier NAT does to incoming UDP. On top of it this speaks
//! the small MQTT 3.1.1 subset in [`crate::relay`]: connect, subscribe to
//! the room's topic, publish sealed envelopes, answer the broker's keep-alive.
//!
//! Nothing here knows about rooms or games: it takes a topic, a subscribe
//! and a payload, and hands payloads back up through a callback. Compiled
//! only for wasm32, like `rtc`.

use std::cell::RefCell;
use std::rc::Rc;

use wasm_bindgen::closure::Closure;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{BinaryType, WebSocket};

use crate::relay::{self, Packet};

/// The public brokers to try, in order. Both are free, account-less brokers
/// that answer MQTT-over-WebSocket on a TLS port; the second is only used
/// by the caller when the first cannot be reached.
pub const BROKERS: [&str; 2] = [
    "wss://broker.hivemq.com:8884/mqtt",
    "wss://broker.emqx.io:8084/mqtt",
];

/// How often to ping the broker so it does not drop a quiet session, in
/// milliseconds — half the announced keep-alive, so one missed ping is not
/// fatal by itself.
const PING_MS: i32 = 15_000;

/// The keep-alive the client announces to the broker, in seconds.
const KEEP_ALIVE_S: u16 = 30;

/// A broker session: the WebSocket, the topic subscribed, and what the page
/// hears back.
pub struct Broker {
    socket: WebSocket,
    /// The topic this session subscribes to and publishes on.
    topic: String,
    /// Bytes received but not yet a whole MQTT packet.
    buffer: Rc<RefCell<Vec<u8>>>,
    /// The packet-identifier counter for publishes and subscribes.
    session: Rc<RefCell<relay::Session>>,
    /// Whether the broker's CONNACK accepted us — nothing may be published
    /// before it, and MQTT forbids a second CONNECT on the session.
    ready: Rc<RefCell<bool>>,
    /// The keep-alive interval's handle, cleared when the session closes.
    ping: Rc<RefCell<Option<i32>>>,
    /// Set once the session is over (broker refused, socket closed, or the
    /// page closed it), so a late callback or timer does nothing.
    closed: Rc<RefCell<bool>>,
}

impl Broker {
    /// Open a session to `url` and move it to `topic` with `client_id`.
    ///
    /// Synchronous: the WebSocket connects in the background. `on_message`
    /// receives each sealed payload delivered on the topic (as text) and
    /// `on_closed` fires once when the session dies (socket closed or the
    /// broker refused the connection) — unless [`Broker::close`] ended it.
    ///
    /// # Errors
    ///
    /// When the browser refuses the WebSocket URL at once (a malformed URL,
    /// or a security policy blocking it).
    pub fn open(
        url: &str,
        client_id: &str,
        topic: &str,
        on_message: Rc<dyn Fn(String)>,
        on_closed: Rc<dyn Fn()>,
    ) -> Result<Self, JsValue> {
        let socket = WebSocket::new_with_str(url, "mqtt")?;
        socket.set_binary_type(BinaryType::Arraybuffer);
        let broker = Self {
            socket: socket.clone(),
            topic: topic.to_owned(),
            buffer: Rc::new(RefCell::new(Vec::new())),
            session: Rc::new(RefCell::new(relay::Session::default())),
            ready: Rc::new(RefCell::new(false)),
            ping: Rc::new(RefCell::new(None)),
            closed: Rc::new(RefCell::new(false)),
        };
        broker.wire(client_id, on_message, on_closed);
        Ok(broker)
    }

    /// Publish one sealed envelope on the subscribed topic. Returns `false`
    /// until the broker has accepted the connection, and once the session
    /// is closed: the caller's keep-alive or re-offer decides what next.
    pub fn send(&self, payload: &str) -> bool {
        if !*self.ready.borrow() || *self.closed.borrow() {
            return false;
        }
        let id = self.session.borrow_mut().next_id();
        let Some(packet) = relay::encode(&Packet::Publish {
            topic: self.topic.clone(),
            id: Some(id),
            payload: payload.as_bytes().to_vec(),
        }) else {
            return false;
        };
        self.socket.send_with_u8_array(&packet).is_ok()
    }

    /// Whether the broker accepted the session and it is still open.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        *self.ready.borrow() && !*self.closed.borrow()
    }

    /// Close the session on purpose: stop pinging and close the WebSocket
    /// without calling `on_closed`.
    pub fn close(&self) {
        *self.closed.borrow_mut() = true;
        let handle = self.ping.borrow_mut().take();
        if let (Some(handle), Some(window)) = (handle, web_sys::window()) {
            window.clear_interval_with_handle(handle);
        }
        let _ = self.socket.close();
    }

    /// Hook the socket's events up. Kept separate from `open` so the
    /// closures can capture the broker's own shared state.
    fn wire(&self, client_id: &str, on_message: Rc<dyn Fn(String)>, on_closed: Rc<dyn Fn()>) {
        // OPEN: send CONNECT. The CONNACK handler then subscribes.
        let client_id = client_id.to_owned();
        let socket = self.socket.clone();
        let opened = Closure::<dyn FnMut()>::new(move || {
            if let Some(connect) = relay::encode(&Packet::Connect {
                client_id: client_id.clone(),
                keep_alive: KEEP_ALIVE_S,
            }) {
                let _ = socket.send_with_u8_array(&connect);
            }
        });
        self.socket
            .set_onopen(Some(opened.as_ref().unchecked_ref()));
        opened.forget();

        // MESSAGE: append to the buffer, then decode every whole packet in
        // it — one WebSocket message can hold several MQTT packets, or part
        // of one.
        let buffer = Rc::clone(&self.buffer);
        let session = Rc::clone(&self.session);
        let ready = Rc::clone(&self.ready);
        let ping = Rc::clone(&self.ping);
        let closed = Rc::clone(&self.closed);
        let socket = self.socket.clone();
        let topic = self.topic.clone();
        let on_closed_message = Rc::clone(&on_closed);
        let message = Closure::<dyn FnMut(web_sys::MessageEvent)>::new(
            move |event: web_sys::MessageEvent| {
                let bytes = js_sys::Uint8Array::new(&event.data()).to_vec();
                let mut buffer = buffer.borrow_mut();
                buffer.extend_from_slice(&bytes);
                while let Some((packet, used)) = relay::decode(&buffer) {
                    buffer.drain(..used);
                    match packet {
                        Packet::ConnAck { accepted } => {
                            if !accepted {
                                *closed.borrow_mut() = true;
                                on_closed_message();
                                return;
                            }
                            *ready.borrow_mut() = true;
                            // SUBSCRIBE to the room's one topic at QoS 1.
                            let id = session.borrow_mut().next_id();
                            if let Some(subscribe) = relay::encode(&Packet::Subscribe {
                                id,
                                topic: topic.clone(),
                            }) {
                                let _ = socket.send_with_u8_array(&subscribe);
                            }
                            // Keep-alive pings: MQTT wants a packet from the
                            // client inside its keep-alive window.
                            let ping_socket = socket.clone();
                            let ping_closed = Rc::clone(&closed);
                            let tick = Closure::<dyn FnMut()>::new(move || {
                                if *ping_closed.borrow() {
                                    return;
                                }
                                if let Some(ping) = relay::encode(&Packet::PingReq) {
                                    let _ = ping_socket.send_with_u8_array(&ping);
                                }
                            });
                            if let Some(window) = web_sys::window() {
                                if let Ok(handle) = window
                                    .set_interval_with_callback_and_timeout_and_arguments_0(
                                        tick.as_ref().unchecked_ref(),
                                        PING_MS,
                                    )
                                {
                                    *ping.borrow_mut() = Some(handle);
                                }
                            }
                            tick.forget();
                        }
                        Packet::Publish {
                            topic: published,
                            id,
                            payload,
                        } => {
                            if published == topic {
                                if let Ok(text) = String::from_utf8(payload) {
                                    on_message(text);
                                }
                            }
                            // Acknowledge a QoS 1 delivery, or the broker
                            // will redeliver it.
                            if let Some(id) = id {
                                if let Some(ack) = relay::encode(&Packet::PubAck { id }) {
                                    let _ = socket.send_with_u8_array(&ack);
                                }
                            }
                        }
                        // Pings and subscribe acks need nothing from us.
                        Packet::PingResp | Packet::SubAck { .. } => {}
                        // Client→broker packets never arrive from a broker;
                        // ignore anything else.
                        _ => {}
                    }
                }
            },
        );
        self.socket
            .set_onmessage(Some(message.as_ref().unchecked_ref()));
        message.forget();

        // CLOSE: the session is over. Fires on a failed connection too; one
        // call of `on_closed`, and not when the page closed it on purpose.
        let closed = Rc::clone(&self.closed);
        let ping = Rc::clone(&self.ping);
        let closing =
            Closure::<dyn FnMut(web_sys::CloseEvent)>::new(move |_event: web_sys::CloseEvent| {
                if *closed.borrow() {
                    return;
                }
                *closed.borrow_mut() = true;
                let handle = ping.borrow_mut().take();
                if let (Some(handle), Some(window)) = (handle, web_sys::window()) {
                    window.clear_interval_with_handle(handle);
                }
                on_closed();
            });
        self.socket
            .set_onclose(Some(closing.as_ref().unchecked_ref()));
        closing.forget();

        // ERROR is followed by CLOSE in every browser; log it and let the
        // close handler do the one `on_closed` call.
        let error = Closure::<dyn FnMut(web_sys::Event)>::new(move |_event: web_sys::Event| {});
        self.socket
            .set_onerror(Some(error.as_ref().unchecked_ref()));
        error.forget();
    }
}

/// How long to wait before repeating our hello, in milliseconds.
const HELLO_MS: i32 = 2_000;
/// How often to send a ping once the peer is heard, in milliseconds.
const HEARTBEAT_MS: i32 = 5_000;
/// How long without any envelope from the peer before the peer counts as
/// gone, in milliseconds.
const PEER_TIMEOUT_MS: i32 = 20_000;
/// The tick the relay's timers run on, in milliseconds.
const TICK_MS: i32 = 1_000;

/// A relayed link: the room, which seat this side is, and the broker session
/// carrying sealed envelopes.
///
/// The page sees the same operations as the direct [`crate::rtc::Transport`]:
/// `send`, `details`, `connection_state`, `close`. Behind that: the broker is
/// connected and subscribed, a hello goes out until the other side answers,
/// a heartbeat keeps the topic warm, and envelopes from the peer are opened
/// and handed to `on_message`.
pub struct RelayLink {
    shared: Rc<RefCell<RelayShared>>,
}

/// What the relay's closures and timers share.
struct RelayShared {
    side: relay::Side,
    key: [u8; 32],
    topic: String,
    /// The broker session we are talking to, if one is up.
    broker: Option<Rc<Broker>>,
    /// Which of [`BROKERS`] we are trying next.
    next_broker: usize,
    /// The peer has been heard from and has not timed out.
    peer_seen: bool,
    /// When the peer was last heard from.
    last_peer_ms: f64,
    /// When we last said hello.
    last_hello_ms: f64,
    /// When we last sent a heartbeat.
    last_heartbeat_ms: f64,
    /// `on_open` was called for the current session and not yet `on_closed`.
    announced: bool,
    /// The page closed this link.
    closed: bool,
    /// Every broker has been tried and none accepted.
    failed: bool,
    /// What the link has done, for the Details box.
    log: Vec<String>,
    /// The tick's interval handle.
    timer: Option<i32>,
    on_message: Rc<dyn Fn(String)>,
    on_open: Rc<dyn Fn()>,
    on_closed: Rc<dyn Fn()>,
}

impl RelayShared {
    fn note(&mut self, line: String) {
        if self.log.len() < 120 {
            self.log.push(line);
        }
    }
}

impl RelayLink {
    /// Open a relayed session on `room` for `side`.
    ///
    /// Returns immediately: the broker connects in the background and the
    /// session state advances on its tick. `on_open` fires once the peer is
    /// heard on the room's topic, `on_message` for every game message from
    /// the peer, and `on_closed` when the peer goes quiet (sent as an id
    /// `side` so the page can tell the two sides apart).
    pub fn open(
        room: relay::Room,
        side: relay::Side,
        on_message: Rc<dyn Fn(String)>,
        on_open: Rc<dyn Fn()>,
        on_closed: Rc<dyn Fn()>,
    ) -> Self {
        let shared = Rc::new(RefCell::new(RelayShared {
            side,
            key: room.key(),
            topic: room.topic(),
            broker: None,
            next_broker: 0,
            peer_seen: false,
            last_peer_ms: 0.0,
            last_hello_ms: 0.0,
            last_heartbeat_ms: 0.0,
            announced: false,
            closed: false,
            failed: false,
            log: Vec::new(),
            timer: None,
            on_message,
            on_open,
            on_closed,
        }));
        {
            let mut guard = shared.borrow_mut();
            let topic = guard.topic.clone();
            let side = guard.side;
            guard.note(format!("relay: topic {topic} as {}", side_name(side)));
        }
        let link = Self {
            shared: Rc::clone(&shared),
        };
        connect_next(&shared);
        start_timer(&shared);
        link
    }

    /// Seal `text` as a message envelope and publish it on the room's topic.
    /// Returns `false` until the broker is ready, and once the link is
    /// closed or every broker failed.
    #[must_use]
    pub fn send(&self, text: &str) -> bool {
        let (key, side, broker) = {
            let guard = self.shared.borrow();
            if guard.closed || guard.failed {
                return false;
            }
            (guard.key, guard.side, guard.broker.clone())
        };
        let Some(broker) = broker else {
            return false;
        };
        let Some(sealed) = seal_envelope(&key, side, relay::Kind::Message, text) else {
            return false;
        };
        broker.send(&sealed)
    }

    /// What the relay has done so far, for the Details box.
    #[must_use]
    pub fn details(&self) -> String {
        let guard = self.shared.borrow();
        let mut out = String::new();
        for line in &guard.log {
            out.push_str(line);
            out.push('\n');
        }
        out.push_str("relay state: ");
        out.push_str(self.connection_state());
        out
    }

    /// The relay's state: `"connected"` once the peer is heard,
    /// `"connecting"` while waiting, `"failed"` when no broker accepted, or
    /// `"disconnected"` once the link is closed.
    #[must_use]
    pub fn connection_state(&self) -> &'static str {
        let guard = self.shared.borrow();
        if guard.closed {
            "disconnected"
        } else if guard.failed {
            "failed"
        } else if guard.peer_seen {
            "connected"
        } else {
            "connecting"
        }
    }

    /// Close the link: the timer stops and the broker session closes.
    pub fn close(&self) {
        let mut guard = self.shared.borrow_mut();
        guard.closed = true;
        stop_timer(&mut guard);
        if let Some(broker) = guard.broker.take() {
            broker.close();
        }
    }
}

/// The current time in milliseconds since the epoch.
fn now_ms() -> f64 {
    js_sys::Date::now()
}

/// 12 random bytes for a nonce, from the browser's CSPRNG.
fn random_bytes<const N: usize>() -> Option<[u8; N]> {
    let window = web_sys::window()?;
    let crypto = window.crypto().ok()?;
    let mut bytes = [0u8; N];
    crypto.get_random_values_with_u8_array(&mut bytes).ok()?;
    Some(bytes)
}

/// Seal one envelope with a fresh nonce.
fn seal_envelope(
    key: &[u8; 32],
    side: relay::Side,
    kind: relay::Kind,
    text: &str,
) -> Option<String> {
    let nonce = random_bytes::<12>()?;
    relay::seal(key, &nonce, side, kind, text)
}

/// Start the next broker in [`BROKERS`], or mark the relay failed when none
/// is left.
fn connect_next(shared: &Rc<RefCell<RelayShared>>) {
    let (url, topic, client_id) = {
        let mut guard = shared.borrow_mut();
        if guard.closed {
            return;
        }
        if guard.next_broker >= BROKERS.len() {
            guard.failed = true;
            guard.note("relay: no public broker was reachable".to_owned());
            return;
        }
        let url = BROKERS[guard.next_broker].to_owned();
        guard.next_broker += 1;
        let client_id = random_bytes::<16>()
            .map(relay::client_id)
            .unwrap_or_else(|| "chess-relay-fallback-client".to_owned());
        guard.note(format!("relay: connecting to {url}"));
        (url, guard.topic.clone(), client_id)
    };

    let weak = Rc::downgrade(shared);
    let on_message = Rc::new(move |payload: String| {
        if let Some(shared) = weak.upgrade() {
            receive(&shared, &payload);
        }
    });
    let weak = Rc::downgrade(shared);
    let on_closed = Rc::new(move || {
        let Some(shared) = weak.upgrade() else {
            return;
        };
        let (closed_by_page, was_announced) = {
            let mut guard = shared.borrow_mut();
            if guard.closed || guard.failed {
                return;
            }
            guard.broker = None;
            let was_announced = guard.announced;
            guard.announced = false;
            guard.peer_seen = false;
            guard.note("relay: broker connection closed".to_owned());
            (false, was_announced)
        };
        let _ = closed_by_page;
        if was_announced {
            let callback = shared.borrow().on_closed.clone();
            callback();
        }
        connect_next(&shared);
    });

    match Broker::open(&url, &client_id, &topic, on_message, on_closed) {
        Ok(broker) => shared.borrow_mut().broker = Some(Rc::new(broker)),
        Err(_) => {
            shared
                .borrow_mut()
                .note("relay: broker refused the WebSocket at once".to_owned());
            connect_next(shared);
        }
    }
}

/// One sealed payload arrived on the topic. Open it: not ours, not this
/// room's, or malformed means dropped. Any envelope from the peer proves the
/// peer is there; the first one calls `on_open`, and a `Message` goes on to
/// `on_message`.
fn receive(shared: &Rc<RefCell<RelayShared>>, payload: &str) {
    let (opened, side) = {
        let guard = shared.borrow();
        if guard.closed || guard.failed {
            return;
        }
        (relay::open(&guard.key, payload), guard.side)
    };
    let Some(envelope) = opened else {
        return;
    };
    if envelope.side == side {
        // Our own publish, echoed back by the broker.
        return;
    }
    let welcome = {
        let mut guard = shared.borrow_mut();
        guard.last_peer_ms = now_ms();
        let first = !guard.peer_seen;
        guard.peer_seen = true;
        if first {
            guard.note(format!(
                "relay: peer ({}) is on the topic",
                side_name(envelope.side)
            ));
        }
        if envelope.kind == relay::Kind::Message {
            guard.note(format!(
                "relay: got a message ({} bytes)",
                envelope.body.len()
            ));
        }
        if !guard.announced {
            guard.announced = true;
            true
        } else {
            false
        }
    };
    if welcome {
        let callback = shared.borrow().on_open.clone();
        callback();
    }
    if envelope.kind == relay::Kind::Message {
        let callback = shared.borrow().on_message.clone();
        callback(envelope.body);
    }
}

/// A side's name for the log.
fn side_name(side: relay::Side) -> &'static str {
    match side {
        relay::Side::Host => "host",
        relay::Side::Guest => "guest",
    }
}

/// Send a hello until the peer answers (then an occasional heartbeat), and
/// drop a peer that has gone quiet. Runs every [`TICK_MS`].
fn tick(shared: &Rc<RefCell<RelayShared>>) {
    let (ready, kind, side, key) = {
        let mut guard = shared.borrow_mut();
        if guard.closed || guard.failed {
            stop_timer(&mut guard);
            return;
        }
        let now = now_ms();
        if guard.peer_seen && now - guard.last_peer_ms > f64::from(PEER_TIMEOUT_MS) {
            guard.peer_seen = false;
            guard.note("relay: the peer went quiet".to_owned());
            let announced = std::mem::take(&mut guard.announced);
            drop(guard);
            if announced {
                let callback = shared.borrow().on_closed.clone();
                callback();
            }
            return;
        }
        let Some(broker) = guard.broker.clone() else {
            return;
        };
        if !broker.is_ready() {
            return;
        }
        let hello_gap = if guard.peer_seen {
            f64::from(HEARTBEAT_MS)
        } else {
            f64::from(HELLO_MS)
        };
        let mut send_kind = None;
        if now - guard.last_hello_ms >= hello_gap {
            guard.last_hello_ms = now;
            send_kind = Some(if guard.peer_seen {
                relay::Kind::Ping
            } else {
                relay::Kind::Hello
            });
        }
        if guard.peer_seen && now - guard.last_heartbeat_ms >= f64::from(HEARTBEAT_MS) {
            guard.last_heartbeat_ms = now;
            send_kind = Some(relay::Kind::Ping);
        }
        (broker, send_kind, guard.side, guard.key)
    };
    let Some(kind) = kind else {
        return;
    };
    if let Some(sealed) = seal_envelope(&key, side, kind, "") {
        let _ = ready.send(&sealed);
    }
}

/// Start the relay's tick interval, if not already running.
fn start_timer(shared: &Rc<RefCell<RelayShared>>) {
    if shared.borrow().timer.is_some() {
        return;
    }
    let weak = Rc::downgrade(shared);
    let callback = Closure::<dyn FnMut()>::new(move || {
        if let Some(shared) = weak.upgrade() {
            tick(&shared);
        }
    });
    if let Some(window) = web_sys::window() {
        if let Ok(handle) = window.set_interval_with_callback_and_timeout_and_arguments_0(
            callback.as_ref().unchecked_ref(),
            TICK_MS,
        ) {
            shared.borrow_mut().timer = Some(handle);
        }
    }
    callback.forget();
}

/// Stop the tick interval, if one is running.
fn stop_timer(shared: &mut RelayShared) {
    if let Some(handle) = shared.timer.take() {
        if let Some(window) = web_sys::window() {
            window.clear_interval_with_handle(handle);
        }
    }
}
