//! hiprint client core.
//!
//! Platform-independent pieces: the socket.io server and transit client, the
//! event surface exposed to vue-plugin-hiprint, configuration, and the print
//! log store. Rendering and printing live in the Tauri crate because they are
//! tied to the platform webview and print spooler.

pub mod config;
pub mod platform;
pub mod db;
pub mod print;
pub mod net;
