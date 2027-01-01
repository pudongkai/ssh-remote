//! Runs a `SyncEngine` on a dedicated thread so pasteboard access and image
//! conversion never block a session's message loop.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::Result;
use crossbeam_channel::{bounded, unbounded, Receiver, RecvTimeoutError, Sender};
use sshr_proto::{split_clipboard, ClipboardChunk, ClipboardData, Message, SendQueue};

use crate::backend::ClipboardBackend;
use crate::engine::SyncEngine;
use crate::POLL_INTERVAL;

/// Longest wait for the video lane before queueing the next clipboard chunk anyway.
const PACE_TIMEOUT: Duration = Duration::from_millis(200);

/// Longest `spawn` waits for the clipboard to open. A clipboard that hangs
/// must not hold up the session.
const OPEN_TIMEOUT: Duration = Duration::from_secs(1);

/// Handle to the clipboard thread. Stops the thread on `stop` or drop.
pub struct ClipboardWorker {
    chunks: Option<Sender<ClipboardChunk>>,
    /// Set by `stop`; checked between chunks so a paced transfer ends early.
    stopping: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ClipboardWorker {
    /// Starts the thread. The backend is created on that thread, so it need
    /// not be `Send`. Returns once the current content is taken as the
    /// baseline, so everything copied afterwards is sent.
    pub fn spawn<B, F>(make_backend: F, outgoing: SendQueue) -> std::io::Result<Self>
    where
        B: ClipboardBackend,
        F: FnOnce() -> Result<B> + Send + 'static,
    {
        let (tx, rx) = unbounded::<ClipboardChunk>();
        let stopping = Arc::new(AtomicBool::new(false));
        let flag = stopping.clone();
        let (opened_tx, opened) = bounded::<()>(1);
        let thread = thread::Builder::new().name("sshr-clipboard".into()).spawn(move || {
            match make_backend() {
                Ok(backend) => {
                    let engine = SyncEngine::new(backend);
                    let _ = opened_tx.send(());
                    run(engine, &outgoing, &rx, &flag);
                }
                Err(e) => {
                    drop(opened_tx);
                    tracing::error!(error = %e, "clipboard unavailable; sync disabled");
                }
            }
            tracing::debug!("clipboard thread finished");
        })?;
        if opened.recv_timeout(OPEN_TIMEOUT) == Err(RecvTimeoutError::Timeout) {
            tracing::warn!(timeout = ?OPEN_TIMEOUT, "clipboard still opening; what is copied until then is not sent");
        }
        Ok(ClipboardWorker { chunks: Some(tx), stopping, thread: Some(thread) })
    }

    /// Hands a chunk received from the peer to the clipboard thread.
    pub fn push_chunk(&self, chunk: ClipboardChunk) {
        if let Some(tx) = &self.chunks {
            let _ = tx.send(chunk);
        }
    }

    /// Stops the thread and waits for it. Idempotent.
    pub fn stop(&mut self) {
        self.stopping.store(true, Ordering::Relaxed);
        self.chunks.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for ClipboardWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Thread body: polls the local clipboard and applies chunks from the peer
/// until stopped, the chunk sender is dropped, or the send queue closes.
fn run<B: ClipboardBackend>(mut engine: SyncEngine<B>, outgoing: &SendQueue, rx: &Receiver<ClipboardChunk>, stopping: &AtomicBool) {
    let mut next_poll = Instant::now() + POLL_INTERVAL;
    while !stopping.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now >= next_poll {
            if let Some(data) = engine.poll() {
                if send_paced(outgoing, &data, stopping) == Paced::Ended {
                    return;
                }
            }
            next_poll = Instant::now() + POLL_INTERVAL;
            continue;
        }
        match rx.recv_timeout(next_poll - now) {
            Ok(chunk) => engine.on_remote_chunk(chunk),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

#[derive(Debug, PartialEq)]
enum Paced {
    Sent,
    /// Queue closed or worker stopping; the thread should exit.
    Ended,
}

/// Queues `data` as chunks. Clipboard chunks outrank video in the send queue,
/// so before each further chunk this waits until the video lane has room:
/// on a slow link frames keep getting written between chunks instead of
/// waiting for the whole transfer. Gives up between chunks once `stopping` is set.
fn send_paced(queue: &SendQueue, data: &ClipboardData, stopping: &AtomicBool) -> Paced {
    let chunks = match split_clipboard(data.seq, data.kind, &data.data) {
        Ok(chunks) => chunks,
        Err(e) => {
            tracing::warn!(seq = data.seq, error = %e, "cannot send clipboard");
            return Paced::Sent;
        }
    };
    let mut count = 0usize;
    for (i, chunk) in chunks.enumerate() {
        if stopping.load(Ordering::Relaxed) {
            tracing::info!(seq = data.seq, sent = i, "clipboard transfer abandoned: stopping");
            return Paced::Ended;
        }
        let queued = (i == 0 || queue.wait_video_space(PACE_TIMEOUT).is_ok()) && queue.send(Message::ClipboardChunk(chunk)).is_ok();
        if !queued {
            tracing::info!(seq = data.seq, sent = i, "clipboard transfer abandoned: send queue closed");
            return Paced::Ended;
        }
        count += 1;
    }
    tracing::info!(seq = data.seq, kind = ?data.kind, bytes = data.data.len(), chunks = count, "clipboard sent");
    Paced::Sent
}

#[cfg(test)]
mod tests {
    use sshr_proto::{
        send_queue, ClipboardAssembler, ClipboardKind, QueueReceiver, VideoFrame, CLIPBOARD_CHUNK_SIZE, VIDEO_QUEUE_CAPACITY,
    };

    use super::*;
    use crate::test_support::FakeClipboard;

    fn video(seq: u64) -> Message {
        Message::VideoFrame(VideoFrame { seq, capture_ts_us: 0, keyframe: false, width: 2, height: 2, data: vec![0] })
    }

    fn recv_payload(rx: &QueueReceiver, within: Duration) -> Option<ClipboardData> {
        let deadline = Instant::now() + within;
        let mut asm = ClipboardAssembler::new();
        while Instant::now() < deadline {
            match rx.try_recv() {
                Some(Message::ClipboardChunk(c)) => {
                    if let Some(done) = asm.push(c).unwrap() {
                        return Some(done);
                    }
                }
                Some(other) => panic!("unexpected {other:?}"),
                None => thread::sleep(Duration::from_millis(10)),
            }
        }
        None
    }

    #[test]
    fn local_change_is_sent_and_remote_one_applied_without_echo() {
        let (queue, rx) = send_queue();
        let fake = FakeClipboard::default();
        let backend = fake.clone();
        let mut worker = ClipboardWorker::spawn(move || Ok(backend), queue).unwrap();

        let big = vec![7u8; CLIPBOARD_CHUNK_SIZE * 2 + 5];
        fake.set(None, Some(&big));
        let sent = recv_payload(&rx, Duration::from_secs(2)).expect("local change sent");
        assert_eq!((sent.kind, sent.data), (ClipboardKind::Png, big));

        for chunk in split_clipboard(1, ClipboardKind::Text, "远端".as_bytes()).unwrap() {
            worker.push_chunk(chunk);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while fake.text().as_deref() != Some("远端") {
            assert!(Instant::now() < deadline, "remote text not applied");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(recv_payload(&rx, POLL_INTERVAL * 3), None, "applied text must not be echoed");
        worker.stop();
    }

    #[test]
    fn copy_right_after_start_is_sent_even_if_the_thread_starts_late() {
        let (queue, rx) = send_queue();
        let fake = FakeClipboard::default();
        let backend = fake.clone();
        let slow_open = move || {
            thread::sleep(Duration::from_millis(200));
            Ok(backend)
        };
        let _worker = ClipboardWorker::spawn(slow_open, queue).unwrap();
        fake.set(Some("刚连上就复制"), None);
        let sent = recv_payload(&rx, Duration::from_secs(2)).expect("copy after start is sent");
        assert_eq!(sent.data, "刚连上就复制".as_bytes());
    }

    #[test]
    fn stop_interrupts_a_paced_transfer() {
        let (queue, rx) = send_queue();
        // A stalled link: the video lane stays full, so every chunk after the
        // first waits the full pacing timeout.
        for seq in 0..VIDEO_QUEUE_CAPACITY as u64 {
            queue.try_send(video(seq)).unwrap();
        }
        let fake = FakeClipboard::default();
        let backend = fake.clone();
        let mut worker = ClipboardWorker::spawn(move || Ok(backend), queue.clone()).unwrap();
        fake.set(None, Some(&vec![1u8; CLIPBOARD_CHUNK_SIZE * 40]));

        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            assert!(Instant::now() < deadline, "transfer never started");
            match rx.try_recv() {
                Some(Message::ClipboardChunk(_)) => break,
                // Popping a frame frees video room; put it back to keep the lane full.
                Some(frame) => queue.try_send(frame).unwrap(),
                None => thread::sleep(Duration::from_millis(10)),
            }
        }
        assert!(!queue.has_video_space());
        let start = Instant::now();
        worker.stop();
        let took = start.elapsed();
        assert!(took < PACE_TIMEOUT * 3, "stop took {took:?}");
        assert!(!queue.is_closed());
    }
}
