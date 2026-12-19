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

use std::cell::Cell;
use std::cell::RefCell;
use std::rc::Rc;

use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::{spawn_local, JsFuture};
use web_sys::{Document, Element, HtmlButtonElement, Storage, Window};

use crate::chess::{Colour, Game, Kind, Move, STORAGE_KEY};

/// The number of squares on a side, said once because the board is built from
/// it twice: the grid template and the cell loop.
const BOARD_SIDE: usize = 8;

/// The button ids, in the order the shell lists them. Said once; the bind and
/// the render both walk it.
const BUTTON_IDS: [&str; 4] = ["new", "undo", "resign", "flip"];

/// The scope this app's worker is registered for.
///
/// Stated rather than inherited, and it is the one string that has to agree
/// with `src/service-worker.js`: the worker resolves its own directory the
/// same way, from `self.location`. See [`announce_offline`] for why this is
/// not optional.
const SCOPE: &str = "./";

// Whether the board is drawn from black's side up. A view preference: it
// lives for the page's life and is not persisted, because the two players
// share one device and can ask again with one tap.
thread_local! {
    static FLIPPED: Cell<bool> = const { Cell::new(false) };
}

/// The app's mutable state: one game, plus the square a player is holding a
/// piece from.
///
/// `Rc<RefCell<_>>` because wasm has no threads and the event handlers below
/// are plain closures, not `'static` Rust threads. The rule that keeps this
/// honest: a handler borrows, mutates, drops the borrow, and then renders.
/// It never renders from inside a borrow.
struct App {
    game: Game,
    selected: Option<u8>,
}

impl App {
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
    /// piece back down.
    ///
    /// `chess::play` refuses anything illegal, so a stale highlight or a
    /// double-tap race cannot corrupt the game; a refused move simply leaves
    /// the selection where it was.
    fn tap(&mut self, square: u8) {
        if self.game.is_over() {
            return;
        }
        let own = self
            .game
            .position()
            .piece_at(square)
            .is_some_and(|piece| piece.colour == self.game.position().turn);
        match self.selected {
            // A second tap on the held square puts the piece back down.
            Some(from) if from == square => self.selected = None,
            // Holding a piece: a legal destination plays; a tap on one of our
            // own pieces picks that one up instead; anything else lets go.
            Some(from) => {
                let mv = self
                    .game
                    .legal_moves()
                    .into_iter()
                    .find(|mv| mv.from == from && mv.to == square);
                if mv.is_some() || !own {
                    self.play_from(from, square);
                } else {
                    self.selected = Some(square);
                }
            }
            // Empty hand: only the side to move can pick a piece up. A tap on
            // the other side's pieces is a tap on the table.
            None if own => self.selected = Some(square),
            None => {}
        }
    }

    /// Play the move `from`->`to` if the rules allow it, promoting with a
    /// queen when a pawn arrives at its last rank.
    ///
    /// The rules offer all four pieces; this page offers the queen, which is
    /// what a casual game wants and the one choice that needs no second
    /// screen on a shared phone.
    fn play_from(&mut self, from: u8, to: u8) {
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

    let state: Rc<RefCell<App>> = Rc::new(RefCell::new(App {
        game: load(&window),
        selected: None,
    }));

    render(&shell, &state);
    bind(&window, &shell, &state);
    // Owned clones, because the spawned future outlives this function.
    let offline: Window = window.clone();
    spawn_local(announce_offline(offline));
    Ok(())
}

/// The elements the app cannot run without, gathered once by id.
struct Shell {
    board: Element,
    status: Element,
    moves: Element,
    buttons: Vec<HtmlButtonElement>,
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
    })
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

/// Read the persisted game, falling back to a fresh one.
///
/// A `localStorage` that throws — Safari in private mode, a browser with site
/// data blocked — is a normal condition, not an error worth failing startup
/// over. The game's own replay handles everything else.
fn load(window: &Window) -> Game {
    window
        .local_storage()
        .ok()
        .flatten()
        .map(|storage| Game::from_stored(read(&storage).as_deref()))
        .unwrap_or_default()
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
    let selected = app.selected;
    let destinations = app.destinations();
    let flipped = FLIPPED.with(Cell::get);
    let last = game.last_move();
    let checked = if game.in_check() {
        let king = crate::chess::Piece::new(turn, Kind::King);
        Some(king)
    } else {
        None
    };

    // The board. The squares are the ones `build_board` made, in order; a
    // flip is a per-square decision, never a reorder of the children.
    let children = shell.board.children();
    for index in 0..(BOARD_SIDE * BOARD_SIDE) {
        let Some(cell) = children
            .item(index as u32)
            .and_then(|node| node.dyn_into::<Element>().ok())
        else {
            continue;
        };
        let square: u8 = if flipped {
            (63 - index) as u8
        } else {
            index as u8
        };
        let piece = game.position().piece_at(square);

        // The glyph is one filled chess set for both sides; the class carries
        // the colour, so the shapes stay identical and the sides stay
        // readable on any square in either scheme.
        let glyph = piece.map_or(String::new(), |p| p.kind.glyph().to_owned());
        cell.set_text_content(Some(&glyph));

        let mut classes = String::from("square");
        classes.push_str(if (index / 8 + index % 8) % 2 == 0 {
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
        let _ = cell.set_attribute("disabled", "");
        if !game.is_over() {
            let _ = cell.remove_attribute("disabled");
        }
    }

    // The status line. `role="status"` on the shell announces every change.
    set_text(&shell.status, &game.status_line());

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

    // The buttons. Undo has nothing to take back on a fresh game, resign has
    // nothing to end once the game is over; a new game and a flip are views
    // and restarts, which stay available either way.
    for (position, button) in shell.buttons.iter().enumerate() {
        let id = BUTTON_IDS.get(position).copied().unwrap_or_default();
        let enabled = match id {
            "undo" => game.can_undo(),
            "resign" => !game.is_over(),
            _ => true,
        };
        button.set_disabled(!enabled);
    }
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

/// Bind the board and the four buttons.
///
/// Handlers mutate the state and then call `render`. That is the whole
/// application loop; there is no framework, no virtual DOM and no diffing.
/// The shell was gathered once and proved complete; its handles are cloned
/// into the closures, which outlive this call.
fn bind(window: &Window, shell: &Shell, state: &Rc<RefCell<App>>) {
    // One listener on the board answers for every square: delegation, rather
    // than 64 closures.
    let tapped: Rc<RefCell<App>> = Rc::clone(state);
    let board: Element = shell.board.clone();
    let listen_board: Element = shell.board.clone();
    let status: Element = shell.status.clone();
    let moves: Element = shell.moves.clone();
    let buttons: Vec<HtmlButtonElement> = shell.buttons.clone();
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
        {
            let mut app = tapped.borrow_mut();
            app.tap(square);
        }
        let drawn = Shell {
            board: board.clone(),
            status: status.clone(),
            moves: moves.clone(),
            buttons: buttons.clone(),
        };
        render(&drawn, &tapped);
        store(&handler_window, &tapped.borrow().game);
    });
    if let Err(error) =
        listen_board.add_event_listener_with_callback("click", closure.as_ref().unchecked_ref())
    {
        warn("could not bind the board", &error);
        return;
    }
    // `forget` is the correct owner here: the closure must outlive `bind` or
    // the listener becomes a dangling function pointer.
    closure.forget();

    // The four buttons, each the same shape: mutate, render, store.
    for (position, button) in shell.buttons.iter().enumerate() {
        let id = BUTTON_IDS.get(position).copied().unwrap_or_default();
        let tapped: Rc<RefCell<App>> = Rc::clone(state);
        let board: Element = shell.board.clone();
        let status: Element = shell.status.clone();
        let moves: Element = shell.moves.clone();
        let buttons: Vec<HtmlButtonElement> = shell.buttons.clone();
        let handler_window: Rc<Window> = Rc::new(window.clone());
        let closure = Closure::<dyn FnMut()>::new(move || {
            {
                let mut app = tapped.borrow_mut();
                match id {
                    "new" => {
                        app.game = Game::new();
                        app.selected = None;
                    }
                    "undo" => app.game.undo(),
                    "resign" => app.game.resign(),
                    _ => {
                        FLIPPED.with(|flipped| flipped.set(!flipped.get()));
                    }
                }
            }
            let drawn = Shell {
                board: board.clone(),
                status: status.clone(),
                moves: moves.clone(),
                buttons: buttons.clone(),
            };
            render(&drawn, &tapped);
            store(&handler_window, &tapped.borrow().game);
        });
        if let Err(error) =
            button.add_event_listener_with_callback("click", closure.as_ref().unchecked_ref())
        {
            warn(&format!("could not bind #{id}"), &error);
            continue;
        }
        closure.forget();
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
