//! Sync rules: when to send the local clipboard and how to apply the peer's.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use sshr_proto::{ClipboardAssembler, ClipboardChunk, ClipboardData, MAX_CLIPBOARD_LEN};

use crate::backend::{read_content, write_content, ClipboardBackend, ClipboardBusy, ClipboardContent};

/// Polls an empty clipboard is read again before its change is given up.
/// Programs clear the clipboard first and then write to it, and on macOS only
/// clearing changes the count, so a poll in between finds nothing yet.
const EMPTY_POLLS: u32 = 10;

/// Decides what to send and applies what arrives, for one clipboard.
///
/// Loop prevention: after writing peer content the engine records the
/// clipboard's change count, so the next poll does not report our own write
/// as a local change. Content identical to the last sent or received payload
/// is never sent or written again.
pub struct SyncEngine<B> {
    backend: B,
    /// Change count already handled (seen by a poll or produced by our write).
    seen_count: i64,
    /// Polls in a row that found the clipboard empty, and its change count then.
    empty_polls: (i64, u32),
    /// Hash of the last content sent to or received from the peer.
    last_hash: Option<u64>,
    next_seq: u64,
    assembler: ClipboardAssembler,
}

impl<B: ClipboardBackend> SyncEngine<B> {
    /// Takes the current clipboard as the baseline; it is not sent.
    pub fn new(mut backend: B) -> Self {
        let seen_count = backend.change_count();
        SyncEngine { backend, seen_count, empty_polls: (seen_count, 0), last_hash: None, next_seq: 1, assembler: ClipboardAssembler::new() }
    }

    pub fn backend(&mut self) -> &mut B {
        &mut self.backend
    }

    /// Checks for a local change. Returns the payload to send, if any.
    pub fn poll(&mut self) -> Option<ClipboardData> {
        let count = self.backend.change_count();
        if count == self.seen_count {
            return None;
        }
        let read = read_content(&mut self.backend);
        if let Err(e) = &read {
            if e.is::<ClipboardBusy>() {
                // Keep the old count so the next poll reads this change again.
                tracing::debug!(change_count = count, "clipboard busy, retrying next poll");
                return None;
            }
        }
        if matches!(read, Ok(None)) && self.may_still_be_written(count) {
            return None;
        }
        // Other outcomes, errors included, consume the change so bad data is not reread.
        self.seen_count = count;
        let content = match read {
            Ok(Some(content)) => content,
            Ok(None) => {
                tracing::debug!(change_count = count, "clipboard changed but holds no text or image");
                return None;
            }
            Err(e) => {
                tracing::warn!(error = %e, "reading clipboard failed");
                return None;
            }
        };
        let (kind, bytes) = (content.kind, content.data.len());
        if bytes > MAX_CLIPBOARD_LEN {
            tracing::warn!(?kind, bytes, limit = MAX_CLIPBOARD_LEN, "clipboard too large, not syncing");
            return None;
        }
        if !self.remember(&content) {
            tracing::debug!(?kind, bytes, "clipboard content unchanged, not sending");
            return None;
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        tracing::info!(seq, ?kind, bytes, "local clipboard changed");
        Some(ClipboardData { seq, kind, data: content.data })
    }

    /// Counts a poll that found the clipboard empty; whether to look again.
    fn may_still_be_written(&mut self, count: i64) -> bool {
        let earlier = if self.empty_polls.0 == count { self.empty_polls.1 } else { 0 };
        self.empty_polls = (count, earlier + 1);
        earlier + 1 < EMPTY_POLLS
    }

    /// Feeds one chunk from the peer; applies the payload once complete.
    pub fn on_remote_chunk(&mut self, chunk: ClipboardChunk) {
        match self.assembler.push(chunk) {
            Ok(Some(data)) => self.apply_remote(data),
            Ok(None) => {}
            Err(e) => tracing::warn!(error = %e, "bad clipboard chunk"),
        }
    }

    /// Writes a complete payload from the peer to the local clipboard.
    pub fn apply_remote(&mut self, data: ClipboardData) {
        let (seq, kind, bytes) = (data.seq, data.kind, data.data.len());
        tracing::info!(seq, ?kind, bytes, "clipboard received");
        let content = ClipboardContent { kind: data.kind, data: data.data };
        let previous = self.last_hash;
        if !self.remember(&content) {
            tracing::debug!(seq, "received clipboard matches the last synced content, not writing");
            return;
        }
        match write_content(&mut self.backend, &content) {
            Ok(()) => self.seen_count = self.backend.change_count(),
            Err(e) => {
                self.last_hash = previous;
                tracing::warn!(seq, ?kind, bytes, error = %e, "writing clipboard failed");
            }
        }
    }

    /// Records `content` as the last synced one. Returns false if it already was.
    fn remember(&mut self, content: &ClipboardContent) -> bool {
        let hash = content_hash(content);
        if self.last_hash == Some(hash) {
            return false;
        }
        self.last_hash = Some(hash);
        true
    }
}

fn content_hash(content: &ClipboardContent) -> u64 {
    let mut hasher = DefaultHasher::new();
    content.kind.hash(&mut hasher);
    content.data.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use sshr_proto::{split_clipboard, ClipboardKind};

    use super::*;
    use crate::test_support::FakeClipboard;

    fn engine() -> (FakeClipboard, SyncEngine<FakeClipboard>) {
        let fake = FakeClipboard::default();
        (fake.clone(), SyncEngine::new(fake))
    }

    fn data(seq: u64, kind: ClipboardKind, bytes: &[u8]) -> ClipboardData {
        ClipboardData { seq, kind, data: bytes.to_vec() }
    }

    #[test]
    fn baseline_is_not_sent_and_changes_are() {
        let fake = FakeClipboard::default();
        fake.set(Some("old"), None);
        let mut engine = SyncEngine::new(fake.clone());
        assert_eq!(engine.poll(), None);
        fake.set(Some("new"), None);
        assert_eq!(engine.poll(), Some(data(1, ClipboardKind::Text, b"new")));
        assert_eq!(engine.poll(), None, "same change count is reported once");
        fake.set(Some("newer"), None);
        assert_eq!(engine.poll().unwrap().seq, 2);
    }

    #[test]
    fn busy_read_is_retried_and_other_errors_are_not() {
        let (fake, mut engine) = engine();
        fake.set(Some("copied"), None);
        fake.fail_reads(1, true);
        assert_eq!(engine.poll(), None, "busy clipboard is skipped this round");
        assert_eq!(engine.poll(), Some(data(1, ClipboardKind::Text, b"copied")));

        fake.set(Some("broken"), None);
        fake.fail_reads(1, false);
        assert_eq!(engine.poll(), None);
        assert_eq!(engine.poll(), None, "a non-busy failure is not reread");
    }

    #[test]
    fn empty_clipboard_is_read_again_for_a_while() {
        let (fake, mut engine) = engine();
        fake.set(None, None);
        assert_eq!(engine.poll(), None);
        fake.fill("written after clearing");
        assert_eq!(engine.poll().unwrap().data, b"written after clearing");

        // Holds something else, such as files: not read forever.
        fake.set(None, None);
        (0..EMPTY_POLLS).for_each(|_| assert_eq!(engine.poll(), None));
        fake.fill("too late");
        assert_eq!(engine.poll(), None);
    }

    #[test]
    fn remote_write_is_not_echoed_back() {
        let (fake, mut engine) = engine();
        engine.apply_remote(data(7, ClipboardKind::Text, b"from peer"));
        assert_eq!(fake.text().as_deref(), Some("from peer"));
        assert_eq!(fake.writes(), 1);
        assert_eq!(engine.poll(), None);
        // A later local copy is still picked up.
        fake.set(Some("local"), None);
        assert_eq!(engine.poll().unwrap().data, b"local");
    }

    #[test]
    fn same_content_is_not_resent_or_rewritten() {
        let (fake, mut engine) = engine();
        fake.set(Some("x"), None);
        assert!(engine.poll().is_some());
        fake.set(Some("x"), None);
        assert_eq!(engine.poll(), None, "copying the same text again is not resent");
        engine.apply_remote(data(1, ClipboardKind::Text, b"x"));
        assert_eq!(fake.writes(), 0, "peer echo of our own content is not written");
        engine.apply_remote(data(2, ClipboardKind::Text, b"y"));
        fake.set(Some("y"), None);
        assert_eq!(engine.poll(), None, "content just received is not sent back");
    }

    #[test]
    fn oversized_content_is_not_sent() {
        let (fake, mut engine) = engine();
        fake.set(None, Some(&vec![0; MAX_CLIPBOARD_LEN + 1]));
        assert_eq!(engine.poll(), None);
        fake.set(None, Some(&[1, 2, 3]));
        assert_eq!(engine.poll().unwrap().seq, 1, "seq only advances for sent payloads");
    }

    #[test]
    fn image_takes_priority_over_text() {
        let (fake, mut engine) = engine();
        fake.set(Some("caption"), Some(b"png bytes"));
        let sent = engine.poll().unwrap();
        assert_eq!((sent.kind, sent.data.as_slice()), (ClipboardKind::Png, &b"png bytes"[..]));
    }

    #[test]
    fn chunks_are_assembled_and_failed_writes_retried() {
        let (fake, mut engine) = engine();
        fake.fail_writes(true);
        engine.apply_remote(data(1, ClipboardKind::Png, b"img"));
        assert_eq!(fake.writes(), 0);
        fake.fail_writes(false);
        for chunk in split_clipboard(2, ClipboardKind::Png, b"img").unwrap() {
            engine.on_remote_chunk(chunk);
        }
        assert_eq!(fake.png().as_deref(), Some(&b"img"[..]));
    }

    #[test]
    fn invalid_utf8_text_is_rejected() {
        let (fake, mut engine) = engine();
        engine.apply_remote(data(1, ClipboardKind::Text, &[0xff, 0xfe]));
        assert_eq!(fake.writes(), 0);
    }
}
