//! Framing: `u32 big-endian length | postcard(message)`, for any `WireMessage`.

use std::io::{self, Read, Write};
use std::marker::PhantomData;

use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::{Hello, Message, Os, ProtoError, Quality, MAGIC, MAGIC_SEARCH_LIMIT, MAX_FRAME_LEN, PROTO_VERSION, TERM_MAGIC};

const LEN_PREFIX: usize = 4;
const READ_CHUNK: usize = 64 * 1024;
const NOISE_PREVIEW: usize = 256;
const SHRINK_ABOVE: usize = 4 * READ_CHUNK;
/// postcard variant index of `Hello`, the first variant of every protocol.
const HELLO_VARIANT: u32 = 0;
/// Magics of all protocols; finding another one than expected means the
/// stream belongs to the other channel.
const ALL_MAGICS: [[u8; 6]; 2] = [MAGIC, TERM_MAGIC];

/// The message type of one protocol. Its variant 0 is `Hello`, whose first
/// field is `proto_version`.
pub trait WireMessage: Serialize + DeserializeOwned {
    /// Written by the host before its first frame.
    const MAGIC: [u8; 6];
    const PROTO_VERSION: u32;

    /// A `Hello` that carries only `proto_version`.
    fn placeholder_hello(proto_version: u32) -> Self;
}

impl WireMessage for Message {
    const MAGIC: [u8; 6] = MAGIC;
    const PROTO_VERSION: u32 = PROTO_VERSION;

    fn placeholder_hello(proto_version: u32) -> Self {
        Message::Hello(Hello { proto_version, display: 0, quality: Quality::default(), fps: 0, client_os: Os::Other })
    }
}

/// Protocol version of a `Hello` frame body written by any protocol version.
/// Relies on what every version keeps fixed: `Hello` is variant 0
/// and `proto_version` is its first field. `None` if the body is not a `Hello`.
pub fn peek_hello_version(body: &[u8]) -> Option<u32> {
    let ((variant, version), _) = postcard::take_from_bytes::<(u32, u32)>(body).ok()?;
    (variant == HELLO_VARIANT).then_some(version)
}

/// Serializes `msg` into a complete frame including the length prefix.
pub fn encode_frame<M: Serialize>(msg: &M) -> Result<Vec<u8>, ProtoError> {
    let mut out = vec![0u8; LEN_PREFIX];
    out = postcard::to_extend(msg, out).map_err(ProtoError::Encode)?;
    let len = out.len() - LEN_PREFIX;
    if len > MAX_FRAME_LEN {
        return Err(ProtoError::FrameTooLarge { len, limit: MAX_FRAME_LEN });
    }
    out[..LEN_PREFIX].copy_from_slice(&(len as u32).to_be_bytes());
    Ok(out)
}

/// Encodes and writes one frame. Does not flush.
pub fn write_frame<W: Write + ?Sized, M: Serialize>(w: &mut W, msg: &M) -> Result<(), ProtoError> {
    w.write_all(&encode_frame(msg)?)?;
    Ok(())
}

/// Writes the 6-byte magic of the remote desktop protocol and flushes.
pub fn write_magic<W: Write + ?Sized>(w: &mut W) -> io::Result<()> {
    write_magic_for::<Message, W>(w)
}

/// Writes the 6-byte magic of `M`'s protocol and flushes.
pub fn write_magic_for<M: WireMessage, W: Write + ?Sized>(w: &mut W) -> io::Result<()> {
    w.write_all(&M::MAGIC)?;
    w.flush()
}

/// Buffered frame reader over any byte stream; handles frames split across
/// reads and several frames arriving in one read. `M` is the protocol's
/// message type. After a read error such as `WouldBlock` it can continue
/// where it stopped.
pub struct FrameReader<R, M = Message> {
    inner: R,
    /// Storage; only `buf[start..end]` holds unconsumed data.
    buf: Vec<u8>,
    start: usize,
    end: usize,
    /// See `with_version_probe`.
    probe_hello: bool,
    message: PhantomData<fn() -> M>,
}

impl<R: Read> FrameReader<R> {
    /// Reader of the remote desktop protocol; `for_messages` serves the others.
    pub fn new(inner: R) -> Self {
        FrameReader::for_messages(inner)
    }
}

impl<R: Read, M: WireMessage> FrameReader<R, M> {
    pub fn for_messages(inner: R) -> Self {
        FrameReader { inner, buf: Vec::new(), start: 0, end: 0, probe_hello: false, message: PhantomData }
    }

    /// A `Hello` from another protocol version that fails to decode is returned
    /// as a `Hello` carrying only its `proto_version` (other fields are
    /// placeholders), so the host can answer with a version mismatch error
    /// instead of dropping the connection.
    pub fn with_version_probe(mut self) -> Self {
        self.probe_hello = true;
        self
    }

    pub fn get_ref(&self) -> &R {
        &self.inner
    }

    pub fn get_mut(&mut self) -> &mut R {
        &mut self.inner
    }

    /// Consumes bytes up to and including the magic and returns how many bytes
    /// preceded it. Fails if the magic does not start within `MAGIC_SEARCH_LIMIT`,
    /// or if another protocol's magic comes first.
    pub fn find_magic(&mut self) -> Result<usize, ProtoError> {
        // Offset (relative to `start`) where the next search resumes; earlier
        // positions were already ruled out.
        let mut from = 0;
        loop {
            let avail = &self.buf[self.start..self.end];
            let found = avail[from..].windows(MAGIC.len()).position(|w| ALL_MAGICS.iter().any(|m| w == m));
            if let Some(i) = found.map(|j| from + j) {
                if avail[i..i + MAGIC.len()] != M::MAGIC {
                    return Err(ProtoError::WrongChannel);
                }
                if i > MAGIC_SEARCH_LIMIT {
                    return Err(ProtoError::MagicNotFound { scanned: i });
                }
                log_noise(&avail[..i]);
                self.start += i + MAGIC.len();
                return Ok(i);
            }
            let scanned = avail.len();
            from = scanned.saturating_sub(MAGIC.len() - 1);
            if scanned >= MAGIC_SEARCH_LIMIT + MAGIC.len() {
                return Err(ProtoError::MagicNotFound { scanned });
            }
            if self.fill(1)? == 0 {
                return Err(ProtoError::MagicNotFound { scanned });
            }
        }
    }

    /// Reads the next message. `Ok(None)` means the stream ended cleanly on a
    /// frame boundary; EOF inside a frame is `TruncatedFrame`.
    pub fn read_message(&mut self) -> Result<Option<M>, ProtoError> {
        loop {
            let need = match self.frame_len()? {
                Some(len) if self.available() >= LEN_PREFIX + len => {
                    return self.take_frame(len).map(Some);
                }
                Some(len) => LEN_PREFIX + len - self.available(),
                None => LEN_PREFIX - self.available(),
            };
            if self.fill(need)? == 0 {
                return match self.available() {
                    0 => Ok(None),
                    _ => Err(ProtoError::TruncatedFrame),
                };
            }
        }
    }

    fn available(&self) -> usize {
        self.end - self.start
    }

    /// Length of the next frame body once its prefix is buffered; rejects
    /// oversized frames before any of the body is read.
    fn frame_len(&self) -> Result<Option<usize>, ProtoError> {
        if self.available() < LEN_PREFIX {
            return Ok(None);
        }
        let prefix = &self.buf[self.start..self.start + LEN_PREFIX];
        let len = u32::from_be_bytes(prefix.try_into().expect("4-byte slice")) as usize;
        if len > MAX_FRAME_LEN {
            return Err(ProtoError::FrameTooLarge { len, limit: MAX_FRAME_LEN });
        }
        Ok(Some(len))
    }

    fn take_frame(&mut self, len: usize) -> Result<M, ProtoError> {
        let body_start = self.start + LEN_PREFIX;
        let body = &self.buf[body_start..body_start + len];
        let msg = match postcard::take_from_bytes(body) {
            Ok((msg, [])) => msg,
            Ok((_, rest)) => self.foreign_hello(body).ok_or(ProtoError::TrailingBytes { len: rest.len() })?,
            Err(e) => self.foreign_hello(body).ok_or(ProtoError::Decode(e))?,
        };
        self.start = body_start + len;
        self.release_if_drained();
        Ok(msg)
    }

    /// Placeholder `Hello` for an undecodable frame that is a `Hello` of another version.
    fn foreign_hello(&self, body: &[u8]) -> Option<M> {
        let version = peek_hello_version(body).filter(|&v| self.probe_hello && v != M::PROTO_VERSION)?;
        tracing::warn!(version, "hello from another protocol version");
        Some(M::placeholder_hello(version))
    }

    /// Rewinds an empty buffer and frees memory left over from an unusually large frame.
    fn release_if_drained(&mut self) {
        if self.start != self.end {
            return;
        }
        self.start = 0;
        self.end = 0;
        if self.buf.len() > SHRINK_ABOVE {
            self.buf = Vec::new();
        }
    }

    /// Performs one read into the buffer after making room for at least `need`
    /// more bytes. Data is moved to the front only when the tail lacks room,
    /// so each byte is copied at most once.
    fn fill(&mut self, need: usize) -> io::Result<usize> {
        if self.buf.len() - self.end < need {
            self.buf.copy_within(self.start..self.end, 0);
            self.end -= self.start;
            self.start = 0;
            if self.buf.len() - self.end < need {
                self.buf.resize(self.end + need.max(READ_CHUNK), 0);
            }
        }
        loop {
            match self.inner.read(&mut self.buf[self.end..]) {
                Ok(n) => {
                    self.end += n;
                    return Ok(n);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }
}

fn log_noise(noise: &[u8]) {
    if noise.is_empty() {
        return;
    }
    let preview = String::from_utf8_lossy(&noise[..noise.len().min(NOISE_PREVIEW)]);
    tracing::warn!(bytes = noise.len(), preview = %preview, "discarded bytes before stream magic");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ClipboardChunk, ClipboardKind, DisplayInfo, Hello, HelloAck, NoticeKind, Os, Permissions, Quality, VideoFrame,
    };

    /// Yields the underlying bytes in fixed-size pieces to simulate partial reads.
    struct Trickle {
        data: Vec<u8>,
        pos: usize,
        step: usize,
    }

    impl Read for Trickle {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let n = self.step.min(out.len()).min(self.data.len() - self.pos);
            out[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    fn sample_messages() -> Vec<Message> {
        vec![
            Message::Hello(Hello::new(1, Quality::High, 30)),
            Message::Hello(Hello { client_os: Os::Windows, ..Hello::new(0, Quality::Standard, 0) }),
            Message::HelloAck(HelloAck {
                proto_version: crate::PROTO_VERSION,
                displays: vec![DisplayInfo { id: 3, width_pt: 1920, height_pt: 1080, scale: 1.5 }],
                permissions: Permissions { screen: true, accessibility: false },
                host_os: Os::Windows,
                host_version: "0.3.0".into(),
            }),
            Message::HostNotice { kind: NoticeKind::CaptureBlocked },
            Message::HostNotice { kind: NoticeKind::CaptureResumed },
            Message::SetVideo { quality: Quality::Original, fps: 60 },
            Message::VideoFrame(VideoFrame {
                seq: 7,
                capture_ts_us: 123,
                keyframe: true,
                width: 1920,
                height: 1080,
                data: (0..200_000u32).map(|i| i as u8).collect(),
            }),
            Message::MouseMove { x: 0.25, y: 0.75 },
            Message::ClipboardChunk(ClipboardChunk {
                seq: 1,
                kind: ClipboardKind::Text,
                total_len: 3,
                offset: 0,
                data: b"abc".to_vec(),
            }),
            Message::Bye { message: "done".into() },
        ]
    }

    fn concat_frames(msgs: &[Message]) -> Vec<u8> {
        msgs.iter().flat_map(|m| encode_frame(m).unwrap()).collect()
    }

    fn read_all<R: Read>(reader: &mut FrameReader<R>) -> Vec<Message> {
        std::iter::from_fn(|| reader.read_message().unwrap()).collect()
    }

    /// Body of a version 2 `Hello`: the v3 layout without `client_os`.
    fn v2_hello_body() -> Vec<u8> {
        #[derive(serde::Serialize)]
        enum OldMessage {
            Hello { proto_version: u32, display: u32, quality: Quality, fps: u32 },
        }
        postcard::to_allocvec(&OldMessage::Hello { proto_version: 2, display: 0, quality: Quality::High, fps: 30 }).unwrap()
    }

    fn frame_of(body: &[u8]) -> Vec<u8> {
        let mut out = (body.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn peek_hello_version_reads_any_version() {
        let current = encode_frame(&Message::Hello(Hello::new(1, Quality::High, 30))).unwrap();
        assert_eq!(peek_hello_version(&current[LEN_PREFIX..]), Some(PROTO_VERSION));
        let other = Hello { proto_version: 7, ..Hello::new(0, Quality::Standard, 0) };
        let other = encode_frame(&Message::Hello(other)).unwrap();
        assert_eq!(peek_hello_version(&other[LEN_PREFIX..]), Some(7));
        assert_eq!(peek_hello_version(&v2_hello_body()), Some(2));
        let ping = encode_frame(&Message::Ping { ts_us: 5 }).unwrap();
        assert_eq!(peek_hello_version(&ping[LEN_PREFIX..]), None);
        assert_eq!(peek_hello_version(&[]), None);
        assert_eq!(peek_hello_version(&[0]), None);
    }

    #[test]
    fn version_probe_turns_old_hello_into_placeholder() {
        let mut bytes = frame_of(&v2_hello_body());
        bytes.extend(encode_frame(&Message::Ping { ts_us: 9 }).unwrap());
        let mut reader = FrameReader::new(io::Cursor::new(bytes.clone())).with_version_probe();
        match reader.read_message().unwrap() {
            Some(Message::Hello(h)) => assert_eq!((h.proto_version, h.client_os), (2, Os::Other)),
            other => panic!("expected placeholder Hello, got {other:?}"),
        }
        assert_eq!(reader.read_message().unwrap(), Some(Message::Ping { ts_us: 9 }));

        let mut plain = FrameReader::new(io::Cursor::new(bytes));
        assert!(matches!(plain.read_message(), Err(ProtoError::Decode(_))));
    }

    /// A newer `Hello` with extra fields also becomes a placeholder; a broken
    /// frame claiming the current version stays an error.
    #[test]
    fn version_probe_limits() {
        let mut newer = encode_frame(&Message::Hello(Hello { proto_version: 9, ..Hello::new(0, Quality::High, 30) })).unwrap();
        newer.push(0x01);
        let len = (newer.len() - LEN_PREFIX) as u32;
        newer[..LEN_PREFIX].copy_from_slice(&len.to_be_bytes());
        let mut reader = FrameReader::new(io::Cursor::new(newer)).with_version_probe();
        assert!(matches!(reader.read_message(), Ok(Some(Message::Hello(h))) if h.proto_version == 9));

        let truncated = frame_of(&[0, PROTO_VERSION as u8]);
        let mut reader = FrameReader::new(io::Cursor::new(truncated)).with_version_probe();
        assert!(matches!(reader.read_message(), Err(ProtoError::Decode(_))));
    }

    #[test]
    fn round_trip_coalesced_frames() {
        let msgs = sample_messages();
        let mut reader = FrameReader::new(io::Cursor::new(concat_frames(&msgs)));
        assert_eq!(read_all(&mut reader), msgs);
    }

    #[test]
    fn round_trip_partial_reads() {
        let msgs = sample_messages();
        for step in [1, 3, 4, 5, 1000] {
            let src = Trickle { data: concat_frames(&msgs), pos: 0, step };
            assert_eq!(read_all(&mut FrameReader::new(src)), msgs, "step {step}");
        }
    }

    #[test]
    fn trailing_bytes_in_frame_rejected() {
        let mut bytes = encode_frame(&Message::Ping { ts_us: 1 }).unwrap();
        bytes.push(0);
        let len = (bytes.len() - LEN_PREFIX) as u32;
        bytes[..LEN_PREFIX].copy_from_slice(&len.to_be_bytes());
        let mut reader = FrameReader::new(io::Cursor::new(bytes));
        assert!(matches!(reader.read_message(), Err(ProtoError::TrailingBytes { len: 1 })));
    }

    #[test]
    fn truncated_frame_is_error() {
        let mut bytes = encode_frame(&Message::Ping { ts_us: 99 }).unwrap();
        bytes.pop();
        let mut reader = FrameReader::new(io::Cursor::new(bytes));
        assert!(matches!(reader.read_message(), Err(ProtoError::TruncatedFrame)));
    }

    #[test]
    fn oversized_frame_rejected_on_read() {
        let mut bytes = ((MAX_FRAME_LEN + 1) as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(&[0; 16]);
        let mut reader = FrameReader::new(io::Cursor::new(bytes));
        assert!(matches!(reader.read_message(), Err(ProtoError::FrameTooLarge { .. })));
    }

    #[test]
    fn oversized_frame_rejected_on_encode() {
        let msg = Message::VideoFrame(VideoFrame {
            seq: 0,
            capture_ts_us: 0,
            keyframe: false,
            width: 1,
            height: 1,
            data: vec![0; MAX_FRAME_LEN + 1],
        });
        assert!(matches!(encode_frame(&msg), Err(ProtoError::FrameTooLarge { .. })));
    }

    #[test]
    fn magic_after_noise() {
        let noise = b"Last login: today\nSSH welcome SSHR\x00 banner\n".to_vec();
        let mut bytes = noise.clone();
        bytes.extend_from_slice(&MAGIC);
        bytes.extend(concat_frames(&[Message::RequestKeyframe]));
        let src = Trickle { data: bytes, pos: 0, step: 2 };
        let mut reader = FrameReader::new(src);
        assert_eq!(reader.find_magic().unwrap(), noise.len());
        assert_eq!(reader.read_message().unwrap(), Some(Message::RequestKeyframe));
    }

    #[test]
    fn magic_without_noise() {
        let mut bytes = Vec::new();
        write_magic(&mut bytes).unwrap();
        write_frame(&mut bytes, &Message::ReleaseAll).unwrap();
        let mut reader = FrameReader::new(io::Cursor::new(bytes));
        assert_eq!(reader.find_magic().unwrap(), 0);
        assert_eq!(reader.read_message().unwrap(), Some(Message::ReleaseAll));
    }

    #[test]
    fn magic_beyond_limit_rejected() {
        let mut bytes = vec![b'x'; MAGIC_SEARCH_LIMIT + 100];
        bytes.extend_from_slice(&MAGIC);
        let mut reader = FrameReader::new(io::Cursor::new(bytes));
        assert!(matches!(reader.find_magic(), Err(ProtoError::MagicNotFound { .. })));
    }

    #[test]
    fn magic_missing_before_eof() {
        let mut reader = FrameReader::new(io::Cursor::new(b"bash: sshr-host: not found\n".to_vec()));
        assert!(matches!(reader.find_magic(), Err(ProtoError::MagicNotFound { .. })));
    }
}
