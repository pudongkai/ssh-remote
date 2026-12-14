//! Two-way clipboard sync shared by sshr and sshr-host.
//!
//! [`SyncEngine`] holds the sync rules (change detection, size limit, content
//! dedup, loop prevention) on top of a [`ClipboardBackend`]. [`ClipboardWorker`]
//! runs an engine on its own thread, polling every [`POLL_INTERVAL`] and
//! applying chunks received from the peer. [`ClipboardSync`] is the session-facing
//! interface both binaries use; [`NativeClipboard`] implements it on the pasteboard.

mod backend;
#[cfg(any(windows, test))]
mod dib;
mod engine;
#[cfg(target_os = "macos")]
mod macos;
mod native;
#[cfg(any(windows, test))]
mod newline;
// Windows always builds it: `SSHR_PASTEBOARD` selects its in-memory clipboard there.
#[cfg(any(test, feature = "test-support", windows))]
pub mod test_support;
#[cfg(windows)]
mod windows;
mod worker;

use std::time::Duration;

pub use backend::{read_content, ClipboardBackend, ClipboardBusy, ClipboardContent};
pub use engine::SyncEngine;
#[cfg(target_os = "macos")]
pub use macos::MacPasteboard;
#[cfg(windows)]
pub use windows::WinClipboard;
pub use native::{pasteboard_from_env, ClipboardSync, NativeClipboard, PASTEBOARD_ENV};
pub use worker::ClipboardWorker;

/// How often the local clipboard's change counter is checked.
pub const POLL_INTERVAL: Duration = Duration::from_millis(300);
