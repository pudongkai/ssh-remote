//! Terminal session service (`sessiond`): keeps Claude Code sessions and
//! shells running in pseudo-terminals and lets clients watch and control
//! them over a local socket.

mod boundary;
pub mod bridge;
mod connection;
pub mod daemon;
mod dirs;
mod external;
mod history;
mod outbox;
mod progress;
mod pty;
pub mod query;
mod screen;
mod session;
mod store;
mod takeover;
mod watch;

use std::sync::{Mutex, MutexGuard};

use sshr_proto::term::ErrorCode;
use sshr_proto::TermMessage;

/// Why a request was turned down, as told to the client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub code: ErrorCode,
    pub message: String,
}

impl Refusal {
    fn new(code: ErrorCode, message: impl Into<String>) -> Refusal {
        Refusal { code, message: message.into() }
    }

    fn into_message(self) -> TermMessage {
        TermMessage::Error { code: self.code, message: self.message }
    }
}

/// Locks `mutex` even if a thread panicked while holding it, so one broken
/// session cannot take the others down.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// `text` on one line, without control characters, cut to `max` characters.
/// Clients print titles into terminals.
fn printable(text: &str, max: usize) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    words.join(" ").chars().filter(|c| !c.is_control()).take(max).collect()
}

/// Current Unix time in seconds.
fn now_secs() -> u64 {
    sshr_proto::time::now_ms() / 1000
}
