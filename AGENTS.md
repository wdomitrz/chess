# chess

Two-player chess for one device: a static PWA in the family shape — Rust
logic, a static shell, `cargo build` writes the whole site to `dist/`.

Public `github.com/bot-git-ai/chess` (fork, working repository), upstream
`github.com/wdomitrz/chess` (the user's own, read-only). One branch:
`master`. Development happens in `cobalt` feature worktrees and lands on
master through the tool's `release`; nothing is ever pushed by hand.

## Where things are

    src/chess.rs     the rules engine: Position, Game, Move, SAN, storage.
                     No web-sys, no js-sys, no wasm-bindgen — plain `cargo
                     test` runs its 79 tests on the host.
    src/link.rs      the two-device protocol, plain Rust: the connection-code
                     format (compact SDP → bytes → base64url), the minimal
                     SDP rebuilt from a code, and the wire messages. 16 host
                     tests, including every refusal.
    src/rtc.rs       wasm-only: the browser side of the direct link (one
                     RtcPeerConnection + data channel, the ICE wait, the
                     code exchange). No DOM.
    src/ui.rs        the browser layer. Compiled only for wasm32. Every
                     document, localStorage and service-worker call lives
                     here and nowhere else.
    src/ui.html      the static shell. The board's 64 squares are built by
                     the app at startup; the shell is the frame.
    src/style.css    the family palette (dark first), the board, the
                     highlights. No <style> block anywhere.
    build.rs         writes dist/ and derives the worker's cache version
                     from the bytes of everything in it — the shell files it
                     writes and the two wasm artefacts wasm-bindgen wrote
                     before it. Without the wasm, a Rust-only change ships
                     under the same cache name and browsers keep the old
                     cached app.

## Decisions worth knowing

- **Storage is a move list, not a position.** `chess.game` holds
  `v1` plus the moves in UCI (`e2e4`, `e7e8q`) plus an optional
  `rw`/`rb` resignation marker for an untimed game. Reading it back replays
  the moves through the rules, so a corrupt, truncated or hand-edited entry
  can only ever become a fresh game — never a position that could not
  exist. A game that never started writes nothing at all.
- **A timed game is stored as `v2`.** `chess.game` then holds the time
  control (`initial+increment` ms), the two clocks as they stand now, each
  ply as `uci@before` (the mover's reading when the move was made, so the
  increment is added back on replay and undo restores the exact reading),
  and an ending token (`rw`/`rb` resigned, `tw`/`tb` ran out of time). The
  replay rebuilds the clocks from the plies first and then allows the
  header's readings only to be no more than the rebuilt ones — a clock never
  gains time except by the increment — so a forged reading is a fresh game.
- **Time controls.** `TIME_PRESETS` in `src/chess.rs` is the one list the
  selector is built from; a label like `3+2` is minutes+seconds and the
  engine's tests hold it to the control it carries. The tick is anchored
  (recomputed from the reading and timestamp when a side's turn began,
  never accumulated), so a late tick changes smoothness and nothing else.
  The selector's last choice is remembered under `chess.control` (the
  preset index) so a reload before the first move keeps it; once moves are
  on the board the selector stands at the control in force and is disabled
  until a new game.
- **Promotion is auto-queen on this page.** The engine generates all four
  choices and accepts any of them (`play`, `play_uci`); the UI always
  asks for the queen. Adding a promotion picker later touches only
  `App::play_from`.
- **No flip control.** The board is always drawn White at the bottom; the
  two players share one device and sit on opposite sides, and the flip was
  a second view to keep in step for no gain.
- **Board indexing** runs 0 = a8 .. 63 = h1 (FEN placement order). `wide()`
  is the one `u8`→`i8` widening; the colour helpers carry the direction
  (white pawns walk towards smaller indices).
- **Two devices, no server — and both codes at once.** A linked game is one
  WebRTC data channel between the two browsers. Each player picks a side
  (host = White, guest = Black) and *both* immediately make their own code:
  each browser creates an offer, gathers its addresses and encodes ICE
  ufrag/pwd, a DTLS SHA-256 fingerprint and the candidates (~110 bytes,
  base64url, ~166 characters). Neither code depends on the other and neither
  player waits: a pasted code is applied as the **answer** to this side's own
  offer (`rtc::Transport::accept`). Both sides also create a data channel, so
  both arrive via `ondatachannel`; sending goes on this side's own.
- **The DTLS role is fixed by seat.** `link::Setup::Active` (guest, DTLS
  client) and `Setup::Passive` (host, DTLS server) — the two ends disagree,
  so neither code has to carry a role or negotiate one. `sdp_for(endpoints,
  setup)` writes that `a=setup:` and every candidate the code carries.
- **No withheld host candidates any more.** The earlier sequential flow had
  to leave host candidates out of the offer because a browser seeing one in a
  remote *offer* pruned its own gathering (lost STUN, `.local`-only code).
  Here both sides finish gathering before either code is applied, so the
  pruning cannot happen and the rebuilt answer carries every candidate.
  Verified in two network namespaces behind NAT and on loopback.
- **IPv6 candidates are carried too.** Phones are often IPv6-only or
  IPv6-preferred, and dropping IPv6 leaves a device with no reachable
  address at all. The SDP's `c=` line names the family of the first
  candidate (`IP6 ::` or `IP4 0.0.0.0`).
- **Two STUN servers** (Google and Cloudflare) so one being unreachable
  still gets a public address.
- **Relay fallback for phones that cannot reach each other.** Two phones on
  mobile data sit behind symmetric carrier NAT — every destination gets a
  fresh port, so each ICE pair ends `sent N, recv 0` and no direct path
  exists. Then the same game messages go through a **public MQTT-over-WebSocket
  broker** instead (`broker.hivemq.com:8884`, `broker.emqx.io:8084`, both
  free and account-less; WebSocket over TLS, so NAT does not care). The
  *room* is derived from the two connection codes both players already hold
  (`relay::Room::from_codes`, sorted so order does not matter): a SHA-256
  topic (the broker never sees the codes) and an AES-256-GCM key, fresh
  random nonce per message (`relay::seal`/`open`). Envelopes carry side +
  kind (hello / ping / message). `src/relay.rs` is the pure protocol (host
  tests: room round trip, seal/open + refusals, the MQTT packet codec);
  `src/mqtt.rs` is the wasm side (`Broker` = one WebSocket MQTT session;
  `RelayLink` = room + hello/heartbeat/timeout on a 1 s tick). It starts when
  the player taps **Use relay instead** (shown once both codes are in) or
  automatically when the direct link fails or is still "Connecting" after
  `DIRECT_WAIT_MS` (15 s) — UDP blocked leaves ICE stuck at checking rather
  than failed, hence the deadline. The dialog says "Connected through a
  relay". Both paths reuse `on_message`/`on_open`; the link state is an
  enum `Live::{Direct, Relay}` with one send/details/close surface.
  Verified in two Chromium instances with UDP blocked: the fallback fires
  after 15 s, the game and undo flow over the relay.
- **The dialog has a Details box.** It shows the connection's own log
  (candidates, state changes) and ends with the
  live states, refreshed every 400 ms while open, with "Copy details" —
  a stuck connection can be reported without a console. `rtc.rs` keeps the
  log (a `RefCell<Vec<String>>` on `Transport`), `ui.rs` displays it.
- **The host is the authority; the guest asks.** Host = White, guest =
  Black. The host sends the whole game (`Message::State`, the engine's own
  stored form, rebuilt by replay on the guest) after every change; the guest
  applies its own move optimistically and sends `Message::Move`/`Undo`/
  `New`/`Resign`, and the host answers every request with a State. That
  makes a lost, duplicated or refused message converge on the next state
  instead of drifting. The undo button takes back only one's own move
  (`Game::can_undo_as`); the guest's board is flipped (`App::flipped`), and
  `data-square` is rewritten each render so a tap names the real square
  whichever way up the board is.
- **A resignation may come from either side.** Across a link the player who
  is waiting may resign (`Game::resign_as`); the stored `v2` replay accepts
  `rw`/`rb` for either colour for that reason (a flag `tw`/`tb` is still
  only ever the side to move). `Game::flag_as` applies the other device's
  time-out report.
- **The icon** is a knight silhouette, one family colour `#444444` on a
  transparent ground, drawn inside the maskable safe zone. Its SHA-256 is
  pinned in `tests/shell.rs` and both workflows; the three must move
  together.

## What is tested

- `src/chess.rs` (host, 79 tests): per-piece movement, pins, double check,
  check evasion, castling through/into attacked squares and every way a
  right dies, en passant (the one-move window, the removal, the horizontal
  pin trap), promotion (all four, both colours), mate/stalemate positions,
  SAN (castling, disambiguation by file and rank, captures, `+`/`#`,
  `=Q`), FEN round trips and its refusals, storage round trips and its
  refusals, undo (including across castling and en passant), the time
  controls (preset labels against their numbers, `format_time`, the anchored
  tick, increment, flagging on time, undo giving time back, and the `v2`
  timed-storage round trip and every refusal), undo over a link (only the
  caller's own move), a resignation by either side, a time-out report, and
  the time-control token round trip.
- `src/relay.rs` (host, 15 tests): the room code (round trip, refusals, order
  independence), topic/key derivation, AES-GCM sealing and opening (wrong
  key, tamper, truncation), and the MQTT 3.1.1 packet codec (connect,
  subscribe, publish QoS 1, ping, decode refusals).
- `src/link.rs` (host, 17 tests): SDP field extraction and refusals (no
  ufrag/pwd/fingerprint/candidate, IPv6-only, TCP/relay candidates), the
  code round trip and its size bound, wrapped codes, malformed codes and
  trailing bytes, the rebuilt SDP's fields for both DTLS roles and its round
  trip through the parser, every message round trip, malformed messages, and
  a state message rebuilding the same game.
- `tests/shell.rs` (host, 40 tests): the committed shell's shape — one
  script tag, the loader's exact job, no absolute URLs, no visible
  implementation vocabulary, the one allowed aria-label (the board's),
  44px targets, one-screen CSS, the dist/ file list derived from
  `build.rs` and the worker rather than duplicated, the worker's
  skipWaiting shape and directory guard, and both workflows (action pins,
  the fork gate, the site check they run, the icon digest they share).

Both suites run under plain `cargo test --locked`; neither touches a
browser.

## What is not enforced (deliberate, and said twice)

- **Fifty-move rule, threefold repetition.** No draw claim exists. The
  half-move clock is already tracked in `Position`, so the fifty-move rule
  is a small addition; threefold repetition needs position hashing (or a
  FEN-keyed history), which is the reason it was left out of the first
  build rather than done badly. `Outcome::Draw` today means stalemate only.
- **Draw agreement** — there is no "offer draw" control. Two people at one
  device can settle it by talking.
- **Per-piece move animation** — the board repaints in one pass; the
  family's card apps animate because a deal travels, a chess move does not
  need it.
- **A linked game is still stored locally.** Both ends write the game under
  `chess.game`, so a reload mid-link comes back as a local single-device
  game (the link itself is not restored; reload the page and make a new
  code). Nothing is lost position-wise, and a linked game that ends is
  reopened exactly as it ended.

## Verification commands

```sh
cargo test --locked
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --lib --target wasm32-unknown-unknown -- -D warnings
# then, in order, both build steps (README.md spells them out), and check
# dist/ has its nine files afterwards
```

The wasm leg needs no `RUSTFLAGS`: this crate uses no unstable web-sys
API, and the workflows lint the same program that ships by carrying no
cfg either.

## Traps this repository already knows

- The order of the two build steps is load-bearing (see `build.rs`'s
  module comment). The `touch build.rs` between them is not optional.
- `wasm-bindgen` must be the version `Cargo.lock` records (0.2.130 at
  this writing) or the page fails at load, not at compile.
- `cobalt commit` commits staged changes only: `git add -A` first.
- Never edit the main worktree; the pre-commit hook is the reminder.
