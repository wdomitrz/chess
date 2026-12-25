# Chess

Two-player chess on one device, or on two. A small static progressive web
app: the board, the rules, the move list and the whole interface live on one
screen that never scrolls, and the game survives a reload — close the tab
mid-game and it comes back where you left it. Two people with their own
phones or laptops can also play each other directly, without an account and
without a server of this app's: press **Link game**, swap one short code
each way through whatever chat they already share, and the two browsers
talk to each other.

## Playing

Tap a piece to pick it up; its legal destinations light up. Tap one to move.
The move just played is marked, a king in check is ringed in red, and the
line under the board says whose turn it is — and says so when the game is
over: checkmate, stalemate, time, or a resignation.

Above the board are the two clocks, and beside the status line a **Time**
selector: Unlimited or a preset from 1+0 to 15+10 (minutes, plus seconds
added to the mover's clock after every move). The clocks start with the
first move, the side on the move burns down, and a side that runs out of
time loses. Picking another control starts a new game under it.

Four buttons: **New game**, **Undo** (one ply back, within the current
game), **Resign**, and **Link game** for a second device. Every square is a
real button, so a keyboard and a screen reader can play too; a square is
announced as "white e4", the same words the move list uses.

## Two devices

**Link game** opens a panel with two choices: **Play White** and **Play
Black**. Each player taps one — a short code appears at once, with a **Copy
code** button, to send to the other player by message or email. Both players
can do this at the same time: paste the code you were sent into **The code
they sent you** and tap **Connect**. The panel then says who plays which
colour; close it and the board is live on both sides.

White is the host and Black the guest, and each device only lets its own
player pick up their own pieces. The Black player's board is
turned round to face them. Undo takes back your own last move. New game and
the time control are the White player's to set (the other side's panel shows
no controls for them); the win, the clocks and a resignation are shared
instantly by both boards.

The game travels straight between the two browsers over an encrypted
peer-to-peer connection, so there is no server in the middle and no account
to make. A public STUN server is asked only for each device's address; if it
cannot answer, the two devices on the same network still connect. Connection
codes are ~160 characters, and they are made for one game: closing the page
ends the connection.

On many mobile networks the two phones sit behind carrier NAT that gives
every connection a different public port, so no direct path exists. When
that happens — the direct link fails, or has not come up after a few seconds
— the page switches to a **relay**: the same messages, sealed with a key
derived from your two codes (so the relay cannot read them), go through a
free public broker instead. You can also tap **Use relay instead** directly
once both codes are in. The room is derived from the two codes you already
exchanged — nothing extra to send — and the status line says "Connected
through a relay".

If a connection will not come up, open **Link game** again and unfold
**Details** in the panel: it lists what the attempt has done so far, and
**Copy details** puts that on the clipboard to send on.

## Rules coverage

Enforced: how each piece moves and captures, check, checkmate and
stalemate, castling with all of its preconditions (rights, empty path, not
out of check, not through an attacked square), en passant for the one move
it is available, promotion (all four pieces; this page offers the queen),
and the rule that a move may not leave your own king in check — which
covers pins as a special case.

Not enforced: the fifty-move rule and threefold repetition. The half-move
clock is tracked, so the fifty-move rule can be added without a migration.
`AGENTS.md` is honest about the gap.

## Build

Two steps, because there are two targets. Nothing generated is committed.

```bash
rustup target add wasm32-unknown-unknown
# the generator must be the version Cargo.lock records
cargo install wasm-bindgen-cli --locked \
  --version "$(sed -n '/^name = "wasm-bindgen"$/{n;s/^version = "\(.*\)"$/\1/p;}' Cargo.lock)"

# 1. the site: compile to wasm and generate the JS bindings
cargo build --locked --lib --target wasm32-unknown-unknown --release
wasm-bindgen --target web --no-typescript --out-dir dist --out-name app \
  target/wasm32-unknown-unknown/release/chess.wasm

# 2. the rest of the site
touch build.rs
cargo build --release --locked
```

That leaves a publishable `dist/` of nine files. **The order matters**:
step 2 derives the service worker's cache name from the wasm, so running it
first would pin that to the previous build. The `touch` matters too —
`build.rs` writes into the source tree, so cargo would otherwise skip the
second build and copy nothing.

`cargo test --locked` needs none of the above: the rules engine is plain
Rust and its tests run on the host, no browser required.

## Layout

    src/chess.rs           the rules: positions, moves, notation, storage
    src/ui.rs              the browser layer: the only file that touches the DOM
    src/ui.html            the static shell: one script tag, the board's frame
    src/style.css          the family palette, the board, the highlights
    src/service-worker.js  install, activate, fetch; one __VERSION__ placeholder
    build.rs               writes the site into dist/, derives the cache version
    assets/icon.svg        the knight, committed and authoritative
    dist/                  build output — the site itself, gitignored
    tests/shell.rs         invariants of the committed shell and workflows

## Licence

AGPL-3.0-only. See `LICENSE`.
