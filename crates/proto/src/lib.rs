//! sshr wire protocol: message types, framing, magic handshake prefix,
//! priority send queue, reader/writer threads and clipboard chunking.
//!
//! Typical use on either side:
//!
//! ```no_run
//! # use std::io::{Read, Write};
//! # fn demo<R, W>(input: R, output: W) -> Result<(), sshr_proto::ProtoError>
//! # where
//! #     R: Read + Send + 'static,
//! #     W: Write + sshr_proto::ShutdownWrite + Send + 'static,
//! # {
//! use sshr_proto::{Connection, FrameReader, Message};
//! let mut reader = FrameReader::new(input);
//! let skipped = reader.find_magic()?; // client side only
//! // When the writer finishes it calls `shutdown_write`, so the peer sees EOF
//! // even if the reader still holds another handle to the same stream.
//! let conn = Connection::spawn(reader, output);
//! conn.queue.send(Message::RequestKeyframe).ok();
//! while let Ok(msg) = conn.incoming.recv() { /* handle */ let _ = (msg, skipped); }
//! let (_read_result, _write_result) = conn.join();
//! # Ok(()) }
//! ```

mod clipboard;
#[cfg(feature = "dialog")]
pub mod dialog;
mod error;
mod frame;
pub mod host_command;
pub mod keymap;
/// Not built for Android: apps there only connect over SSH, and its libc has no `getpeereid`.
#[cfg(any(all(unix, not(target_os = "android")), windows))]
pub mod local_ipc;
#[cfg(feature = "logging")]
pub mod logging;
mod message;
pub mod paths;
pub mod process;
mod queue;
#[cfg(feature = "test-support")]
pub mod test_support;
pub mod term;
pub mod time;
mod transport;
#[cfg(windows)]
pub mod win_str;

use std::time::Duration;

pub use clipboard::{split_clipboard, ClipboardAssembler, ClipboardData};
pub use error::{ProtoError, QueueClosed, TrySendError};
pub use frame::{encode_frame, peek_hello_version, write_frame, write_magic, write_magic_for, FrameReader, WireMessage};
pub use message::{
    ClipboardChunk, ClipboardKind, DisplayInfo, Hello, HelloAck, Message, MouseButtonKind, NoticeKind, Os,
    Permissions, Priority, Quality, ScrollUnit, VideoFrame,
};
pub use queue::{send_queue, QueueReceiver, SendQueue};
pub use term::{TermMessage, TERM_MAGIC, TERM_PROTO_VERSION};
pub use transport::{spawn_reader, spawn_writer, Connection, JoinResult, PendingJoin, ShutdownWrite};

/// Re-exported so downstream crates use the same channel type as `Connection::incoming`.
pub use crossbeam_channel;

/// Bumped on any incompatible change to `Message`.
pub const PROTO_VERSION: u32 = 3;

/// Sent by the host before the first frame; lets the client skip shell banner noise.
pub const MAGIC: [u8; 6] = *b"SSHR\x00\x01";

/// The magic must start within this many bytes of the stream.
pub const MAGIC_SEARCH_LIMIT: usize = 64 * 1024;

/// Upper bound for one encoded message (length prefix excluded).
pub const MAX_FRAME_LEN: usize = 16 * 1024 * 1024;

/// Max queued, not-yet-written video frames; encoders only encode when below this.
pub const VIDEO_QUEUE_CAPACITY: usize = 2;

/// Max payload bytes per `ClipboardChunk`.
pub const CLIPBOARD_CHUNK_SIZE: usize = 256 * 1024;

/// Clipboard contents larger than this are not synced.
pub const MAX_CLIPBOARD_LEN: usize = 32 * 1024 * 1024;

/// Client sends `Ping` at this interval.
pub const PING_INTERVAL: Duration = Duration::from_secs(2);

/// Connection is considered dead after this long without any incoming message.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(15);
