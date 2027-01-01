//! Messages waiting to be written to one client, with a limit on how much
//! terminal output a slow client can pile up.

use std::collections::{BTreeSet, VecDeque};
use std::io::Write;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use sshr_proto::term::ExternalSession;
use sshr_proto::{write_frame, ProtoError, TermMessage};

use super::lock;

/// Unsent output of one session beyond this is dropped and replaced by a
/// fresh snapshot once the client reads again.
const MAX_BACKLOG: usize = 4 * 1024 * 1024;

/// Output is merged into one message up to this size.
const MERGE_LIMIT: usize = 32 * 1024;

/// Shortest time between two output messages below `MERGE_LIMIT`.
const MERGE_INTERVAL: Duration = Duration::from_millis(16);

/// Next thing for the writer to do.
#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    Send(TermMessage),
    /// Everything else is written; this session needs a new snapshot.
    Resync(u64),
    Closed,
}

#[derive(Default)]
struct State {
    queue: VecDeque<TermMessage>,
    /// Sessions whose output was dropped.
    lagging: BTreeSet<u64>,
    closed: bool,
}

#[derive(Default)]
pub struct Outbox {
    state: Mutex<State>,
    changed: Condvar,
}

impl Outbox {
    pub fn push(&self, msg: TermMessage) {
        let mut state = lock(&self.state);
        if !state.closed {
            state.queue.push_back(msg);
            self.changed.notify_all();
        }
    }

    /// Queues output of session `id`, merged with what is already waiting.
    pub fn push_output(&self, id: u64, bytes: &[u8]) {
        let mut state = lock(&self.state);
        if state.closed || state.lagging.contains(&id) {
            return;
        }
        if state.backlog(id) + bytes.len() > MAX_BACKLOG {
            tracing::info!(id, "client is behind, dropping output until it catches up");
            state.drop_output(id);
            state.lagging.insert(id);
            self.changed.notify_all();
            return;
        }
        match state.queue.back_mut() {
            Some(TermMessage::Output { id: last, data }) if *last == id && data.len() + bytes.len() <= MERGE_LIMIT => {
                data.extend_from_slice(bytes);
            }
            _ => state.queue.push_back(TermMessage::Output { id, data: bytes.to_vec() }),
        }
        self.changed.notify_all();
    }

    /// Queues a snapshot, which makes waiting output of the session obsolete.
    pub fn push_snapshot(&self, id: u64, data: Vec<u8>) {
        let mut state = lock(&self.state);
        if state.closed {
            return;
        }
        state.drop_output(id);
        state.lagging.remove(&id);
        state.queue.push_back(TermMessage::Snapshot { id, data });
        self.changed.notify_all();
    }

    /// Drops everything waiting for a session the client no longer watches.
    pub fn forget(&self, id: u64) {
        let mut state = lock(&self.state);
        state.drop_output(id);
        state.lagging.remove(&id);
    }

    /// Queues the list of sessions elsewhere in place of one not sent yet.
    pub fn push_external(&self, list: Vec<ExternalSession>) {
        let mut state = lock(&self.state);
        if !state.closed {
            state.queue.retain(|msg| !matches!(msg, TermMessage::ExternalSessions(_)));
            state.queue.push_back(TermMessage::ExternalSessions(list));
            self.changed.notify_all();
        }
    }

    /// Whether the client still has to take earlier progress.
    pub fn has_progress(&self) -> bool {
        lock(&self.state).queue.iter().any(is_progress)
    }

    /// Drops progress the client no longer wants.
    pub fn forget_progress(&self) {
        lock(&self.state).queue.retain(|msg| !is_progress(msg));
    }

    /// Ends the writer after what is already queued.
    pub fn close(&self) {
        lock(&self.state).closed = true;
        self.changed.notify_all();
    }

    /// Waits for work. Output smaller than `MERGE_LIMIT` is held back until
    /// `not_before` so that more can be merged into it.
    pub fn next(&self, not_before: Instant) -> Next {
        let mut state = lock(&self.state);
        loop {
            let wait = match state.queue.front() {
                Some(TermMessage::Output { data, .. }) if state.queue.len() == 1 && data.len() < MERGE_LIMIT && !state.closed => {
                    not_before.saturating_duration_since(Instant::now())
                }
                Some(_) => Duration::ZERO,
                None if state.closed => return Next::Closed,
                None => {
                    if let Some(id) = state.lagging.pop_first() {
                        return Next::Resync(id);
                    }
                    state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
                    continue;
                }
            };
            if wait.is_zero() {
                return Next::Send(state.queue.pop_front().expect("front was just checked"));
            }
            state = self.changed.wait_timeout(state, wait).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Writes messages until the outbox is closed or the client is gone.
    /// `resync` is called with a session that needs a new snapshot.
    pub fn write_to<W: Write>(&self, out: &mut W, resync: impl Fn(u64)) -> Result<(), ProtoError> {
        let mut not_before = Instant::now();
        loop {
            match self.next(not_before) {
                Next::Send(msg) => {
                    write_frame(out, &msg)?;
                    out.flush()?;
                    if matches!(msg, TermMessage::Output { .. }) {
                        not_before = Instant::now() + MERGE_INTERVAL;
                    }
                }
                Next::Resync(id) => resync(id),
                Next::Closed => return Ok(()),
            }
        }
    }
}

fn is_progress(msg: &TermMessage) -> bool {
    matches!(msg, TermMessage::Progress { .. })
}

impl State {
    /// Unsent output bytes. A snapshot does not count: replacing a large one
    /// with another would never let the client catch up.
    fn backlog(&self, id: u64) -> usize {
        self.queue
            .iter()
            .map(|msg| match msg {
                TermMessage::Output { id: owner, data } if *owner == id => data.len(),
                _ => 0,
            })
            .sum()
    }

    fn drop_output(&mut self, id: u64) {
        self.queue.retain(
            |msg| !matches!(msg, TermMessage::Output { id: owner, .. } | TermMessage::Snapshot { id: owner, .. } if *owner == id),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next(outbox: &Outbox) -> Next {
        outbox.next(Instant::now())
    }

    fn output(id: u64, data: &[u8]) -> Next {
        Next::Send(TermMessage::Output { id, data: data.to_vec() })
    }

    #[test]
    fn output_is_merged_per_session_and_keeps_its_place() {
        let outbox = Outbox::default();
        outbox.push_output(1, b"a");
        outbox.push_output(1, b"b");
        outbox.push_output(2, b"c");
        outbox.push(TermMessage::Pong { seq: 1 });
        outbox.push_output(1, b"d");
        outbox.close();
        assert_eq!(next(&outbox), output(1, b"ab"));
        assert_eq!(next(&outbox), output(2, b"c"));
        assert_eq!(next(&outbox), Next::Send(TermMessage::Pong { seq: 1 }));
        assert_eq!(next(&outbox), output(1, b"d"));
        assert_eq!(next(&outbox), Next::Closed);
    }

    #[test]
    fn small_output_waits_for_more_but_other_messages_do_not() {
        let outbox = Outbox::default();
        let later = Instant::now() + Duration::from_millis(80);
        outbox.push_output(1, b"a");
        assert_eq!(outbox.next(later), output(1, b"a"));
        assert!(Instant::now() >= later);

        outbox.push(TermMessage::Pong { seq: 1 });
        assert_eq!(outbox.next(Instant::now() + Duration::from_secs(60)), Next::Send(TermMessage::Pong { seq: 1 }));
    }

    #[test]
    fn only_the_newest_list_and_wanted_progress_wait() {
        use sshr_proto::term::{ExternalProcess, ProgressState};
        let outbox = Outbox::default();
        outbox.push_external(Vec::new());
        outbox.push(TermMessage::Pong { seq: 1 });
        outbox.push_external(Vec::new());
        assert!(!outbox.has_progress());
        let process = ExternalProcess { pid: 1, started_at: 1 };
        outbox.push(TermMessage::Progress { process, reset: true, state: ProgressState::Live, items: Vec::new() });
        assert!(outbox.has_progress());
        outbox.forget_progress();
        outbox.close();
        assert_eq!(next(&outbox), Next::Send(TermMessage::Pong { seq: 1 }));
        assert_eq!(next(&outbox), Next::Send(TermMessage::ExternalSessions(Vec::new())));
        assert_eq!(next(&outbox), Next::Closed);
    }

    #[test]
    fn slow_client_gets_a_snapshot_instead_of_its_backlog() {
        let outbox = Outbox::default();
        let chunk = vec![b'x'; 1024 * 1024];
        (0..6).for_each(|_| outbox.push_output(1, &chunk));
        outbox.push_output(2, b"other");
        assert_eq!(next(&outbox), output(2, b"other"));
        assert_eq!(next(&outbox), Next::Resync(1));
        outbox.push_snapshot(1, b"screen".to_vec());
        outbox.push_output(1, b"after");
        assert_eq!(next(&outbox), Next::Send(TermMessage::Snapshot { id: 1, data: b"screen".to_vec() }));
        assert_eq!(next(&outbox), output(1, b"after"));
    }
}
