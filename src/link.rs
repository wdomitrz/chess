//! Playing across two devices without a server of our own.
//!
//! The transport is a WebRTC data channel, opened by a small copy-and-paste
//! exchange of *connection codes*. A code is the answer to one question: what
//! does the other browser need in order to reach this one directly? That is
//! the ICE credentials (a short user fragment and a longer password), the
//! DTLS certificate's fingerprint, and the addresses the browser gathered.
//! Nothing else in an SDP offer/answer is used by a data-channel-only peer
//! connection, so a code carries those fields alone and the far side rebuilds
//! a minimal SDP from them ([`sdp_for`]).
//!
//! Everything here is plain Rust — no `web-sys`, no `js-sys` — so the whole
//! of the code format and the message protocol is exercised by `cargo test`
//! on the host, including every refusal.

use std::fmt::Write as _;

use crate::chess::{Game, TimeControl};

/// Every connection code opens with this, so a pasted string from some other
/// app is refused as "not a connection code" rather than parsed into
/// nonsense: the version after the colon is the format's own number.
pub const CODE_PREFIX: &str = "chess1:";

/// The version byte that follows [`CODE_PREFIX`] inside the packed code.
const CODE_VERSION: u8 = 1;

/// What the far side needs to reach one browser directly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    /// The ICE user fragment (`a=ice-ufrag`).
    pub ufrag: String,
    /// The ICE password (`a=ice-pwd`).
    pub pwd: String,
    /// The SHA-256 fingerprint of the peer's DTLS certificate.
    pub fingerprint: [u8; 32],
    /// The addresses the browser gathered, in the order it offered them.
    pub candidates: Vec<Candidate>,
}

/// One address a peer says it can be reached at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// How the address was obtained: a local interface or a STUN server.
    pub kind: CandidateKind,
    /// The UDP port to try.
    pub port: u16,
    /// The address itself.
    pub address: Address,
}

/// Where a candidate's address came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateKind {
    /// A local interface (or a `.local` name resolving to one).
    Host,
    /// A server-reflexive address: what a STUN server saw us as.
    Srflx,
}

/// A candidate's address.
///
/// IPv4 and IPv6 are both carried: phones are frequently IPv6-only (or
/// IPv6-preferred), and a carrier-grade IPv4 NAT is the case a direct
/// connection cannot cross, so dropping IPv6 can leave two devices with no
/// usable address at all. The rebuilt SDP names the family in its `c=` line
/// — the first candidate's family — and each candidate line repeats its own
/// address; a mixed line list parses on Chrome, which is the browser this
/// app's link runs in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Address {
    /// A host name — in practice the browser's `.local` mDNS alias.
    Name(String),
    /// An IPv4 address.
    V4([u8; 4]),
    /// An IPv6 address.
    V6([u8; 16]),
}

/// Turn one browser's SDP into a connection code, or `None` when the SDP
/// lacks something a data channel cannot be opened without.
///
/// Only the fields [`Endpoints`] carries are read; everything else in the SDP
/// is derived again on the other side by [`sdp_for`].
#[must_use]
pub fn encode(sdp: &str) -> Option<String> {
    let endpoints = parse_sdp(sdp)?;
    let bytes = pack(&endpoints);
    let mut code = String::with_capacity(CODE_PREFIX.len() + bytes.len() * 4 / 3 + 2);
    code.push_str(CODE_PREFIX);
    code.push_str(&base64_encode(&bytes));
    Some(code)
}

/// Read a connection code back into the endpoints it carries, or `None` for
/// anything that is not a well-formed code.
///
/// Whitespace is ignored, so a code that was line-wrapped in a chat message
/// is still a code. Dashes are part of the alphabet and are not ignored.
#[must_use]
pub fn decode(code: &str) -> Option<Endpoints> {
    let body = code.trim();
    let body = body.strip_prefix(CODE_PREFIX)?;
    let cleaned: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = base64_decode(&cleaned)?;
    unpack(&bytes)
}

/// The minimal SDP to hand to `setRemoteDescription` for `endpoints`.
///
/// `answering` selects which side of the exchange this SDP is: the offer
/// (from the host, `a=setup:actpass`) or the answer (from the joiner,
/// `a=setup:active`). The joiner becoming the DTLS client and the offerer the
/// server is the standard pairing; the two `setup` values must disagree about
/// who is client, and these two do.
///
/// The **offer** leaves the host candidates out on purpose. A browser that
/// sees a reachable host address in the remote offer prunes ICE gathering —
/// it keeps the local path and never asks STUN — so the answerer's code came
/// out with only an mDNS `.local` name and no public address. On one machine
/// that .local name still resolves and the two connect; on two devices it
/// resolves to nothing and the attempt sits in "connecting". The answerer is
/// therefore offered the STUN-reflexive addresses only and gathers its own
/// public address; the host candidates the code also carries are handed to
/// the connection afterwards as remote candidates, once gathering is done
/// ([`host_candidates`]). The **answer** keeps every candidate: the host has
/// already gathered its full set and nothing prunes it.
#[must_use]
pub fn sdp_for(endpoints: &Endpoints, answering: bool) -> String {
    // The `c=` line names the address family the m-line carries. It takes
    // the first candidate's family (IPv6 when the first one is IPv6); a
    // `c=IN IP4 0.0.0.0` line with an IPv6 candidate parses on Chrome but is
    // wrong by the letter, so the line follows what is there.
    let connection = endpoints
        .candidates
        .iter()
        .map(|candidate| match &candidate.address {
            Address::V6(_) => "IP6 ::",
            Address::V4(_) | Address::Name(_) => "IP4 0.0.0.0",
        })
        .next()
        .unwrap_or("IP4 0.0.0.0");
    let mut out = String::from("v=0\r\no=- 0 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n");
    out.push_str("a=group:BUNDLE 0\r\n");
    out.push_str("m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n");
    let _ = write!(out, "c=IN {connection}\r\n");
    let _ = write!(out, "a=ice-ufrag:{}\r\n", endpoints.ufrag);
    let _ = write!(out, "a=ice-pwd:{}\r\n", endpoints.pwd);
    let _ = write!(
        out,
        "a=fingerprint:sha-256 {}\r\n",
        hex_colon(&endpoints.fingerprint)
    );
    let _ = write!(
        out,
        "a=setup:{}\r\n",
        if answering { "active" } else { "actpass" }
    );
    out.push_str("a=mid:0\r\n");
    out.push_str("a=sctp-port:5000\r\n");
    out.push_str("a=max-message-size:262144\r\n");
    let mut host_priority: u32 = 2_122_260_223;
    let mut srflx_priority: u32 = 1_686_052_607;
    for (foundation, candidate) in (1..).zip(endpoints.candidates.iter()) {
        // The offerer's host candidates are withheld from the offer — see
        // the doc comment: they would make the answerer prune its gathering.
        if !answering && candidate.kind == CandidateKind::Host {
            continue;
        }
        let (kind, priority) = match candidate.kind {
            CandidateKind::Host => {
                let priority = host_priority;
                host_priority = host_priority.saturating_sub(1_000);
                ("host", priority)
            }
            CandidateKind::Srflx => {
                let priority = srflx_priority;
                srflx_priority = srflx_priority.saturating_sub(1_000);
                ("srflx", priority)
            }
        };
        let address = match &candidate.address {
            Address::Name(name) => name.clone(),
            Address::V4(octets) => {
                format!("{}.{}.{}.{}", octets[0], octets[1], octets[2], octets[3])
            }
            Address::V6(segments) => format_v6(segments),
        };
        let _ = write!(
            out,
            "a=candidate:{foundation} 1 udp {priority} {address} {} typ {kind}",
            candidate.port
        );
        if candidate.kind == CandidateKind::Srflx {
            out.push_str(" raddr 0.0.0.0 rport 0");
        }
        out.push_str("\r\n");
    }
    out.push_str("a=end-of-candidates\r\n");
    out
}

/// The host candidates in `endpoints` as `candidate:` strings, to be fed to
/// `addIceCandidate` once the offer or answer is in place.
///
/// These are the lines [`sdp_for`] leaves out of an offer so the answerer
/// does not prune its gathering; the far side adds them afterwards, and a
/// pair over the local network can still be chosen.
#[must_use]
pub fn host_candidates(endpoints: &Endpoints) -> Vec<String> {
    endpoints
        .candidates
        .iter()
        .filter(|candidate| candidate.kind == CandidateKind::Host)
        .enumerate()
        .map(|(index, candidate)| {
            let address = match &candidate.address {
                Address::Name(name) => name.clone(),
                Address::V4(octets) => {
                    format!("{}.{}.{}.{}", octets[0], octets[1], octets[2], octets[3])
                }
                Address::V6(segments) => format_v6(segments),
            };
            format!(
                "candidate:{} 1 udp 2122260223 {address} {} typ host",
                index + 1,
                candidate.port
            )
        })
        .collect()
}

/// Pull the fields a data channel needs out of one browser's SDP.
fn parse_sdp(sdp: &str) -> Option<Endpoints> {
    let mut ufrag: Option<String> = None;
    let mut pwd: Option<String> = None;
    let mut fingerprint: Option<[u8; 32]> = None;
    let mut candidates: Vec<Candidate> = Vec::new();
    for line in sdp.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("a=ice-ufrag:") {
            ufrag = Some(rest.trim().to_owned());
        } else if let Some(rest) = line.strip_prefix("a=ice-pwd:") {
            pwd = Some(rest.trim().to_owned());
        } else if let Some(rest) = line.strip_prefix("a=fingerprint:") {
            let mut fields = rest.split_whitespace();
            if fields.next() == Some("sha-256") {
                fingerprint = fields.next().and_then(parse_hex_colon);
            }
        } else if let Some(rest) = line.strip_prefix("a=candidate:") {
            if let Some(candidate) = parse_candidate(rest) {
                if !candidates.contains(&candidate) {
                    candidates.push(candidate);
                }
            }
        }
    }
    let endpoints = Endpoints {
        ufrag: ufrag.filter(|value| !value.is_empty())?,
        pwd: pwd.filter(|value| !value.is_empty())?,
        fingerprint: fingerprint?,
        candidates,
    };
    // A connection with no candidate at all cannot be made: refuse the SDP
    // rather than emit a code that is certain not to work.
    (!endpoints.candidates.is_empty()).then_some(endpoints)
}

/// One `a=candidate:` line: `foundation component transport priority address
/// port typ kind ...`. Only a UDP component-1 host or server-reflexive
/// candidate is kept.
fn parse_candidate(rest: &str) -> Option<Candidate> {
    let fields: Vec<&str> = rest.split_whitespace().collect();
    if fields.len() < 8 {
        return None;
    }
    if fields[1] != "1" || !fields[2].eq_ignore_ascii_case("udp") || fields[6] != "typ" {
        return None;
    }
    let kind = match fields[7] {
        "host" => CandidateKind::Host,
        "srflx" => CandidateKind::Srflx,
        _ => return None,
    };
    let port = fields[5].parse::<u16>().ok()?;
    let address = parse_address(fields[4])?;
    Some(Candidate {
        kind,
        port,
        address,
    })
}

/// A candidate address: dotted-quad IPv4 or a `.local` mDNS name. Anything
/// else (IPv6, a raw interface name) is not carried — see [`Address`].
fn parse_address(text: &str) -> Option<Address> {
    if let Ok(v4) = text.parse::<std::net::Ipv4Addr>() {
        return Some(Address::V4(v4.octets()));
    }
    if let Ok(v6) = text.parse::<std::net::Ipv6Addr>() {
        return Some(Address::V6(v6.octets()));
    }
    if text.ends_with(".local") && text.len() > ".local".len() {
        let name = text.rsplit_once('.').map_or("", |(rest, _)| rest);
        if !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
        {
            return Some(Address::Name(text.to_owned()));
        }
    }
    None
}

/// An IPv6 address in the usual compressed form, as RFC 5952 writes it
/// (lower-case hex, the longest run of zero groups collapsed to `::`).
fn format_v6(bytes: &[u8; 16]) -> String {
    let mut groups = [0u16; 8];
    for (index, pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
        groups[index] = u16::from_be_bytes(*pair);
    }
    // The longest run of two or more zero groups, first one wins a tie.
    let (mut best_start, mut best_len) = (0usize, 0usize);
    let mut start: Option<usize> = None;
    for (index, group) in groups.iter().copied().chain(std::iter::once(1)).enumerate() {
        if group == 0 {
            start.get_or_insert(index);
        } else if let Some(begin) = start.take() {
            if index - begin > best_len {
                best_start = begin;
                best_len = index - begin;
            }
        }
    }
    if best_len < 2 {
        return groups
            .iter()
            .map(|group| format!("{group:x}"))
            .collect::<Vec<_>>()
            .join(":");
    }
    let head = groups[..best_start]
        .iter()
        .map(|group| format!("{group:x}"))
        .collect::<Vec<_>>()
        .join(":");
    let tail = groups[best_start + best_len..]
        .iter()
        .map(|group| format!("{group:x}"))
        .collect::<Vec<_>>()
        .join(":");
    format!("{head}::{tail}")
}

/// `AB:CD:...` — 32 bytes of hex with colons, as an SDP fingerprint is written.
fn parse_hex_colon(text: &str) -> Option<[u8; 32]> {
    let compact: String = text.chars().filter(|c| *c != ':').collect();
    if compact.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (index, pair) in compact.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let hi = hex_digit(pair[0])?;
        let lo = hex_digit(pair[1])?;
        out[index] = hi << 4 | lo;
    }
    Some(out)
}

/// One hex digit, upper or lower case.
fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// The fingerprint back in SDP form: upper-case hex, colon-separated.
fn hex_colon(bytes: &[u8; 32]) -> String {
    let mut out = String::with_capacity(95);
    for (index, byte) in bytes.iter().enumerate() {
        if index > 0 {
            out.push(':');
        }
        let _ = write!(out, "{byte:02X}");
    }
    out
}

// ------------------------------------------------------------- the code bytes

/// The pack format, byte for byte:
///
/// ```text
/// 0x01                       version
/// u8 len, ufrag bytes        ASCII
/// u8 len, pwd bytes          ASCII
/// 32 bytes                   DTLS fingerprint
/// u8 count, then count times:
///   u8 kind (0 host, 1 srflx)
///   u8 address kind (0 name, 1 IPv4)
///   u16 port, big-endian
///   address bytes            name: u8 len + ASCII; IPv4: four bytes
/// ```
fn pack(endpoints: &Endpoints) -> Vec<u8> {
    let mut out = Vec::with_capacity(128);
    out.push(CODE_VERSION);
    push_text(&mut out, &endpoints.ufrag);
    push_text(&mut out, &endpoints.pwd);
    out.extend_from_slice(&endpoints.fingerprint);
    out.push(u8::try_from(endpoints.candidates.len()).unwrap_or(u8::MAX));
    for candidate in endpoints.candidates.iter().take(usize::from(u8::MAX)) {
        out.push(match candidate.kind {
            CandidateKind::Host => 0,
            CandidateKind::Srflx => 1,
        });
        match &candidate.address {
            Address::Name(name) => {
                out.push(0);
                out.extend_from_slice(&candidate.port.to_be_bytes());
                push_text(&mut out, name);
            }
            Address::V4(octets) => {
                out.push(1);
                out.extend_from_slice(&candidate.port.to_be_bytes());
                out.extend_from_slice(octets);
            }
            Address::V6(segments) => {
                out.push(2);
                out.extend_from_slice(&candidate.port.to_be_bytes());
                out.extend_from_slice(segments);
            }
        }
    }
    out
}

/// A length-prefixed ASCII string; `None`-free because every field written is
/// already checked to fit.
fn push_text(out: &mut Vec<u8>, text: &str) {
    let bytes = text.as_bytes();
    let len = u8::try_from(bytes.len()).unwrap_or(u8::MAX);
    out.push(len);
    out.extend_from_slice(&bytes[..usize::from(len)]);
}

/// Unpack what [`pack`] wrote, refusing anything that does not decode exactly
/// to the end of the buffer.
fn unpack(bytes: &[u8]) -> Option<Endpoints> {
    let mut reader = Reader { bytes, at: 0 };
    if reader.take(1)?[0] != CODE_VERSION {
        return None;
    }
    let ufrag = reader.text()?;
    let pwd = reader.text()?;
    if ufrag.is_empty() || pwd.is_empty() {
        return None;
    }
    let print = reader.take(32)?;
    let mut fingerprint = [0u8; 32];
    fingerprint.copy_from_slice(print);
    let count = reader.byte()?;
    let mut candidates = Vec::with_capacity(usize::from(count));
    for _ in 0..count {
        let kind = match reader.byte()? {
            0 => CandidateKind::Host,
            1 => CandidateKind::Srflx,
            _ => return None,
        };
        let address_kind = reader.byte()?;
        let port_bytes = reader.take(2)?;
        let port = u16::from_be_bytes([port_bytes[0], port_bytes[1]]);
        let address = match address_kind {
            0 => Address::Name(reader.text()?),
            1 => {
                let octets = reader.take(4)?;
                Address::V4([octets[0], octets[1], octets[2], octets[3]])
            }
            2 => {
                let bytes = reader.take(16)?;
                let mut segments = [0u8; 16];
                segments.copy_from_slice(bytes);
                Address::V6(segments)
            }
            _ => return None,
        };
        candidates.push(Candidate {
            kind,
            port,
            address,
        });
    }
    if reader.at != bytes.len() || candidates.is_empty() {
        return None;
    }
    Some(Endpoints {
        ufrag,
        pwd,
        fingerprint,
        candidates,
    })
}

/// A cursor over a packed code.
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(count)?;
        let slice = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(slice)
    }

    fn byte(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn text(&mut self) -> Option<String> {
        let len = usize::from(self.byte()?);
        let raw = self.take(len)?;
        String::from_utf8(raw.to_vec()).ok()
    }
}

// ------------------------------------------------------------- base64url

/// The URL-safe alphabet, no padding: a code is a thing to paste into a chat.
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Base64 without padding (`-` and `_` for 62 and 63).
fn base64_encode(bytes: &[u8]) -> String {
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

/// Decode [`base64_encode`]'s output. Returns `None` for a stray character or
/// an impossible length.
fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let bytes = text.as_bytes();
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for &byte in bytes {
        let value = ALPHABET.iter().position(|&c| c == byte)? as u32;
        acc = acc << 6 | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    (bits < 6).then_some(out)
}

// ------------------------------------------------------------- the message

/// One message between the two devices: the whole game as it stands.
///
/// There is only one kind of message, and it is idempotent: the receiver
/// rebuilds its game by replaying `stored` through the rules engine, which
/// refuses anything that could not be a real game. So a duplicated, late or
/// reordered message can never leave the two boards disagreeing about the
/// position — the next one replaces it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    /// The time control in force.
    pub control: Option<TimeControl>,
    /// `Game::to_stored`, or `None` while the game is untouched.
    pub stored: Option<String>,
}

/// The longest message either side will act on, in bytes. A stored game of a
/// thousand plies is a few kilobytes; anything far beyond that is not a game.
const MAX_MESSAGE: usize = 65_536;

impl State {
    /// The text that travels over the data channel.
    #[must_use]
    pub fn to_text(&self) -> String {
        format!(
            "state {} {}",
            control_token(self.control),
            self.stored.as_deref().unwrap_or("-")
        )
    }

    /// Read one message back, or `None` for anything malformed.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        if text.len() > MAX_MESSAGE {
            return None;
        }
        let rest = text.strip_prefix("state ")?;
        let (control, stored) = rest.split_once(' ')?;
        let control = parse_control_token(control)?;
        let stored = match stored {
            "-" => None,
            raw if !raw.is_empty() => Some(raw.to_owned()),
            _ => return None,
        };
        Some(Self { control, stored })
    }

    /// The game this message describes, rebuilt through the engine.
    #[must_use]
    pub fn rebuild(&self) -> Game {
        match &self.stored {
            Some(raw) => {
                let game = Game::from_stored(Some(raw));
                if game.time_control() == self.control {
                    game
                } else {
                    Game::with_time_control(self.control)
                }
            }
            None => Game::with_time_control(self.control),
        }
    }
}

/// One message in either direction, once the channel is open.
///
/// The host is the authority on the game: it sends [`Message::State`] after
/// every change. The joiner never edits its own copy from its own action —
/// it sends a *request* (a move, an undo, a new game, a resignation) and the
/// host applies it and answers with a fresh state. That asymmetry is the
/// whole protocol: one authority, one idempotent reply, and a lost or
/// reordered message is repaired by the next state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// Host → joiner: the whole game as it stands.
    State(State),
    /// Joiner → host: play this move, in UCI (`e2e4`, `e7e8q`).
    Move(String),
    /// Joiner → host: take back the last move.
    Undo,
    /// Joiner → host: start a fresh game under this control.
    New(Option<TimeControl>),
    /// Joiner → host: the joiner gives up.
    Resign,
    /// Either → the other: `colour`'s clock has run out.
    Flag(crate::chess::Colour),
}

impl Message {
    /// The text that travels over the data channel.
    #[must_use]
    pub fn to_text(&self) -> String {
        match self {
            Self::State(state) => state.to_text(),
            Self::Move(uci) => format!("move {}", uci.trim()),
            Self::Undo => "undo".to_owned(),
            Self::New(control) => format!("new {}", control_token(*control)),
            Self::Resign => "resign".to_owned(),
            Self::Flag(colour) => match colour {
                crate::chess::Colour::White => "flag w".to_owned(),
                crate::chess::Colour::Black => "flag b".to_owned(),
            },
        }
    }

    /// Read one message back, or `None` for anything malformed.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        if text.len() > MAX_MESSAGE {
            return None;
        }
        if let Some(state) = State::parse(text) {
            return Some(Self::State(state));
        }
        if text == "undo" {
            return Some(Self::Undo);
        }
        if text == "resign" {
            return Some(Self::Resign);
        }
        let (tag, rest) = text.split_once(' ')?;
        match tag {
            "move" => {
                // A UCI move is four characters (a promotion adds a fifth),
                // all of them a file, a rank, a file, a rank, optionally a
                // piece letter.
                let uci = rest.trim();
                let well_formed = (uci.len() == 4 || uci.len() == 5)
                    && uci.bytes().enumerate().all(|(index, byte)| {
                        if index == 4 {
                            matches!(byte, b'q' | b'r' | b'b' | b'n')
                        } else if index % 2 == 0 {
                            (b'a'..=b'h').contains(&byte)
                        } else {
                            (b'1'..=b'8').contains(&byte)
                        }
                    });
                well_formed.then(|| Self::Move(uci.to_owned()))
            }
            "undo" if rest.is_empty() => Some(Self::Undo),
            "resign" if rest.is_empty() => Some(Self::Resign),
            "new" => Some(Self::New(parse_control_token(rest)?)),
            "flag" => match rest {
                "w" => Some(Self::Flag(crate::chess::Colour::White)),
                "b" => Some(Self::Flag(crate::chess::Colour::Black)),
                _ => None,
            },
            _ => None,
        }
    }
}

/// A control as one token: `-` for unlimited, `initial+increment` otherwise.
#[must_use]
pub fn control_token(control: Option<TimeControl>) -> String {
    match control {
        Some(control) => control.to_token(),
        None => "-".to_owned(),
    }
}

/// The inverse of [`control_token`]; `None` when the token is not one.
#[must_use]
pub fn parse_control_token(token: &str) -> Option<Option<TimeControl>> {
    if token == "-" {
        return Some(None);
    }
    TimeControl::from_token(token).map(Some)
}

/// The message for a game as it stands now.
#[must_use]
pub fn state_of(game: &Game) -> State {
    State {
        control: game.time_control(),
        stored: game.to_stored(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_sdp() -> String {
        "\r\n".to_owned()
            + &[
                "v=0",
                "o=- 7828930066187374996 2 IN IP4 127.0.0.1",
                "s=-",
                "t=0 0",
                "a=group:BUNDLE 0",
                "a=extmap-allow-mixed",
                "a=msid-semantic: WMS",
                "m=application 46223 UDP/DTLS/SCTP webrtc-datachannel",
                "c=IN IP4 140.228.37.205",
                "a=candidate:898519218 1 udp 2113937151 c3e2b85c-a331-4d73-9393-f332da6ccc69.local 51881 typ host generation 0 network-cost 999",
                "a=candidate:2682174028 1 udp 1677729535 140.228.37.205 46223 typ srflx raddr 0.0.0.0 rport 0 generation 0 network-cost 999",
                "a=ice-ufrag:0rBz",
                "a=ice-pwd:lqNBmy/Ov6uAzsiJ3MEl+OQx",
                "a=ice-options:trickle",
                "a=fingerprint:sha-256 91:19:1E:54:66:53:2B:CC:42:43:89:09:E0:FE:82:4A:01:EB:7D:CD:B5:25:7F:EF:4D:D1:73:01:D5:07:3F:D0",
                "a=setup:actpass",
                "a=mid:0",
                "a=sctp-port:5000",
                "a=max-message-size:262144",
                "",
            ]
            .join("\r\n")
    }

    fn endpoints() -> Endpoints {
        parse_sdp(&sample_sdp()).expect("the sample SDP parses")
    }

    #[test]
    fn an_sdp_offer_yields_its_endpoints() {
        let e = endpoints();
        assert_eq!(e.ufrag, "0rBz");
        assert_eq!(e.pwd, "lqNBmy/Ov6uAzsiJ3MEl+OQx");
        assert_eq!(e.fingerprint[0], 0x91);
        assert_eq!(e.fingerprint[31], 0xD0);
        assert_eq!(e.candidates.len(), 2);
        assert_eq!(
            e.candidates[0],
            Candidate {
                kind: CandidateKind::Host,
                port: 51881,
                address: Address::Name("c3e2b85c-a331-4d73-9393-f332da6ccc69.local".to_owned()),
            }
        );
        assert_eq!(
            e.candidates[1],
            Candidate {
                kind: CandidateKind::Srflx,
                port: 46223,
                address: Address::V4([140, 228, 37, 205]),
            }
        );
    }

    #[test]
    fn a_code_round_trips_through_decode() {
        let code = encode(&sample_sdp()).expect("a code");
        assert!(code.starts_with(CODE_PREFIX), "{code}");
        let back = decode(&code).expect("decodes");
        assert_eq!(back, endpoints());
    }

    #[test]
    fn the_code_is_short_enough_to_send_by_hand() {
        let code = encode(&sample_sdp()).expect("a code");
        // 1 + 5 + 25 + 32 + 1 + (1+1+2+1+36) + (1+1+2+4) = 109 bytes -> 146 chars
        // of base64 plus the prefix. Asserted so a field added to the code
        // cannot quietly double it.
        assert!(
            code.len() < 170,
            "the code grew to {} chars: {code}",
            code.len()
        );
    }

    #[test]
    fn a_wrapped_or_grouped_code_still_decodes() {
        let code = encode(&sample_sdp()).expect("a code");
        let (prefix, body) = code.split_at(CODE_PREFIX.len());
        let mut wrapped = String::from(prefix);
        for (index, chunk) in body.as_bytes().chunks(8).enumerate() {
            if index > 0 {
                wrapped.push_str("\n  ");
            }
            wrapped.push_str(std::str::from_utf8(chunk).expect("ascii"));
        }
        assert_eq!(decode(&wrapped).expect("decodes"), endpoints());
    }

    #[test]
    fn a_code_from_something_else_is_refused() {
        for bad in [
            "",
            "hello",
            "chess1:",
            "chess2:AAAA",
            "chess1:!!!!",
            "chess1:AAAA",
        ] {
            assert!(decode(bad).is_none(), "{bad:?} must not decode");
        }
    }

    #[test]
    fn trailing_bytes_after_a_valid_code_are_refused() {
        let code = encode(&sample_sdp()).expect("a code");
        let mut packed = decode(&code).expect("decodes");
        let mut bytes = pack(&packed);
        bytes.push(0);
        assert!(unpack(&bytes).is_none());
        // A version byte from the future is refused too.
        bytes.truncate(bytes.len() - 1);
        bytes[0] = 2;
        assert!(unpack(&bytes).is_none());
        // And an empty candidate list is no connection at all.
        packed.candidates.clear();
        assert!(unpack(&pack(&packed)).is_none());
    }

    #[test]
    fn an_sdp_without_the_essentials_is_refused() {
        let full = sample_sdp();
        for missing in [
            "a=ice-ufrag:",
            "a=ice-pwd:",
            "a=fingerprint:",
            "a=candidate:",
        ] {
            let stripped: String = full
                .lines()
                .filter(|line| !line.starts_with(missing))
                .collect::<Vec<_>>()
                .join("\r\n");
            assert!(
                encode(&stripped).is_none(),
                "an SDP without {missing} must not become a code"
            );
        }
        // An IPv6 address is carried like an IPv4 one: phones are often
        // IPv6-only, and a dropped IPv6 candidate can leave no reachable path.
        let v6 = full
            .replace(
                "a=candidate:898519218 1 udp 2113937151 c3e2b85c-a331-4d73-9393-f332da6ccc69.local 51881 typ host",
                "a=candidate:898519218 1 udp 2113937151 2001:db8::1 51881 typ host",
            )
            .replace(
                "a=candidate:2682174028 1 udp 1677729535 140.228.37.205 46223 typ srflx",
                "a=candidate:2682174028 1 udp 1677729535 2001:db8::2 46223 typ srflx",
            );
        let parsed = decode(&encode(&v6).expect("an IPv6 SDP makes a code"));
        assert_eq!(
            parsed.expect("the code decodes").candidates,
            vec![
                Candidate {
                    kind: CandidateKind::Host,
                    port: 51881,
                    address: Address::V6([
                        0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1
                    ]),
                },
                Candidate {
                    kind: CandidateKind::Srflx,
                    port: 46223,
                    address: Address::V6([
                        0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2
                    ]),
                },
            ]
        );
    }

    #[test]
    fn ipv6_addresses_format_and_round_trip() {
        // RFC 5952 compression: longest zero run, lower-case hex.
        assert_eq!(
            format_v6(&[0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]),
            "2001:db8::1"
        );
        assert_eq!(
            format_v6(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]),
            "::1"
        );
        assert_eq!(
            format_v6(&[0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            "fe80::"
        );
        assert_eq!(
            format_v6(&[0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1]),
            "2001:db8:0:1::1"
        );
        // An IPv6 candidate becomes a candidate line with its own address.
        let line = "candidate:1 1 udp 2113937151 2001:db8::1 51881 typ host";
        let cands = [line.to_owned()];
        let endpoints = Endpoints {
            ufrag: "abcd".to_owned(),
            pwd: "0123456789abcdef0123456789".to_owned(),
            fingerprint: [0; 32],
            candidates: vec![Candidate {
                kind: CandidateKind::Host,
                port: 51881,
                address: Address::V6([0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]),
            }],
        };
        let answer = sdp_for(&endpoints, true);
        assert!(answer.contains("c=IN IP6 ::\r\n"), "{answer}");
        assert!(
            answer.contains(" 2001:db8::1 51881 typ host\r\n"),
            "{answer}"
        );
        let parsed = parse_sdp(&answer).expect("parses back");
        assert_eq!(parsed.candidates, endpoints.candidates);
        let _ = cands;
    }

    #[test]
    fn a_tcp_or_relay_candidate_is_dropped_and_the_rest_kept() {
        let mixed = sample_sdp().replace(
            "a=ice-ufrag:",
            "a=candidate:1 2 udp 1 10.0.0.1 5000 typ host\r\na=candidate:2 1 tcp 1 10.0.0.2 5001 typ host\r\na=candidate:3 1 udp 1 203.0.113.9 6000 typ relay raddr 0.0.0.0 rport 0\r\na=ice-ufrag:",
        );
        let e = parse_sdp(&mixed).expect("parses");
        assert_eq!(e.candidates.len(), 2);
    }

    #[test]
    fn the_rebuilt_sdp_carries_every_field_a_peer_needs() {
        let e = endpoints();
        let offer = sdp_for(&e, false);
        assert!(offer.contains("a=ice-ufrag:0rBz\r\n"));
        assert!(offer.contains("a=ice-pwd:lqNBmy/Ov6uAzsiJ3MEl+OQx\r\n"));
        assert!(offer.contains(
            "a=fingerprint:sha-256 91:19:1E:54:66:53:2B:CC:42:43:89:09:E0:FE:82:4A:01:EB:7D:CD:B5:25:7F:EF:4D:D1:73:01:D5:07:3F:D0\r\n"
        ));
        assert!(offer.contains("a=setup:actpass\r\n"));
        // The offer withholds host candidates: a browser that saw one would
        // prune its own gathering and lose its public address.
        assert!(
            !offer.contains(" typ host"),
            "the offer must not carry host candidates: {offer}"
        );
        assert!(offer.contains("a=setup:actpass\r\n"));
        assert!(offer.contains("a=candidate:2 1 udp 1686052607 140.228.37.205 46223 typ srflx raddr 0.0.0.0 rport 0\r\n"));
        assert!(offer.contains("a=end-of-candidates\r\n"));
        // The answer carries everything, host candidates included.
        let answer = sdp_for(&e, true);
        assert!(answer.contains("a=setup:active\r\n"));
        assert!(!answer.contains("a=setup:actpass"));
        assert!(answer.contains(" typ host"));
    }

    #[test]
    fn the_withheld_host_candidates_are_handed_over_separately() {
        let e = endpoints();
        let hosts = host_candidates(&e);
        assert_eq!(
            hosts,
            vec!["candidate:1 1 udp 2122260223 c3e2b85c-a331-4d73-9393-f332da6ccc69.local 51881 typ host".to_owned()]
        );
        // Only a host candidate is handed over: the srflx one was in the offer.
        assert_eq!(hosts.len(), 1);
        assert!(hosts[0].contains(" typ host"));
    }

    #[test]
    fn a_rebuilt_sdp_parses_back_to_the_same_endpoints() {
        let e = endpoints();
        // The answer carries every candidate, so it parses back whole.
        let answer = sdp_for(&e, true);
        assert_eq!(parse_sdp(&answer).expect("parses back"), e);
        // The offer leaves the host candidates out; what parses back is the
        // same endpoints minus those, and they come back through
        // `host_candidates` when it is their turn to be added.
        let offer = sdp_for(&e, false);
        let parsed = parse_sdp(&offer).expect("parses back");
        let expected: Vec<Candidate> = e
            .candidates
            .iter()
            .filter(|candidate| candidate.kind != CandidateKind::Host)
            .cloned()
            .collect();
        assert_eq!(parsed.candidates, expected);
        assert_eq!(parsed.ufrag, e.ufrag);
        assert_eq!(parsed.pwd, e.pwd);
        assert_eq!(parsed.fingerprint, e.fingerprint);
    }

    #[test]
    fn every_message_round_trips_as_text() {
        let messages = [
            Message::State(State {
                control: Some(TimeControl {
                    initial: 180_000,
                    increment: 2_000,
                }),
                stored: Some("v2 180000+2000 182000 180000 e2e4@180000".to_owned()),
            }),
            Message::Move("e2e4".to_owned()),
            Message::Move("e7e8q".to_owned()),
            Message::Undo,
            Message::New(Some(TimeControl {
                initial: 60_000,
                increment: 0,
            })),
            Message::New(None),
            Message::Resign,
            Message::Flag(crate::chess::Colour::White),
            Message::Flag(crate::chess::Colour::Black),
        ];
        for message in messages {
            let text = message.to_text();
            assert_eq!(Message::parse(&text), Some(message.clone()), "text: {text}");
        }
    }

    #[test]
    fn every_state_round_trips_as_text() {
        let states = [
            State {
                control: Some(TimeControl {
                    initial: 600_000,
                    increment: 0,
                }),
                stored: Some("v2 600000+0 599000 600000 e2e4@600000".to_owned()),
            },
            State {
                control: None,
                stored: Some("v1 e2e4 e7e5".to_owned()),
            },
            State {
                control: None,
                stored: None,
            },
            State {
                control: Some(TimeControl {
                    initial: 180_000,
                    increment: 2_000,
                }),
                stored: None,
            },
        ];
        for state in states {
            let text = state.to_text();
            assert_eq!(State::parse(&text), Some(state.clone()), "text: {text}");
        }
    }

    #[test]
    fn malformed_messages_are_refused() {
        for bad in [
            "",
            "hello",
            "state",
            "state -",
            "state bogus v1 e2e4",
            "state - ",
            "STATE - -",
            "move e2e4x",
            "move e2",
            "move z2e4",
            "move e2z4",
            "move e7e8k",
            "new",
            "flag",
            "flag x",
            "resign now",
        ] {
            assert!(Message::parse(bad).is_none(), "{bad:?} must be refused");
        }
        assert!(Message::parse(&"a".repeat(MAX_MESSAGE + 1)).is_none());
    }

    #[test]
    fn a_state_message_rebuilds_the_same_game_on_the_other_side() {
        let mut game = Game::with_time_control(Some(TimeControl {
            initial: 600_000,
            increment: 5_000,
        }));
        game.play_uci("e2e4").expect("legal");
        game.play_uci("e7e5").expect("legal");
        game.play_uci("g1f3").expect("legal");
        let state = state_of(&game);
        let rebuilt = State::parse(&state.to_text()).expect("parses").rebuild();
        assert_eq!(rebuilt.to_stored(), game.to_stored());
        assert_eq!(rebuilt.time_control(), game.time_control());
        assert_eq!(rebuilt.status_line(), "Black to move");
    }

    #[test]
    fn an_untouched_state_is_a_fresh_game_under_its_control() {
        let game = Game::with_time_control(Some(TimeControl {
            initial: 180_000,
            increment: 2_000,
        }));
        let state = state_of(&game);
        assert_eq!(state.stored, None);
        let rebuilt = State::parse(&state.to_text()).expect("parses").rebuild();
        assert_eq!(rebuilt.time_control(), game.time_control());
        assert_eq!(rebuilt.to_stored(), None);
        assert_eq!(rebuilt.status_line(), "White to move");
    }

    #[test]
    fn a_stored_game_under_another_control_is_not_trusted() {
        let mut game = Game::new();
        game.play_uci("e2e4").expect("legal");
        let stored = game.to_stored().expect("a move was played");
        // The message claims a timed control but the game text is untimed:
        // the state must not contradict itself, so the control wins and the
        // game starts fresh under it.
        let rebuilt = State {
            control: Some(TimeControl {
                initial: 300_000,
                increment: 0,
            }),
            stored: Some(stored),
        }
        .rebuild();
        assert_eq!(rebuilt.to_stored(), None);
        assert_eq!(rebuilt.status_line(), "White to move");
    }
}
