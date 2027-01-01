//! NSPasteboard backend. Every call runs inside its own autorelease pool,
//! since the clipboard thread has no run loop to drain autoreleased objects.

use anyhow::{anyhow, ensure, Result};
use objc2::rc::{autoreleasepool, Retained};
use objc2::msg_send;
use objc2_app_kit::{
    NSBitmapImageFileType, NSBitmapImageRep, NSPasteboard, NSPasteboardType, NSPasteboardTypePNG,
    NSPasteboardTypeString, NSPasteboardTypeTIFF,
};
use objc2_foundation::{NSData, NSDictionary, NSString};

use crate::backend::ClipboardBackend;

pub struct MacPasteboard {
    pasteboard: Retained<NSPasteboard>,
}

impl MacPasteboard {
    /// The system clipboard.
    pub fn general() -> Self {
        MacPasteboard { pasteboard: NSPasteboard::generalPasteboard() }
    }

    /// A private pasteboard, created on first use and shared by every process using the name.
    pub fn named(name: &str) -> Self {
        let pasteboard = autoreleasepool(|_| NSPasteboard::pasteboardWithName(&NSString::from_str(name)));
        MacPasteboard { pasteboard }
    }

    /// The named pasteboard if `name` is given, else the system clipboard.
    pub fn open(name: Option<&str>) -> Self {
        name.map_or_else(Self::general, Self::named)
    }

    /// Removes a named pasteboard from the pasteboard server.
    pub fn release_globally(&self) {
        // SAFETY: `releaseGlobally` takes no arguments and returns void.
        let () = unsafe { msg_send![&*self.pasteboard, releaseGlobally] };
    }

    fn data(&self, kind: &NSPasteboardType) -> Option<Vec<u8>> {
        self.pasteboard.dataForType(kind).map(|data| data.to_vec())
    }

    fn replace_with(&self, kind: &NSPasteboardType, set: impl FnOnce(&NSPasteboard) -> bool) -> Result<()> {
        self.pasteboard.clearContents();
        ensure!(set(&self.pasteboard), "pasteboard rejected {kind}");
        Ok(())
    }
}

/// Re-encodes image data in any format NSBitmapImageRep reads (TIFF here) as PNG.
fn to_png(image: &[u8]) -> Result<Vec<u8>> {
    let rep = NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(image))
        .ok_or_else(|| anyhow!("unreadable image data"))?;
    // SAFETY: an empty properties dictionary is valid for any file type.
    let png = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) };
    png.map(|data| data.to_vec()).ok_or_else(|| anyhow!("PNG encoding failed"))
}

impl ClipboardBackend for MacPasteboard {
    fn change_count(&mut self) -> i64 {
        autoreleasepool(|_| self.pasteboard.changeCount() as i64)
    }

    fn read_png(&mut self) -> Result<Option<Vec<u8>>> {
        autoreleasepool(|_| {
            // SAFETY: AppKit type constants are immutable statics.
            let (png_type, tiff_type) = unsafe { (NSPasteboardTypePNG, NSPasteboardTypeTIFF) };
            if let Some(png) = self.data(png_type) {
                return Ok(Some(png));
            }
            match self.data(tiff_type) {
                Some(tiff) => {
                    let png = to_png(&tiff)?;
                    tracing::debug!(tiff_bytes = tiff.len(), png_bytes = png.len(), "converted clipboard TIFF to PNG");
                    Ok(Some(png))
                }
                None => Ok(None),
            }
        })
    }

    fn read_text(&mut self) -> Result<Option<String>> {
        autoreleasepool(|_| {
            // SAFETY: AppKit type constants are immutable statics.
            let text_type = unsafe { NSPasteboardTypeString };
            Ok(self.pasteboard.stringForType(text_type).map(|s| s.to_string()))
        })
    }

    fn write_text(&mut self, text: &str) -> Result<()> {
        autoreleasepool(|_| {
            // SAFETY: AppKit type constants are immutable statics.
            let text_type = unsafe { NSPasteboardTypeString };
            let text = NSString::from_str(text);
            self.replace_with(text_type, |pb| pb.setString_forType(&text, text_type))
        })
    }

    fn write_png(&mut self, png: &[u8]) -> Result<()> {
        autoreleasepool(|_| {
            // SAFETY: AppKit type constants are immutable statics.
            let png_type = unsafe { NSPasteboardTypePNG };
            let data = NSData::with_bytes(png);
            self.replace_with(png_type, |pb| pb.setData_forType(Some(&data), png_type))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::read_content;
    use crate::test_support::{noise_png, TestPasteboard};
    use sshr_proto::ClipboardKind;

    #[test]
    fn text_and_png_round_trip() {
        let mut pb = TestPasteboard::new("unit-roundtrip");
        let before = pb.pb.change_count();
        pb.pb.write_text("你好 clipboard").unwrap();
        assert_ne!(pb.pb.change_count(), before);
        assert_eq!(pb.pb.read_png().unwrap(), None);
        assert_eq!(pb.pb.read_text().unwrap().as_deref(), Some("你好 clipboard"));

        let png = noise_png(10_000, 1);
        pb.pb.write_png(&png).unwrap();
        let content = read_content(&mut pb.pb).unwrap().unwrap();
        assert_eq!((content.kind, content.data), (ClipboardKind::Png, png));
    }

    /// Programs copy in two steps, and only the first one changes the count.
    #[test]
    fn copy_seen_between_clearing_and_writing_is_still_sent() {
        let pb = TestPasteboard::new("unit-two-steps");
        let mut engine = crate::SyncEngine::new(MacPasteboard::named(&pb.name));
        let pasteboard = &pb.pb.pasteboard;
        pasteboard.clearContents();
        assert_eq!(engine.poll(), None);
        let text_type = unsafe { NSPasteboardTypeString };
        assert!(pasteboard.setString_forType(&NSString::from_str("复制"), text_type));
        assert_eq!(engine.poll().expect("copied text").data, "复制".as_bytes());
    }

    #[test]
    fn tiff_is_converted_to_png() {
        let mut pb = TestPasteboard::new("unit-tiff");
        let png = noise_png(3_000, 2);
        let tiff = autoreleasepool(|_| {
            let rep = NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(&png)).unwrap();
            rep.TIFFRepresentation().unwrap().to_vec()
        });
        let tiff_type = unsafe { NSPasteboardTypeTIFF };
        pb.pb.replace_with(tiff_type, |p| p.setData_forType(Some(&NSData::with_bytes(&tiff)), tiff_type)).unwrap();
        let converted = pb.pb.read_png().unwrap().expect("image read back");
        assert_eq!(&converted[..8], b"\x89PNG\r\n\x1a\n");
        let decoded = png::Decoder::new(converted.as_slice()).read_info().unwrap();
        let original = png::Decoder::new(png.as_slice()).read_info().unwrap();
        assert_eq!(decoded.info().size(), original.info().size());
    }
}
