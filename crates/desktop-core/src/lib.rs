//! artcraftCloud Desktop, minus the window (docs/desktop.md).
//!
//! - [`sync`]: two-way sync between local folders and an artcraftCloud server over WebDAV
//!   (`/dav/`, app passwords), with the last synced state in SQLite and conflict copies when both
//!   sides changed.
//! - [`local`]: the artcraftCloud server running inside this process on `127.0.0.1`.
//! - [`settings`] and [`secrets`]: what the settings window saves, and where passwords go.
//!
//! The `artcraft-cloud-desktop` crate adds the window and the tray icon on top.

pub mod dav;
pub mod local;
pub mod secrets;
pub mod settings;
pub mod sync;
