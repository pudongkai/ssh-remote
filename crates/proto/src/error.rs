use crate::Message;

/// Errors from framing, magic search and the reader thread.
#[derive(Debug, thiserror::Error)]
pub enum ProtoError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("frame of {len} bytes exceeds limit of {limit} bytes")]
    FrameTooLarge { len: usize, limit: usize },
    #[error("failed to encode message: {0}")]
    Encode(#[source] postcard::Error),
    #[error("failed to decode message: {0}")]
    Decode(#[source] postcard::Error),
    #[error("frame has {len} trailing bytes after the message")]
    TrailingBytes { len: usize },
    #[error("stream ended in the middle of a frame")]
    TruncatedFrame,
    #[error("magic not found in the first {scanned} bytes")]
    MagicNotFound { scanned: usize },
    #[error("connected to the wrong channel: the magic belongs to another protocol")]
    WrongChannel,
    #[error("bad clipboard chunk: {0}")]
    Clipboard(String),
}

/// The queue was closed (writer gone or `close()` called).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("send queue closed")]
pub struct QueueClosed;

/// Returned by `SendQueue::try_send`; hands the message back to the caller.
#[derive(Debug, thiserror::Error)]
pub enum TrySendError {
    #[error("video queue full")]
    Full(Message),
    #[error("send queue closed")]
    Closed(Message),
}

impl TrySendError {
    pub fn into_inner(self) -> Message {
        match self {
            TrySendError::Full(m) | TrySendError::Closed(m) => m,
        }
    }
}
