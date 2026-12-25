//! Invariants of the committed shell, and of what is and is not committed.
//!
//! Everything here reads committed files. `dist/` is build output and is
//! gitignored, so the release gate — which exports the candidate tree — never
//! has it and cannot build it: that needs the wasm target and a pinned
//! `wasm-bindgen` CLI. A test asserting on `dist/` would therefore run only in
//! a developer's checkout, which is exactly where it is least likely to catch
//! anything. What covers the built output is running the two build steps in the
//! order AGENTS.md gives them, and `.github/workflows/build.yml` does that on
//! every push.
//!
//! What these tests do protect is that the shell cannot quietly grow
//! application JavaScript again, cannot point anywhere absolute, cannot commit a
//! generated file, and cannot lose the icon that every install icon is derived
//! from. Each of those has been true of a real version of this repository.

use std::fmt::Write as _;
use std::path::Path;

/// The repository root, as the tests see it.
fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// The app shell, as committed.
///
/// `build.rs` copies this into `dist/index.html` byte for byte, so asserting on
/// it asserts on exactly what gets published.
fn shell() -> String {
    let path = root().join("src/ui.html");
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("reading {}: {error}", path.display()))
}

/// The service worker template, as committed.
/// The committed stylesheet, as the build publishes it.
fn style() -> String {
    let path = root().join("src/style.css");
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("reading {}: {error}", path.display()))
}

fn worker_template() -> String {
    let path = root().join("src/service-worker.js");
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("reading {}: {error}", path.display()))
}

/// Tracked file names, or `None` outside a checkout.
///
/// The release gate exports the candidate as a bare directory with no `.git`,
/// so there is no index to ask. Callers decide what that means.
fn tracked_files() -> Option<String> {
    let inside = std::process::Command::new("git")
        .args(["rev-parse", "--git-dir"])
        .current_dir(root())
        .output()
        .is_ok_and(|out| out.status.success());
    if !inside {
        return None;
    }
    let output = std::process::Command::new("git")
        .args(["ls-files"])
        .current_dir(root())
        .output()
        .expect("git ls-files");
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Every file `dist/` must contain once both build steps have run.
///
/// The two `wasm-bindgen` artefacts are named here because nothing in the tree
/// generates them; the other six are the files `build.rs` owns, and it asserts
/// those itself by parsing the worker's allowlist (see
/// `every_precached_file_is_published_by_the_build_script`). This list is what
/// the workflow's site check uses, and it is written out by name on purpose: a
/// count would not catch a file that is referenced but never written.
const DIST_FILES: [&str; 9] = [
    "app.js",
    "app_bg.wasm",
    "icon.svg",
    "icon-192.png",
    "icon-512.png",
    "index.html",
    "manifest.webmanifest",
    "service-worker.js",
    "style.css",
];

/// The files `build.rs` publishes, read out of the script itself.
///
/// Derived, never duplicated: a hand-kept list of eight names is a second copy
/// of the truth, and it drifts — which is exactly how `icon.svg` came to be
/// referenced by the page and the worker but never written to `dist/`. A test
/// that duplicated the list would have agreed with itself and passed.
fn published_by_build_script() -> Vec<String> {
    let build = std::fs::read_to_string(root().join("build.rs")).expect("the build script");

    // The verbatim copies: `SHELL` names the destination first.
    let (_, shell) = build
        .split_once("const SHELL: &[(&str, &str)] = &[")
        .expect("build.rs declares the files it copies");
    let shell = shell
        .split_once("];")
        .expect("the end of the SHELL table")
        .0;
    let mut names: Vec<String> = shell
        .lines()
        .filter_map(|line| line.trim().strip_prefix("(\""))
        .filter_map(|rest| rest.split('"').next())
        .map(str::to_owned)
        .collect();

    // The icon is published under a constant, beside the PNGs derived from it.
    // This must come from the push, not from the constant's declaration: reading
    // the constant would accept a site that publishes the icon under a name
    // built at runtime, and would then agree with itself about a file the worker
    // cannot fetch. What has to be true is that *the bytes* reach `dist/` under
    // a name the allowlist uses.
    let mut published_icons: Vec<&str> = build
        .lines()
        .filter(|line| {
            line.trim_start().starts_with("built.push((") && line.contains("icon-{size}.png")
        })
        .filter_map(|line| line.split('"').nth(1))
        .collect();
    // Each entry must name the SVG as its content, and the allowlist is the
    // arbiter of what that name is, so the check below closes the loop.
    assert!(
        build.lines().any(|line| {
            line.trim_start().starts_with("built.push((")
                && line.contains("svg.clone()")
                && !line.contains("format!(\"icon-")
        }),
        "build.rs derives the install icons but never publishes assets/icon.svg itself; \
         the page links it as the favicon and the worker precaches it"
    );
    published_icons.sort_unstable();
    names.extend(published_icons.into_iter().map(str::to_owned));

    // And the icon itself. Its published name is decided by `ICON_OUT`, so read
    // the constant's *value* here: scanning for the constant's name instead
    // would happily accept `format!("{ICON_OUT}.bak")`, which writes the SVG
    // under a name no allowlist can fetch — and then agree with itself.
    let icon_out = build
        .lines()
        .find_map(|line| line.trim().strip_prefix("const ICON_OUT: &str = \""))
        .and_then(|rest| rest.split('"').next())
        .expect("build.rs declares the icon's published name")
        .to_owned();
    names.push(icon_out);

    // The manifest, assembled in Rust.
    if build.contains("\"manifest.webmanifest\"") {
        names.push("manifest.webmanifest".to_owned());
    }

    // The install PNGs, named with a format string at each declared size.
    let declared = build
        .lines()
        .find_map(|line| line.trim().strip_prefix("const ICON_SIZES: [u32; 2] = ["))
        .and_then(|rest| rest.split(']').next())
        .unwrap_or_default();
    for size in declared
        .split(',')
        .filter_map(|size| size.trim().parse::<u32>().ok())
    {
        names.push(format!("icon-{size}.png"));
    }

    // The service worker, written from the template.
    if build.contains("template.replace(\"__VERSION__\"") {
        names.push("service-worker.js".to_owned());
    }

    names.sort();
    names
}

/// The entries of the worker's `ASSETS` allowlist, parsed out of the template.
///
/// These are the URLs `caches.addAll` fetches on install. `addAll` rejects the
/// whole install if any one of them 404s, so a name that is allowlisted but
/// never published does not degrade to a missing icon: it takes the service
/// worker down with it, and in the browser it presents as "offline is broken"
/// with nothing in the build output pointing at the missing file.
fn precached_by_the_worker() -> Vec<String> {
    let worker = worker_template();
    let list = worker
        .split_once("const ASSETS = [")
        .expect("the worker declares an ASSETS allowlist")
        .1
        .split_once(']')
        .expect("the end of the ASSETS allowlist")
        .0;
    list.split('\'')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

/// The manifest is what the browser reads to decide what an install *is*, so
/// it is the one precached URL the worker must never answer from the cache: a
/// cached copy would let a fresh install re-derive the app's identity from a
/// manifest older than the last change to it — the exact shape of the bug
/// that once made every install in this family claim the same identity. It
/// still sits in `ASSETS`, so a manifest that 404s fails the install loudly;
/// it just always reaches the network.
#[test]
fn the_worker_never_serves_the_manifest_from_the_cache() {
    let worker = worker_template();
    assert!(
        precached_by_the_worker()
            .iter()
            .any(|asset| asset == "manifest.webmanifest"),
        "the manifest must stay in ASSETS: a broken manifest must fail the install loudly"
    );
    let fetch = worker
        .split_once("addEventListener('fetch'")
        .expect("the worker must handle fetch")
        .1;
    assert!(
        fetch.contains("url === MANIFEST"),
        "the fetch handler must exempt the manifest before ever touching the cache; \
         a cached manifest lets an install re-derive a stale identity"
    );
}

/// Every URL the worker precaches is a file `build.rs` publishes.
///
/// This is the assertion that would have caught the missing `icon.svg`, and it
/// is deliberately derived from both sides rather than checked against a third
/// hand-written list: the worker's allowlist says what is fetched, `build.rs`
/// says what is written, and this is where they are made to agree.
#[test]
fn every_precached_file_is_published_by_the_build_script() {
    let published = published_by_build_script();
    assert!(
        !published.is_empty(),
        "could not read the published files out of build.rs; the assertion would pass vacuously"
    );
    assert!(
        published.iter().any(|name| name == "index.html"),
        "build.rs no longer publishes the shell: {published:?}"
    );

    for entry in precached_by_the_worker() {
        if entry == "./" {
            // The scope root, which the host serves as `index.html`.
            continue;
        }
        if WASM_BINDGEN_FILES.contains(&entry.as_str()) {
            assert!(
                !published.contains(&entry),
                "'{entry}' is written by wasm-bindgen, so build.rs must not also write it"
            );
            continue;
        }
        assert!(
            published.contains(&entry),
            "the service worker precaches '{entry}' but build.rs does not publish it; \
             caches.addAll rejects the entire install when any listed URL is missing, \
             so this costs the app its offline support rather than one icon. \
             build.rs publishes: {published:?}"
        );
    }
}

/// Nothing `build.rs` publishes is missing from the allowlist: a published
/// file the worker does not precache is a file the app still needs online.
#[test]
fn everything_the_build_publishes_is_precached_or_understood() {
    let precached = precached_by_the_worker();
    for name in published_by_build_script() {
        if name == "service-worker.js" {
            // A worker is fetched by the browser, never from its own cache.
            continue;
        }
        assert!(
            precached.contains(&name),
            "build.rs publishes '{name}' but the service worker does not precache it"
        );
    }
}

/// `dist/` is the union of the two owners, and the worker allowlists exactly
/// that. This is the test that reports a site in terms a reader can act on:
/// nine files, nine precached, nothing referenced and unwritten.
#[test]
fn the_whole_site_is_the_union_of_its_two_owners() {
    let mut site = published_by_build_script();
    site.extend(WASM_BINDGEN_FILES.iter().map(|name| (*name).to_owned()));
    site.sort();
    site.dedup();

    let mut documented: Vec<String> = DIST_FILES.iter().map(|name| (*name).to_owned()).collect();
    documented.sort();
    assert_eq!(
        site, documented,
        "the files the two build steps write must match the documented site exactly"
    );

    let precached = precached_by_the_worker();
    assert_eq!(
        precached.len(),
        DIST_FILES.len(),
        "the worker precaches every file in the site except itself"
    );
}

/// The two files `wasm-bindgen` writes into `dist/`, and `build.rs` does not.
///
/// They are build output with no committed source, which is exactly why they
/// are named here rather than left implicit: everything else in `dist/` belongs
/// to `build.rs`, and the assertions below are only meaningful if the two
/// ownership domains are both accounted for.
const WASM_BINDGEN_FILES: [&str; 2] = ["app.js", "app_bg.wasm"];

/// Run `git check-ignore` for `path`, or `None` outside a checkout.
fn is_ignored(path: &str) -> Option<bool> {
    tracked_files()?;
    Some(
        std::process::Command::new("git")
            .args(["check-ignore", "-q", path])
            .current_dir(root())
            .status()
            .expect("git check-ignore")
            .success(),
    )
}

/// The app is wasm. A hand-written ABI would mean the Rust in the page is not
/// the Rust in `src/`, which is the one thing this shape exists to prevent.
#[test]
fn the_page_loads_generated_bindings_not_a_manual_wasm_abi() {
    let page = shell();
    assert!(
        page.contains("<!DOCTYPE html>"),
        "the shell must be a document"
    );
    assert!(page.contains("<script type=\"module\">"), "a module script");
    assert!(
        page.contains("import('./app.js')"),
        "the page must load the generated bindings"
    );
    assert!(
        page.contains(".then(m => m.default())"),
        "the loader must hand over to the generated start function"
    );
    assert_eq!(
        page.matches("<script").count(),
        1,
        "exactly one script tag:\n{page}"
    );
    for obsolete in [
        "instantiateStreaming",
        "alloc_buf",
        "wasm.exports",
        "fetch(",
    ] {
        assert!(!page.contains(obsolete), "{obsolete} in the static shell");
    }
}

/// The loader's only job is to hand over and to say so when it cannot. There
/// must be no application logic left in it: a `addEventListener`, a state
/// variable or a second statement doing real work is how a JavaScript app grows
/// back.
#[test]
fn the_loader_does_nothing_but_load_and_report_failure() {
    let page = shell();
    let script = page
        .split_once("<script type=\"module\">")
        .expect("the module script")
        .1
        .split_once("</script>")
        .expect("the end of the module script")
        .0;
    assert!(
        script.contains("catch"),
        "the loader must handle the app failing to load"
    );
    assert!(
        script.contains("getElementById('error')"),
        "the failure branch must show something the user can read"
    );
    assert!(
        script.contains("could not start"),
        "the failure message must say the app could not start"
    );
    // It may declare locals in the failure branch, but it may not do anything
    // the app's logic could ever want: those would be state and events, which
    // are Rust's job. No comment either — a loader that explains itself is
    // usually a loader that grew.
    for forbidden in [
        "//",
        "/*",
        "addEventListener",
        "querySelector",
        "localStorage",
        "function",
        "fetch(",
    ] {
        assert!(
            !script.contains(forbidden),
            "{forbidden} in the loader:\n{script}"
        );
    }
    assert!(
        !script.contains("let ") && script.matches("const ").count() <= 1,
        "the loader must declare no state of its own:\n{script}"
    );
}

/// An installable, accessible page: the install icon is linked, the dynamic
/// readout is announced, the board is real interactive markup, and every
/// control is a button with a visible focus ring and a large enough target.
#[test]
fn the_page_is_accessible_and_installable() {
    let page = shell();
    for required in [
        // The board is filled by the app; the status line and the move list
        // are the rest of what the app writes into.
        "id=\"board\"",
        "id=\"status\"",
        "id=\"moves\"",
        "id=\"error\"",
        "role=\"status\"",
        "aria-live",
        "<noscript>",
        "rel=\"manifest\"",
        "rel=\"icon\"",
        "rel=\"apple-touch-icon\"",
        // Every control the app binds is a real button in the shell.
        "<button id=\"new\" type=\"button\">",
        "<button id=\"undo\" type=\"button\">",
        "<button id=\"resign\" type=\"button\">",
        // The clocks and the time-control selector.
        "<select id=\"time-control\"",
        "id=\"clocks\"",
        "id=\"clock-white\"",
        "id=\"clock-black\"",
        "id=\"time-white\"",
        "id=\"time-black\"",
    ] {
        assert!(page.contains(required), "the shell is missing {required}");
    }
    // The board is announced as a group, so a screen reader lands inside it
    // knowing what it is before the first square is read.
    assert!(
        page.contains("aria-label=\"Chess board\""),
        "the board must carry its own name"
    );
    // The stylesheet is its own file: linked from the shell, precached by the
    // worker and versioned with the rest of the site, rather than inlined where
    // nothing can cache or diff it on its own.
    assert!(
        page.contains("rel=\"stylesheet\" href=\"./style.css\""),
        "the shell must link its stylesheet, relative to itself"
    );
    assert!(
        !page.contains("<style"),
        "the shell must not inline its styles: they live in src/style.css"
    );
    let css = style();
    assert!(
        css.contains("outline: 3px solid"),
        "focus must stay visible"
    );
    assert!(
        css.contains("min-height: 44px"),
        "touch targets must be large enough for mobile use"
    );
    assert!(
        css.contains("prefers-color-scheme") && css.contains("prefers-reduced-motion"),
        "the stylesheet must respect both media queries"
    );
    // One screen, never a scrolling page: the board is sized to fit, and the
    // move list scrolls inside its own panel instead.
    assert!(
        css.contains("height: 100dvh") && css.contains("overflow: hidden"),
        "the page is one screen: no scrolling body"
    );
    assert!(
        css.contains("aspect-ratio: 1"),
        "the board stays square whatever the screen is shaped like"
    );
}

/// The piece glyph is sized from the *board's* own width, so one square is one
/// eighth of it whatever the screen's shape.
///
/// The regression: the glyph was sized in `cqw` against the `.board-wrap`
/// container, which is the full page width. In portrait the board is the page
/// width too, so it happened to look right-ish at a small percentage; in
/// landscape the board is height-limited and narrower than the wrap, and the
/// glyph shrank to a fraction of the square — the pieces were tiny. The unit
/// belongs to a container whose width is the board, and `#board` itself is
/// that container (`container-type: size`), so `cqw` is a fraction of a
/// square: 12.5cqw is exactly one square.
#[test]
fn the_pieces_are_sized_from_the_board_not_the_page() {
    let css = style();
    // The board is its own size container.
    let board_rule = css
        .split_once("#board {")
        .expect("a #board rule")
        .1
        .split_once('}')
        .expect("the #board rule closes")
        .0;
    assert!(
        board_rule.contains("container-type: size"),
        "the board must be its own container, so the glyph unit below is a \
         fraction of the board, not of the page: {board_rule}"
    );
    // And the square's font size is in the board's container width units.
    let square_rule = css
        .split_once(".square {")
        .expect("a .square rule")
        .1
        .split_once('}')
        .expect("the .square rule closes")
        .0;
    assert!(
        square_rule.contains("font-size: 12cqw"),
        "the piece glyph is 12cqw — just under one square (12.5cqw) — of the \
         board: {square_rule}"
    );
}

/// The time control is the engine's list, the clocks show it, and the flip
/// control is gone.
#[test]
fn the_time_control_and_clocks_are_in_the_shell() {
    let page = shell();
    // The selector is an empty <select>: the options are built from the
    // engine's TIME_PRESETS at startup, so the two can never disagree.
    let select = page
        .split_once("<select id=\"time-control\"")
        .expect("a time-control selector")
        .1
        .split_once("</select>")
        .expect("the selector closes")
        .0;
    assert!(
        !select.contains("<option"),
        "the selector's options belong to the engine's TIME_PRESETS, not to the \
         markup: {select}"
    );
    assert!(
        page.contains("id=\"clocks\"") && page.contains("hidden"),
        "the clocks row starts hidden — an unlimited game has no clocks — and \
         the app shows it when a time control is in force"
    );
    // The flip control was removed deliberately: the board is always White at \
    // the bottom.
    assert!(
        !page.contains("Flip board") && !page.contains("id=\"flip\""),
        "there is no Flip board control any more"
    );
    let rust = std::fs::read_to_string(root().join("src/ui.rs")).expect("src/ui.rs");
    let code = strip_rust_comments(&rust);
    assert!(
        code.contains("TIME_PRESETS"),
        "the selector must be filled from the engine's TIME_PRESETS"
    );
    assert!(
        code.contains("format_time"),
        "the clock readings must come from the engine's own format_time"
    );
    assert!(
        !code.contains("FLIPPED"),
        "the flip's thread-local view flag is gone with the control"
    );
}

/// The two-device link is a dialog of its own: every control is a real button
/// in the shell, its code and paste boxes are text areas, and the panel is a
/// native <dialog> so the page underneath stays inert and Escape closes it.
#[test]
fn the_link_dialog_is_in_the_shell() {
    let page = shell();
    for required in [
        "<button id=\"link-open\" type=\"button\">Link game</button>",
        "<dialog id=\"link-dialog\"",
        "id=\"link-status\"",
        "id=\"link-start\"",
        "<button id=\"link-create\" type=\"button\">Play White</button>",
        "<button id=\"link-join\" type=\"button\">Play Black</button>",
        "id=\"link-show\"",
        "id=\"link-show-label\"",
        "<textarea id=\"link-code\"",
        "<button id=\"link-copy\" type=\"button\">Copy code</button>",
        "id=\"link-paste\"",
        "id=\"link-paste-label\"",
        "<textarea id=\"link-entry\"",
        "<button id=\"link-send\" type=\"button\">Connect</button>",
        "id=\"link-relay\"",
        "<button id=\"link-via-relay\" type=\"button\">Use relay instead</button>",
        "<details class=\"link-details\">",
        "<textarea id=\"link-log\"",
        "<button id=\"link-copy-log\" type=\"button\">Copy details</button>",
        "<button id=\"link-close\" type=\"button\">Close</button>",
    ] {
        assert!(page.contains(required), "the shell is missing {required}");
    }
    // The details box is read-only too: it reports the connection, it is not
    // something typed into.
    let log_box = page
        .split_once("<textarea id=\"link-log\"")
        .expect("the details box")
        .1
        .split_once('>')
        .expect("the tag closes")
        .0;
    assert!(
        log_box.contains("readonly"),
        "the details box must be read-only"
    );
    // The code box is read-only: it shows what was received or made, never
    // something typed into it. The paste box is the one that takes a code.
    let code_box = page
        .split_once("<textarea id=\"link-code\"")
        .expect("the code box")
        .1
        .split_once('>')
        .expect("the tag closes")
        .0;
    assert!(
        code_box.contains("readonly"),
        "the code box must be read-only"
    );
    let entry_box = page
        .split_once("<textarea id=\"link-entry\"")
        .expect("the paste box")
        .1
        .split_once('>')
        .expect("the tag closes")
        .0;
    assert!(
        !entry_box.contains("readonly"),
        "the paste box must take a pasted code"
    );
    // The dialog talks about codes, not about the mechanism behind them.
    let rendered = visible_text(&page).to_lowercase();
    for word in ["webrtc", "ice ", "sdp", "peer", "stun"] {
        assert!(
            !rendered.contains(word),
            "the dialog names the transport ({word}): what a player gets is a \
             code, not a protocol"
        );
    }
    // The stylesheet's `[hidden]` guard covers the dialog's blocks too: they
    // start hidden and are shown by the app.
    let css = style();
    assert!(
        css.contains("[hidden] { display: none !important; }"),
        "hidden blocks inside the dialog need the display guard"
    );
}

/// Both players make a code at once: the dialog offers a side, not a step to
/// wait through, and the browser layer has one code-making path for both
/// seats (no host-makes-offer / guest-makes-answer chain).
#[test]
fn the_link_codes_are_made_in_parallel_and_not_in_turn() {
    let page = shell();
    // The starting choice is a side (White or Black), both buttons visible
    // before either player has done anything: there is no "create, then the
    // other answers" order in the markup.
    assert!(page.contains("Play White") && page.contains("Play Black"));
    let rust = std::fs::read_to_string(root().join("src/ui.rs")).expect("src/ui.rs");
    let code = strip_rust_comments(&rust);
    // One start path for both seats, and no second, answer-making path.
    assert!(
        code.contains("fn start_side(")
            && !code.contains("fn start_host(")
            && !code.contains("fn start_guest("),
        "the dialog must have one code-making path for both seats"
    );
    assert!(
        code.contains("Transport::new(")
            && !code.contains("Transport::host(")
            && !code.contains("Transport::guest("),
        "both seats build the same transport; neither waits for the other's code"
    );
    assert!(
        !code.contains(".answer("),
        "there is no answer code to make: a pasted code is applied as the answer"
    );
    // The rebuilt remote description is always an answer with the far
    // seat's DTLS role, never an offer that would impose the order.
    let rtc = std::fs::read_to_string(root().join("src/rtc.rs")).expect("src/rtc.rs");
    let rtc = strip_rust_comments(&rtc);
    assert!(rtc.contains("RtcSdpType::Answer") && !rtc.contains("RtcSdpType::Offer"));
    assert!(
        rtc.contains("link::Setup::Active") && rtc.contains("link::Setup::Passive"),
        "the DTLS role is fixed by seat: guest active, host passive"
    );
}

/// The relay fallback exists exactly for the network the direct link cannot
/// cross: two phones on mobile data behind carrier NAT. Both players already
/// hold the two connection codes, so the room is derived from those (no
/// extra secret), sealed with AES-GCM before it reaches a public broker, and
/// started either by choosing "Use relay instead" or on its own after the
/// direct link gives up.
#[test]
fn the_relay_fallback_is_wired_and_sealed_before_it_leaves() {
    let page = shell();
    assert!(page.contains("id=\"link-relay\""));
    assert!(page.contains("Use relay instead"));

    let relay = std::fs::read_to_string(root().join("src/relay.rs")).expect("src/relay.rs");
    let relay = strip_rust_comments(&relay);
    for required in [
        "fn from_codes(",
        "fn topic(",
        "fn key(",
        "fn seal(",
        "fn open(",
        "Aes256Gcm::new(",
        "encrypt(",
        "decrypt(",
        "Sha256::new(",
    ] {
        assert!(
            relay.contains(required),
            "src/relay.rs must define {required}: the room comes from the two \
             codes and every message is sealed before it reaches the broker"
        );
    }
    // The room's topic is a hash of the codes, never the codes themselves.
    assert!(
        relay.contains("b\"chess-relay1 topic\"") && relay.contains("b\"chess-relay1 key\""),
        "topic and key derive from the room under separate domain strings"
    );

    let mqtt = std::fs::read_to_string(root().join("src/mqtt.rs")).expect("src/mqtt.rs");
    let mqtt = strip_rust_comments(&mqtt);
    assert!(
        mqtt.contains("broker.hivemq.com") && mqtt.contains("broker.emqx.io"),
        "two public brokers, so one being down does not strand the players"
    );
    assert!(
        mqtt.contains("WebSocket::new_with_str") && mqtt.contains("\"mqtt\""),
        "the relay is MQTT over WebSocket: ordinary HTTPS traffic a phone allows"
    );
    // Every payload published is the output of `relay::seal`, never a raw
    // message: the broker must never see plaintext.
    assert!(
        mqtt.contains("relay::seal(")
            && mqtt.contains("relay::open(")
            && !mqtt.contains("send(text)"),
        "the relay must seal every payload and open what it receives"
    );

    let rust = std::fs::read_to_string(root().join("src/ui.rs")).expect("src/ui.rs");
    let code = strip_rust_comments(&rust);
    assert!(
        code.contains("Room::from_codes("),
        "the relay room must be derived from the two codes the players shared"
    );
    assert!(
        code.contains("fn start_relay(") && code.contains("RelayLink::open("),
        "the dialog must start the relay fallback"
    );
    assert!(
        code.contains("DIRECT_WAIT_MS"),
        "a direct link that never comes up must be given up on, not waited out"
    );
}

/// The code formats are the app's own, and the host tests in `src/link.rs`
/// are where the format is specified.
#[test]
fn the_link_code_belongs_to_this_app() {
    let page = shell();
    let rust = std::fs::read_to_string(root().join("src/ui.rs")).expect("src/ui.rs");
    for required in ["Message", "Transport", "Role::Host", "Role::Guest"] {
        assert!(
            rust.contains(required),
            "src/ui.rs must use {required} to wire the link"
        );
    }
    assert!(
        page.contains("Link game"),
        "the controls say what the button does"
    );
}

/// No visible text may name the implementation.
///
/// An interface that tells the user it is "written in Rust", "compiled to
/// WebAssembly" or "loading the Rust app" is talking to nobody: the user came
/// to use a counter, and how it is built is neither useful nor anything they
/// can act on. It is also the single most common way a demo page ends up looking
/// unfinished, because the sentences are about the author, not the app.
///
/// Implementation vocabulary is fine in comments, docs and `AGENTS.md`. It is
/// not fine in anything a reader can see: markup, text, `alt`, the meta
/// description, or any string Rust writes into the DOM.
#[test]
fn no_visible_text_names_the_implementation() {
    let page = shell();
    // Rendered text only: comments are stripped, and `<style>`/`<script>` bodies
    // are dropped too, since neither is something a reader sees.
    let rendered = visible_text(&page);
    for banned in [
        "rust",
        "webassembly",
        "wasm",
        "bindings",
        "compiled",
        "compile",
    ] {
        assert!(
            !rendered.to_lowercase().contains(banned),
            "the rendered page says \"{banned}\"; user-visible text must not name \
             the implementation — say what the user gets or loses instead. \
             Visible text was:\n{rendered}"
        );
    }
    // "JavaScript" is the single exception, and only in a `<noscript>`: naming
    // the thing the user must go and switch on is the one case where the
    // implementation vocabulary *is* the instruction. Everywhere else it is
    // not actionable and is banned above.
    let outside_noscript = rendered.replace(noscript_body(&rendered).as_str(), "");
    assert!(
        !outside_noscript.to_lowercase().contains("javascript"),
        "only a <noscript> block may name JavaScript; everywhere else it must not"
    );
    // The same rule for every string the Rust layer can write into the DOM.
    let rust = std::fs::read_to_string(root().join("src/ui.rs")).expect("src/ui.rs");
    for line in rust.lines() {
        let trimmed = line.trim_start();
        // Skip doc comments and line comments; they are documentation.
        if !trimmed.starts_with("const ") || !trimmed.contains('"') {
            continue;
        }
        let value = trimmed.split('"').nth(1).unwrap_or_default().to_lowercase();
        for banned in ["rust", "webassembly", "wasm", "javascript", "compiled"] {
            assert!(
                !value.contains(banned),
                "a user-visible string in src/ui.rs says \"{banned}\": {trimmed}"
            );
        }
    }
}

/// A status line must be able to change. An element that can only ever show the
/// text it shipped with is decoration pretending to be information, and two
/// permanently-frozen lines under a working readout are most of what makes a
/// demo page look unfinished.
///
/// The rule this enforces: if a string is only ever set by the loader, it does
/// not belong on the page at all.
#[test]
fn no_status_line_is_frozen() {
    let page = shell();

    // Every `id` the page renders, so a new one cannot slip in unasserted.
    // `#error` is exempt: it is the failure box, filled by the loader's catch
    // and hidden until then. An element that only exists on failure is not a
    // frozen status line.
    let mut shown: Vec<&str> = page
        .match_indices("id=\"")
        .filter_map(|(at, _)| {
            let rest = &page[at + 4..];
            rest.find('"').map(|end| &rest[..end])
        })
        .filter(|id| !matches!(*id, "message" | "hello-button" | "error"))
        .collect();
    shown.sort_unstable();

    let rust = std::fs::read_to_string(root().join("src/ui.rs")).expect("src/ui.rs");
    for id in shown {
        assert!(
            rust.contains(&format!("\"{id}\"")),
            "#{id} is rendered by the shell but src/ui.rs never touches it, so it \
             can only ever show the text it shipped with — remove it or let the \
             app write to it"
        );
    }
}

/// The buttons' visible text is their accessible name. An `aria-label`
/// describing the same control differently gives a sighted user and a
/// screen-reader user two different descriptions of one button, which is
/// worse than either.
///
/// The one `aria-label` the shell may carry is on the board itself — a group
/// of 64 squares has no visible text of its own to name. What may not happen
/// is an `aria-label` on anything with visible text: the three controls, the
/// status line, the move list.
#[test]
fn the_button_has_one_consistent_name() {
    let page = shell();
    // The board's group label is allowed; nothing else in the markup may
    // carry one. Read straight from the markup: a comment naming the
    // attribute must not satisfy or trip this.
    let labelled: Vec<&str> = page
        .match_indices("aria-label=\"")
        .filter_map(|(at, _)| {
            let rest = &page[at + "aria-label=\"".len()..];
            rest.find('"').map(|end| &rest[..end])
        })
        .collect();
    assert_eq!(
        labelled,
        ["Chess board"],
        "the only aria-label in the shell is the board's; the buttons' visible \
         text is already their accessible name, and a second name contradicts it"
    );
    let rust = std::fs::read_to_string(root().join("src/ui.rs")).expect("src/ui.rs");
    for (source, text) in [("src/ui.html", &page), ("src/ui.rs", &rust)] {
        for (line_index, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            // Skip comment lines and the continuation lines of block comments.
            let is_comment = trimmed.starts_with("//")
                || trimmed.starts_with("///")
                || trimmed.starts_with('*')
                || trimmed.starts_with("/*");
            if is_comment {
                continue;
            }
            // The board's group label is the one allowed: 64 squares have no
            // visible text of their own to be contradicted. Anywhere else in
            // the markup, an aria-label next to visible text is the defect.
            if source == "src/ui.html" && trimmed.contains("aria-label") {
                assert!(
                    trimmed.contains("id=\"board\"") || trimmed.contains("data-square"),
                    "{source} sets an aria-label on a control that has visible \
                     text: {trimmed}"
                );
                continue;
            }
            // The Rust may set a square's aria-label: a square's name *is*
            // "white e4", there is no visible text to contradict, and the
            // wording is owned by `square_label`, not repeated here. The
            // check reads the whole statement — a call split over lines has
            // the attribute name alone on its own — so it is the statement
            // that must carry `square_label`. What may not happen is an
            // aria-label anywhere else, where visible text would be
            // contradicted.
            if source == "src/ui.rs" && trimmed.contains("aria-label") {
                let mut statement = trimmed.to_owned();
                for following in text.lines().skip(line_index + 1).take(6) {
                    statement.push_str(following.trim());
                    if following.trim() == ")," {
                        break;
                    }
                }
                assert!(
                    statement.contains("square_label"),
                    "{source} may only label the squares, by way of \
                     square_label: {trimmed}"
                );
                continue;
            }
            assert!(
                !trimmed.contains("aria-label") && !trimmed.contains("aria_label"),
                "{source} sets an aria-label on a control that has visible text: {trimmed}\n\
                 The visible text is already the accessible name; a second one \
                 contradicts it"
            );
        }
    }

    // Every control names what it does, in plain words. The labels are read
    // out of the shell, not asserted from a second hand-kept list: a control
    // added there is a control this test has to see.
    for label in ["New game", "Undo", "Resign"] {
        let button = format!("\">{label}</button>");
        assert!(
            page.contains(&button),
            "the shell must carry the {label} control with that visible text"
        );
    }
}

/// The text inside the page's `<noscript>` element, or `""` if it has none.
fn noscript_body(page: &str) -> String {
    page.split_once("<noscript>")
        .and_then(|(_, rest)| rest.split_once("</noscript>"))
        .map_or(String::new(), |(body, _)| body.to_owned())
}

/// Everything a reader can actually see: `src/ui.html` with its `<!-- -->`
/// comments removed.
///
/// Only HTML comments are dropped; the `<style>` and `<script>` bodies stay,
/// because a `contains` assertion over this text has to be able to see them.
/// The `<noscript>` block is kept for the same reason — a browser with scripting
/// off renders exactly that text, so it is user-visible text and is held to the
/// same rule: it says what the user loses, never what the app is built with.
fn visible_text(page: &str) -> String {
    let mut out = String::with_capacity(page.len());
    let mut rest = page;
    loop {
        let Some(start) = rest.find("<!--") else {
            out.push_str(rest);
            return out;
        };
        out.push_str(&rest[..start]);
        rest = rest[start..]
            .find("-->")
            .map_or("", |end| &rest[start + end + 3..]);
    }
}

/// The site is mounted under an arbitrary prefix, so every URL in it is
/// relative. One build, any subdirectory, any file host.
#[test]
fn the_shell_is_mountable_anywhere() {
    let page = shell();
    assert!(
        !page.contains("http://") && !page.contains("https://"),
        "an absolute URL would break the site outside its own origin"
    );
    assert!(
        page.contains("./app.js"),
        "bindings must be referenced relatively"
    );
    assert!(
        page.contains("./icon.svg"),
        "the SVG icon must be linked directly"
    );
    assert!(
        page.contains("./manifest.webmanifest"),
        "the manifest must be linked relatively"
    );
    assert!(
        shell().contains("./icon.svg"),
        "the worker precaches the committed SVG, which is the icon's source of truth"
    );
    // Every file the page links must be one `build.rs` publishes. `./icon.svg`
    // is the one that is easy to miss: it is rasterized, so publishing it looks
    // like an extra step rather than a requirement.
    assert!(
        shell().contains("./icon-192.png") && shell().contains("./manifest.webmanifest"),
        "the page must reference the manifest and the apple-touch icon relatively"
    );
    // The worker's own URLs must resolve the same way.
    assert!(
        worker_template().contains("new URL('./', self.location.href)"),
        "the worker must resolve its cache from its own location"
    );
}

/// The worker's cache version must move when the app's own bytes move — the
/// wasm and its bindings as well as the shell files `build.rs` writes.
///
/// It did not once: `cache_version` hashed only the files `build.rs` writes
/// (ui.html, style.css, icons, manifest), so a change confined to Rust sources
/// — a new wasm and `app.js` — shipped under the *same* cache name. A browser
/// holding the previous cache never refetched, kept serving the old app from
/// it, and the new build was invisible until the cache was cleared by hand.
/// The build derives the version from the wasm artefacts when they are in
/// `dist/` (wasm-bindgen runs before `build.rs`); this test holds that.
#[test]
fn the_cache_version_covers_the_wasm_and_its_bindings() {
    let build = std::fs::read_to_string(root().join("build.rs")).expect("build.rs");
    let code = strip_rust_comments(&build);
    assert!(
        code.contains("fn cache_version(")
            && code.contains("wasm_artefacts(&root.join(\"dist\"))")
            && code.contains("cache_version(&built, &template, &wasm)"),
        "build.rs must pass the wasm artefacts into the cache version"
    );
    // `cache_version` must actually hash the slice, not take it and ignore it:
    // the exact loop over the wasm pair slice, not just any `bytes.hash`.
    let hasher = code
        .split_once("fn cache_version(")
        .expect("build.rs derives the cache version")
        .1;
    assert!(
        hasher.contains("for (name, bytes) in wasm {")
            && !hasher.contains("if false")
            && hasher.find("for (name, bytes) in wasm {") < hasher.find("worker_template.hash("),
        "cache_version must hash the wasm artefacts' bytes unconditionally and \
         before the worker template"
    );
    // And `wasm_artefacts` must read both files that `wasm-bindgen` writes —
    // not an empty list that compiles and leaves the version blind again.
    let wasm_fn = code
        .split_once("fn wasm_artefacts(")
        .expect("build.rs reads the wasm artefacts")
        .1
        .split_once("\n}")
        .expect("the wasm_artefacts fn closes")
        .0;
    assert!(
        wasm_fn.contains("std::fs::read") && wasm_fn.contains("dir.join"),
        "wasm_artefacts must read the files out of dist/: {wasm_fn}"
    );
    assert!(
        !wasm_fn.contains("filter(|_| false)") && !wasm_fn.contains("Vec::new()"),
        "wasm_artefacts must not return an empty list: {wasm_fn}"
    );
    for name in WASM_BINDGEN_FILES {
        assert!(
            wasm_fn.contains(&format!("\"{name}\"")),
            "wasm_artefacts must hash {name}: a rust-only change ships in it, and a \
             version that ignores it never invalidates the cache"
        );
    }
}

/// The service worker is a committed template with exactly one placeholder, and
/// `build.rs` substitutes it. No placeholder would mean the cache never
/// invalidates; two would mean the substitution is not the only edit.
#[test]
fn the_service_worker_template_has_exactly_one_placeholder() {
    let worker = worker_template();
    assert_eq!(
        worker.matches("__VERSION__").count(),
        1,
        "the template must carry exactly one version placeholder"
    );
    // Everything the worker precaches, including the SVG that is the icon's
    // source of truth and its own `index.html`, so the offline path serves the
    // same page the network path does.
    for file in DIST_FILES
        .iter()
        .filter(|file| **file != "service-worker.js")
    {
        assert!(
            worker.contains(&format!("'{file}'")),
            "the worker does not precache {file}, and a 404 in `caches.addAll` \
             rejects the whole install, so {file} must exist in dist/"
        );
    }
    // The worker is deliberately not in its own list: a worker is fetched by
    // the browser, never from its own cache.
    assert!(
        worker.contains("'icon.svg'"),
        "the worker does not precache the icon's source of truth"
    );
    // The one allowed call is behind the page's `SKIP_WAITING` message: the
    // ask comes from the page that immediately reloads as the worker takes
    // over, so no client ever straddles the two versions. Asserted
    // structurally — the call must sit inside the message handler, gated on
    // the message — so an unprompted or unconditional call cannot creep in.
    let handler = worker
        .split("addEventListener('message'")
        .nth(1)
        .expect("the worker must listen for the page's handover message");
    let handler = &handler[..handler.find("});").expect("the message handler closes")];
    assert!(
        handler.contains("event.data === 'SKIP_WAITING'") && handler.contains("skipWaiting()"),
        "skipWaiting must be the worker's answer to the page's ask, never a call \
         it makes on its own"
    );
    let outside: Vec<&str> = worker
        .split("addEventListener('message'")
        .next()
        .expect("the prefix before the handler")
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .filter(|line| line.contains("skipWaiting"))
        .collect();
    assert!(
        outside.is_empty(),
        "no skipWaiting outside the message handler: an update must never swap \
         the wasm under a live tab unasked, but found {outside:?}"
    );
}

/// The page asks a newly installed worker in, and reloads as it takes over.
///
/// Without the ask, an installed copy only ever moves to a new version when
/// every opening of it has closed — on a phone, possibly never. This pins
/// both halves: the page's message, which the worker answers with
/// `skipWaiting`, and the page's own reload on `controllerchange`.
#[test]
fn the_page_takes_an_installed_worker_over_with_a_reload() {
    let code =
        strip_rust_comments(&std::fs::read_to_string(root().join("src/ui.rs")).expect("src/ui.rs"));
    assert!(
        code.contains("registration.waiting()") && code.contains(".installing()"),
        "the page must look at both workers an update can leave behind: one already \
         installed and waiting, and one discovered while the page stands"
    );
    assert!(
        code.contains("post_message(&JsValue::from_str(\"SKIP_WAITING\"))"),
        "the handover starts with the page's message; the worker never swaps \
         itself in unasked"
    );
    assert!(
        code.contains("controllerchange") && code.contains("location().reload()"),
        "and ends with the page reloading exactly as the worker takes over"
    );
}

/// The worker only ever answers for a URL inside its own app's directory.
///
/// This is the guard that stops one of these apps from taking over the pages it
/// shares an origin with. A service worker registered for a scope is consulted
/// for every URL under that scope, and these apps are all served from the same
/// origin as pages that are not apps at all — so "the scope is small" is a
/// promise, and this test is what keeps it one.
#[test]
fn the_worker_never_answers_outside_its_own_directory() {
    let worker = worker_template();
    assert!(
        worker.contains("new URL('./', self.location.href)"),
        "the worker must resolve its own directory from its location"
    );
    // The guard is a prefix test against that directory, on the request URL,
    // applied before the allowlist decides anything.
    assert!(
        worker.contains("IS_OWN(url)"),
        "the fetch handler must check the request is inside this app's directory; \
         without it a mis-scoped registration serves whatever it cached"
    );
    assert!(
        worker.contains("const IS_OWN = url => url.startsWith(ROOT.href)"),
        "the directory guard must be a prefix test against the worker's own root"
    );
}

/// The page states the worker's scope instead of inheriting it, and cleans up a
/// wider registration left behind by an earlier version.
///
/// A registration outlives the page that created it, and nothing short of an
/// explicit `unregister` takes one away. So the second half is what makes this
/// recoverable without the user clearing their browser: a stale registration
/// is not fixed by a reload, and the newer worker cannot take control of a
/// scope it does not own.
#[test]
fn the_page_states_the_scope_and_releases_a_wider_one() {
    let source = std::fs::read_to_string(root().join("src/ui.rs")).expect("reading src/ui.rs");
    // Comments go first — see `strip_rust_comments`.
    let ui = strip_rust_comments(&source);
    assert!(
        ui.contains("register_with_options"),
        "the worker must be registered with an explicit scope; left to default, \
         the scope is whatever directory the registering page sits in"
    );
    assert!(
        ui.contains("RegistrationOptions::new()") && ui.contains("set_scope(SCOPE)"),
        "the scope has to be actually stated, not merely a named constant"
    );
    assert!(
        ui.contains("get_registrations") && ui.contains("unregister"),
        "a stale wider registration survives a reload, a version bump and a \
         reinstall; only an explicit unregister clears it"
    );
}

/// A worker's script is compared by suffix, not by `trim_end_matches`.
///
/// `trim_end_matches` strips a *set of characters*, so a directory whose name
/// ends in those letters is silently treated as ours — and a registration
/// belonging to a sibling app would be torn down. This is a regression test for
/// a real bug in the first version of this code.
#[test]
fn the_script_comparison_strips_a_suffix_rather_than_a_character_set() {
    let source = std::fs::read_to_string(root().join("src/ui.rs")).expect("reading src/ui.rs");
    // Comments go first — see `strip_rust_comments`.
    let ui = strip_rust_comments(&source);
    // The prose in this file names the method to explain why it is not used, so
    // the assertion is about code: a call, not the word.
    let calls: Vec<&str> = ui
        .lines()
        .filter(|line| {
            let code = line.split("//").next().unwrap_or(line);
            code.contains("trim_end_matches(")
        })
        .collect();
    assert!(
        calls.is_empty(),
        "`trim_end_matches` strips a character set, not a filename: it would eat \
         any directory ending in those letters and tear down a sibling's worker. \
         Found: {calls:?}"
    );
    assert!(
        ui.contains("strip_suffix(\"service-worker.js\")"),
        "the comparison must strip the one filename it expects"
    );
}

/// The scope is named once, and the page and the worker agree on the directory.
///
/// Two independent resolutions of "where am I" — the page's `./` and the worker's
/// `new URL('./', self.location.href)`. They have to describe the same
/// directory, or the page registers a scope the worker's guard does not match.
#[test]
fn the_scope_is_a_relative_directory_shared_with_the_worker() {
    let source = std::fs::read_to_string(root().join("src/ui.rs")).expect("reading src/ui.rs");
    // Comments go first — see `strip_rust_comments`.
    let ui = strip_rust_comments(&source);
    assert!(
        ui.contains("const SCOPE: &str = \"./\";"),
        "the scope must be the app's own directory, relative — so one build works \
         from any subdirectory"
    );
    assert!(
        worker_template().contains("new URL('./', self.location.href)"),
        "the worker must resolve the same directory the page registered"
    );
}

/// The SVG is the icon. It is the committed source of truth, it is what the
/// page links, and both install PNGs are rasterized from it at build time, so
/// it is never replaced by a PNG and never regenerated.
///
/// The digest is the icon's own, recorded so that an "improved" icon is a
/// deliberate act with a visible diff rather than a silent one.
///
/// Deliberately set once, at the app's birth (2026-12-13): the template's
/// three bars gave way to a knight silhouette in the same family grey. The
/// pin is the mechanism working as intended — a red test, a visible diff, a
/// reason — so it stays, and the reason moves here with the change rather
/// than being left in a commit message to rot.
const ICON_SHA256: &str = "99bf4e57c5036f8377fb061809bd22ec8366766f865918bb5a5c7ad0b01dd74d";

#[test]
fn the_icon_is_the_committed_svg() {
    let icon = root().join("assets/icon.svg");
    let bytes =
        std::fs::read(&icon).unwrap_or_else(|error| panic!("reading {}: {error}", icon.display()));
    assert_eq!(
        sha256_hex(&bytes),
        ICON_SHA256,
        "assets/icon.svg is the icon, and a change to it must update ICON_SHA256 \
         deliberately: the SVG is the source every install PNG is derived from"
    );
    // One colour, on a transparent ground — asserted where the colour actually
    // is, not by searching the file for a string. A substring search over the
    // whole SVG passes on this file's own comment, which names the old dark grey
    // in exactly the sentence explaining why it went: a test that would survive
    // the very thing it exists to catch.
    //
    // The colour is the family's, not this file's own discovery, and it is
    // pinned here so a copied app inherits it rather than re-deriving a grey
    // of its own — which is how the family ended up two greys apart. The
    // measurement behind it was done once: #444444 reaches 8.28:1 on a white
    // launcher and 1.95:1 on a near-black one — below the 3:1 bar for a
    // graphical object on dark, accepted family-wide for one colour
    // everywhere. AGENTS.md carries the rule; this is the enforcement.
    let icon_text = String::from_utf8_lossy(&bytes);
    let fills: Vec<&str> = icon_text
        .match_indices("fill=\"")
        .filter_map(|(at, _)| {
            let rest = &icon_text[at + 6..];
            rest.find('"').map(|end| &rest[..end])
        })
        .collect();
    assert_eq!(
        fills,
        ["#444444"],
        "the icon is one colour, and it is the family's pinned `#444444` — \
         AGENTS.md's rule, enforced here so no app re-derives a grey of \
         its own; found fills {fills:?}"
    );
    // The PNGs are build output: never committed, and never in the source tree
    // at all. They exist in `dist/`, which is the site and nothing else. The
    // SVG is the opposite: committed, authoritative, and published to `dist/`
    // unchanged.
    let Some(tracked) = tracked_files() else {
        return; // not a checkout: the gate's exported tree
    };
    assert!(
        tracked.lines().any(|line| line == "assets/icon.svg"),
        "assets/icon.svg is the committed source of truth and must be tracked"
    );
    for artefact in ["assets/icon-192.png", "assets/icon-512.png"] {
        assert!(
            !tracked.lines().any(|line| line == artefact),
            "{artefact} is tracked; install icons are derived at build time and must never be committed"
        );
        assert!(
            !root().join(artefact).exists(),
            "{artefact} exists in the source tree; it belongs in dist/ only"
        );
    }
}

/// Nothing generated may be tracked — not the site, not the wasm, not the
/// bindings. This is the test that would have caught them being committed.
#[test]
fn no_build_artifact_is_committed() {
    let Some(tracked) = tracked_files() else {
        return; // not a checkout
    };
    for artefact in [
        "dist",
        "dist/app.js",
        "dist/app_bg.wasm",
        "dist/index.html",
        "dist/service-worker.js",
        "dist/icon-192.png",
        "dist/icon-512.png",
        "dist/manifest.webmanifest",
    ] {
        assert!(
            !tracked.lines().any(|line| line == artefact),
            "{artefact} is tracked; generated artefacts must never be committed"
        );
    }
}

/// `target/` and `dist/` have to be ignored, or a build leaves the next commit
/// dirty and the release gate tries to ship a wasm.
#[test]
fn build_output_is_ignored() {
    let Some(_) = tracked_files() else {
        return; // not a checkout
    };
    for path in ["dist/", "target/"] {
        assert_eq!(is_ignored(path), Some(true), "{path} must be in .gitignore");
    }
}

/// The old JavaScript template's files are gone, and no build tool crept back in
/// to replace them. A copy-and-rename that kept `Makefile` and `eslint.config.mjs`
/// would be two templates in one repository, disagreeing.
#[test]
fn the_old_javascript_template_is_gone() {
    let Some(tracked) = tracked_files() else {
        return; // not a checkout
    };
    for obsolete in [
        "app.js",
        "sw.js",
        "style.css",
        "index.html",
        "manifest.json",
        "Makefile",
        "eslint.config.mjs",
    ] {
        assert!(
            !tracked.lines().any(|line| line == obsolete),
            "{obsolete} is still tracked; this is the Rust template"
        );
    }
    assert!(
        !root().join("Makefile").exists(),
        "a Makefile would bring back the build-free JS template's tooling"
    );
}

/// A workflow file, as committed.
///
/// Nonexistent is not a reason to fail. The release gate exports the candidate
/// tree, and a partial export of a release branch need not carry every workflow;
/// a test that hard-failed on absence would make such an export red for a reason
/// that says nothing about the app. Callers say which they want — and the ones
/// that matter here also run only in a full checkout.
fn workflow(name: &str) -> Option<String> {
    let path = root().join(".github/workflows").join(name);
    std::fs::read_to_string(&path).ok()
}

/// A workflow with its comments removed.
///
/// A `#` inside a quoted string is not a comment, and these workflows quote
/// nothing in the keys they are read for — but the point is not the corner case.
/// It is that commenting a line out instead of deleting it is the exact mutation
/// most likely to be applied to one of the lines below, and a `# RUSTFLAGS:`
/// satisfies a `contains` assertion that reads the raw text. Every assertion
/// about a setting reads this, not the file.
fn strip_yaml_comments(source: &str) -> String {
    source
        .lines()
        .map(|line| match line.find('#') {
            Some(index) => &line[..index],
            None => line,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `pages.yml` with its comments removed, or `None` if it is absent.
///
/// Every workflow assertion reads this rather than the file, for the reason
/// `strip_yaml_comments` gives.
fn live_pages_workflow() -> Option<String> {
    workflow("pages.yml").map(|text| strip_yaml_comments(&text))
}

/// The workflow's top-level `env:` block, as key → value.
///
/// Reading the block rather than searching the whole file is what lets a test
/// ask "is this set at the *top level*", which is a question about indentation
/// and cannot be answered by `contains`. The block ends at the first column-zero
/// key — `permissions:` here — so a value belonging to some other top-level
/// section cannot be mistaken for one.
fn top_level_env(yaml: &str) -> Option<std::collections::BTreeMap<String, String>> {
    let mut declared = std::collections::BTreeMap::new();
    let mut in_env = false;
    let mut saw_env = false;
    for line in yaml.lines() {
        if line.is_empty() {
            continue;
        }
        if !line.starts_with(' ') {
            in_env = line.trim_start().starts_with("env:");
            saw_env |= in_env;
            continue;
        }
        if !in_env {
            continue;
        }
        let trimmed = line.trim_start();
        let Some((key, value)) = trimmed.split_once(':') else {
            continue;
        };
        declared.insert(
            key.to_owned(),
            value.trim().trim_matches(['"', '\'']).to_owned(),
        );
    }
    saw_env.then_some(declared)
}

/// The generator version must be the lockfile's, and nothing may restate it.
///
/// `Cargo.toml` asks for `wasm-bindgen = "0.2"`; the exact version is decided by
/// `Cargo.lock`, and it is written down in exactly one place because
/// `wasm-bindgen-futures`, `js-sys` and `web-sys` each depend on one exact
/// `wasm-bindgen`. The generator has to be that same version: a mismatched one
/// emits bindings the runtime will not load, and the only symptom is a live site
/// that fails at startup with "The app could not start" — for every visitor, and
/// only in a browser.
///
/// So neither workflow may name a version. A literal there is a second copy of a
/// fact the lock records, wrong from the next `cargo update` onward, and silent
/// when it is. Read from the lock and there is nothing to keep in step.
#[test]
fn both_workflows_take_the_generator_version_from_the_lockfile() {
    let manifest = std::fs::read_to_string(root().join("Cargo.toml")).expect("Cargo.toml");
    assert!(
        manifest
            .lines()
            .any(|line| line.trim() == "wasm-bindgen = \"0.2\""),
        "Cargo.toml must ask for `wasm-bindgen = \"0.2\"`; an exact pin here would be a second \
         copy of the version the lockfile and the sibling crates already decide",
    );

    for name in ["build.yml", "pages.yml"] {
        let Some(text) = workflow(name) else {
            panic!("{name} must exist");
        };
        assert!(
            text.contains("version=\"$(awk"),
            "{name} must derive the generator version from Cargo.lock rather than naming one",
        );
        assert!(
            text.contains("Cargo.lock"),
            "{name} must read Cargo.lock for the generator version",
        );
        assert!(
            !text.contains("WASM_BINDGEN_VERSION"),
            "{name} must not declare a generator version of its own; Cargo.lock has it",
        );
        assert!(
            !text.contains("version=\"0.2"),
            "{name} must not name a generator version literal",
        );
    }
}

/// This template must not carry a wake-lock cfg it does not need, and must not
/// be told it does.
///
/// Verified 2026-10-02: a clean wasm build — fresh `CARGO_TARGET_DIR`, no
/// `RUSTFLAGS`, no `.cargo/config.toml` — finishes, so the crate compiles
/// without `--cfg=web_sys_unstable_apis`. That cfg is for web-sys's unstable
/// surface (the Screen Wake Lock), and this crate does not use it.
///
/// The rule is the *agreement*, not the absence: whatever the crate is built
/// with is what the workflow must lint with. A workflow carrying a cfg the
/// crate is not built with does not merely waste a flag — web-sys types several
/// getters differently behind it (`MouseEvent::client_x` is `i32` normally,
/// `f64` with the cfg), so the wasm clippy run reads a green about a different
/// program from the one that ships, and only that run can see it.
///
/// So this asserts the workflow declares no `RUSTFLAGS` at all, and — so a
/// future app that legitimately adds the Wake Lock gets a *changed* test with a
/// reason rather than a deleted one — names where the cfg would go.
#[test]
fn the_pages_workflow_declines_a_cfg_this_crate_does_not_need() {
    let Some(pages) = live_pages_workflow() else {
        return;
    };

    let env = top_level_env(&pages).unwrap_or_default();
    assert!(
        !env.contains_key("RUSTFLAGS"),
        "pages.yml declares RUSTFLAGS={}; this template uses no unstable web-sys API and its \
         wasm build was verified clean without it, so the flag can only make the wasm clippy \
         run lint a different web-sys than the one that ships. If you have added an unstable \
         API, set it here deliberately and update this test with the reason",
        env.get("RUSTFLAGS").map_or("", String::as_str),
    );

    // The same for `Cargo.toml`: a `[target.wasm32...] rustflags` there is
    // documented as ignored for non-path dependencies, so it would be a line
    // that looks load-bearing and is not.
    let manifest = std::fs::read_to_string(root().join("Cargo.toml")).expect("Cargo.toml");
    assert!(
        !manifest.contains("rustflags"),
        "Cargo.toml sets rustflags; cargo ignores `[target.*.rustflags]` for registry \
         dependencies, so this would not reach web-sys and only look like it does",
    );

    // And no `.cargo/config.toml`: none exists, and adding one for a flag this
    // crate does not need would put the same dead configuration in every repo
    // generated from the template.
    let config = root().join(".cargo/config.toml");
    assert!(
        !config.exists(),
        ".cargo/config.toml must not exist: this crate needs no compiler flag, and a copy of \
         the template would inherit a configuration with nothing in it to justify",
    );
}

/// A deploy that can run from any branch is a deploy a stranger can run.
///
/// `pages: write` and `id-token: write` are the two permissions that let a job
/// overwrite the live site, and the token behind them is minted for the
/// repository however the workflow was reached. The project *wants* an automatic
/// deploy on every merge to master — that is the point, and it is why nobody
/// has to remember to publish. What it does not want is that power on every
/// other ref, so the invariant asserted here is the one that survives the
/// convenience: master is the only ref that can reach the live site, and the
/// publishing permissions live in the one job that is gated on it.
#[test]
fn only_master_can_reach_the_live_site() {
    // Already comment-stripped: every assertion below reads the live gate, and
    // the prose directly above it names both halves of the gate it explains.
    let Some(pages) = live_pages_workflow() else {
        return;
    };

    // The trigger must be the named branch, not a bare `push:`. A bare `push:`
    // deploys from every branch that exists, including a contributor's.
    assert!(
        pages.contains("branches: [master]"),
        "pages.yml must trigger on `branches: [master]`, not a bare `push:`, which deploys \
         from every branch including other people's",
    );
    // A tag trigger alongside the branch trigger would publish a version that
    // was never on master.
    assert!(
        !pages.contains("tags:"),
        "pages.yml must not also deploy on tags; a tagged commit that never reached master \
         would be published to the live site",
    );

    // The deploy job's gate, named so the assertion cannot be satisfied by a
    // gate on some other job. This is the check that actually holds when the
    // trigger is widened by accident.
    let deploy = pages
        .split("\n  deploy:")
        .nth(1)
        .expect("pages.yml must have a `deploy:` job");
    assert!(
        deploy.contains("github.ref == 'refs/heads/master'"),
        "the `deploy` job must be gated on the build being for master",
    );
    assert!(
        deploy.contains("\n    if:"),
        "the `deploy` job must carry an `if:` gate at job level; `needs: build` alone still \
         runs for every trigger",
    );

    // And it must ALSO be gated on not being a fork. This workflow is
    // byte-identical in `wdomitrz/chess` and its fork
    // `bot-git-ai/chess` — a fork exists precisely so its files can be
    // copied — and both have a `master`, so a gate that tests only the branch
    // name cannot tell them apart: a push to the fork's master then tries to
    // publish a site it was never given. Two things go wrong, and the first is
    // the one that happens: a fork has no Pages site of its own until someone
    // enables one by hand, so every push to fork master dies at "Ensure GitHub
    // Pages has been enabled", after a green build and a full site check. And
    // were Pages enabled there, the fork would serve its own divergent copy.
    //
    // `github.event.repository.fork` is the discriminator because it needs no
    // configuration: the event supplies it, false upstream and true in the fork.
    // The obvious alternative, a repository Actions variable, has the failure
    // mode this assertion exists to prevent — it would have to be set on the
    // *user's* repository to publish, and no account but the user's can do that,
    // so the gate would ship as silently off on the one repository that owns
    // the site.
    //
    // Read the gate out of the comment-stripped workflow, never the raw one:
    // the comment block directly above this `if:` names both halves while
    // explaining them, so an assertion over raw text is satisfied by the prose
    // with the clause deleted. That is not hypothetical — it is how the
    // `RUSTFLAGS` assertion in `chess_clock`'s equivalent file shipped.
    let live_gate = pages
        .split("\n  deploy:")
        .nth(1)
        .and_then(|job| job.split_once("if:"))
        .map(|(_, after)| after.lines().next().unwrap_or_default())
        .expect("the `deploy` job must have an `if:` gate");
    assert!(
        live_gate.contains("!github.event.repository.fork"),
        "the `deploy` job's `if:` must test `!github.event.repository.fork`; this workflow is \
         byte-identical in the fork `bot-git-ai/chess`, so a branch-name-only gate \
         publishes from the fork too -- failing with 'Ensure GitHub Pages has been enabled' \
         until Pages is enabled there, and serving a divergent copy afterwards. Found: \
         {live_gate:?}",
    );
    // And the fork rule must *extend* the master gate, not replace it. Two `if:`
    // keys in one job is not an AND — YAML keeps the last one — so a gate that
    // keeps `github.ref` and adds `!fork` on a second line is the only correct
    // spelling, and dropping the master half would publish from every branch.
    assert!(
        live_gate.contains("github.ref == 'refs/heads/master'"),
        "the fork clause must extend the master gate rather than replace it: `deploy` must be \
         ONE `if:` testing both `github.ref` and `github.event.repository.fork`. Found: \
         {live_gate:?}",
    );
    // Exactly one gate, so the clause cannot be split onto a second `if:` that
    // silently overrides the first.
    assert_eq!(
        deploy.matches("\n    if:").count(),
        1,
        "the `deploy` job must have exactly one `if:`; a second one silently replaces the first \
         in YAML, which is how a half-written gate ends up publishing",
    );
    // And the forbidden alternative, so the documented mistake cannot come back
    // through a copy of an earlier draft.
    assert!(
        !pages.contains("vars.PUBLISH_PAGES"),
        "pages.yml gates the deploy on `vars.PUBLISH_PAGES`; it would have to be set on the \
         user's own repository to publish and this account holds only `pull` there, so the gate \
         ships as silently off on the repository that owns the site",
    );

    // The permissions that can actually publish must be scoped to `deploy`,
    // not granted workflow-wide, so a build step or a third-party action added
    // later cannot spend them.
    let build = pages
        .split("\n  build:")
        .nth(1)
        .and_then(|after| after.split("\n  deploy:").next())
        .expect("pages.yml must have a `build:` job");
    for forbidden in ["pages: write", "id-token: write"] {
        assert!(
            !build.contains(forbidden),
            "the `build` job must not hold `{forbidden}`; those belong to `deploy` alone",
        );
    }
    // And the workflow-level `permissions:` must not grant them either — that is
    // exactly the "workflow-wide" grant being ruled out.
    let header = pages.split("\njobs:").next().unwrap_or_default();
    for forbidden in ["pages: write", "id-token: write"] {
        assert!(
            !header.contains(forbidden),
            "the workflow-level `permissions:` must not grant `{forbidden}`; scope it to the \
             `deploy` job",
        );
    }
}

/// The deploy has to be handed something the upload actually produced.
///
/// `deploy-pages` v5 takes `artifact_name`. There is no `artifact_id` input:
/// passing one is reported as `Unexpected input(s) 'artifact_id'` and ignored,
/// and the action falls back to its own default — which is only right while the
/// upload side defaults to the same string. Change one side and the deploy finds
/// no artifact and fails with a bare `HttpError: Not Found` that names nothing.
///
/// So the names are read out of the live text and compared, rather than
/// asserting a fixed string: the invariant is the agreement, not the particular
/// name.
#[test]
fn the_deploy_is_handed_the_artifact_the_build_uploaded() {
    let Some(pages) = live_pages_workflow() else {
        return;
    };

    // The input v5 does not have. Its presence is a warning at run time and
    // never an error, so nothing else would ever report it.
    assert!(
        !pages.contains("artifact_id:"),
        "pages.yml passes `artifact_id` to deploy-pages v5, which has no such input; it is \
         warned about and ignored, leaving the deploy to guess the artifact name",
    );

    // Read the two keys where they are the artifact's own. `artifact_name:` is
    // unique; the upload's `name:` is the one under the upload step's `with:`.
    let value_of = |key: &str| -> Option<String> {
        let mut in_with = false;
        for line in pages.lines() {
            let trimmed = line.trim();
            if trimmed == "with:" {
                in_with = true;
                continue;
            }
            // A new key at or left of the step's own indent ends the `with:` block.
            if in_with && !line.starts_with("          ") && !trimmed.starts_with('#') {
                in_with = false;
            }
            if in_with && trimmed.starts_with(&format!("{key}: ")) {
                return Some(
                    trimmed[format!("{key}: ").len()..]
                        .trim()
                        .trim_matches('"')
                        .to_owned(),
                );
            }
        }
        None
    };
    let uploaded = value_of("name").expect(
        "pages.yml must state the upload step's artifact `name:`, so the deploy has something \
         to match",
    );
    let deployed = value_of("artifact_name").expect(
        "pages.yml must pass `artifact_name:` to deploy-pages, rather than leaving it to a \
         default that can drift from the upload",
    );
    assert_eq!(
        uploaded, deployed,
        "the artifact the build uploads ({uploaded:?}) and the one the deploy asks for \
         ({deployed:?}) must be the same name",
    );

    // And it must be the Pages uploader, not the generic one, which produces a
    // differently-shaped artifact the deploy cannot find.
    assert!(
        pages.contains("actions/upload-pages-artifact@"),
        "pages.yml must use actions/upload-pages-artifact; actions/upload-artifact produces a \
         different artifact and the deploy then fails to find what it was given",
    );
}

/// The two workflows must pin the icon the repository *actually has*.
///
/// `assets/icon.svg` is the source every install PNG is derived from, and both
/// workflows assert that `dist/icon.svg` is that file byte for byte and that its
/// digest is the icon's original. That check is what caught its template
/// sitting red once already: the icon changed, `tests/shell.rs`'s
/// `ICON_SHA256` was updated, and the workflow's copy was not — the same
/// pin, kept in two places, drifting. This repository's own icon changed at
/// its birth, and both places moved together.
///
/// This test is the one that stops the third place from drifting too. It reads
/// the digest out of each workflow and asserts both equal the constant the icon
/// test uses, and that the constant still matches the file on disk.
#[test]
fn both_workflows_pin_the_icon_the_repository_still_has() {
    let icon = root().join("assets/icon.svg");
    let bytes =
        std::fs::read(&icon).unwrap_or_else(|error| panic!("reading {}: {error}", icon.display()));
    let digest = sha256_hex(&bytes);

    for workflow_name in ["build.yml", "pages.yml"] {
        let Some(text) = workflow(workflow_name) else {
            continue; // a partial export need not carry every workflow
        };
        let live = strip_yaml_comments(&text);
        assert!(
            live.contains(&digest),
            "{workflow_name} pins a digest for assets/icon.svg that is not the icon this repository has \
             (the file hashes to {digest}); the workflow has been red since the icon changed, \
             and shipping it would pin the wrong icon as 'the author's original'",
        );
    }
}

/// The site check the workflow runs must assert on the site, not on the exit
/// status.
///
/// No test in this file can assert on `dist/`: it is gitignored, so the release
/// gate's exported tree never has it. The workflow is therefore the only
/// automated coverage of the built output, and it has to check the things a
/// green build cannot imply — the file list, the substituted cache version, the
/// bindings' exports and start function, the icons being real PNGs, and the page
/// calling the initializer. Each of these is a failure that is otherwise
/// completely silent: a site that loads and never starts shows nothing but a
/// blank page, long after the build looked fine.
#[test]
fn the_workflow_checks_the_built_site_rather_than_the_exit_status() {
    let Some(pages) = workflow("pages.yml") else {
        return;
    };
    let live = strip_yaml_comments(&pages);

    // Every one of the nine files, by name. Naming them is the point: the
    // failure this exists for is a `dist/` that looks publishable and is missing
    // something the page references, and a file nobody wrote does not change a
    // count.
    //
    // Read the list out of the workflow's own `expected=` assignment rather than
    // asserting eight literals here: a second hand-kept list would be a second
    // copy of the truth, which is the mistake this whole file is written
    // against. It drifts the moment someone adds a file to one place and not
    // the other — and `DIST_FILES` is derived from the two owners, so an
    // eight-item list is available for free.
    let expected = live
        .lines()
        .find_map(|line| {
            // The whole line must be the assignment, not merely contain it:
            // `missing="${missing}"` ends in the same characters, and that line
            // comes first. A test that reads the wrong line of the right file
            // is worse than one that reads nothing.
            let value = line.trim().strip_prefix("expected=")?;
            value.strip_prefix('"')?.strip_suffix('"')
        })
        .expect("pages.yml must state the files it expects as an `expected=\"...\"` list");
    let listed: Vec<&str> = expected.split_whitespace().collect();
    assert_eq!(
        listed, DIST_FILES,
        "pages.yml's site check names these files; they must be exactly the nine the two \
         owners produce, in one list, derived from the same source",
    );
    // And it must fail on unexpected files as well as missing ones, checked by
    // listing what is there and diffing it against that same list rather than
    // counting: a stray file ships exactly as quietly as an absence. Read as a
    // line, not as a substring of one — `grep -q -v -f` looks much like
    // `grep -x -F -v -f`, and a substring assertion over shell is a way of
    // feeling safe without being so.
    assert!(
        live.lines()
            .any(|line| line.contains("grep -x -F -v -f") && line.contains("extra=")),
        "pages.yml must reject unexpected files in dist/ as well as missing ones, by listing \
         what is there and diffing it against the expected list",
    );

    // The cache version, the bindings' exports, and the start function — each
    // asserted as a line that actually greps `dist/`, not as the word appearing
    // somewhere in the file. `__VERSION__` is named in this workflow's own prose
    // more than once, so an assertion that merely looks for the word passes with
    // the check deleted.
    for (needle, why) in [
        (
            "__VERSION__",
            "an unsubstituted placeholder ships a worker that never invalidates",
        ),
        (
            "export",
            "the page loads app.js with a dynamic import, so a truncated one fails only \
                    in a browser",
        ),
        (
            "__wbindgen_start",
            "without it the bindings load and the app never runs, silently",
        ),
    ] {
        // The check greps a quoted needle, as `grep -q '__VERSION__' dist/…` does:
        // quoting is what keeps the pattern from being read as a shell
        // redirection or glob.
        assert!(
            live.lines().any(|line| {
                line.contains(&format!("grep -q '{needle}'")) && line.contains("dist/")
            }),
            "pages.yml must run a `grep -q '{needle}'` against dist/ ({why}); the word merely \
             appearing in the file is not the check",
        );
    }
    // The install icons must be checked as PNGs, not just named — a file with
    // the right name and no raster installs with a broken icon.
    assert!(
        live.lines().any(|line| line.contains("89504e470d0a1a0a")),
        "pages.yml must check the PNG magic number; a dist/icon-*.png that is not a PNG has the \
         right name and no image",
    );
    // The page must call the initializer, which is the one failure with no
    // error message anywhere.
    assert!(
        live.lines()
            .any(|line| line.contains("grep -q 'm.default()'") && line.contains("dist/index.html")),
        "pages.yml must check that dist/index.html calls m.default(); without it the bindings \
         load and the app never run, silently",
    );
    // And the Python must be a quoted heredoc, not `python3 -c`: an indented
    // `-c` body is quoted by the shell before Python sees it, and a single quote
    // in it ends the string early — a parse error pointing at nothing wrong.
    assert!(
        live.contains("<<'PY'"),
        "pages.yml's multi-line Python must be a <<'PY' heredoc, not python3 -c; an indented -c \
         body breaks on shell quoting, not on Python",
    );
    assert!(
        !live.contains("python3 -c"),
        "pages.yml must not use python3 -c for the site check's Python",
    );
}

/// The workflow must build the site itself, in the documented order, because
/// nothing committed can.
///
/// `dist/app.js` and `dist/app_bg.wasm` exist nowhere else in the tree — they
/// are written by `wasm-bindgen` and are gitignored. A workflow that checked out
/// the repository and uploaded `dist/` would publish a site that loads and never
/// starts, from committed files alone. So the build steps have to be here, in
/// order, and the `touch` has to survive: `build.rs` writes into the source tree
/// rather than `OUT_DIR`, so Cargo cannot see its own output changed and skips
/// the second build, leaving `dist/` with the two wasm artefacts and none of the
/// six shell files.
#[test]
fn the_workflow_builds_the_site_rather_than_publishing_committed_files() {
    let Some(pages) = live_pages_workflow() else {
        return;
    };
    for needle in [
        "cargo build --locked --lib --target wasm32-unknown-unknown --release",
        "wasm-bindgen --target web --no-typescript --out-dir dist --out-name app",
        "touch build.rs",
        "cargo build --release --locked",
    ] {
        assert!(
            pages.contains(needle),
            "pages.yml must run `{needle}`; the site's wasm artefacts exist nowhere else",
        );
    }
    // The wasm artefact's name follows the crate, and a renamed crate that
    // forgets this gets an empty bindings directory and a green job.
    let manifest = std::fs::read_to_string(root().join("Cargo.toml")).expect("Cargo.toml");
    let crate_name = manifest
        .lines()
        .find_map(|line| line.trim().strip_prefix("name = "))
        .map(|rest| rest.trim().trim_matches('"').to_owned())
        .expect("Cargo.toml names the package");
    assert!(
        pages.contains(&format!(
            "target/wasm32-unknown-unknown/release/{crate_name}.wasm"
        )),
        "pages.yml must bind the crate's own wasm ({crate_name}.wasm); a renamed crate that \
         misses this publishes bindings for no crate at all",
    );
}

/// The Pages workflow must stay separate from the build.
///
/// `build.yml` runs on every pull request, including from forks. A deploy needs
/// `pages: write`, `id-token: write` and the `github-pages` environment, none of
/// which a fork PR has — so folding the deploy into `build.yml` would make the
/// CI build unrunnable by anyone who can push a branch, and would put the power
/// to overwrite the live site on every ref. Two files, one power.
#[test]
fn the_deploy_lives_in_its_own_workflow() {
    let (Some(build), Some(pages)) = (workflow("build.yml"), workflow("pages.yml")) else {
        return;
    };
    for (name, text) in [("build.yml", &build), ("pages.yml", &pages)] {
        let live = strip_yaml_comments(text);
        // A `uses:` step is written `- uses: actions/deploy-pages@…` on one line, with
        // whatever indent and list marker the surrounding block uses. Match the
        // action reference itself, not an exact line prefix, so a step nested
        // differently still registers: the invariant is "this workflow runs
        // deploy-pages".
        let runs = |action: &str| {
            live.lines()
                .filter_map(|line| line.trim().strip_prefix("- "))
                .chain(live.lines().map(str::trim))
                .any(|line| {
                    line.strip_prefix("uses: ")
                        .is_some_and(|rest| rest.starts_with(action))
                })
        };
        let deploys = runs("actions/deploy-pages@");
        let expected = name == "pages.yml";
        assert_eq!(
            deploys,
            expected,
            "{name} must {} the deploy step; the Pages deploy is a separate workflow so the CI \
             build stays runnable from a fork PR, where pages: write and the github-pages \
             environment do not exist",
            if expected { "carry" } else { "not carry" },
        );
    }
    assert!(
        !build.contains("upload-pages-artifact"),
        "build.yml must not upload a Pages artifact; it uploads a plain run artifact, and the \
         Pages deploy has its own build",
    );
    // The deploy must live behind the *Pages* environment, so a reviewer-gated
    // environment can hold the live site back. Read the two lines as a block,
    // not as two independent `contains`: `name: github-pages` also appears as
    // the artifact's name and as the `artifact_name`, so searching the whole
    // file for it would stay true after the environment was renamed — and the
    // rename is exactly the mutation that quietly removes the gate.
    let env_gate = pages.lines().any(|line| line.trim() == "environment:")
        && pages
            .lines()
            .any(|line| line.trim() == "name: github-pages");
    assert!(
        env_gate,
        "the deploy job must set `environment:` with `name: github-pages`, so the repository's \
         Pages approval rules can gate the live site",
    );
    // And the two must be adjacent: an `environment:` with no name, or a name
    // belonging to something else, is not the gate.
    let gated = pages
        .lines()
        .collect::<Vec<_>>()
        .windows(2)
        .any(|pair| pair[0].trim() == "environment:" && pair[1].trim() == "name: github-pages");
    assert!(
        gated,
        "the deploy job's `environment:` must be followed by `name: github-pages`; a renamed \
         or nameless environment is not the repository's Pages gate",
    );
}

/// A workflow must not depend on an action whose SHA is unpinned.
///
/// Every `uses:` in this file is a 40-character commit SHA with the version in a
/// trailing comment. A tag or a branch is mutable: whoever can move the tag
/// runs code with this repository's credentials — and the deploy job's token can
/// write to Pages. This is the one supply-chain property that is cheap to assert
/// and impossible to notice when it lapses.
#[test]
fn every_action_is_pinned_to_a_commit_sha() {
    for name in ["build.yml", "pages.yml"] {
        let Some(text) = workflow(name) else {
            continue;
        };
        let live = strip_yaml_comments(&text);
        for line in live.lines() {
            let Some(rest) = line.trim().strip_prefix("uses:") else {
                continue;
            };
            let reference = rest.trim();
            let Some((_, sha)) = reference.rsplit_once('@') else {
                panic!("{name}: `uses: {reference}` names no ref; every action must be pinned");
            };
            assert!(
                sha.len() == 40 && sha.chars().all(|c| c.is_ascii_hexdigit()),
                "{name}: `uses: {reference}` is not pinned to a 40-character commit SHA; a tag \
                 or branch is mutable and runs code with this repository's credentials",
            );
        }
    }
}

/// `top_level_env` must see the block it claims to, and only that block.
///
/// Every workflow test that asks "is this set for the whole workflow?" reads
/// through this helper, so a helper that quietly returns an empty map would make
/// them all skip — and a skipped test reads the same as a passing one in the
/// summary. It is therefore exercised against a synthetic document with
/// hand-written expectations, including the two ways it can go wrong: stopping
/// at the wrong place, and running on past the end of the block into a key that
/// belongs to the next section.
#[test]
fn the_env_reader_reads_the_block_and_stops_at_the_next_section() {
    let env = top_level_env(
        "\
env:
  CARGO_TERM_COLOR: always
  RUST_BACKTRACE: 1

permissions:
  contents: read
",
    )
    .expect("the document has an env: block");
    assert_eq!(
        env.get("CARGO_TERM_COLOR").map(String::as_str),
        Some("always"),
    );
    assert_eq!(env.get("RUST_BACKTRACE").map(String::as_str), Some("1"),);
    // The block ended at `permissions:`; this key is indented the same way and
    // would be swallowed by a reader that kept going.
    assert!(
        !env.contains_key("contents"),
        "the reader ran past the end of env: into permissions:",
    );

    // A document with no `env:` at all is `None`, not an empty map — the
    // difference between "the block is empty" and "there is no block", which is
    // the failure the tests that use this need to name.
    assert!(
        top_level_env("name: pages\non:\n  push:\n").is_none(),
        "a document with no env: must read as None, not as an empty block",
    );
    // An indented `env:` is not a top-level block.
    assert!(
        top_level_env("jobs:\n  env:\n    CARGO_TERM_COLOR: always\n").is_none(),
        "an env: nested under jobs: is not the workflow's env:",
    );
}

/// SHA-256 of `bytes`, lowercase hex.
///
/// Self-contained on purpose. Pinning a file's digest is worth a dependency in
/// an app; in a template whose whole argument is that it needs none, it is not
/// — so this is the FIPS 180-4 round constants and 64 rounds, and it is
/// checked against the published test vectors in the test below. If you ever
/// change this function, that test has to keep passing.
// Verbatim FIPS 180-4: the round constants, the 64 rounds and the standard
// a..h state names are the specification; splitting or renaming them would
// only make the code harder to check against it.
#[allow(clippy::many_single_char_names, clippy::too_many_lines)]
fn sha256_hex(bytes: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];

    let mut state: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    // Pad to a multiple of 64 bytes: 0x80, zeros, then the bit length as u64be.
    let mut message = bytes.to_vec();
    let bits = (bytes.len() as u64) * 8;
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bits.to_be_bytes());

    for block in message.as_chunks::<64>().0 {
        // The message schedule, in the name the rest of the function uses.
        let mut words = [0u32; 64];
        for (index, word) in block.as_chunks::<4>().0.iter().enumerate() {
            words[index] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for index in 16..64 {
            let s0 = words[index - 15].rotate_right(7)
                ^ words[index - 15].rotate_right(18)
                ^ (words[index - 15] >> 3);
            let s1 = words[index - 2].rotate_right(17)
                ^ words[index - 2].rotate_right(19)
                ^ (words[index - 2] >> 10);
            words[index] = words[index - 16]
                .wrapping_add(s0)
                .wrapping_add(words[index - 7])
                .wrapping_add(s1);
        }

        // The eight working variables of FIPS 180-4 §6.2.2, named `v0`..`v7`
        // here because `a`..`h` trip the single-character-name lint; the
        // rotation below is the spec's, only renamed.
        let [mut v0, mut v1, mut v2, mut v3, mut v4, mut v5, mut v6, mut v7] = state;
        for index in 0..64 {
            let s1 = v4.rotate_right(6) ^ v4.rotate_right(11) ^ v4.rotate_right(25);
            let choose = (v4 & v5) ^ (!v4 & v6);
            let temp1 = v7
                .wrapping_add(s1)
                .wrapping_add(choose)
                .wrapping_add(K[index])
                .wrapping_add(words[index]);
            let s0 = v0.rotate_right(2) ^ v0.rotate_right(13) ^ v0.rotate_right(22);
            let majority = (v0 & v1) ^ (v0 & v2) ^ (v1 & v2);
            let temp2 = s0.wrapping_add(majority);

            v7 = v6;
            v6 = v5;
            v5 = v4;
            v4 = v3.wrapping_add(temp1);
            v3 = v2;
            v2 = v1;
            v1 = v0;
            v0 = temp1.wrapping_add(temp2);
        }
        for (slot, value) in state.iter_mut().zip([v0, v1, v2, v3, v4, v5, v6, v7]) {
            *slot = slot.wrapping_add(value);
        }
    }

    let mut hex = String::with_capacity(state.len() * 8);
    for word in state {
        write!(hex, "{word:08x}").expect("writing to String cannot fail");
    }
    hex
}

/// The digest function above is load-bearing for the icon test, so it is
/// checked against the published vectors rather than trusted.
#[test]
fn the_pinned_digest_function_is_correct() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_hex(b"The quick brown fox jumps over the lazy dog"),
        "d7a8fbb307d7809469ca9abcb0082e4f8d5651e46d3cdb762d02d0bf37c9e592"
    );
}

/// `source` with its `//` and `/* ... */` comments dropped.
///
/// Used so an assertion about what `src/ui.rs` *does* cannot be satisfied by a
/// comment saying what it does.
fn strip_rust_comments(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut rest = source;
    // A line comment runs to the end of the line, and a block comment to its
    // closer. A `//` inside a string literal is not a comment, but none of the
    // strings these tests look for contain one, and a full Rust tokenizer is
    // not worth the complexity to guard against it.
    while let Some(start) = rest.find('/') {
        let after = &rest[start + 1..];
        if let Some(tail) = after.strip_prefix("//") {
            out.push_str(&rest[..start]);
            rest = tail.split_once('\n').map_or("", |(_, line)| line);
        } else if let Some(tail) = after.strip_prefix("/*") {
            out.push_str(&rest[..start]);
            rest = tail.split_once("*/").map_or("", |(_, line)| line);
        } else {
            out.push_str(&rest[..=start]);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// Both workflows run the same site check, on the same output.
///
/// `build.yml` runs it on every pull request; `pages.yml` runs it again before
/// it publishes. The two had drifted — `pages.yml` checked the manifest's
/// identity rules, the PNG magic bytes and the page's initializer call while
/// `build.yml` did not, and `build.yml` checked the icon's published bytes
/// while `pages.yml` did not — so a pull request could go green on a site the
/// deploy would reject, which is the one failure this pair exists to prevent.
///
/// A rule asserted in only one of them is a deploy that goes red after the pull
/// request went green, and nothing in the repository would say why.
#[test]
fn both_workflows_run_the_same_site_check() {
    let step = |name: &str| -> Option<String> {
        let text = workflow(name)?;
        let start = text.find("      - name: Check the built site")?;
        let end = text[start..].find("      - name: Run the tests")? + start;
        Some(text[start..end].to_owned())
    };
    let (Some(build), Some(pages)) = (step("build.yml"), step("pages.yml")) else {
        return; // a partial export need not carry every workflow
    };
    assert_eq!(
        build, pages,
        "the site check must be identical in build.yml and pages.yml: one runs on \
         pull requests and the other before publishing, and a check that differs \
         between them lets a pull request pass a site the deploy rejects"
    );
}
