//! Helpers for tests: an in-memory clipboard and synthetic PNG images. Also
//! the clipboard Windows uses when `SSHR_PASTEBOARD` names a private one.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use anyhow::{bail, Result};

use crate::backend::{ClipboardBackend, ClipboardBusy};

#[derive(Default)]
struct FakeState {
    count: i64,
    text: Option<String>,
    png: Option<Vec<u8>>,
    writes: usize,
    fail_writes: bool,
    /// Reads left to fail, and whether they fail as [`ClipboardBusy`].
    failing_reads: usize,
    busy_reads: bool,
}

/// In-memory clipboard. Clones share state, so a test can keep a handle to a
/// clipboard moved into an engine or worker.
#[derive(Clone, Default)]
pub struct FakeClipboard(Arc<Mutex<FakeState>>);

impl FakeClipboard {
    /// The process-wide in-memory clipboard called `name`, created on first use.
    pub fn shared(name: &str) -> Self {
        static SHARED: OnceLock<Mutex<HashMap<String, FakeClipboard>>> = OnceLock::new();
        let mut map = SHARED.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        map.entry(name.to_owned()).or_default().clone()
    }

    fn state(&self) -> MutexGuard<'_, FakeState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Simulates a local copy.
    pub fn set(&self, text: Option<&str>, png: Option<&[u8]>) {
        let mut s = self.state();
        s.count += 1;
        s.text = text.map(str::to_owned);
        s.png = png.map(<[u8]>::to_vec);
    }

    /// Writes text without a new change count, the second step of a copy that
    /// cleared the clipboard first.
    pub fn fill(&self, text: &str) {
        self.state().text = Some(text.to_owned());
    }

    pub fn text(&self) -> Option<String> {
        self.state().text.clone()
    }

    pub fn png(&self) -> Option<Vec<u8>> {
        self.state().png.clone()
    }

    /// Number of successful writes made through the backend interface.
    pub fn writes(&self) -> usize {
        self.state().writes
    }

    pub fn fail_writes(&self, fail: bool) {
        self.state().fail_writes = fail;
    }

    /// Makes the next `count` reads fail, as [`ClipboardBusy`] when `busy`.
    pub fn fail_reads(&self, count: usize, busy: bool) {
        let mut s = self.state();
        s.failing_reads = count;
        s.busy_reads = busy;
    }

    /// Consumes one pending read failure, if any.
    fn read_failure(&self) -> Result<()> {
        let mut s = self.state();
        if s.failing_reads == 0 {
            return Ok(());
        }
        s.failing_reads -= 1;
        if s.busy_reads {
            return Err(ClipboardBusy.into());
        }
        bail!("fake read failure")
    }

    fn write(&mut self, text: Option<&str>, png: Option<&[u8]>) -> Result<()> {
        if self.state().fail_writes {
            bail!("fake write failure");
        }
        self.set(text, png);
        self.state().writes += 1;
        Ok(())
    }
}

impl ClipboardBackend for FakeClipboard {
    fn change_count(&mut self) -> i64 {
        self.state().count
    }

    fn read_png(&mut self) -> Result<Option<Vec<u8>>> {
        self.read_failure()?;
        Ok(self.png())
    }

    fn read_text(&mut self) -> Result<Option<String>> {
        Ok(self.text())
    }

    fn write_text(&mut self, text: &str) -> Result<()> {
        self.write(Some(text), None)
    }

    fn write_png(&mut self, png: &[u8]) -> Result<()> {
        self.write(None, Some(png))
    }
}

/// An RGB image of pseudo-random noise, encoded as PNG. Noise does
/// not compress, so the file is slightly larger than `min_len` bytes.
pub fn noise_png(min_len: usize, seed: u64) -> Vec<u8> {
    let side = ((min_len / 3) as f64).sqrt().ceil().max(1.0) as u32;
    let mut state = seed | 1;
    let mut pixels = Vec::with_capacity((side * side * 3) as usize);
    for _ in 0..side * side {
        // xorshift64
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let [r, g, b, ..] = state.to_le_bytes();
        pixels.extend_from_slice(&[r, g, b]);
    }
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, side, side);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().expect("png header");
    writer.write_image_data(&pixels).expect("png data");
    writer.finish().expect("png finish");
    out
}

/// A private pasteboard with a unique name, removed from the pasteboard server on drop.
#[cfg(target_os = "macos")]
pub struct TestPasteboard {
    pub name: String,
    pub pb: crate::MacPasteboard,
}

#[cfg(target_os = "macos")]
impl TestPasteboard {
    pub fn new(tag: &str) -> Self {
        let name = format!("sshr-test-{tag}-{}", std::process::id());
        TestPasteboard { pb: crate::MacPasteboard::named(&name), name }
    }
}

#[cfg(target_os = "macos")]
impl Drop for TestPasteboard {
    fn drop(&mut self) {
        self.pb.release_globally();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_clipboards_are_per_name() {
        let a = FakeClipboard::shared("unit-shared-a");
        let mut a2 = FakeClipboard::shared("unit-shared-a");
        let b = FakeClipboard::shared("unit-shared-b");
        a.set(Some("x"), None);
        assert_eq!(a2.read_text().unwrap().as_deref(), Some("x"));
        assert_eq!(b.text(), None);
    }
}
