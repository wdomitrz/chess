//! Two-player chess: a small static progressive web app.
//!
//! The split this crate exists to keep:
//!
//! * [`chess`] — the rules, the notation and every word the page shows. No
//!   `web-sys`, no `js-sys`, no `wasm-bindgen`, so plain `cargo test` runs
//!   them natively.
//! * `ui` — the browser layer, compiled only for `wasm32-unknown-unknown`.
//!   Every `document`, `localStorage` and service-worker call lives there,
//!   and nothing else does.
//!
//! `cargo build --release` writes the whole site to `dist/` through `build.rs`.
//! There is no server, no binary and no run step: the build is the product.

#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

pub mod chess;
pub mod link;
pub mod relay;

#[cfg(target_arch = "wasm32")]
pub mod mqtt;

#[cfg(target_arch = "wasm32")]
pub mod rtc;

#[cfg(target_arch = "wasm32")]
pub mod ui;

pub use chess::{
    san, Castling, Colour, Game, Illegal, Kind, Move, Outcome, Piece, Position, START_FEN,
    STORAGE_KEY,
};
