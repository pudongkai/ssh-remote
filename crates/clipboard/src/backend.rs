//! Clipboard backend abstraction, so sync logic can be tested without a real pasteboard.

use anyhow::Result;
use sshr_proto::ClipboardKind;

/// Clipboard content in wire form: UTF-8 text or PNG bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardContent {
    pub kind: ClipboardKind,
    pub data: Vec<u8>,
}

/// Access to one clipboard. Methods take `&mut self` so fakes can record calls.
pub trait ClipboardBackend {
    /// Counter that changes whenever the clipboard contents change.
    fn change_count(&mut self) -> i64;
    /// The clipboard image as PNG (converted if stored in another format), if any.
    fn read_png(&mut self) -> Result<Option<Vec<u8>>>;
    fn read_text(&mut self) -> Result<Option<String>>;
    /// Replaces the clipboard contents with `text`.
    fn write_text(&mut self, text: &str) -> Result<()>;
    /// Replaces the clipboard contents with a PNG image.
    fn write_png(&mut self, png: &[u8]) -> Result<()>;
}

/// Reads the clipboard, preferring an image over text.
pub fn read_content(backend: &mut dyn ClipboardBackend) -> Result<Option<ClipboardContent>> {
    if let Some(png) = backend.read_png()? {
        return Ok(Some(ClipboardContent { kind: ClipboardKind::Png, data: png }));
    }
    Ok(backend.read_text()?.map(|text| ClipboardContent { kind: ClipboardKind::Text, data: text.into_bytes() }))
}

/// Replaces the clipboard contents with `content`.
pub fn write_content(backend: &mut dyn ClipboardBackend, content: &ClipboardContent) -> Result<()> {
    match content.kind {
        ClipboardKind::Text => backend.write_text(std::str::from_utf8(&content.data)?),
        ClipboardKind::Png => backend.write_png(&content.data),
    }
}
