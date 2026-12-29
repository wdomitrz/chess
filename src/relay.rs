//! Playing across two phones that cannot reach each other directly.
//!
//! The direct link ([`crate::link`] + `crate::rtc`) needs a path the two
//! browsers can open between them: the same home network, or a NAT that lets
//! a hole be punched through it. Two phones on mobile data usually sit behind
//! *symmetric* carrier NAT: every destination is given a fresh public port,
//! so neither can be reached at the address the other was told, and every
//! ICE pair ends `sent N, recv 0`.
//!
//! This module is the fallback for exactly that case: the game messages go
//! through a **public publish/subscribe broker** (MQTT over WebSocket — an
//! ordinary HTTPS connection, which any phone's network allows) instead of a
//! direct WebRTC channel. Nothing to configure and no account: the free
//! brokers only have to carry a few small encrypted text messages.
//!
//! Everything here is plain Rust — no `web-sys`, no `js-sys` — so the whole
//! protocol is exercised by `cargo test` on the host. The browser side (the
//! WebSocket client) is `crate::mqtt`.
//!
//! # The room: derived from the two connection codes
//!
//! The players already swapped a connection code each way to try the direct
//! link, so both hold the same two strings. Those two codes, *sorted* so the
//! order does not matter, are hashed into a [`Room`] — no extra secret for
//! anyone to copy. From the room are derived, one-way:
//!
//! * the **topic** both subscribe and publish to — a hash of the room, so
//!   the broker never learns anything it could use to find another game;
//! * the **key** (AES-256-GCM) every payload is sealed with, with a fresh
//!   random nonce per message.
//!
//! The broker therefore sees only ciphertext and an opaque topic name; it
//! learns that two clients share a topic and how long their messages are,
//! and nothing about the game. A wrong code, a stale message, another
//! room's traffic: none of it opens — it is simply dropped.
//!
//! # The envelope
//!
//! The plaintext is one character for the sender's side (`h` host / `g`
//! guest), one for the kind (`H` hello, `P` ping, `M` message), and the
//! text. Sealed it becomes `base64url(nonce || ciphertext+tag)`, which is
//! a single MQTT-safe token (no spaces, no padding).

use std::fmt::Write as _;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use sha2::{Digest, Sha256};

/// The prefix a human-readable room code opens with.
pub const CODE_PREFIX: &str = "chess-relay1:";

/// The room's entropy, 128 bits: enough that guessing a room's topic is not
/// worth the attempts.
const ROOM_BYTES: usize = 16;

/// The alphabet a room code is written in: 24 lowercase letters (no `l` or
/// `o`, which are easily misread) and the digits 2–9 — 32 symbols, read out
/// loud or typed by a person without guessing.
const ROOM_ALPHABET: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";

/// How many characters a room code's body carries: 128 bits at five bits a
/// character, rounded up.
pub const ROOM_CHARS: usize = 26;

/// A room: the shared secret both players hold. For the link fallback it is
/// derived from the two connection codes they already exchanged, so there is
/// nothing extra to send; [`Room::from_random`] makes one out of random
/// bytes for anything that wants a stand-alone room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Room {
    /// The 16 bytes the room is keyed on.
    pub bytes: [u8; ROOM_BYTES],
}

impl Room {
    /// A room from 16 bytes the caller supplied (the browser supplies
    /// `crypto.getRandomValues`, tests a fixed pattern).
    #[must_use]
    pub const fn from_random(bytes: [u8; ROOM_BYTES]) -> Self {
        Self { bytes }
    }

    /// The room two players share, derived from the two connection codes
    /// they swapped. Sorted first so the order they were pasted in does not
    /// matter: both sides compute the same room.
    #[must_use]
    pub fn from_codes(own: &str, peer: &str) -> Self {
        let own = own.trim();
        let peer = peer.trim();
        let (first, second) = if own <= peer {
            (own, peer)
        } else {
            (peer, own)
        };
        let mut hasher = Sha256::new();
        hasher.update(b"chess-relay1 room");
        hasher.update(first.as_bytes());
        hasher.update([0]);
        hasher.update(second.as_bytes());
        let digest = hasher.finalize();
        let mut bytes = [0u8; ROOM_BYTES];
        bytes.copy_from_slice(&digest[..ROOM_BYTES]);
        Self { bytes }
    }

    /// The room a human-readable code names, or `None` for anything
    /// malformed. Case, dashes and whitespace are forgiven.
    #[must_use]
    pub fn parse(code: &str) -> Option<Self> {
        let body = code.trim().strip_prefix(CODE_PREFIX)?;
        let cleaned: Vec<u8> = body
            .bytes()
            .filter(|byte| !byte.is_ascii_whitespace() && *byte != b'-')
            .map(|byte| byte.to_ascii_lowercase())
            .collect();
        if cleaned.len() != ROOM_CHARS {
            return None;
        }
        let mut acc: u32 = 0;
        let mut bits: u32 = 0;
        let mut out = [0u8; ROOM_BYTES];
        let mut written = 0usize;
        for byte in cleaned {
            let value = ROOM_ALPHABET.iter().position(|c| *c == byte)? as u32;
            acc = acc << 5 | value;
            bits += 5;
            if bits >= 8 {
                bits -= 8;
                out[written] = (acc >> bits) as u8;
                written += 1;
                acc &= (1 << bits) - 1;
            }
        }
        // The encoder padded with zero bits; anything else is not a code.
        if written != ROOM_BYTES || bits >= 5 || acc != 0 {
            return None;
        }
        Some(Self { bytes: out })
    }

    /// The room as a human-readable code: the prefix, then the 26
    /// characters in groups of four separated by dashes.
    #[must_use]
    pub fn code(&self) -> String {
        let mut body = String::with_capacity(ROOM_CHARS);
        let mut acc: u32 = 0;
        let mut bits: u32 = 0;
        for &byte in &self.bytes {
            acc = (acc << 8) | u32::from(byte);
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                body.push(char::from(ROOM_ALPHABET[(acc >> bits) as usize & 0x1F]));
                // Keep only the bits not yet consumed: the accumulator is
                // 32 bits wide and would otherwise overflow on the long.
                acc &= (1 << bits) - 1;
            }
        }
        if bits > 0 {
            body.push(char::from(
                ROOM_ALPHABET[(acc << (5 - bits)) as usize & 0x1F],
            ));
        }
        let grouped: Vec<&str> = body
            .as_bytes()
            .chunks(4)
            .map(|chunk| std::str::from_utf8(chunk).unwrap_or_default())
            .collect();
        format!("{CODE_PREFIX}{}", grouped.join("-"))
    }

    /// The MQTT topic the two players meet on: a hash of the room under a
    /// domain string of its own, so the broker never sees the room itself.
    #[must_use]
    pub fn topic(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(b"chess-relay1 topic");
        hasher.update(self.bytes);
        let digest = hasher.finalize();
        format!("chess-relay1/{}", base64url(&digest[..20]))
    }

    /// The AES-256-GCM key every message is sealed with: a hash of the room
    /// under its own distinct domain string.
    #[must_use]
    pub fn key(&self) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(b"chess-relay1 key");
        hasher.update(self.bytes);
        let digest = hasher.finalize();
        let mut key = [0u8; 32];
        key.copy_from_slice(&digest);
        key
    }
}

/// Which side of the link sent an envelope: the host (White) or the guest
/// (Black).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// The host, White.
    Host,
    /// The guest, Black.
    Guest,
}

impl Side {
    /// The single letter that marks this side in an envelope.
    const fn letter(self) -> char {
        match self {
            Self::Host => 'h',
            Self::Guest => 'g',
        }
    }

    /// The side a letter names.
    fn from_letter(letter: char) -> Option<Self> {
        match letter {
            'h' => Some(Self::Host),
            'g' => Some(Self::Guest),
            _ => None,
        }
    }
}

/// What kind of envelope this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A peer is present on the topic; the other side answers with its own.
    Hello,
    /// A keep-alive ping; any envelope from the peer proves it is alive.
    Ping,
    /// A game message, the text of [`crate::link::Message`].
    Message,
}

impl Kind {
    /// The single letter that marks this kind in an envelope.
    const fn letter(self) -> char {
        match self {
            Self::Hello => 'H',
            Self::Ping => 'P',
            Self::Message => 'M',
        }
    }

    /// The kind a letter names.
    fn from_letter(letter: char) -> Option<Self> {
        match letter {
            'H' => Some(Self::Hello),
            'P' => Some(Self::Ping),
            'M' => Some(Self::Message),
            _ => None,
        }
    }
}

/// One opened envelope: who sent it, what it is, and its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Envelope {
    /// The side that sent it.
    pub side: Side,
    /// What kind of envelope it is.
    pub kind: Kind,
    /// The game message text (empty for a hello or a ping).
    pub body: String,
}

/// Seal one envelope for the topic: `base64url(nonce || ciphertext+tag)`.
///
/// `nonce` is 12 random bytes and must be fresh for every message. Returns
/// `None` only when the ciphertext cannot be produced (never for a game
/// message, which is a few kilobytes).
#[must_use]
pub fn seal(
    key: &[u8; 32],
    nonce: &[u8; 12],
    side: Side,
    kind: Kind,
    body: &str,
) -> Option<String> {
    let mut plain = String::with_capacity(2 + body.len());
    plain.push(side.letter());
    plain.push(kind.letter());
    plain.push_str(body);
    let cipher = Aes256Gcm::new(key.into());
    let sealed = cipher
        .encrypt(Nonce::from_slice(nonce), plain.as_bytes())
        .ok()?;
    let mut bytes = Vec::with_capacity(12 + sealed.len());
    bytes.extend_from_slice(nonce);
    bytes.extend_from_slice(&sealed);
    Some(base64url(&bytes))
}

/// Open one envelope from the topic, or `None` when it is not this room's
/// ciphertext, is malformed, or is not an envelope at all. Never panics on
/// any input.
#[must_use]
pub fn open(key: &[u8; 32], text: &str) -> Option<Envelope> {
    let bytes = base64url_decode(text)?;
    // The nonce (12) plus the AES-GCM tag (16) is the least a sealed empty
    // envelope can be.
    if bytes.len() <= 12 + 16 {
        return None;
    }
    let (nonce, body) = bytes.split_at(12);
    let cipher = Aes256Gcm::new(key.into());
    let opened = cipher.decrypt(Nonce::from_slice(nonce), body).ok()?;
    let plain = String::from_utf8(opened).ok()?;
    let mut chars = plain.chars();
    let side = Side::from_letter(chars.next()?)?;
    let kind = Kind::from_letter(chars.next()?)?;
    let body = chars.as_str().to_owned();
    Some(Envelope { side, kind, body })
}

/// Base64url without padding.
fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let group = b0 << 16 | b1 << 8 | b2;
        out.push(char::from(ALPHABET[(group >> 18) as usize & 0x3F]));
        out.push(char::from(ALPHABET[(group >> 12) as usize & 0x3F]));
        if chunk.len() > 1 {
            out.push(char::from(ALPHABET[(group >> 6) as usize & 0x3F]));
        }
        if chunk.len() > 2 {
            out.push(char::from(ALPHABET[group as usize & 0x3F]));
        }
    }
    out
}

/// Decode base64url without padding, refusing anything else.
fn base64url_decode(text: &str) -> Option<Vec<u8>> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    if text.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for byte in text.bytes() {
        let value = ALPHABET.iter().position(|c| *c == byte)? as u32;
        acc = acc << 6 | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    // A remainder of 6 bits is one base64 digit too many.
    (bits < 6).then_some(out)
}

// ------------------------------------------------------------- MQTT 3.1.1

/// The handful of MQTT 3.1.1 packets a publish/subscribe client needs.
///
/// The broker speaks the full language; this link speaks only what a room
/// needs: connect, subscribe, publish, ping and disconnect. Any other
/// packet on the wire is ignored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Packet {
    /// Client → broker: open a session.
    Connect {
        /// The client id the broker keys the session on.
        client_id: String,
        /// Seconds of silence before the broker drops the session.
        keep_alive: u16,
    },
    /// Broker → client: the session was accepted or refused.
    ConnAck {
        /// `true` when the broker accepted the connection.
        accepted: bool,
    },
    /// Client → broker: subscribe to one topic, asking for QoS 1.
    Subscribe {
        /// The packet identifier the acknowledgement repeats.
        id: u16,
        /// The topic filter.
        topic: String,
    },
    /// Broker → client: the subscription was granted.
    SubAck {
        /// The packet identifier the subscribe carried.
        id: u16,
    },
    /// Either direction: one message on a topic. A message sent with QoS 1
    /// carries a packet identifier, which the receiver acknowledges.
    Publish {
        /// The topic the message travels under.
        topic: String,
        /// The packet identifier, when the message was sent at QoS 1.
        id: Option<u16>,
        /// The message bytes.
        payload: Vec<u8>,
    },
    /// Client → broker: the QoS 1 acknowledgement of a received publish.
    PubAck {
        /// The packet identifier of the publish being acknowledged.
        id: u16,
    },
    /// Client → broker: keep-alive ping.
    PingReq,
    /// Broker → client: the answer to a ping.
    PingResp,
    /// Client → broker: close the session cleanly.
    Disconnect,
}

/// Encode one packet for the wire, or `None` when the packet is not one a
/// client may send (or holds a string longer than MQTT's 65535-byte limit).
///
/// Publishes are always QoS 1, so they always carry a packet id: the
/// broker acknowledges them and may retry, and a retried game message is
/// harmless because every message in the link is idempotent.
#[must_use]
pub fn encode(packet: &Packet) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    let first = match packet {
        Packet::Connect {
            client_id,
            keep_alive,
        } => {
            // Protocol name, protocol level 4 (3.1.1), clean session flag,
            // then the keep-alive seconds and the client id.
            push_string(&mut body, "MQTT")?;
            body.push(4);
            body.push(0x02);
            body.extend_from_slice(&keep_alive.to_be_bytes());
            push_string(&mut body, client_id)?;
            0x10
        }
        Packet::Subscribe { id, topic } => {
            body.extend_from_slice(&id.to_be_bytes());
            push_string(&mut body, topic)?;
            body.push(1); // requested QoS 1
                          // SUBSCRIBE's fixed-header flags are reserved as 0010.
            0x82
        }
        Packet::Publish { topic, id, payload } => {
            let id = (*id)?;
            push_string(&mut body, topic)?;
            body.extend_from_slice(&id.to_be_bytes());
            body.extend_from_slice(payload);
            // PUBLISH with QoS 1: flags 0010.
            0x32
        }
        Packet::PubAck { id } => {
            body.extend_from_slice(&id.to_be_bytes());
            0x40
        }
        Packet::PingReq => 0xC0,
        Packet::Disconnect => 0xE0,
        // Broker-to-client packets are never encoded on this side.
        Packet::ConnAck { .. } | Packet::SubAck { .. } | Packet::PingResp => return None,
    };
    let mut out = vec![first];
    push_varint(&mut out, body.len())?;
    out.extend_from_slice(&body);
    Some(out)
}

/// Read the first packet out of `bytes`, returning it and how many bytes it
/// used. `None` when the buffer does not yet hold a whole packet.
///
/// A caller feeds the bytes it receives into a buffer and keeps calling this
/// until it returns `None`: a WebSocket message may hold several MQTT
/// packets, or part of one.
#[must_use]
pub fn decode(bytes: &[u8]) -> Option<(Packet, usize)> {
    let header = *bytes.first()?;
    let (length, mut at) = read_varint(bytes, 1)?;
    let end = at.checked_add(length)?;
    let body = bytes.get(at..end)?;
    let packet = match header >> 4 {
        2 => {
            if body.len() != 2 {
                return None;
            }
            Packet::ConnAck {
                accepted: body[1] == 0,
            }
        }
        9 => {
            if body.len() < 3 {
                return None;
            }
            Packet::SubAck {
                id: u16::from_be_bytes([body[0], body[1]]),
            }
        }
        3 => {
            let (topic, used) = read_string(body)?;
            let mut rest = &body[used..];
            let qos = (header >> 1) & 0x03;
            let id = if qos > 0 {
                if rest.len() < 2 {
                    return None;
                }
                let id = u16::from_be_bytes([rest[0], rest[1]]);
                rest = &rest[2..];
                Some(id)
            } else {
                None
            };
            Packet::Publish {
                topic,
                id,
                payload: rest.to_vec(),
            }
        }
        4 => {
            if body.len() < 2 {
                return None;
            }
            Packet::PubAck {
                id: u16::from_be_bytes([body[0], body[1]]),
            }
        }
        13 => Packet::PingResp,
        _ => return None,
    };
    at = end;
    Some((packet, at))
}

/// Write a two-byte big-endian length and a string's bytes.
fn push_string(out: &mut Vec<u8>, text: &str) -> Option<()> {
    let len = u16::try_from(text.len()).ok()?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(text.as_bytes());
    Some(())
}

/// Read a two-byte big-endian length and that many bytes as a string.
fn read_string(body: &[u8]) -> Option<(String, usize)> {
    let len = usize::from(u16::from_be_bytes([*body.first()?, *body.get(1)?]));
    let end = 2usize.checked_add(len)?;
    let text = std::str::from_utf8(body.get(2..end)?).ok()?;
    Some((text.to_owned(), end))
}

/// MQTT's variable-length remaining-length encoding: 7 bits a byte, the top
/// bit meaning "more follows", at most four bytes.
fn push_varint(out: &mut Vec<u8>, mut value: usize) -> Option<()> {
    loop {
        let mut byte = u8::try_from(value % 128).ok()?;
        value /= 128;
        if value > 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            return Some(());
        }
        if out.len() > 4 + 1 {
            return None;
        }
    }
}

/// Read a variable-length remaining length starting at `start`; returns it
/// and the index after it.
fn read_varint(bytes: &[u8], start: usize) -> Option<(usize, usize)> {
    let mut value = 0usize;
    let mut multiplier = 1usize;
    for index in 0..4 {
        let byte = *bytes.get(start + index)?;
        value += usize::from(byte & 0x7F) * multiplier;
        if byte & 0x80 == 0 {
            return Some((value, start + index + 1));
        }
        multiplier *= 128;
    }
    None
}

/// A client-side packet identifier counter: starts at 1, cycles through the
/// 16-bit range without ever producing 0 (which is not a valid identifier).
#[derive(Debug, Default)]
pub struct Session {
    next: u16,
}

impl Session {
    /// The next packet identifier.
    pub fn next_id(&mut self) -> u16 {
        self.next = self.next.wrapping_add(1);
        if self.next == 0 {
            self.next = 1;
        }
        self.next
    }
}

/// A client id from 16 random bytes, as 32 lowercase hex characters.
#[must_use]
pub fn client_id(random: [u8; 16]) -> String {
    let mut out = String::with_capacity(32);
    for byte in random {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room() -> Room {
        Room::from_random([
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
            0xee, 0xff,
        ])
    }

    // ------------------------------------------------------------ the room

    #[test]
    fn a_room_code_round_trips() {
        let room = room();
        let code = room.code();
        assert!(code.starts_with(CODE_PREFIX), "{code}");
        assert_eq!(Room::parse(&code), Some(room));
        // Case, dashes and whitespace in the body are forgiven; the prefix
        // is part of the format and is not.
        let (prefix, body) = code.split_at(CODE_PREFIX.len());
        let mangled = format!("{prefix}{}", body.to_uppercase().replace('-', " \n"));
        assert_eq!(Room::parse(&mangled), Some(room));
        assert!(Room::parse(&code.to_uppercase()).is_none());
        // 26 characters, grouped four at a time: six dashes.
        let body = code.strip_prefix(CODE_PREFIX).expect("the prefix");
        let chars: Vec<char> = body.chars().filter(|c| *c != '-').collect();
        assert_eq!(chars.len(), ROOM_CHARS);
        assert_eq!(body.chars().filter(|c| *c == '-').count(), 6);
        assert!(chars.iter().all(|c| ROOM_ALPHABET.contains(&(*c as u8))));
    }

    #[test]
    fn malformed_room_codes_are_refused() {
        for bad in [
            "",
            "chess-relay1:",
            "chess-relay1:abcd",
            "chess-relay2:abcdefghjkmnpqrstuvwxyz",
            "chess1:abcdefghjkmnpqrstuvwxyz2",
            "chess-relay1:abcdefghjkmnpqrstuvwxyz0", // 0 is not in the alphabet
            "chess-relay1:abcdefghjkmnpqrstuvwxyz23", // 28 chars
        ] {
            assert!(Room::parse(bad).is_none(), "{bad:?} must be refused");
        }
        // A valid code with a non-zero padding bit is refused: the encoder
        // always leaves the padding zero.
        let mut code = room().code();
        let last = code.chars().last().expect("non-empty");
        let replacement = if last == 'z' { 'y' } else { 'z' };
        code.pop();
        code.push(replacement);
        assert!(Room::parse(&code).is_none());
    }

    #[test]
    fn the_room_comes_from_both_codes_in_either_order() {
        let one = "chess1:AAAA";
        let two = "chess1:BBBB";
        let a = Room::from_codes(one, two);
        let b = Room::from_codes(two, one);
        assert_eq!(a, b, "order of the two codes must not matter");
        assert_ne!(a, Room::from_codes(one, "chess1:CCCC"));
        // Whitespace around a pasted code is ignored.
        assert_eq!(a, Room::from_codes(" chess1:AAAA\n", "chess1:BBBB "));
    }

    #[test]
    fn a_room_never_leaks_itself_into_its_topic_or_key() {
        let room = room();
        let topic = room.topic();
        assert!(topic.starts_with("chess-relay1/"), "{topic}");
        let suffix = topic.strip_prefix("chess-relay1/").unwrap().to_owned();
        assert_eq!(suffix.len(), 27, "{suffix}");
        assert!(suffix
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        // The raw room bytes and the readable code appear nowhere.
        let hex: String = room.bytes.iter().map(|b| format!("{b:02x}")).collect();
        assert!(!topic.contains(&hex));
        assert_ne!(room.key()[..4], room.bytes[..4]);
        // Different rooms never share a topic or a key.
        let other = Room::from_random([1; 16]);
        assert_ne!(other.topic(), topic);
        assert_ne!(other.key(), room.key());
    }

    // --------------------------------------------------------- the envelope

    #[test]
    fn an_envelope_round_trips_and_carries_its_sender_and_kind() {
        let key = room().key();
        let nonce = [7u8; 12];
        let text = "state v2 600000+0 599000 600000 e2e4@600000";
        let sealed = seal(&key, &nonce, Side::Guest, Kind::Message, text).expect("seals");
        assert_eq!(
            open(&key, &sealed),
            Some(Envelope {
                side: Side::Guest,
                kind: Kind::Message,
                body: text.to_owned(),
            })
        );
        let hello = seal(&key, &nonce, Side::Host, Kind::Hello, "").expect("seals");
        assert_eq!(
            open(&key, &hello),
            Some(Envelope {
                side: Side::Host,
                kind: Kind::Hello,
                body: String::new(),
            })
        );
        let ping = seal(&key, &nonce, Side::Host, Kind::Ping, "").expect("seals");
        assert_eq!(open(&key, &ping).map(|e| e.kind), Some(Kind::Ping));
        // A different nonce gives different ciphertext for the same text.
        assert_ne!(
            seal(&key, &[7u8; 12], Side::Host, Kind::Message, "x"),
            seal(&key, &[8u8; 12], Side::Host, Kind::Message, "x")
        );
    }

    #[test]
    fn an_envelope_opens_only_with_its_own_key_and_is_dropped_otherwise() {
        let key = room().key();
        let sealed = seal(&key, &[3u8; 12], Side::Host, Kind::Message, "move e2e4").unwrap();
        // Another room's key cannot open it.
        assert!(open(&Room::from_random([9; 16]).key(), &sealed).is_none());
        // A flipped character is a different ciphertext, not just a letter.
        let mut bytes = sealed.clone().into_bytes();
        let mid = bytes.len() / 2;
        bytes[mid] = if bytes[mid] == b'A' { b'B' } else { b'A' };
        assert!(open(&key, &String::from_utf8(bytes).unwrap()).is_none());
        // Bit-level tamper in the tag.
        let mut raw = base64url_decode(&sealed).unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 1;
        assert!(open(&key, &base64url(&raw)).is_none());
        // Truncation, garbage, empty.
        assert!(open(&key, "").is_none());
        assert!(open(&key, "!!!").is_none());
        assert!(open(&key, &sealed[..sealed.len() / 2]).is_none());
        assert!(open(&key, "AAAA").is_none());
    }

    #[test]
    fn the_envelope_text_is_one_mqtt_safe_token() {
        let sealed = seal(
            &room().key(),
            &[1; 12],
            Side::Host,
            Kind::Message,
            "hello world",
        )
        .unwrap();
        assert!(sealed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        assert!(!sealed.contains('='));
    }

    // ------------------------------------------------------------ the MQTT

    #[test]
    fn every_client_packet_encodes_and_the_broker_packets_decode() {
        let connect = encode(&Packet::Connect {
            client_id: "0123456789abcdef0123456789abcdef".to_owned(),
            keep_alive: 30,
        })
        .expect("connect encodes");
        assert_eq!(connect[0], 0x10);
        // Body: 2-byte length then "MQTT", level, flags, keep-alive, then the
        // client id.
        assert_eq!(&connect[4..8], b"MQTT");
        assert_eq!(connect[8], 4, "protocol level 3.1.1");
        assert_eq!(connect[9], 0x02, "clean session");
        assert_eq!(&connect[10..12], &30u16.to_be_bytes());
        assert_eq!(&connect[12..14], &32u16.to_be_bytes());

        let subscribe = encode(&Packet::Subscribe {
            id: 7,
            topic: "chess-relay1/abc".to_owned(),
        })
        .expect("subscribe encodes");
        assert_eq!(subscribe[0], 0x82, "SUBSCRIBE keeps flags 0010");
        assert_eq!(&subscribe[2..4], &7u16.to_be_bytes());
        // Topic length at 4..6, topic at 6.., then the requested QoS.
        assert_eq!(&subscribe[4..6], &16u16.to_be_bytes(), "topic length");
        assert_eq!(*subscribe.last().unwrap(), 1, "requested QoS 1");

        let publish = encode(&Packet::Publish {
            topic: "chess-relay1/abc".to_owned(),
            id: Some(9),
            payload: b"payload".to_vec(),
        })
        .expect("publish encodes");
        assert_eq!(publish[0], 0x32, "PUBLISH QoS 1");
        assert_eq!(
            decode(&publish),
            Some((
                Packet::Publish {
                    topic: "chess-relay1/abc".to_owned(),
                    id: Some(9),
                    payload: b"payload".to_vec(),
                },
                publish.len()
            ))
        );

        assert_eq!(
            encode(&Packet::PubAck { id: 9 }),
            Some(vec![0x40, 0x02, 0x00, 0x09])
        );
        assert_eq!(encode(&Packet::PingReq), Some(vec![0xC0, 0x00]));
        assert_eq!(encode(&Packet::Disconnect), Some(vec![0xE0, 0x00]));
    }

    #[test]
    fn broker_packets_decode_and_broker_only_ones_refuse_to_encode() {
        assert_eq!(
            decode(&[0x20, 0x02, 0x00, 0x00]),
            Some((Packet::ConnAck { accepted: true }, 4))
        );
        assert_eq!(
            decode(&[0x20, 0x02, 0x00, 0x05]),
            Some((Packet::ConnAck { accepted: false }, 4))
        );
        assert_eq!(
            decode(&[0x90, 0x03, 0x00, 0x07, 0x01]),
            Some((Packet::SubAck { id: 7 }, 5))
        );
        assert_eq!(decode(&[0xD0, 0x00]), Some((Packet::PingResp, 2)));
        assert_eq!(
            decode(&[0x40, 0x02, 0x00, 0x09]),
            Some((Packet::PubAck { id: 9 }, 4))
        );
        // A QoS 0 publish from the broker carries no packet id.
        let qos0 = [0x30, 0x07, 0x00, 0x03, b'a', b'/', b'b', b'x', b'y'];
        assert_eq!(
            decode(&qos0),
            Some((
                Packet::Publish {
                    topic: "a/b".to_owned(),
                    id: None,
                    payload: b"xy".to_vec(),
                },
                qos0.len()
            ))
        );
        for only_server in [
            Packet::ConnAck { accepted: true },
            Packet::SubAck { id: 1 },
            Packet::PingResp,
        ] {
            assert!(encode(&only_server).is_none());
        }
        // A publish with no packet id cannot be sent at QoS 1.
        assert!(encode(&Packet::Publish {
            topic: "t".to_owned(),
            id: None,
            payload: vec![],
        })
        .is_none());
    }

    #[test]
    fn decode_needs_a_whole_packet_and_refuses_garbage() {
        assert!(decode(&[]).is_none());
        assert!(decode(&[0x20]).is_none(), "no length yet");
        assert!(decode(&[0x20, 0x02, 0x00]).is_none(), "half a CONNACK");
        assert!(
            decode(&[0x20, 0x02, 0x00, 0x00, 0x00]).is_some(),
            "extra bytes are left for the next call"
        );
        assert!(
            decode(&[0x20, 0x05, 0x00, 0x00, 0, 0, 0]).is_none(),
            "CONNACK body is two bytes"
        );
        assert!(decode(&[0xF0, 0x00]).is_none(), "unknown packet type");
        // Publish claiming a topic longer than the body.
        assert!(decode(&[0x30, 0x03, 0x00, 0x10, 0x61]).is_none());
        // A QoS 1 publish with a missing packet id.
        assert!(decode(&[0x32, 0x05, 0x00, 0x01, b'a', 0x00]).is_none());
        // A varint of five bytes is not MQTT.
        assert!(decode(&[0x30, 0xFF, 0xFF, 0xFF, 0xFF, 0x01, 0]).is_none());
    }

    #[test]
    fn a_large_publish_uses_the_multibyte_remaining_length() {
        let topic = "chess-relay1/abcdefghijklmnopqrstuvwxyz1";
        let payload = vec![b'x'; 300];
        let packet = encode(&Packet::Publish {
            topic: topic.to_owned(),
            id: Some(1),
            payload: payload.clone(),
        })
        .expect("publishes");
        assert_eq!(packet[0], 0x32);
        assert!(packet[1] & 0x80 != 0, "remaining length needs two bytes");
        assert_eq!(
            decode(&packet),
            Some((
                Packet::Publish {
                    topic: topic.to_owned(),
                    id: Some(1),
                    payload,
                },
                packet.len()
            ))
        );
    }

    #[test]
    fn two_packets_in_one_buffer_decode_one_after_the_other() {
        let one = encode(&Packet::Publish {
            topic: "chess-relay1/t".to_owned(),
            id: Some(1),
            payload: b"one".to_vec(),
        })
        .unwrap();
        let two = encode(&Packet::Publish {
            topic: "chess-relay1/t".to_owned(),
            id: Some(2),
            payload: b"two".to_vec(),
        })
        .unwrap();
        let mut both = one.clone();
        both.extend_from_slice(&two);
        let (first, used) = decode(&both).expect("first packet");
        assert_eq!(
            first,
            Packet::Publish {
                topic: "chess-relay1/t".to_owned(),
                id: Some(1),
                payload: b"one".to_vec(),
            }
        );
        let (second, used2) = decode(&both[used..]).expect("second packet");
        assert_eq!(
            second,
            Packet::Publish {
                topic: "chess-relay1/t".to_owned(),
                id: Some(2),
                payload: b"two".to_vec(),
            }
        );
        assert_eq!(used + used2, both.len());
    }

    #[test]
    fn session_ids_cycle_without_ever_being_zero() {
        let mut session = Session::default();
        assert_eq!(session.next_id(), 1);
        assert_eq!(session.next_id(), 2);
        session.next = u16::MAX;
        assert_eq!(session.next_id(), 1, "wraps past zero to one");
    }

    #[test]
    fn a_client_id_is_32_lowercase_hex_characters() {
        let id = client_id([
            0x00, 0x01, 0x0a, 0xff, 0x10, 0x20, 0x30, 0x40, 0, 0, 0, 0, 0, 0, 0, 0xab,
        ]);
        assert_eq!(id, "00010aff1020304000000000000000ab");
        assert_eq!(id.len(), 32);
    }
}
