//! The Cookie Agent web client: a Leptos page rendered in the browser
//! (client-side), speaking the client protocol through
//! `cookie_agent_protocol`'s browser transport. `scripts/build-web.sh`
//! builds it with Trunk; `cookie daemon` serves the result.
//!
//! The crate also compiles natively, so the workspace builds without the
//! wasm target; its tests cover the pure logic only.

pub mod agents;
mod app;
pub mod assets;
pub mod attach;
pub mod badges;
pub mod blob_cache;
mod brand_marks;
pub mod brands;
pub mod browser;
pub mod cards;
pub mod clock;
pub mod code_editor;
pub mod commands;
pub mod config_toml;
pub mod connect;
pub mod connection;
pub mod cron;
pub mod dictation;
pub mod emoji;
pub mod errors;
mod files;
pub mod follow;
pub mod goal;
pub mod guest;
mod highlight;
pub mod history_scroll;
pub mod icons;
pub mod install;
pub mod keys;
pub mod layout;
mod lazy_load;
pub mod machines;
mod math;
pub mod media;
pub mod memory;
mod modal;
pub mod modes;
mod morph;
mod near_view;
pub mod oauth;
pub mod offline_store;
pub mod panics;
pub mod places;
pub mod push;
pub mod queue_box;
pub mod render;
mod scroll_mark;
pub mod session_list;
pub mod skills;
pub mod theme;
pub mod thumbnail_store;
pub mod transcript_window;
pub mod tree;
mod views;
pub mod webhook;
pub mod workspace;

pub use app::App;

/// Renders the page into `<body>`, with panics logged to the console.
#[cfg(target_arch = "wasm32")]
pub fn start() {
    panics::install();
    leptos::mount::mount_to_body(App);
}

#[cfg(test)]
#[path = "../../../test-support/golden_history.rs"]
mod golden_history;
#[cfg(test)]
use cookie_agent_protocol::StoredEvent;
