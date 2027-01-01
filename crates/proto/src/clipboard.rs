//! Splitting clipboard payloads into `ClipboardChunk`s and reassembling them,
//! so large clipboards interleave with input and video on the wire.

use crate::{ClipboardChunk, ClipboardKind, ProtoError, CLIPBOARD_CHUNK_SIZE, MAX_CLIPBOARD_LEN};

/// A fully received clipboard payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardData {
    pub seq: u64,
    pub kind: ClipboardKind,
    pub data: Vec<u8>,
}

/// Splits `data` into chunks of at most `CLIPBOARD_CHUNK_SIZE` bytes. Empty
/// data still yields one chunk so the receiver sees the transfer complete.
pub fn split_clipboard(
    seq: u64,
    kind: ClipboardKind,
    data: &[u8],
) -> Result<impl Iterator<Item = ClipboardChunk> + '_, ProtoError> {
    if data.len() > MAX_CLIPBOARD_LEN {
        return Err(ProtoError::Clipboard(format!(
            "{} bytes exceeds clipboard limit of {MAX_CLIPBOARD_LEN}",
            data.len()
        )));
    }
    let total_len = data.len() as u32;
    let pieces = data.chunks(CLIPBOARD_CHUNK_SIZE).chain(data.is_empty().then_some(data));
    Ok(pieces.enumerate().map(move |(i, piece)| ClipboardChunk {
        seq,
        kind,
        total_len,
        offset: (i * CLIPBOARD_CHUNK_SIZE) as u32,
        data: piece.to_vec(),
    }))
}

struct Partial {
    seq: u64,
    kind: ClipboardKind,
    total_len: usize,
    data: Vec<u8>,
}

/// Rebuilds clipboard payloads from in-order chunks. A chunk with offset 0
/// starts a new transfer and abandons any unfinished one.
pub struct ClipboardAssembler {
    partial: Option<Partial>,
    max_len: usize,
}

impl Default for ClipboardAssembler {
    fn default() -> Self {
        Self::new()
    }
}

impl ClipboardAssembler {
    pub fn new() -> Self {
        ClipboardAssembler { partial: None, max_len: MAX_CLIPBOARD_LEN }
    }

    /// Feeds one chunk. Returns the payload once its last chunk arrives. On a
    /// malformed chunk the in-progress transfer is dropped and an error returned;
    /// the assembler stays usable for the next transfer.
    pub fn push(&mut self, chunk: ClipboardChunk) -> Result<Option<ClipboardData>, ProtoError> {
        if chunk.offset == 0 {
            self.start(&chunk)?;
        }
        let res = self.append(chunk);
        if res.is_err() {
            self.partial = None;
        }
        res
    }

    fn start(&mut self, chunk: &ClipboardChunk) -> Result<(), ProtoError> {
        if let Some(old) = self.partial.take() {
            tracing::debug!(old_seq = old.seq, new_seq = chunk.seq, "abandoning unfinished clipboard transfer");
        }
        let total_len = chunk.total_len as usize;
        if total_len > self.max_len {
            return Err(bad_chunk(format!("total_len {total_len} exceeds limit {}", self.max_len)));
        }
        self.partial = Some(Partial {
            seq: chunk.seq,
            kind: chunk.kind,
            total_len,
            // Grow as chunks arrive rather than trusting the peer's total_len up front.
            data: Vec::with_capacity(total_len.min(CLIPBOARD_CHUNK_SIZE)),
        });
        Ok(())
    }

    fn append(&mut self, chunk: ClipboardChunk) -> Result<Option<ClipboardData>, ProtoError> {
        let Some(p) = self.partial.as_mut() else {
            return Err(bad_chunk(format!("seq {} offset {} without a start chunk", chunk.seq, chunk.offset)));
        };
        if p.seq != chunk.seq || p.kind != chunk.kind || p.total_len != chunk.total_len as usize {
            return Err(bad_chunk(format!("chunk header of seq {} does not match transfer {}", chunk.seq, p.seq)));
        }
        if chunk.offset as usize != p.data.len() {
            return Err(bad_chunk(format!("expected offset {}, got {}", p.data.len(), chunk.offset)));
        }
        if p.data.len() + chunk.data.len() > p.total_len {
            return Err(bad_chunk(format!("data overruns total_len {}", p.total_len)));
        }
        p.data.extend_from_slice(&chunk.data);
        if p.data.len() < p.total_len {
            return Ok(None);
        }
        let done = self.partial.take().expect("partial checked above");
        Ok(Some(ClipboardData { seq: done.seq, kind: done.kind, data: done.data }))
    }
}

fn bad_chunk(msg: String) -> ProtoError {
    ProtoError::Clipboard(msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    fn reassemble(chunks: Vec<ClipboardChunk>) -> Vec<Option<ClipboardData>> {
        let mut asm = ClipboardAssembler::new();
        chunks.into_iter().map(|c| asm.push(c).unwrap()).collect()
    }

    #[test]
    fn split_and_reassemble() {
        let data = payload(CLIPBOARD_CHUNK_SIZE * 3 + 17);
        let chunks: Vec<_> = split_clipboard(9, ClipboardKind::Png, &data).unwrap().collect();
        assert_eq!(chunks.len(), 4);
        assert!(chunks.iter().all(|c| c.data.len() <= CLIPBOARD_CHUNK_SIZE));
        let results = reassemble(chunks);
        assert!(results[..3].iter().all(Option::is_none));
        assert_eq!(results[3], Some(ClipboardData { seq: 9, kind: ClipboardKind::Png, data }));
    }

    #[test]
    fn empty_and_exact_multiple() {
        let empty: Vec<_> = split_clipboard(1, ClipboardKind::Text, &[]).unwrap().collect();
        assert_eq!(empty.len(), 1);
        assert_eq!(reassemble(empty)[0].as_ref().unwrap().data, Vec::<u8>::new());

        let data = payload(CLIPBOARD_CHUNK_SIZE * 2);
        let chunks: Vec<_> = split_clipboard(2, ClipboardKind::Text, &data).unwrap().collect();
        assert_eq!(chunks.len(), 2);
        assert_eq!(reassemble(chunks)[1].as_ref().unwrap().data, data);
    }

    #[test]
    fn new_transfer_replaces_unfinished_one() {
        let old = payload(CLIPBOARD_CHUNK_SIZE + 1);
        let mut asm = ClipboardAssembler::new();
        let first = split_clipboard(1, ClipboardKind::Text, &old).unwrap().next().unwrap();
        assert!(asm.push(first).unwrap().is_none());
        let done = split_clipboard(2, ClipboardKind::Text, b"hi").unwrap().map(|c| asm.push(c).unwrap()).last();
        assert_eq!(done.flatten().unwrap().data, b"hi");
    }

    #[test]
    fn out_of_order_or_foreign_chunk_rejected() {
        let data = payload(CLIPBOARD_CHUNK_SIZE * 3);
        let chunks: Vec<_> = split_clipboard(5, ClipboardKind::Png, &data).unwrap().collect();
        let mut asm = ClipboardAssembler::new();
        assert!(asm.push(chunks[1].clone()).is_err());
        asm.push(chunks[0].clone()).unwrap();
        assert!(asm.push(chunks[2].clone()).is_err());
        // The failed transfer is dropped; a later chunk of it is also rejected.
        assert!(asm.push(chunks[1].clone()).is_err());
    }

    #[test]
    fn oversized_rejected() {
        assert!(split_clipboard(1, ClipboardKind::Png, &vec![0; MAX_CLIPBOARD_LEN + 1]).is_err());
        let chunk = ClipboardChunk {
            seq: 1,
            kind: ClipboardKind::Png,
            total_len: (MAX_CLIPBOARD_LEN + 1) as u32,
            offset: 0,
            data: vec![],
        };
        assert!(ClipboardAssembler::new().push(chunk).is_err());
    }
}
