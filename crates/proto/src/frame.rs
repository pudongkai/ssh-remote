//! Framing: `u32 big-endian length | postcard(Message)`.

use std::io::{self, Read, Write};

use crate::{Message, ProtoError, MAGIC, MAGIC_SEARCH_LIMIT, MAX_FRAME_LEN};

const LEN_PREFIX: usize = 4;
const READ_CHUNK: usize = 64 * 1024;
const NOISE_PREVIEW: usize = 256;
const SHRINK_ABOVE: usize = 4 * READ_CHUNK;

/// Serializes `msg` into a complete frame including the length prefix.
pub fn encode_frame(msg: &Message) -> Result<Vec<u8>, ProtoError> {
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
pub fn write_frame<W: Write + ?Sized>(w: &mut W, msg: &Message) -> Result<(), ProtoError> {
    w.write_all(&encode_frame(msg)?)?;
    Ok(())
}

/// Writes the 6-byte stream magic and flushes.
pub fn write_magic<W: Write + ?Sized>(w: &mut W) -> io::Result<()> {
    w.write_all(&MAGIC)?;
    w.flush()
}

/// Buffered frame reader over any byte stream; handles frames split across
/// reads and several frames arriving in one read.
pub struct FrameReader<R> {
    inner: R,
    /// Storage; only `buf[start..end]` holds unconsumed data.
    buf: Vec<u8>,
    start: usize,
    end: usize,
}

impl<R: Read> FrameReader<R> {
    pub fn new(inner: R) -> Self {
        FrameReader { inner, buf: Vec::new(), start: 0, end: 0 }
    }

    pub fn get_ref(&self) -> &R {
        &self.inner
    }

    /// Consumes bytes up to and including the magic and returns how many bytes
    /// preceded it. Fails if the magic does not start within `MAGIC_SEARCH_LIMIT`.
    pub fn find_magic(&mut self) -> Result<usize, ProtoError> {
        // Offset (relative to `start`) where the next search resumes; earlier
        // positions were already ruled out.
        let mut from = 0;
        loop {
            let avail = &self.buf[self.start..self.end];
            let found = avail[from..].windows(MAGIC.len()).position(|w| w == MAGIC);
            if let Some(i) = found.map(|j| from + j) {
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
    pub fn read_message(&mut self) -> Result<Option<Message>, ProtoError> {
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

    fn take_frame(&mut self, len: usize) -> Result<Message, ProtoError> {
        let body_start = self.start + LEN_PREFIX;
        let body = &self.buf[body_start..body_start + len];
        let (msg, rest) = postcard::take_from_bytes(body).map_err(ProtoError::Decode)?;
        if !rest.is_empty() {
            return Err(ProtoError::TrailingBytes { len: rest.len() });
        }
        self.start = body_start + len;
        self.release_if_drained();
        Ok(msg)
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
    use crate::{ClipboardChunk, ClipboardKind, Hello, Quality, VideoFrame};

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
