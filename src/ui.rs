//! The browser layer: the only file that talks to the DOM.
//!
//! Every decision — what a move is, when the game is over, what the status
//! line says, what is worth storing — was made in [`crate::chess`] and is
//! unit tested there. What is left here is `get_element_by_id`, event
//! listeners, and nothing that could have been written down as a rule.
//!
//! The entry point is `#[wasm_bindgen(start)]`, so the loader in `ui.html`
//! needs no argument list, no callback name and no glue: importing the module
//! runs the app.

use std::cell::RefCell;
use std::rc::Rc;

use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::{spawn_local, JsFuture};
use web_sys::{Document, Element, HtmlButtonElement, HtmlSelectElement, Storage, Window};

use crate::chess::{
    format_time, Colour, Game, Kind, Millis, Move, TimeControl, DEFAULT_TIME_CONTROL, STORAGE_KEY,
    TIME_PRESETS,
};
use std::fmt::Write as _;

use crate::link::{self, Message};
use crate::mqtt::RelayLink;
use crate::relay::{Room, Side as RelaySide};
use crate::rtc::{Seat, Transport};

/// The number of squares on a side, said once because the board is built from
/// it twice: the grid template and the cell loop.
const BOARD_SIDE: usize = 8;

/// The button ids, in the order the shell lists them. Said once; the bind and
/// the render both walk it.
const BUTTON_IDS: [&str; 3] = ["new", "undo", "resign"];

/// How often the clocks repaint while one runs, in milliseconds. The tick
/// recomputes from its anchor rather than accumulating, so this is display
/// smoothing only — and tenths of a second is all the readings show.
const CLOCK_TICK_MS: i32 = 100;

/// How long to wait for the direct link before trying the relay instead.
/// Longer than any working WebRTC connection takes to come up, short enough
/// that two players do not sit staring at "Connecting…".
const DIRECT_WAIT_MS: f64 = 15_000.0;

/// The `localStorage` key the chosen time control is remembered under, so a
/// control picked before the first move survives a reload the way one picked
/// by playing a move does.
const CONTROL_KEY: &str = "chess.control";

/// The scope this app's worker is registered for.
///
/// Stated rather than inherited, and it is the one string that has to agree
/// with `src/service-worker.js`: the worker resolves its own directory the
/// same way, from `self.location`. See [`announce_offline`] for why this is
/// not optional.
const SCOPE: &str = "./";

/// The monotonic clock reading, in milliseconds. `performance.now()` is the
/// source: it is monotonic, so a system clock change mid-game cannot move a
/// chess clock. The value is only ever differenced against an anchor, so its
/// sub-millisecond precision never reaches the display.
fn now_ms() -> f64 {
    web_sys::window()
        .and_then(|window| window.performance())
        .map_or_else(js_sys::Date::now, |performance| performance.now())
}

/// Which end of a direct link this page is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    /// The page that made the offer: it holds the game and the other end asks.
    Host,
    /// The page that answered: it sends requests and follows the host's state.
    Guest,
}

/// A live channel to the other player: the direct WebRTC link, or the
/// relay fallback that carries the same messages through a public broker
/// when no direct path can be opened (two phones behind carrier NAT).
#[derive(Clone)]
enum Live {
    /// The direct WebRTC data channel.
    Direct(Rc<Transport>),
    /// The relay fallback.
    Relay(Rc<RelayLink>),
}

impl Live {
    /// Send one message text, if the channel is ready.
    fn send(&self, text: &str) -> bool {
        match self {
            Self::Direct(transport) => transport.send(text),
            Self::Relay(relay) => relay.send(text),
        }
    }

    /// The channel's own log, for the Details box.
    fn details(&self) -> String {
        match self {
            Self::Direct(transport) => transport.details(),
            Self::Relay(relay) => relay.details(),
        }
    }

    /// The channel's state as a word.
    fn connection_state(&self) -> &'static str {
        match self {
            Self::Direct(transport) => transport.connection_state(),
            Self::Relay(relay) => relay.connection_state(),
        }
    }

    /// Whether the channel is the relay.
    fn is_relay(&self) -> bool {
        matches!(self, Self::Relay(_))
    }

    /// Hang up.
    fn close(&self) {
        match self {
            Self::Direct(transport) => transport.close(),
            Self::Relay(relay) => relay.close(),
        }
    }
}

/// The link this page has, if any.
struct Link {
    role: Option<Role>,
    live: Option<Live>,
    connected: bool,
    /// This side's own connection code (direct link), kept so the relay
    /// room can be derived from the two codes.
    own_code: Option<String>,
    /// The other side's code, once pasted.
    peer_code: Option<String>,
    /// The relay fallback was started (so the failure path starts it once).
    fallback_started: bool,
    /// When the peer's code was accepted (`now_ms()`), so a direct link that
    /// never comes up can be given up on after a while.
    connect_started_ms: f64,
}

impl Link {
    const fn none() -> Self {
        Self {
            role: None,
            live: None,
            connected: false,
            own_code: None,
            peer_code: None,
            fallback_started: false,
            connect_started_ms: 0.0,
        }
    }
}

/// The app's mutable state: one game, the square a player is holding a piece
/// from, and where the running clock was anchored.
///
/// `Rc<RefCell<_>>` because wasm has no threads and the event handlers below
/// are plain closures, not `'static` Rust threads. The rule that keeps this
/// honest: a handler borrows, mutates, drops the borrow, and then renders.
/// It never renders from inside a borrow.
struct App {
    game: Game,
    selected: Option<u8>,
    /// The running side's reading at the last repaint and when that was. The
    /// tick derives the display from these two alone, so a dropped or late
    /// frame neither costs nor gives a player time.
    anchor: (Millis, f64),
    /// The pending tick's timeout handle, or `None` when no tick is queued.
    timer: Option<i32>,
    /// The direct link to the other player's device, when there is one.
    link: Link,
}

impl App {
    /// The colour this device plays.
    ///
    /// A shared-device game has no seats: whoever is to move may pick a piece
    /// up, which is the original behaviour. In a linked game each device is
    /// one seat and may only touch that side's pieces.
    fn seat(&self) -> Colour {
        match self.link.role {
            Some(Role::Host) => Colour::White,
            Some(Role::Guest) => Colour::Black,
            None => self.game.position().turn,
        }
    }

    /// Whether the board is drawn from Black's side: only on the guest's
    /// device, where the player sitting at it is Black.
    fn flipped(&self) -> bool {
        self.link.role == Some(Role::Guest)
    }

    /// Whether the link is up and messages can be sent.
    fn linked(&self) -> bool {
        self.link.connected && self.link.live.is_some()
    }

    /// Send `text` over the link if there is an open one.
    fn send(&self, text: &str) -> bool {
        match &self.link.live {
            Some(live) if self.link.connected => live.send(text),
            _ => false,
        }
    }

    /// The destinations the held piece may legally go to.
    fn destinations(&self) -> Vec<u8> {
        match self.selected {
            Some(from) => self
                .game
                .legal_moves()
                .into_iter()
                .filter(|mv| mv.from == from)
                .map(|mv| mv.to)
                .collect(),
            None => Vec::new(),
        }
    }

    /// Answer a tap on a square: pick a piece up, play a move, or put the
    /// piece back down. Returns the move played, if one was.
    ///
    /// `chess::play` refuses anything illegal, so a stale highlight or a
    /// double-tap race cannot corrupt the game; a refused move simply leaves
    /// the selection where it was.
    fn tap(&mut self, square: u8) -> Option<String> {
        if self.game.is_over() {
            return None;
        }
        let seat = self.seat();
        let own = self
            .game
            .position()
            .piece_at(square)
            .is_some_and(|piece| piece.colour == seat);
        match self.selected {
            // A second tap on the held square puts the piece back down.
            Some(from) if from == square => {
                self.selected = None;
                None
            }
            // Holding a piece: a legal destination plays; a tap on one of our
            // own pieces picks that one up instead; anything else lets go.
            Some(from) => {
                let mv = self
                    .game
                    .legal_moves()
                    .into_iter()
                    .find(|mv| mv.from == from && mv.to == square);
                if mv.is_some() || !own {
                    self.play_from(from, square)
                } else {
                    self.selected = Some(square);
                    None
                }
            }
            // Empty hand: only the seat's own pieces can be picked up. A tap
            // on the other side's pieces is a tap on the table.
            None if own => {
                self.selected = Some(square);
                None
            }
            None => None,
        }
    }

    /// Play the move `from`->`to` if the rules allow it, promoting with a
    /// queen when a pawn arrives at its last rank.
    ///
    /// The rules offer all four pieces; this page offers the queen, which is
    /// what a casual game wants and the one choice that needs no second
    /// screen on a shared phone. Returns the move in UCI, for the link.
    fn play_from(&mut self, from: u8, to: u8) -> Option<String> {
        let mut mv = Move {
            from,
            to,
            promotion: None,
        };
        if self
            .game
            .position()
            .piece_at(from)
            .is_some_and(|piece| piece.kind == Kind::Pawn)
            && matches!(to / 8, 0 | 7)
        {
            mv.promotion = Some(Kind::Queen);
        }
        if self.game.play(mv).is_ok() {
            self.selected = None;
            Some(mv.uci())
        } else {
            None
        }
    }
}

/// Start the app.
///
/// # Errors
///
/// When there is no window, no document, or no board to build on — a headless
/// or non-browser context. The rejection is what the loader's `.catch`
/// reports; there is nothing else to do with it.
#[wasm_bindgen(start)]
pub fn start() -> Result<(), JsValue> {
    let window = web_sys::window().ok_or_else(|| JsValue::from_str("no window"))?;
    let document = window
        .document()
        .ok_or_else(|| JsValue::from_str("no document"))?;

    // The whole shell is proved to exist before the first render: the shell
    // and the app are one published unit, and half a page is worse than a
    // page that says it could not start.
    let shell = gather(&document)?;
    build_board(&shell.board);
    build_time_controls(&shell.time_control);

    // A stored game comes back with its own time control; a fresh visit
    // starts with the control picked last time, or the default. The selector
    // then shows whichever control the game actually has.
    let game =
        load(&window).unwrap_or_else(|| Game::with_time_control(remembered_control(&window)));
    let state: Rc<RefCell<App>> = Rc::new(RefCell::new(App {
        game,
        selected: None,
        anchor: (0, 0.0),
        timer: None,
        link: Link::none(),
    }));

    render(&shell, &state);
    bind(&window, &shell, &state);
    settle(&shell, &state);
    // Owned clones, because the spawned future outlives this function.
    let offline: Window = window.clone();
    spawn_local(announce_offline(offline));
    Ok(())
}

/// The elements the app cannot run without, gathered once by id.
#[derive(Clone)]
struct Shell {
    board: Element,
    status: Element,
    moves: Element,
    buttons: Vec<HtmlButtonElement>,
    clocks: Element,
    clock_white: Element,
    clock_black: Element,
    time_white: Element,
    time_black: Element,
    time_control: HtmlSelectElement,
    link_open: HtmlButtonElement,
    link_dialog: web_sys::HtmlDialogElement,
    link_status: Element,
    link_start: Element,
    link_create: HtmlButtonElement,
    link_join: HtmlButtonElement,
    link_show: Element,
    link_show_label: Element,
    link_code: web_sys::HtmlTextAreaElement,
    link_copy: HtmlButtonElement,
    link_paste: Element,
    link_paste_label: Element,
    link_entry: web_sys::HtmlTextAreaElement,
    link_send: HtmlButtonElement,
    link_close: HtmlButtonElement,
    link_relay: Element,
    link_via_relay: HtmlButtonElement,
    link_log: web_sys::HtmlTextAreaElement,
    link_copy_log: HtmlButtonElement,
}

/// Find the elements the shell promises, by id.
fn gather(document: &Document) -> Result<Shell, JsValue> {
    let board = required(document, "board")?;
    let status = required(document, "status")?;
    let moves = required(document, "moves")?;
    let mut buttons = Vec::with_capacity(BUTTON_IDS.len());
    for id in BUTTON_IDS {
        let button = required(document, id)?
            .dyn_into::<HtmlButtonElement>()
            .map_err(|_| JsValue::from_str(&format!("#{id} is not a button")))?;
        buttons.push(button);
    }
    Ok(Shell {
        board,
        status,
        moves,
        buttons,
        clocks: required(document, "clocks")?,
        clock_white: required(document, "clock-white")?,
        clock_black: required(document, "clock-black")?,
        time_white: required(document, "time-white")?,
        time_black: required(document, "time-black")?,
        time_control: required(document, "time-control")?
            .dyn_into::<HtmlSelectElement>()
            .map_err(|_| JsValue::from_str("#time-control is not a select"))?,
        link_open: button_by_id(document, "link-open")?,
        link_dialog: required(document, "link-dialog")?
            .dyn_into::<web_sys::HtmlDialogElement>()
            .map_err(|_| JsValue::from_str("#link-dialog is not a dialog"))?,
        link_status: required(document, "link-status")?,
        link_start: required(document, "link-start")?,
        link_create: button_by_id(document, "link-create")?,
        link_join: button_by_id(document, "link-join")?,
        link_show: required(document, "link-show")?,
        link_show_label: required(document, "link-show-label")?,
        link_code: text_area_by_id(document, "link-code")?,
        link_copy: button_by_id(document, "link-copy")?,
        link_paste: required(document, "link-paste")?,
        link_paste_label: required(document, "link-paste-label")?,
        link_entry: text_area_by_id(document, "link-entry")?,
        link_send: button_by_id(document, "link-send")?,
        link_close: button_by_id(document, "link-close")?,
        link_relay: required(document, "link-relay")?,
        link_via_relay: button_by_id(document, "link-via-relay")?,
        link_log: text_area_by_id(document, "link-log")?,
        link_copy_log: button_by_id(document, "link-copy-log")?,
    })
}

/// A button the shell promises, by id.
fn button_by_id(document: &Document, id: &str) -> Result<HtmlButtonElement, JsValue> {
    required(document, id)?
        .dyn_into::<HtmlButtonElement>()
        .map_err(|_| JsValue::from_str(&format!("#{id} is not a button")))
}

/// A text area the shell promises, by id.
fn text_area_by_id(document: &Document, id: &str) -> Result<web_sys::HtmlTextAreaElement, JsValue> {
    required(document, id)?
        .dyn_into::<web_sys::HtmlTextAreaElement>()
        .map_err(|_| JsValue::from_str(&format!("#{id} is not a text area")))
}

/// Fill the time-control selector from the engine's presets.
///
/// The options are built from [`TIME_PRESETS`], so the selector cannot drift
/// from the controls the engine knows: a preset's label is its visible text
/// and its index is its value.
fn build_time_controls(select: &HtmlSelectElement) {
    let Some(document) = web_sys::window().and_then(|window| window.document()) else {
        return;
    };
    for (index, preset) in TIME_PRESETS.iter().enumerate() {
        let Ok(option) = document.create_element("option") else {
            return;
        };
        option.set_text_content(Some(preset.label));
        let _ = option.set_attribute("value", &index.to_string());
        if select.append_child(&option).is_err() {
            return;
        }
    }
}

/// The control a remembered selector choice names: a stored preset index,
/// or the default when there is none to read. Anything unreadable falls
/// back to the default rather than refusing to start.
fn remembered_control(window: &Window) -> Option<TimeControl> {
    let remembered = window
        .local_storage()
        .ok()
        .flatten()
        .and_then(|storage| storage.get_item(CONTROL_KEY).ok().flatten())
        .and_then(|value| value.parse::<usize>().ok())
        .and_then(|index| TIME_PRESETS.get(index))
        .map(|preset| preset.control);
    remembered.unwrap_or(DEFAULT_TIME_CONTROL)
}

/// Remember the chosen control, so a reload before the first move keeps it.
fn store_control(window: &Window, control: Option<TimeControl>) {
    let Some(storage) = window.local_storage().ok().flatten() else {
        return;
    };
    if let Some(index) = TIME_PRESETS
        .iter()
        .position(|preset| preset.control == control)
    {
        if let Err(error) = storage.set_item(CONTROL_KEY, &index.to_string()) {
            warn("could not save the time control", &error);
        }
    }
}

/// Select the option matching `control`, if one exists. The option is also
/// disabled while the game is over — there is no game left to change, and a
/// new game is the way back.
fn sync_time_control(shell: &Shell, control: Option<TimeControl>) {
    if let Some(index) = TIME_PRESETS
        .iter()
        .position(|preset| preset.control == control)
    {
        if let Ok(index) = i32::try_from(index) {
            shell.time_control.set_selected_index(index);
        }
    }
}

/// An element the app cannot run without.
fn required(document: &Document, id: &str) -> Result<Element, JsValue> {
    document
        .get_element_by_id(id)
        .ok_or_else(|| JsValue::from_str(&format!("no #{id}")))
}

/// Build the 64 squares once, at startup; nothing the game does ever adds or
/// removes one.
///
/// Each square carries its board index in a `data` attribute, so a tap names
/// a square in one parse, and the coordinates sit in the squares themselves
/// so a screen reader reads a move as "e4" rather than "grid cell 37". A
/// button per square, because a tap is an action and a button is what a
/// keyboard and a screen reader both know how to do.
fn build_board(board: &Element) {
    let document = match web_sys::window().and_then(|window| window.document()) {
        Some(document) => document,
        None => return,
    };
    for index in 0..(BOARD_SIDE * BOARD_SIDE) {
        let square = u8::try_from(index).unwrap_or(0);
        let Ok(cell) = document.create_element("button") else {
            return;
        };
        let _ = cell.set_attribute("type", "button");
        let _ = cell.set_attribute("data-square", &square.to_string());
        let _ = cell.set_attribute("aria-label", &square_label(square));
        if board.append_child(&cell).is_err() {
            return;
        }
    }
}

/// A square as words: "e4". The same name the move list uses, so what the
/// page announces and what the list shows are one vocabulary.
fn square_label(square: u8) -> String {
    let mut out = String::with_capacity(2);
    out.push((b'a' + square % 8) as char);
    out.push((b'8' - square / 8) as char);
    out
}

/// Read the persisted game, if there is one worth resuming.
///
/// A `localStorage` that throws — Safari in private mode, a browser with site
/// data blocked — is a normal condition, not an error worth failing startup
/// over. The game's own replay handles everything else. `None` means there
/// was nothing stored, or it was unreadable and came back as a fresh game.
fn load(window: &Window) -> Option<Game> {
    let storage = window.local_storage().ok().flatten()?;
    let stored = read(&storage)?;
    let game = Game::from_stored(Some(&stored));
    // Unreadable storage replays to a fresh game, which is nothing to
    // resume: `None` lets the caller start one under the remembered control
    // rather than pinning an empty board to an untimed game.
    game.to_stored()?;
    Some(game)
}

/// Read one value, treating every failure as "not there".
fn read(storage: &Storage) -> Option<String> {
    storage.get_item(STORAGE_KEY).ok().flatten()
}

/// Write the game, or clear the key when there is nothing worth keeping.
///
/// Clearing rather than writing an empty game is what `Game::to_stored` asks
/// for: an app the user never played leaves no trace.
fn store(window: &Window, game: &Game) {
    let Some(storage) = window.local_storage().ok().flatten() else {
        return;
    };
    let result = match game.to_stored() {
        Some(value) => storage.set_item(STORAGE_KEY, &value),
        None => storage.remove_item(STORAGE_KEY),
    };
    if let Err(error) = result {
        warn("could not save the game", &error);
    }
}

/// Draw the current state into the shell.
///
/// Every text node, every glyph, every class this app owns is written here,
/// from the state, on every change. Nothing in the DOM is a source of truth.
fn render(shell: &Shell, state: &Rc<RefCell<App>>) {
    let app = state.borrow();
    let game = &app.game;
    let turn = game.position().turn;
    let seat = app.seat();
    let flipped = app.flipped();
    let selected = app.selected;
    let destinations = app.destinations();
    let last = game.last_move();
    let checked = if game.in_check() {
        let king = crate::chess::Piece::new(turn, Kind::King);
        Some(king)
    } else {
        None
    };

    // The board. The squares are the ones `build_board` made, in order; a
    // flipped board is a per-square decision, never a reorder of the children.
    let children = shell.board.children();
    for index in 0..(BOARD_SIDE * BOARD_SIDE) {
        let Some(cell) = children
            .item(index as u32)
            .and_then(|node| node.dyn_into::<Element>().ok())
        else {
            continue;
        };
        let square = if flipped {
            (63 - index) as u8
        } else {
            index as u8
        };
        let piece = game.position().piece_at(square);

        // The screen position decides the square's colour, so a flipped
        // board still alternates correctly — the same parity either way.
        let colour_parity = (index / 8 + index % 8) % 2;

        // The glyph is one filled chess set for both sides; the class carries
        // the colour, so the shapes stay identical and the sides stay
        // readable on any square in either scheme.
        let glyph = piece.map_or(String::new(), |p| p.kind.glyph().to_owned());
        cell.set_text_content(Some(&glyph));

        let mut classes = String::from("square");
        classes.push_str(if colour_parity == 0 {
            " light"
        } else {
            " dark"
        });
        if piece.is_some_and(|p| p.colour == Colour::White) {
            classes.push_str(" white-piece");
        }
        if Some(square) == selected {
            classes.push_str(" selected");
        }
        if destinations.contains(&square) {
            classes.push_str(" dest");
        }
        if last.is_some_and(|mv| mv.from == square || mv.to == square) {
            classes.push_str(" last");
        }
        if checked.is_some_and(|king| piece == Some(king)) {
            classes.push_str(" checked");
        }
        let _ = cell.set_attribute("class", &classes);
        // The square the cell stands for, so a tap names the board square
        // whatever the board's orientation.
        let _ = cell.set_attribute("data-square", &square.to_string());

        let _ = cell.set_attribute(
            "aria-label",
            &match piece {
                Some(piece) => format!("{} {}", side_word(piece.colour), square_label(square)),
                None => square_label(square),
            },
        );
        // The board stops taking taps when the game is over: `disabled` is
        // what a keyboard and a screen reader both see, and it needs no
        // explanation beside it because the status line carries the reason.
        // Squares stay enabled otherwise: the other side's pieces are still
        // worth hearing about, and a tap on one is simply ignored.
        let _ = cell.set_attribute("disabled", "");
        if !game.is_over() {
            let _ = cell.remove_attribute("disabled");
        }
    }

    // The status line. `role="status"` on the shell announces every change.
    // Over a link the line also says which seat this device is, because it
    // is not the one sitting at a shared board.
    let mut status = game.status_line();
    if let Some(role) = app.link.role {
        let seat_name = match role {
            Role::Host => "White",
            Role::Guest => "Black",
        };
        let _ = write!(status, " \u{b7} you play {seat_name}");
    }
    set_text(&shell.status, &status);

    // The clocks: shown only under a time control, the side on the move
    // lit, a side that ran out red. `format_time` is the engine's own
    // formatter, so the page and the tests agree on every reading's shape.
    if game.time_control().is_some() {
        let _ = shell.clocks.remove_attribute("hidden");
        let clock = game.clock();
        let readings: [(&Element, &Element, Colour, Millis); 2] = [
            (
                &shell.clock_white,
                &shell.time_white,
                Colour::White,
                clock[0],
            ),
            (
                &shell.clock_black,
                &shell.time_black,
                Colour::Black,
                clock[1],
            ),
        ];
        let running = game.running();
        let lost = game.time_forfeit();
        for (cell, reading, colour, time) in readings {
            set_text(reading, &format_time(time));
            let mut classes = String::from("clock");
            if running == Some(colour) {
                classes.push_str(" active");
            }
            if lost == Some(colour) {
                classes.push_str(" flagged");
            }
            let _ = cell.set_attribute("class", &classes);
        }
    } else {
        let _ = shell.clocks.set_attribute("hidden", "");
    }

    // The selector stands at the control the game in force has; a finished
    // game's control cannot be changed — a new game is the way back, and
    // the selector is re-enabled with it.
    sync_time_control(shell, game.time_control());

    // The move list, oldest first; the panel scrolls to it, not the page.
    // The list is rebuilt from the state: the `<li>` entries are the only
    // children it ever has, and one full move is one entry.
    let document = web_sys::window()
        .and_then(|window| window.document())
        .expect("the document outlives the page");
    while shell.moves.first_child().is_some() {
        let _ = shell
            .moves
            .first_child()
            .map(|child| shell.moves.remove_child(&child));
    }
    for line in game.move_list() {
        if let Ok(item) = document.create_element("li") {
            item.set_text_content(Some(&line));
            let _ = shell.moves.append_child(&item);
        }
    }
    // The newest move is the one both players are talking about, so the
    // panel keeps it in view without the page itself ever scrolling.
    shell.moves.set_scroll_top(shell.moves.scroll_height());

    // The buttons. Undo has nothing to take back on a fresh game or after a
    // loss on time, resign has nothing to end once the game is over; a new
    // game is always available. Across a link the undo button takes back
    // only this seat's own move: a guest pressing undo must never retract
    // the host's move.
    for (position, button) in shell.buttons.iter().enumerate() {
        let id = BUTTON_IDS.get(position).copied().unwrap_or_default();
        let enabled = match id {
            "undo" if app.link.role.is_some() => game.can_undo_as(seat),
            "undo" => game.can_undo(),
            "resign" => !game.is_over(),
            _ => true,
        };
        button.set_disabled(!enabled);
    }
    shell.time_control.set_disabled(game.is_over());
}

/// "White" or "black", for a square's spoken name.
fn side_word(colour: Colour) -> &'static str {
    match colour {
        Colour::White => "white",
        Colour::Black => "black",
    }
}

/// Replace an element's text, treating the empty string as "nothing".
fn set_text(element: &Element, text: &str) {
    element.set_text_content(if text.is_empty() { None } else { Some(text) });
}

/// Put the running clock's anchor at its current reading and now.
///
/// Called whenever the side on the clock changes — a move, an undo, a new
/// game — so the elapsed time measured since the anchor is exactly the time
/// this side has thought since their turn began. No reading is changed
/// here; the anchor only records where the reading was and when.
fn reanchor(app: &mut App) {
    app.anchor = match app.game.running() {
        Some(player) => (app.game.clock()[player.index()], now_ms()),
        None => (0, 0.0),
    };
}

/// Queue a clock tick, unless one is already queued.
///
/// A tick that has run has cleared the handle before deciding whether to
/// queue the next, so a running clock always has exactly one tick pending
/// and a stopped clock has none. The closure is `forget`-ed because the
/// listener it becomes belongs to the window for the page's life — the same
/// ownership every closure in this file has.
fn arm_timer(shell: &Shell, state: &Rc<RefCell<App>>) {
    if state.borrow().timer.is_some() {
        return;
    }
    let app = Rc::clone(state);
    let drawn = shell.clone();
    let closure = Closure::<dyn FnMut()>::new(move || tick(&drawn, &app));
    if let Some(window) = web_sys::window() {
        if let Ok(handle) = window.set_timeout_with_callback_and_timeout_and_arguments_0(
            closure.as_ref().unchecked_ref(),
            CLOCK_TICK_MS,
        ) {
            state.borrow_mut().timer = Some(handle);
        }
    }
    closure.forget();
}

/// One clock tick: repaint the readings, flag the side that ran out, and
/// queue the next tick while a clock is still running.
///
/// The reading is recomputed from the anchor recorded when this side's turn
/// began, never accumulated tick by tick: a late or dropped timer changes
/// how smoothly the clock counts down, never how much time a player had.
fn tick(shell: &Shell, state: &Rc<RefCell<App>>) {
    let flagged;
    {
        let mut app = state.borrow_mut();
        app.timer = None;
        let Some(player) = app.game.running() else {
            return;
        };
        let (anchor_remaining, anchor_at) = app.anchor;
        #[allow(clippy::cast_possible_truncation)]
        let elapsed = (now_ms() - anchor_at).max(0.0) as Millis;
        flagged = app.game.tick(elapsed, anchor_remaining).is_some();
        if !flagged {
            app.anchor = (app.game.clock()[player.index()], now_ms());
        } else if app.linked() {
            // Whose clock ran out is now this page's claim about the game;
            // the host's answer is what both devices settle on.
            let message = if app.link.role == Some(Role::Host) {
                Message::State(link::state_of(&app.game))
            } else {
                Message::Flag(player)
            };
            let _ = app.send(&message.to_text());
        }
    }
    render(shell, state);
    if flagged {
        if let Some(window) = web_sys::window() {
            store(&window, &state.borrow().game);
        }
    } else if state.borrow().game.running().is_some() {
        arm_timer(shell, state);
    }
}

/// Re-anchor the clock for the side on the move and keep ticks queued while
/// one runs. Called after any handler that may have changed whose turn it is.
fn settle(shell: &Shell, state: &Rc<RefCell<App>>) {
    reanchor(&mut state.borrow_mut());
    if state.borrow().game.running().is_some() {
        arm_timer(shell, state);
    }
}

/// Bind the board, the three buttons and the time-control selector.
///
/// Handlers mutate the state and then call `render`. That is the whole
/// application loop; there is no framework, no virtual DOM and no diffing.
/// The shell was gathered once and proved complete; a clone of it travels
/// into each closure, which outlives this call.
fn bind(window: &Window, shell: &Shell, state: &Rc<RefCell<App>>) {
    // One listener on the board answers for every square: delegation, rather
    // than 64 closures.
    {
        let tapped: Rc<RefCell<App>> = Rc::clone(state);
        let drawn: Shell = shell.clone();
        let handler_window: Rc<Window> = Rc::new(window.clone());
        let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |event: web_sys::Event| {
            let Some(target) = event.target() else {
                return;
            };
            let Ok(cell) = target.dyn_into::<Element>() else {
                return;
            };
            let Ok(square) = cell
                .get_attribute("data-square")
                .unwrap_or_default()
                .parse::<u8>()
            else {
                return;
            };
            let was_running = tapped.borrow().game.running();
            let played = {
                let mut app = tapped.borrow_mut();
                let played = app.tap(square);
                if let Some(uci) = &played {
                    if app.link.role == Some(Role::Guest) && app.linked() {
                        // The guest's optimistic copy is the authority's to
                        // confirm: the move goes to the host as a request.
                        let _ = app.send(&Message::Move(uci.clone()).to_text());
                    }
                }
                played
            };
            if played.is_some() && tapped.borrow().link.role == Some(Role::Host) {
                push_state(&tapped);
            }
            if tapped.borrow().game.running() != was_running {
                settle(&drawn, &tapped);
            }
            render(&drawn, &tapped);
            store(&handler_window, &tapped.borrow().game);
            let _ = handler_window;
        });
        if let Err(error) = shell
            .board
            .add_event_listener_with_callback("click", closure.as_ref().unchecked_ref())
        {
            warn("could not bind the board", &error);
            return;
        }
        // `forget` is the correct owner here: the closure must outlive `bind`
        // or the listener becomes a dangling function pointer.
        closure.forget();
    }

    // The three buttons, each the same shape: mutate, render, store. In a
    // linked game the guest's buttons send a request to the host and apply
    // the change locally at the same time; the host's answer is the state
    // that both sides end up on.
    for (position, button) in shell.buttons.iter().enumerate() {
        let id = BUTTON_IDS.get(position).copied().unwrap_or_default();
        let tapped: Rc<RefCell<App>> = Rc::clone(state);
        let drawn: Shell = shell.clone();
        let handler_window: Rc<Window> = Rc::new(window.clone());
        let closure = Closure::<dyn FnMut()>::new(move || {
            let request: Message;
            {
                let mut app = tapped.borrow_mut();
                match id {
                    "new" => {
                        let control = TIME_PRESETS
                            .get(
                                usize::try_from(drawn.time_control.selected_index())
                                    .unwrap_or_default(),
                            )
                            .and_then(|preset| preset.control);
                        app.game = Game::with_time_control(control);
                        app.selected = None;
                        request = Message::New(control);
                    }
                    "undo" => {
                        app.game.undo();
                        app.selected = None;
                        request = Message::Undo;
                    }
                    _ => {
                        let seat = app.seat();
                        if app.link.role.is_some() {
                            app.game.resign_as(seat);
                        } else {
                            app.game.resign();
                        }
                        request = Message::Resign;
                    }
                }
                if app.linked() {
                    let message = if app.link.role == Some(Role::Host) {
                        Message::State(link::state_of(&app.game))
                    } else {
                        request
                    };
                    let _ = app.send(&message.to_text());
                }
            }
            settle(&drawn, &tapped);
            render(&drawn, &tapped);
            store(&handler_window, &tapped.borrow().game);
            let _ = handler_window;
        });
        if let Err(error) =
            button.add_event_listener_with_callback("click", closure.as_ref().unchecked_ref())
        {
            warn(&format!("could not bind #{id}"), &error);
            continue;
        }
        closure.forget();
    }

    // The time control. A control belongs to the game being set up: while
    // moves are on the board and the game is still on, the selector is
    // disabled showing the control in force. Picking another control starts
    // a fresh untroubled game under it, and the choice is remembered for the
    // next visit.
    {
        let tapped: Rc<RefCell<App>> = Rc::clone(state);
        let drawn: Shell = shell.clone();
        let handler_window: Rc<Window> = Rc::new(window.clone());
        let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |_event: web_sys::Event| {
            let control = TIME_PRESETS
                .get(usize::try_from(drawn.time_control.selected_index()).unwrap_or_default())
                .and_then(|preset| preset.control);
            {
                let mut app = tapped.borrow_mut();
                app.game = Game::with_time_control(control);
                app.selected = None;
                if app.linked() {
                    let message = if app.link.role == Some(Role::Host) {
                        Message::State(link::state_of(&app.game))
                    } else {
                        Message::New(control)
                    };
                    let _ = app.send(&message.to_text());
                }
            }
            settle(&drawn, &tapped);
            render(&drawn, &tapped);
            store(&handler_window, &tapped.borrow().game);
            store_control(&handler_window, control);
        });
        if let Err(error) = shell
            .time_control
            .add_event_listener_with_callback("change", closure.as_ref().unchecked_ref())
        {
            warn("could not bind #time-control", &error);
        }
        closure.forget();
    }

    bind_link(window, shell, state);
}

/// Send the game as it stands to the other device, if this one is the host
/// with an open link. The guest never sends state: the host is the authority,
/// and every request is answered with one of these.
fn push_state(state: &Rc<RefCell<App>>) {
    let app = state.borrow();
    if app.link.role == Some(Role::Host) && app.linked() {
        let message = Message::State(link::state_of(&app.game));
        let _ = app.send(&message.to_text());
    }
}

/// Bind the link dialog's controls and the button that opens it.
///
/// The dialog is a small state machine over the copy-paste exchange: the
/// host makes a code, the guest answers it with one of their own, the host
/// pastes that back, and the channel opens. Every step writes its status line
/// into `#link-status` and shows the one block of the dialog that step needs.
/// Refresh the Details box while the dialog is open, so the log and the
/// connection state it ends with keep up as the attempt progresses. One
/// interval per page: opening the dialog again reuses it, and it idles while
/// the dialog is closed.
fn start_log_refresh(shell: &Shell, state: &Rc<RefCell<App>>) {
    thread_local! {
        static RUNNING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if RUNNING.with(std::cell::Cell::get) {
        return;
    }
    RUNNING.with(|running| running.set(true));
    let drawn = shell.clone();
    let tapped = Rc::clone(state);
    let callback = Closure::<dyn FnMut()>::new(move || {
        // The relay fallback must switch whether or not the dialog is still
        // on screen; the dialog's own boxes are only touched while it is.
        report_failure(&drawn, &tapped);
        if drawn.link_dialog.open() {
            refresh_stats(&tapped);
            refresh_log(&drawn, &tapped);
        }
    });
    if let Some(window) = web_sys::window() {
        let _ = window.set_interval_with_callback_and_timeout_and_arguments_0(
            callback.as_ref().unchecked_ref(),
            400,
        );
    }
    callback.forget();
}

/// The direct link has given up: try the relay instead.
///
/// Two phones on mobile data cannot open a direct WebRTC path between them
/// (symmetric carrier NAT answers every destination with a fresh port, so
/// every ICE pair ends `sent N, recv 0`). Both players already hold the two
/// connection codes, so the relay room is derived from them — no extra
/// secret and no new instruction. If the relay is already running, or the
/// other player's code is not in yet, this only reports the failure.
fn report_failure(shell: &Shell, state: &Rc<RefCell<App>>) {
    let (live, own, peer, started, connected) = {
        let app = state.borrow();
        (
            app.link.live.clone(),
            app.link.own_code.clone(),
            app.link.peer_code.clone(),
            app.link.fallback_started,
            app.link.connected,
        )
    };
    let Some(live) = live else {
        return;
    };
    if connected || live.is_relay() {
        return;
    }
    // A link that cannot be punched through does not always reach
    // "failed": with UDP blocked ICE stays at "checking" indefinitely, so
    // give it a deadline as well — a quarter minute is far longer than a
    // working direct connection needs.
    let elapsed = now_ms() - state.borrow().link.connect_started_ms;
    let failed = matches!(live.connection_state(), "failed" | "disconnected")
        || (state.borrow().link.connect_started_ms > 0.0 && elapsed > DIRECT_WAIT_MS);
    if !failed {
        return;
    }
    // Both codes are in: the relay room is derivable, so switch to it once.
    // Without the other player's code there is no room and nothing to do
    // but say so.
    if !started {
        if let (Some(own), Some(peer)) = (own, peer) {
            start_relay(shell, state, &own, &peer, true);
            return;
        }
    }
    let status = shell.link_status.text_content().unwrap_or_default();
    if status.starts_with("Connecting") {
        set_text(
            &shell.link_status,
            "Could not reach the other device. Both players can retry with a new code, and Details below says what happened.",
        );
    }
}

/// Switch this link to the relay: a sealed-envelope session on the room
/// derived from the two connection codes, through a public broker.
fn start_relay(shell: &Shell, state: &Rc<RefCell<App>>, own: &str, peer: &str, automatic: bool) {
    let Some(role) = state.borrow().link.role else {
        return;
    };
    let room = Room::from_codes(own, peer);
    let side = match role {
        Role::Host => RelaySide::Host,
        Role::Guest => RelaySide::Guest,
    };
    {
        let mut app = state.borrow_mut();
        app.link.fallback_started = true;
        app.link.connected = false;
    }

    let weak = Rc::downgrade(state);
    let shell_for_message = shell.clone();
    let window_for_message = web_sys::window();
    let on_message = Rc::new(move |text: String| {
        if let (Some(state), Some(window)) = (weak.upgrade(), &window_for_message) {
            on_message(&shell_for_message, &state, window, &text);
        }
    });
    let shell_for_open = shell.clone();
    let state_for_open = Rc::clone(state);
    let on_open = Rc::new(move || {
        if let Some(window) = web_sys::window() {
            on_open(&shell_for_open, &state_for_open, &window);
        }
    });
    let shell_for_closed = shell.clone();
    let state_for_closed = Rc::clone(state);
    let on_closed = Rc::new(move || {
        set_text(
            &shell_for_closed.link_status,
            "The other device dropped off the relay.",
        );
        let mut app = state_for_closed.borrow_mut();
        app.link.connected = false;
    });
    let relay = RelayLink::open(room, side, on_message, on_open, on_closed);
    let relay = Rc::new(relay);
    {
        let mut app = state.borrow_mut();
        if let Some(previous) = &app.link.live {
            previous.close();
        }
        app.link.live = Some(Live::Relay(Rc::clone(&relay)));
    }
    set_text(
        &shell.link_status,
        if automatic {
            "No direct path between the devices could be opened. Waiting for the other player on the relay\u{2026}"
        } else {
            "Waiting for the other player on the relay\u{2026}"
        },
    );
    refresh_log(shell, state);
}

fn bind_link(window: &Window, shell: &Shell, state: &Rc<RefCell<App>>) {
    // The button in the tools row opens the dialog.
    {
        let drawn: Shell = shell.clone();
        let tapped: Rc<RefCell<App>> = Rc::clone(state);
        let closure = Closure::<dyn FnMut()>::new(move || {
            let status = if tapped.borrow().linked() {
                "Already connected to the other device. Each player moves their own side."
            } else {
                "Pick a side to make your code. Both codes can be sent at the same time."
            };
            link_panel(&drawn, &tapped, status, None, None, None);
            let _ = drawn.link_dialog.show_modal();
            start_log_refresh(&drawn, &tapped);
        });
        if let Err(error) = shell
            .link_open
            .add_event_listener_with_callback("click", closure.as_ref().unchecked_ref())
        {
            warn("could not bind #link-open", &error);
        }
        closure.forget();
    }

    // The dialog closes, which leaves the game (and any open link) running.
    {
        let drawn: Shell = shell.clone();
        let closure = Closure::<dyn FnMut()>::new(move || {
            drawn.link_dialog.close();
        });
        if let Err(error) = shell
            .link_close
            .add_event_listener_with_callback("click", closure.as_ref().unchecked_ref())
        {
            warn("could not bind #link-close", &error);
        }
        closure.forget();
    }

    // Host: create the offer and show its code.
    {
        let drawn: Shell = shell.clone();
        let tapped: Rc<RefCell<App>> = Rc::clone(state);
        let handler_window: Rc<Window> = Rc::new(window.clone());
        let closure = Closure::<dyn FnMut()>::new(move || {
            start_side(&drawn, &tapped, &handler_window, Role::Host);
        });
        if let Err(error) = shell
            .link_create
            .add_event_listener_with_callback("click", closure.as_ref().unchecked_ref())
        {
            warn("could not bind #link-create", &error);
        }
        closure.forget();
    }

    // Guest: show the box to paste the host's code into.
    {
        let drawn: Shell = shell.clone();
        let tapped: Rc<RefCell<App>> = Rc::clone(state);
        let handler_window: Rc<Window> = Rc::new(window.clone());
        let closure = Closure::<dyn FnMut()>::new(move || {
            start_side(&drawn, &tapped, &handler_window, Role::Guest);
        });
        if let Err(error) = shell
            .link_join
            .add_event_listener_with_callback("click", closure.as_ref().unchecked_ref())
        {
            warn("could not bind #link-join", &error);
        }
        closure.forget();
    }

    // "Copy code": put the shown code on the clipboard, falling back to
    // selecting it when the clipboard is refused (a page not in a secure
    // context, or a permission the browser withholds).
    {
        let drawn: Shell = shell.clone();
        let tapped: Rc<RefCell<App>> = Rc::clone(state);
        let closure = Closure::<dyn FnMut()>::new(move || {
            let code = drawn.link_code.value();
            if code.is_empty() {
                return;
            }
            drawn.link_code.select();
            let Some(navigator) = web_sys::window().map(|window| window.navigator()) else {
                return;
            };
            let promise = navigator.clipboard().write_text(&code);
            let _ = tapped;
            let drawn_status = drawn.link_status.clone();
            let drawn_code = drawn.link_code.clone();
            spawn_local(async move {
                if JsFuture::from(promise).await.is_err() {
                    set_text(
                        &drawn_status,
                        "Could not copy automatically \u{2014} the code is selected, copy it by hand.",
                    );
                    drawn_code.select();
                } else {
                    set_text(&drawn_status, "Code copied. Send it to the other player.");
                }
            });
        });
        if let Err(error) = shell
            .link_copy
            .add_event_listener_with_callback("click", closure.as_ref().unchecked_ref())
        {
            warn("could not bind #link-copy", &error);
        }
        closure.forget();
    }

    // "Copy details": put the connection log on the clipboard, selecting it
    // instead when the clipboard is refused.
    {
        let drawn: Shell = shell.clone();
        let closure = Closure::<dyn FnMut()>::new(move || {
            let text = drawn.link_log.value();
            if text.is_empty() {
                return;
            }
            drawn.link_log.select();
            let Some(window) = web_sys::window() else {
                return;
            };
            let promise = window.navigator().clipboard().write_text(&text);
            spawn_local(async move {
                let _ = JsFuture::from(promise).await;
            });
        });
        if let Err(error) = shell
            .link_copy_log
            .add_event_listener_with_callback("click", closure.as_ref().unchecked_ref())
        {
            warn("could not bind #link-copy-log", &error);
        }
        closure.forget();
    }

    // "Use relay instead": start the relay from the two codes the players
    // already exchanged — for two phones that cannot reach each other.
    {
        let drawn: Shell = shell.clone();
        let tapped: Rc<RefCell<App>> = Rc::clone(state);
        let closure = Closure::<dyn FnMut()>::new(move || {
            let (own, peer) = {
                let app = tapped.borrow();
                (app.link.own_code.clone(), app.link.peer_code.clone())
            };
            if let (Some(own), Some(peer)) = (own, peer) {
                if !tapped.borrow().link.fallback_started {
                    start_relay(&drawn, &tapped, &own, &peer, false);
                }
            }
        });
        if let Err(error) = shell
            .link_via_relay
            .add_event_listener_with_callback("click", closure.as_ref().unchecked_ref())
        {
            warn("could not bind #link-via-relay", &error);
        }
        closure.forget();
    }

    // "Connect": take the code in the paste box. What it means depends on
    // which side of the exchange this page is: a host is completing its
    // connection, a guest is making its answer.
    {
        let drawn: Shell = shell.clone();
        let tapped: Rc<RefCell<App>> = Rc::clone(state);
        let handler_window: Rc<Window> = Rc::new(window.clone());
        let closure = Closure::<dyn FnMut()>::new(move || {
            let code = drawn.link_entry.value();
            let code = code.trim().to_owned();
            if code.is_empty() {
                return;
            }
            accept_code(&drawn, &tapped, &handler_window, &code);
        });
        if let Err(error) = shell
            .link_send
            .add_event_listener_with_callback("click", closure.as_ref().unchecked_ref())
        {
            warn("could not bind #link-send", &error);
        }
        closure.forget();
    }
}

/// Put the connection's own log into the dialog's "Details" box.
///
/// Nothing is recorded for a page that never tried to link, so the box stays
/// empty and the step shows nothing to read.
fn refresh_log(shell: &Shell, state: &Rc<RefCell<App>>) {
    let mut text = state
        .borrow()
        .link
        .live
        .as_ref()
        .map_or_else(String::new, Live::details);
    let pairs = PAIRS.with(|pairs| pairs.borrow().clone());
    if !pairs.is_empty()
        && state
            .borrow()
            .link
            .live
            .as_ref()
            .is_some_and(|live| !live.is_relay())
    {
        text.push_str("\npairs:\n");
        text.push_str(&pairs);
    }
    shell.link_log.set_value(&text);
}

thread_local! {
    /// The latest ICE candidate-pair summary. Kept outside `App` because it
    /// is fetched asynchronously and read by the synchronous repaint.
    static PAIRS: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Refresh the ICE candidate-pair summary in the background while the dialog
/// is open. A failed link is diagnosed from these lines: whether a pair was
/// ever tried, and whether any answer came back.
fn refresh_stats(state: &Rc<RefCell<App>>) {
    let live = state.borrow().link.live.clone();
    let Some(Live::Direct(transport)) = live else {
        return;
    };
    spawn_local(async move {
        let summary = transport.stats_summary().await;
        if !summary.is_empty() {
            PAIRS.with(|pairs| *pairs.borrow_mut() = summary);
        }
    });
}

/// Write the dialog's current step: its status line, the code block if this
/// step shows one, and the paste block if it asks for one.
fn link_panel(
    shell: &Shell,
    state: &Rc<RefCell<App>>,
    status: &str,
    code: Option<(&str, &str)>,
    paste: Option<(&str, &str)>,
    start: Option<bool>,
) {
    refresh_log(shell, state);
    set_text(&shell.link_status, status);
    if let Some(visible) = start {
        set_hidden(&shell.link_start, !visible);
    }
    match code {
        Some((label, text)) => {
            set_text(&shell.link_show_label, label);
            shell.link_code.set_value(text);
            set_hidden(&shell.link_show, false);
        }
        None => {
            shell.link_code.set_value("");
            set_hidden(&shell.link_show, true);
        }
    }
    match paste {
        Some((label, action)) => {
            set_text(&shell.link_paste_label, label);
            shell.link_send.set_text_content(Some(action));
            set_hidden(&shell.link_paste, false);
        }
        None => {
            shell.link_entry.set_value("");
            set_hidden(&shell.link_paste, true);
        }
    }
}

/// Show the "Use relay instead" row once both connection codes are known:
/// the relay room is derived from the two, so it can only start then.
fn sync_relay_button(shell: &Shell, state: &Rc<RefCell<App>>) {
    let ready = {
        let app = state.borrow();
        app.link.own_code.is_some() && app.link.peer_code.is_some()
    };
    set_hidden(&shell.link_relay, !ready);
}

/// Show or hide an element through the `hidden` attribute.
fn set_hidden(element: &Element, hidden: bool) {
    if let Some(element) = element.dyn_ref::<web_sys::HtmlElement>() {
        element.set_hidden(hidden);
    } else if hidden {
        let _ = element.set_attribute("hidden", "");
    } else {
        let _ = element.remove_attribute("hidden");
    }
}

/// Host: make the offer, wait for its candidates, show the code.
fn start_side(shell: &Shell, state: &Rc<RefCell<App>>, window: &Window, role: Role) {
    link_panel(
        shell,
        state,
        "Preparing your code\u{2026}",
        None,
        None,
        Some(false),
    );
    let weak = Rc::downgrade(state);
    let shell_for_message = shell.clone();
    let window_for_message: Window = window.clone();
    let shell_for_open = shell.clone();
    let state_for_open = Rc::clone(state);
    let window_for_open: Window = window.clone();
    let shell_for_closed = shell.clone();
    let state_for_closed = Rc::clone(state);
    let seat = match role {
        Role::Host => Seat::Host,
        Role::Guest => Seat::Guest,
    };
    let transport = Transport::new(
        seat,
        Rc::new(move |text: String| {
            if let Some(state) = weak.upgrade() {
                on_message(&shell_for_message, &state, &window_for_message, &text);
            }
        }),
        Rc::new(move || {
            on_open(&shell_for_open, &state_for_open, &window_for_open);
        }),
        Rc::new(move || {
            // A direct link that dies after the fallback took over must not
            // overwrite the relay's status line.
            let relay = state_for_closed
                .borrow()
                .link
                .live
                .as_ref()
                .is_some_and(Live::is_relay);
            if !relay {
                set_text(
                    &shell_for_closed.link_status,
                    "The other device disconnected.",
                );
            }
        }),
    );
    let transport = match transport {
        Ok(transport) => Rc::new(transport),
        Err(error) => {
            warn("could not start the connection", &error);
            link_panel(
                shell,
                state,
                "This browser could not open a connection.",
                None,
                None,
                Some(true),
            );
            return;
        }
    };
    {
        let mut app = state.borrow_mut();
        if let Some(previous) = &app.link.live {
            previous.close();
        }
        app.link = Link {
            role: Some(role),
            live: Some(Live::Direct(Rc::clone(&transport))),
            connected: false,
            own_code: None,
            peer_code: None,
            fallback_started: false,
            connect_started_ms: 0.0,
        };
    }
    start_log_refresh(shell, state);
    let drawn = shell.clone();
    let tapped: Rc<RefCell<App>> = Rc::clone(state);
    spawn_local(async move {
        match transport.offer().await {
            Ok(code) => {
                tapped.borrow_mut().link.own_code = Some(code.clone());
                link_panel(
                    &drawn,
                    &tapped,
                    "Send your code to the other player, and paste the code they send you.",
                    Some(("Your code", &code)),
                    Some(("The code they sent you", "Connect")),
                    Some(false),
                );
                sync_relay_button(&drawn, &tapped);
            }
            Err(error) => {
                warn("could not make a connection code", &error);
                link_panel(
                    &drawn,
                    &tapped,
                    "Could not make a code. Try again.",
                    None,
                    None,
                    Some(true),
                );
            }
        }
    });
}

/// Take the code in the paste box.
///
/// Both seats do the same thing now: apply the other player's code as the
/// answer to this side's own offer. Neither waits for the other to go first.
fn accept_code(shell: &Shell, state: &Rc<RefCell<App>>, window: &Window, code: &str) {
    let code = code.to_owned();
    let live = state.borrow().link.live.clone();
    let Some(Live::Direct(transport)) = live else {
        return;
    };
    let drawn = shell.clone();
    let tapped = Rc::clone(state);
    let handler_window = window.clone();
    spawn_local(async move {
        match transport.accept(&code).await {
            Ok(()) => {
                {
                    let mut app = tapped.borrow_mut();
                    app.link.peer_code = Some(code);
                    app.link.connect_started_ms = now_ms();
                }
                set_text(&drawn.link_status, "Connecting\u{2026}");
                sync_relay_button(&drawn, &tapped);
            }
            Err(error) => {
                warn("could not use that code", &error);
                set_text(
                    &drawn.link_status,
                    "That is not a code from the other player. Check it and try again.",
                );
            }
        }
        let _ = handler_window;
    });
}

/// The channel opened: both devices are connected.
fn on_open(shell: &Shell, state: &Rc<RefCell<App>>, window: &Window) {
    let relay = {
        let mut app = state.borrow_mut();
        app.link.connected = true;
        app.link.live.as_ref().is_some_and(Live::is_relay)
    };
    let seat = match state.borrow().link.role {
        Some(Role::Host) => "White",
        Some(Role::Guest) => "Black",
        None => return,
    };
    set_text(
        &shell.link_status,
        &if relay {
            format!("Connected through a relay. You play {seat}. Close this and play.")
        } else {
            format!("Connected. You play {seat}. Close this and play.")
        },
    );
    // The host announces the game as it stands; the guest waits for it.
    if state.borrow().link.role == Some(Role::Host) {
        push_state(state);
    }
    settle(shell, state);
    render(shell, state);
    store(window, &state.borrow().game);
}

/// One message from the other device.
fn on_message(shell: &Shell, state: &Rc<RefCell<App>>, window: &Window, text: &str) {
    let Some(message) = Message::parse(text) else {
        return;
    };
    let mut changed = false;
    {
        let mut app = state.borrow_mut();
        match message {
            Message::State(sync) => {
                if app.link.role == Some(Role::Guest) {
                    app.game = sync.rebuild();
                    app.selected = None;
                    changed = true;
                }
            }
            Message::Move(uci) => {
                if app.link.role == Some(Role::Host) && app.game.position().turn == Colour::Black {
                    changed = app.game.play_uci(&uci).is_ok();
                }
            }
            Message::Undo => {
                if app.link.role == Some(Role::Host) && app.game.last_mover() == Some(Colour::Black)
                {
                    app.game.undo();
                    app.selected = None;
                    changed = true;
                }
            }
            Message::New(control) => {
                if app.link.role == Some(Role::Host) {
                    app.game = Game::with_time_control(control);
                    app.selected = None;
                    changed = true;
                }
            }
            Message::Resign => {
                if app.link.role == Some(Role::Host) {
                    app.game.resign_as(Colour::Black);
                    changed = true;
                }
            }
            Message::Flag(colour) => {
                if app.link.role == Some(Role::Host) && app.game.flag_as(colour) {
                    changed = true;
                }
            }
        }
    }
    // Every request is answered with the state, whether or not it changed
    // anything: that is what makes a refused or duplicated request converge
    // instead of drifting.
    {
        let app = state.borrow();
        if app.link.role == Some(Role::Host) && app.linked() {
            let message = Message::State(link::state_of(&app.game));
            let _ = app.send(&message.to_text());
        }
    }
    if changed {
        settle(shell, state);
        render(shell, state);
        store(window, &state.borrow().game);
    }
}

/// Register the service worker, and release any stale registration.
///
/// Deliberately silent. The worker is a background concern: either it works
/// and the user notices nothing, or it does not and the app still runs.
///
/// Registration is awaited, but not before the app is interactive: offline
/// support is not worth a blank screen.
async fn announce_offline(window: Window) {
    let container = window.navigator().service_worker();

    // The scope is stated rather than inherited. Left to itself, a
    // registration's scope is the directory of the page that registered it:
    // right today, and silently wrong once the app is published somewhere
    // else or opened through a path resolving higher up the origin. Naming
    // the scope keeps that claim as small as the app.
    let options = web_sys::RegistrationOptions::new();
    options.set_scope(SCOPE);
    let registered =
        JsFuture::from(container.register_with_options("./service-worker.js", &options)).await;
    let registered = match registered {
        Ok(value) => value,
        Err(error) => {
            warn("service worker registration failed", &error);
            return;
        }
    };

    // The promise resolves to the registration, which is the handle the
    // update nudge watches.
    if let Ok(registered) = registered.dyn_into::<web_sys::ServiceWorkerRegistration>() {
        nudge_worker_update(&registered).await;
    }

    release_stale_registrations(&window).await;
}

/// Ask this app's service worker to update as soon as it can take over.
///
/// The worker never swaps itself in unasked: an update waits for every page
/// it controls to close, because a live app must not run half old code under
/// half new. Left exactly there, an installed copy would update only when
/// every opening of it has closed — on a phone, possibly never. So this
/// asks, and the ask is safe by construction: the sender is the page itself,
/// which then reloads as the swap happens. The worker answers the message
/// with `skipWaiting`, the browser fires `controllerchange`, the page reloads
/// exactly once, and the old worker is redundant.
///
/// Best effort like everything around it: a failure is a console line, and an
/// app that stays on this version still runs.
async fn nudge_worker_update(registration: &web_sys::ServiceWorkerRegistration) {
    let Some(window) = web_sys::window() else {
        return;
    };

    // The reload that follows a swap. The flag keeps it one-per-swap, so a
    // late `updatefound` from the same registration cannot reload again
    // underneath it.
    watch_for_controller_change(&window);

    // A worker installed and waiting for pages like this one to close. This
    // is the state an update is left in when a visit ended before its
    // handover.
    if let Some(worker) = registration.waiting() {
        if worker.state() == web_sys::ServiceWorkerState::Installed {
            ask_worker_in(&worker);
            return;
        }
    }

    // A worker installing right now — this visit's own update check found
    // one — or one that arrives later while the page stands.
    let installing = match registration.installing() {
        Some(worker) => Some(worker),
        None => update_found(registration).await,
    };
    let Some(worker) = installing else {
        return;
    };
    if wait_for_state_change(&worker).await.is_err() {
        warn("could not wait for the worker to install", &JsValue::NULL);
        return;
    }
    if worker.state() == web_sys::ServiceWorkerState::Installed {
        ask_worker_in(&worker);
    }
}

/// Send the message the worker answers with `skipWaiting`.
fn ask_worker_in(worker: &web_sys::ServiceWorker) {
    worker.post_message(&JsValue::from_str("SKIP_WAITING")).ok();
}

/// Reload once when the worker in charge changes.
///
/// The guard is the in-flight flag: an ask sent twice would fire the event
/// once, and a second registration's late update could fire it again under a
/// page already reloading. One reload per swap, and never two in a row, is
/// what keeps this from becoming the loop the naive version of this code is:
/// a page that reloads unasked on `installed` never lets the waiting worker
/// activate, because a reloading page still counts as a client.
fn watch_for_controller_change(window: &web_sys::Window) {
    thread_local! {
        static WATCHING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if WATCHING.with(std::cell::Cell::get) {
        return;
    }
    WATCHING.with(|watching| watching.set(true));

    let container = window.navigator().service_worker();
    let handler = Closure::<dyn FnMut(JsValue)>::new(move |_event: JsValue| {
        if let Some(window) = web_sys::window() {
            window.location().reload().ok();
        }
    });
    let _ = container
        .add_event_listener_with_callback("controllerchange", handler.as_ref().unchecked_ref());
    // Never dropped: exactly one listener for the page's lifetime, and the
    // guard above makes re-registering a no-op.
    handler.forget();
}

/// The worker this registration announces through `updatefound`, if one
/// arrives while the page stands.
///
/// The event carries the registration, not the worker; the worker is its
/// `installing` one. `None` resolves the wait empty if the registration is
/// ever torn down between the two states this cares about.
async fn update_found(
    registration: &web_sys::ServiceWorkerRegistration,
) -> Option<web_sys::ServiceWorker> {
    let event = JsFuture::from(js_sys::Promise::new(&mut |resolve, _reject| {
        let resolved = Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
            resolve.call1(&JsValue::NULL, &value).ok();
        });
        let _ = registration
            .add_event_listener_with_callback("updatefound", resolved.as_ref().unchecked_ref());
        // Never dropped: the promise settles at most once, and the
        // registration outlives the page anyway.
        resolved.forget();
    }))
    .await
    .ok()?;
    let event = event.dyn_into::<web_sys::Event>().ok()?;
    let announced = event
        .target()?
        .dyn_into::<web_sys::ServiceWorkerRegistration>()
        .ok()?;
    announced.installing()
}

/// Resolve at the worker's next state change, whichever it is.
async fn wait_for_state_change(worker: &web_sys::ServiceWorker) -> Result<(), JsValue> {
    JsFuture::from(js_sys::Promise::new(&mut |resolve, _reject| {
        let resolved = Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
            resolve.call1(&JsValue::NULL, &value).ok();
        });
        let _ = worker
            .add_event_listener_with_callback("statechange", resolved.as_ref().unchecked_ref());
        // Never dropped, like the one above: at most one state change is
        // waited for here, and the worker outlives the page.
        resolved.forget();
    }))
    .await
    .map(|_| ())
}

/// Hand this app's own URLs back to the current worker.
///
/// A registration is kept by the browser, not the tab, so it outlives the
/// page that made it and keeps answering for its scope until something
/// explicitly unregisters it. That is how a page on this origin comes to be
/// served by a worker installed for a *different* app, long after that app
/// was closed — and a reload, a newer version or a newer worker installing
/// itself cannot fix it, because the newer worker only takes control where
/// its own scope reaches.
///
/// So: unregister any registration whose scope covers this app's directory
/// but is not this app's directory. Failures are ignored — this is
/// best-effort cleanup of state this app did not create, and a browser that
/// refuses leaves the user no worse off.
async fn release_stale_registrations(window: &Window) {
    let container = window.navigator().service_worker();
    let Ok(registrations) = JsFuture::from(container.get_registrations()).await else {
        return;
    };
    let Ok(array) = registrations.dyn_into::<js_sys::Array>() else {
        return;
    };

    // This app's own directory, as an absolute URL with a trailing slash. The
    // app is served from a subdirectory and every URL of ours is inside it.
    let Ok(home) = window.location().href() else {
        return;
    };
    let Ok(ours) = web_sys::Url::new_with_base(&home, "./") else {
        return;
    };
    let ours = ours.href();

    for entry in array.iter() {
        let Ok(registration) = entry.dyn_into::<web_sys::ServiceWorkerRegistration>() else {
            continue;
        };
        let scope = registration.scope();
        // Leave alone any scope that is this app's own, or narrower: a
        // sibling app mounted inside this directory is legitimate and
        // separate, and nothing there can intercept us.
        if ours.starts_with(&scope) {
            continue;
        }
        // What is left is a scope that is a *strict* prefix of ours: a worker
        // that would be consulted for this app's URLs while registered for
        // more of the origin. Only our own worker qualifies — a different
        // app's worker lives in a different directory, so unregistering it
        // would break the app it belongs to.
        let script = registration
            .active()
            .map(|worker| worker.script_url())
            .unwrap_or_default();
        if script_belongs_to_app(&script, &ours) {
            match registration.unregister() {
                Ok(promise) => {
                    let _ = JsFuture::from(promise).await;
                }
                Err(error) => warn("stale service worker could not be released", &error),
            }
        }
    }
}

/// Whether a worker script at `script` is this app's own worker, registered
/// for more of the origin than this app's directory.
///
/// A wider scope means the script sits at the root of this app's own
/// directory rather than below it: a sibling app's worker is in a sibling
/// directory and does not match. `strip_suffix`, not `trim_end_matches` —
/// the latter strips a *set of characters*, so it would eat a directory named
/// `...e-worker.js` and call it ours.
fn script_belongs_to_app(script: &str, ours: &str) -> bool {
    match web_sys::Url::new(script) {
        Ok(url) => url.href().strip_suffix("service-worker.js") == Some(ours),
        Err(_) => false,
    }
}

/// Report something recoverable. Never a panic, never silent.
fn warn(context: &str, error: &JsValue) {
    web_sys::console::warn_2(&JsValue::from_str(context), error);
}
