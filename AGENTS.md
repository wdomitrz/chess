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
                     test` runs its 60 tests on the host.
    src/ui.rs        the browser layer. Compiled only for wasm32. Every
                     document, localStorage and service-worker call lives
                     here and nowhere else.
    src/ui.html      the static shell. The board's 64 squares are built by
                     the app at startup; the shell is the frame.
    src/style.css    the family palette (dark first), the board, the
                     highlights. No <style> block anywhere.
    build.rs         writes dist/ and derives the worker's cache version
                     from the bytes of everything in it.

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
- **The icon** is a knight silhouette, one family colour `#444444` on a
  transparent ground, drawn inside the maskable safe zone. Its SHA-256 is
  pinned in `tests/shell.rs` and both workflows; the three must move
  together.

## What is tested

- `src/chess.rs` (host, 75 tests): per-piece movement, pins, double check,
  check evasion, castling through/into attacked squares and every way a
  right dies, en passant (the one-move window, the removal, the horizontal
  pin trap), promotion (all four, both colours), mate/stalemate positions,
  SAN (castling, disambiguation by file and rank, captures, `+`/`#`,
  `=Q`), FEN round trips and its refusals, storage round trips and its
  refusals, undo (including across castling and en passant), the time
  controls (preset labels against their numbers, `format_time`, the anchored
  tick, increment, flagging on time, undo giving time back, and the `v2`
  timed-storage round trip and every refusal).
- `tests/shell.rs` (host, 33 tests): the committed shell's shape — one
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
