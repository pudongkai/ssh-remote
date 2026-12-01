//! Three-lane priority send queue: Control > Clipboard > Video.
//!
//! Control and clipboard lanes are unbounded. The video lane holds at most
//! `VIDEO_QUEUE_CAPACITY` frames so the encoder can wait for room before
//! encoding, dropping raw frames instead of encoded ones when the link is slow.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::{Message, Priority, QueueClosed, TrySendError, VIDEO_QUEUE_CAPACITY};

#[derive(Default)]
struct Lanes {
    control: VecDeque<Message>,
    clipboard: VecDeque<Message>,
    video: VecDeque<Message>,
    closed: bool,
    senders: usize,
}

impl Lanes {
    fn lane(&mut self, p: Priority) -> &mut VecDeque<Message> {
        match p {
            Priority::Control => &mut self.control,
            Priority::Clipboard => &mut self.clipboard,
            Priority::Video => &mut self.video,
        }
    }

    fn pop(&mut self) -> Option<Message> {
        self.control
            .pop_front()
            .or_else(|| self.clipboard.pop_front())
            .or_else(|| self.video.pop_front())
    }

    fn is_empty(&self) -> bool {
        self.control.is_empty() && self.clipboard.is_empty() && self.video.is_empty()
    }

    fn video_has_space(&self) -> bool {
        self.video.len() < VIDEO_QUEUE_CAPACITY
    }
}

struct Shared {
    lanes: Mutex<Lanes>,
    /// Signalled when a message is queued or the queue closes.
    readable: Condvar,
    /// Signalled when a video slot frees up or the queue closes.
    video_space: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Lanes> {
        // A panic while holding the lock cannot leave the deques inconsistent.
        self.lanes.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn close(&self) {
        self.lock().closed = true;
        self.readable.notify_all();
        self.video_space.notify_all();
    }
}

/// Producer handle; cheap to clone. The queue closes when the last handle drops.
pub struct SendQueue {
    shared: Arc<Shared>,
}

/// Consumer handle used by the writer thread. Dropping it closes the queue.
pub struct QueueReceiver {
    shared: Arc<Shared>,
}

/// Closes the queue without counting as a producer, so it does not keep the writer alive.
pub(crate) struct QueueCloser {
    shared: Arc<Shared>,
}

impl QueueCloser {
    pub(crate) fn close(&self) {
        self.shared.close();
    }
}

/// Creates a connected producer/consumer pair.
pub fn send_queue() -> (SendQueue, QueueReceiver) {
    let shared = Arc::new(Shared {
        lanes: Mutex::new(Lanes { senders: 1, ..Lanes::default() }),
        readable: Condvar::new(),
        video_space: Condvar::new(),
    });
    (SendQueue { shared: shared.clone() }, QueueReceiver { shared })
}

impl SendQueue {
    /// Queues a message on its priority lane. Video blocks while its lane is full.
    pub fn send(&self, msg: Message) -> Result<(), QueueClosed> {
        let prio = msg.priority();
        let mut lanes = self.shared.lock();
        while prio == Priority::Video && !lanes.closed && !lanes.video_has_space() {
            lanes = self.shared.video_space.wait(lanes).unwrap_or_else(|e| e.into_inner());
        }
        self.push(lanes, prio, msg).map_err(|_| QueueClosed)
    }

    /// Non-blocking send; returns the message back if the video lane is full or closed.
    pub fn try_send(&self, msg: Message) -> Result<(), TrySendError> {
        let prio = msg.priority();
        let lanes = self.shared.lock();
        if prio == Priority::Video && !lanes.closed && !lanes.video_has_space() {
            return Err(TrySendError::Full(msg));
        }
        self.push(lanes, prio, msg).map_err(TrySendError::Closed)
    }

    /// Whether a video frame could be queued right now without blocking.
    pub fn has_video_space(&self) -> bool {
        let lanes = self.shared.lock();
        !lanes.closed && lanes.video_has_space()
    }

    /// Waits up to `timeout` for room in the video lane. `Ok(false)` on timeout.
    pub fn wait_video_space(&self, timeout: Duration) -> Result<bool, QueueClosed> {
        let deadline = Instant::now() + timeout;
        let mut lanes = self.shared.lock();
        loop {
            if lanes.closed {
                return Err(QueueClosed);
            }
            if lanes.video_has_space() {
                return Ok(true);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(false);
            }
            lanes = self.shared.video_space.wait_timeout(lanes, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Closes the queue: further sends fail; the writer drains what is queued, then exits.
    pub fn close(&self) {
        self.shared.close();
    }

    pub(crate) fn closer(&self) -> QueueCloser {
        QueueCloser { shared: self.shared.clone() }
    }

    pub fn is_closed(&self) -> bool {
        self.shared.lock().closed
    }

    fn push(&self, mut lanes: MutexGuard<'_, Lanes>, prio: Priority, msg: Message) -> Result<(), Message> {
        if lanes.closed {
            return Err(msg);
        }
        lanes.lane(prio).push_back(msg);
        drop(lanes);
        self.shared.readable.notify_one();
        Ok(())
    }
}

impl Clone for SendQueue {
    fn clone(&self) -> Self {
        self.shared.lock().senders += 1;
        SendQueue { shared: self.shared.clone() }
    }
}

impl Drop for SendQueue {
    fn drop(&mut self) {
        let mut lanes = self.shared.lock();
        lanes.senders -= 1;
        if lanes.senders == 0 {
            drop(lanes);
            self.shared.close();
        }
    }
}

impl QueueReceiver {
    /// Blocks for the highest-priority message. `None` once closed and drained.
    pub fn recv(&self) -> Option<Message> {
        let mut lanes = self.shared.lock();
        loop {
            if let Some(msg) = self.pop_locked(&mut lanes) {
                return Some(msg);
            }
            if lanes.closed {
                return None;
            }
            lanes = self.shared.readable.wait(lanes).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Non-blocking variant of `recv`.
    pub fn try_recv(&self) -> Option<Message> {
        let mut lanes = self.shared.lock();
        self.pop_locked(&mut lanes)
    }

    pub fn is_empty(&self) -> bool {
        self.shared.lock().is_empty()
    }

    fn pop_locked(&self, lanes: &mut Lanes) -> Option<Message> {
        let msg = lanes.pop()?;
        if msg.priority() == Priority::Video {
            self.shared.video_space.notify_all();
        }
        Some(msg)
    }
}

impl Drop for QueueReceiver {
    fn drop(&mut self) {
        self.shared.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClipboardChunk, ClipboardKind, VideoFrame};
    use std::thread;

    fn video(seq: u64) -> Message {
        Message::VideoFrame(VideoFrame { seq, capture_ts_us: 0, keyframe: false, width: 1, height: 1, data: vec![] })
    }

    fn clip(seq: u64) -> Message {
        Message::ClipboardChunk(ClipboardChunk { seq, kind: ClipboardKind::Text, total_len: 0, offset: 0, data: vec![] })
    }

    #[test]
    fn pops_by_priority_then_fifo() {
        let (tx, rx) = send_queue();
        tx.send(video(1)).unwrap();
        tx.send(clip(1)).unwrap();
        tx.send(video(2)).unwrap();
        tx.send(Message::Ping { ts_us: 1 }).unwrap();
        tx.send(clip(2)).unwrap();
        tx.send(Message::Ping { ts_us: 2 }).unwrap();
        let order: Vec<_> = std::iter::from_fn(|| rx.try_recv()).collect();
        assert_eq!(
            order,
            vec![Message::Ping { ts_us: 1 }, Message::Ping { ts_us: 2 }, clip(1), clip(2), video(1), video(2)]
        );
    }

    #[test]
    fn video_lane_is_bounded() {
        let (tx, rx) = send_queue();
        assert!(tx.has_video_space());
        tx.try_send(video(1)).unwrap();
        tx.try_send(video(2)).unwrap();
        assert!(!tx.has_video_space());
        assert!(matches!(tx.try_send(video(3)), Err(TrySendError::Full(_))));
        assert!(!tx.wait_video_space(Duration::from_millis(10)).unwrap());
        // Other lanes are unaffected by a full video lane.
        tx.try_send(clip(1)).unwrap();
        tx.try_send(Message::ReleaseAll).unwrap();
        assert_eq!(rx.recv(), Some(Message::ReleaseAll));
        assert_eq!(rx.recv(), Some(clip(1)));
        assert_eq!(rx.recv(), Some(video(1)));
        assert!(tx.has_video_space());
    }

    #[test]
    fn blocked_video_send_wakes_on_pop() {
        let (tx, rx) = send_queue();
        tx.send(video(1)).unwrap();
        tx.send(video(2)).unwrap();
        let tx2 = tx.clone();
        let producer = thread::spawn(move || tx2.send(video(3)));
        thread::sleep(Duration::from_millis(20));
        assert_eq!(rx.recv(), Some(video(1)));
        producer.join().unwrap().unwrap();
        assert_eq!(rx.recv(), Some(video(2)));
        assert_eq!(rx.recv(), Some(video(3)));
    }

    #[test]
    fn close_drains_then_ends() {
        let (tx, rx) = send_queue();
        tx.send(Message::Bye { message: String::new() }).unwrap();
        tx.close();
        assert_eq!(tx.send(Message::ReleaseAll), Err(QueueClosed));
        assert!(matches!(tx.wait_video_space(Duration::from_secs(1)), Err(QueueClosed)));
        assert!(rx.recv().is_some());
        assert_eq!(rx.recv(), None);
    }

    #[test]
    fn dropping_all_senders_closes() {
        let (tx, rx) = send_queue();
        let tx2 = tx.clone();
        drop(tx);
        tx2.send(Message::ReleaseAll).unwrap();
        drop(tx2);
        assert_eq!(rx.recv(), Some(Message::ReleaseAll));
        assert_eq!(rx.recv(), None);
    }

    #[test]
    fn dropping_receiver_fails_senders() {
        let (tx, rx) = send_queue();
        drop(rx);
        assert!(tx.is_closed());
        assert!(matches!(tx.try_send(video(1)), Err(TrySendError::Closed(_))));
    }
}
