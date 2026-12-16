//! The Cadence web server.
//!
//! The server owns the running application: it opens the database, starts the TeamSpeak
//! engine, the player and the chat command handler, applies settings while everything
//! runs, and exposes the dashboard over HTTP (REST API, WebSocket, static files).
//!
//! * [`app`] builds the application state and keeps the settings live.
//! * [`routes`] is the HTTP surface; every handler checks a permission first.
//! * [`auth`] is the cookie session with CSRF and origin checks.
//! * [`logs`] writes rolling log files per category and keeps a ring buffer for the
//!   dashboard.
//! * [`secrets`] stores passwords encrypted and never returns them to the browser.
//! * [`instance`] makes sure only one process uses a data directory.
//! * [`updates`] checks GitHub releases for a newer version.

#![deny(unsafe_code)]

pub mod app;
pub mod auth;
pub mod error;
pub mod instance;
pub mod logs;
pub mod routes;
pub mod secrets;
pub mod service;
pub mod system;
pub mod tts;
pub mod updates;

pub use app::{App, ServerConfig};
pub use instance::{IpcCommand, IpcResponse};
pub use service::{LocalControl, ServiceControl, ServiceMode, StartupType};
