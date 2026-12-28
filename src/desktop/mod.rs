//! Windows desktop tray shell for the local Agent Hub.
//!
//! The module is compiled only with the optional `desktop` feature. The
//! default `agent-hub` binary remains free of WebView2 and tray dependencies.

pub mod app;
pub mod autostart;
pub mod config;
pub mod icon;
mod icon_render;
pub mod ipc;
pub mod layout;
pub mod logging;
pub mod runtime;
pub mod single_instance;

pub use app::run;
