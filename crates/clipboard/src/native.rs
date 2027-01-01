//! Session-facing adapter: syncs the system pasteboard (or a named one) with the peer.

use sshr_proto::{ClipboardChunk, SendQueue};

use crate::worker::ClipboardWorker;

/// Environment variable naming a private pasteboard to sync instead of the
/// system clipboard, so tests can run both ends on one machine.
pub const PASTEBOARD_ENV: &str = "SSHR_PASTEBOARD";

/// Pasteboard name from [`PASTEBOARD_ENV`], if set and non-empty.
pub fn pasteboard_from_env() -> Option<String> {
    std::env::var(PASTEBOARD_ENV).ok().filter(|name| !name.is_empty())
}

/// Clipboard integration point of a session loop, on either side. Called from
/// the session thread: `start` after the handshake, `on_remote_chunk` for every
/// `ClipboardChunk` from the peer in arrival order, `stop` when the session
/// ends. Implementations must not block, except that `start` may wait briefly
/// for the clipboard to open; local changes go to the queue given to `start`.
pub trait ClipboardSync: Send {
    fn start(&mut self, _outgoing: SendQueue) {}
    fn on_remote_chunk(&mut self, chunk: ClipboardChunk);
    fn stop(&mut self) {}
}

/// Syncs the system pasteboard (or a named one) with the peer through a
/// [`ClipboardWorker`] thread.
pub struct NativeClipboard {
    /// `None` means the system clipboard.
    pasteboard: Option<String>,
    worker: Option<ClipboardWorker>,
}

impl NativeClipboard {
    pub fn new(pasteboard: Option<String>) -> Self {
        NativeClipboard { pasteboard, worker: None }
    }

    /// Uses the pasteboard named by [`PASTEBOARD_ENV`], else the system clipboard.
    pub fn from_env() -> Self {
        Self::new(pasteboard_from_env())
    }
}

impl ClipboardSync for NativeClipboard {
    /// Starts syncing; local changes are queued on `outgoing`.
    fn start(&mut self, outgoing: SendQueue) {
        self.stop();
        let pasteboard = self.pasteboard.clone();
        tracing::info!(pasteboard = pasteboard.as_deref().unwrap_or("general"), "clipboard sync starting");
        match spawn_native(pasteboard, outgoing) {
            Ok(worker) => self.worker = Some(worker),
            Err(e) => tracing::error!(error = %e, "cannot start clipboard thread"),
        }
    }

    fn on_remote_chunk(&mut self, chunk: ClipboardChunk) {
        match &self.worker {
            Some(worker) => worker.push_chunk(chunk),
            None => tracing::debug!(?chunk, "clipboard sync not running, dropping chunk"),
        }
    }

    fn stop(&mut self) {
        if let Some(mut worker) = self.worker.take() {
            worker.stop();
        }
    }
}

impl Drop for NativeClipboard {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(target_os = "macos")]
fn spawn_native(pasteboard: Option<String>, outgoing: SendQueue) -> std::io::Result<ClipboardWorker> {
    ClipboardWorker::spawn(move || Ok(crate::MacPasteboard::open(pasteboard.as_deref())), outgoing)
}

/// Windows has no named clipboards: a named one is an in-memory clipboard
/// shared within this process, so tests never touch the system clipboard.
#[cfg(windows)]
fn spawn_native(pasteboard: Option<String>, outgoing: SendQueue) -> std::io::Result<ClipboardWorker> {
    match pasteboard {
        Some(name) => {
            tracing::info!(%name, "using in-process clipboard instead of the system clipboard");
            ClipboardWorker::spawn(move || Ok(crate::test_support::FakeClipboard::shared(&name)), outgoing)
        }
        None => ClipboardWorker::spawn(crate::WinClipboard::open, outgoing),
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn spawn_native(_pasteboard: Option<String>, _outgoing: SendQueue) -> std::io::Result<ClipboardWorker> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "no clipboard backend for this OS"))
}
