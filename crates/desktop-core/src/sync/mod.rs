//! Two-way sync between local folders and an artcraftCloud server over WebDAV.
//!
//! Every pass compares three views of each path: the local folder now, the server now, and what
//! both looked like after the last successful sync (the *base*, in SQLite). A side "changed" when
//! it differs from the base: the server by etag, the local file by size and modification time
//! (and, when only the time moved, by content hash). Then:
//!
//! | local      | server     | action                                                  |
//! |------------|------------|---------------------------------------------------------|
//! | changed    | unchanged  | upload (with `If-Match`, so a server edit in between is caught) |
//! | unchanged  | changed    | download to a temporary file, then rename over the old one |
//! | deleted    | unchanged  | delete on the server (artcraftCloud moves it to the trash) |
//! | unchanged  | deleted    | delete locally (the server's trash still has it)        |
//! | changed    | changed    | keep both: the local file becomes `name (conflict …).ext` and is uploaded next to the server's version |
//! | deleted    | changed    | download (an edit beats a delete)                       |
//! | changed    | deleted    | upload again (an edit beats a delete)                   |
//!
//! The base only moves forward one finished action at a time, so a pass that stops halfway
//! (offline, app quit, crash) loses nothing: the next pass sees whatever is still different and
//! carries on. Changes made while offline are simply differences from the base, so there is no
//! separate queue to lose.

pub mod engine;
pub mod runner;
pub mod state;

pub use engine::{conflict_name, sync_pair, Pair, PassReport, Progress, SyncError};
pub use runner::{pairs_for, SyncConfig, SyncHandle, SyncStatus};
pub use state::StateDb;
