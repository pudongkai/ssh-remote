//! Win32 clipboard backend. Created and used on the clipboard worker thread:
//! it owns a message-only window there, which is passed to `OpenClipboard` so
//! `SetClipboardData` works after `EmptyClipboard`.

use std::thread;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable,
    OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_UNICODETEXT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, PeekMessageW, HWND_MESSAGE, MSG, PM_REMOVE, WINDOW_EX_STYLE,
    WINDOW_STYLE,
};

use crate::backend::{ClipboardBackend, ClipboardBusy};
use crate::dib::{dib_to_png, png_len, png_to_dib};
use crate::newline::{crlf_to_lf, lf_to_crlf};

/// `OpenClipboard` fails while another program has the clipboard open.
const OPEN_ATTEMPTS: u32 = 10;
const OPEN_RETRY_DELAY: Duration = Duration::from_millis(10);

/// The system clipboard. Not `Send`: the window belongs to the creating thread.
pub struct WinClipboard {
    hwnd: HWND,
    /// Registered "PNG" format, used by browsers and Office.
    png_format: u32,
}

/// Raw image data found on the clipboard.
enum RawImage {
    Png(Vec<u8>),
    Dib(Vec<u8>),
}

impl WinClipboard {
    /// Creates the clipboard owner window on the calling thread.
    pub fn open() -> Result<Self> {
        // SAFETY: plain Win32 calls with static strings; the system "STATIC"
        // class needs no registration.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                PCWSTR::null(),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .context("creating clipboard window")?;
        // SAFETY: static NUL-terminated name.
        let png_format = unsafe { RegisterClipboardFormatW(w!("PNG")) };
        if png_format == 0 {
            // SAFETY: `hwnd` was created above on this thread.
            let _ = unsafe { DestroyWindow(hwnd) };
            return Err(anyhow!("registering the PNG clipboard format failed: {}", windows::core::Error::from_thread()));
        }
        tracing::info!(png_format, "Windows clipboard backend ready");
        Ok(WinClipboard { hwnd, png_format })
    }

    /// Handles messages sent to the owner window (such as WM_DESTROYCLIPBOARD
    /// when another program empties the clipboard), so senders do not wait long.
    fn pump_messages(&self) {
        let mut msg = MSG::default();
        // SAFETY: `msg` is a valid out-pointer; only this thread's queue is read.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
        }
    }

    /// Opens the clipboard, retrying briefly while another program holds it.
    fn lock(&self) -> Result<OpenGuard> {
        self.pump_messages();
        let mut last_error = None;
        for attempt in 0..OPEN_ATTEMPTS {
            if attempt > 0 {
                thread::sleep(OPEN_RETRY_DELAY);
            }
            // SAFETY: `hwnd` is a live window owned by this thread.
            match unsafe { OpenClipboard(Some(self.hwnd)) } {
                Ok(()) => return Ok(OpenGuard),
                Err(e) => last_error = Some(e),
            }
        }
        let error = last_error.map_or_else(|| "unknown".to_owned(), |e| e.to_string());
        tracing::debug!(attempts = OPEN_ATTEMPTS, %error, "clipboard busy");
        Err(ClipboardBusy.into())
    }

    /// Copies the first available image format, in order of preference.
    fn read_raw_image(&self) -> Result<Option<RawImage>> {
        let _open = self.lock()?;
        if let Some(png) = read_global(self.png_format) {
            return Ok(Some(RawImage::Png(png)));
        }
        for format in [u32::from(CF_DIBV5.0), u32::from(CF_DIB.0)] {
            if let Some(dib) = read_global(format) {
                tracing::debug!(format, bytes = dib.len(), "clipboard holds a DIB");
                return Ok(Some(RawImage::Dib(dib)));
            }
        }
        Ok(None)
    }
}

impl Drop for WinClipboard {
    fn drop(&mut self) {
        // SAFETY: the window was created on this thread, which `WinClipboard` never leaves.
        if let Err(e) = unsafe { DestroyWindow(self.hwnd) } {
            tracing::debug!(error = %e, "destroying clipboard window failed");
        }
    }
}

/// Closes the clipboard when dropped.
struct OpenGuard;

impl Drop for OpenGuard {
    fn drop(&mut self) {
        // SAFETY: only created after a successful `OpenClipboard`.
        if let Err(e) = unsafe { CloseClipboard() } {
            tracing::warn!(error = %e, "CloseClipboard failed");
        }
    }
}

/// Copies the data of `format` out of the open clipboard, if present.
fn read_global(format: u32) -> Option<Vec<u8>> {
    // SAFETY: the caller holds the clipboard open; the handle stays valid until
    // it is closed, and the locked block is `GlobalSize` bytes long.
    unsafe {
        IsClipboardFormatAvailable(format).ok()?;
        let handle = GetClipboardData(format).ok()?;
        let memory = HGLOBAL(handle.0);
        let size = GlobalSize(memory);
        let ptr = GlobalLock(memory) as *const u8;
        if ptr.is_null() {
            tracing::warn!(format, "GlobalLock on clipboard data failed");
            return None;
        }
        let data = std::slice::from_raw_parts(ptr, size).to_vec();
        let _ = GlobalUnlock(memory);
        Some(data)
    }
}

/// Puts `bytes` on the open, emptied clipboard as `format`.
fn write_global(format: u32, bytes: &[u8]) -> Result<()> {
    // SAFETY: the block is allocated with `bytes.len()` bytes and filled while
    // locked; the system owns it once `SetClipboardData` succeeds, otherwise
    // it is freed here.
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).context("GlobalAlloc")?;
        let ptr = GlobalLock(memory) as *mut u8;
        if ptr.is_null() {
            let _ = GlobalFree(Some(memory));
            return Err(anyhow!("GlobalLock failed"));
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        let _ = GlobalUnlock(memory);
        if let Err(e) = SetClipboardData(format, Some(HANDLE(memory.0))) {
            let _ = GlobalFree(Some(memory));
            return Err(anyhow!("SetClipboardData({format}) failed: {e}"));
        }
    }
    Ok(())
}

fn empty_clipboard() -> Result<()> {
    // SAFETY: the caller holds the clipboard open with an owner window.
    unsafe { EmptyClipboard() }.context("EmptyClipboard")
}

impl ClipboardBackend for WinClipboard {
    fn change_count(&mut self) -> i64 {
        self.pump_messages();
        // SAFETY: no arguments, no preconditions.
        i64::from(unsafe { GetClipboardSequenceNumber() })
    }

    fn read_png(&mut self) -> Result<Option<Vec<u8>>> {
        match self.read_raw_image()? {
            None => Ok(None),
            Some(RawImage::Png(mut data)) => {
                let len = png_len(&data).context("clipboard PNG data is malformed")?;
                data.truncate(len);
                Ok(Some(data))
            }
            Some(RawImage::Dib(dib)) => {
                let png = dib_to_png(&dib)?;
                tracing::debug!(dib_bytes = dib.len(), png_bytes = png.len(), "converted clipboard DIB to PNG");
                Ok(Some(png))
            }
        }
    }

    fn read_text(&mut self) -> Result<Option<String>> {
        let raw = {
            let _open = self.lock()?;
            read_global(u32::from(CF_UNICODETEXT.0))
        };
        Ok(raw.map(|bytes| {
            let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).collect();
            let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
            crlf_to_lf(&String::from_utf16_lossy(&units[..end]))
        }))
    }

    fn write_text(&mut self, text: &str) -> Result<()> {
        let bytes: Vec<u8> = lf_to_crlf(text).encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
        let _open = self.lock()?;
        empty_clipboard()?;
        write_global(u32::from(CF_UNICODETEXT.0), &bytes)
    }

    /// Writes the PNG and a DIB copy for programs that only read `CF_DIB`.
    fn write_png(&mut self, png: &[u8]) -> Result<()> {
        let dib = png_to_dib(png)
            .inspect_err(|e| tracing::warn!(error = %e, "cannot convert PNG to DIB, writing PNG only"))
            .ok();
        let _open = self.lock()?;
        empty_clipboard()?;
        write_global(self.png_format, png)?;
        if let Some(dib) = dib {
            write_global(u32::from(CF_DIB.0), &dib)?;
        }
        Ok(())
    }
}

/// These change the system clipboard; run by hand on Windows with
/// `cargo test -p sshr-clipboard -- --ignored`.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::read_content;
    use crate::test_support::noise_png;
    use sshr_proto::ClipboardKind;

    #[test]
    #[ignore = "changes the system clipboard"]
    fn system_clipboard_text_round_trip() {
        let mut cb = WinClipboard::open().unwrap();
        let before = cb.change_count();
        cb.write_text("你好 clipboard\nsecond line").unwrap();
        assert_ne!(cb.change_count(), before);
        assert_eq!(cb.read_png().unwrap(), None);
        assert_eq!(cb.read_text().unwrap().as_deref(), Some("你好 clipboard\nsecond line"));
        let raw = {
            let _open = cb.lock().unwrap();
            read_global(u32::from(CF_UNICODETEXT.0)).unwrap()
        };
        let units: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).collect();
        assert!(String::from_utf16_lossy(&units).contains("clipboard\r\nsecond"));
    }

    #[test]
    #[ignore = "changes the system clipboard"]
    fn system_clipboard_image_round_trip() {
        let mut cb = WinClipboard::open().unwrap();
        let png = noise_png(20_000, 5);
        cb.write_png(&png).unwrap();
        let content = read_content(&mut cb).unwrap().unwrap();
        assert_eq!((content.kind, content.data), (ClipboardKind::Png, png.clone()));
        let dib = {
            let _open = cb.lock().unwrap();
            read_global(u32::from(CF_DIB.0)).expect("CF_DIB written alongside PNG")
        };
        let decode = |data: &[u8]| {
            let mut reader = png::Decoder::new(data).read_info().unwrap();
            let mut buf = vec![0; reader.output_buffer_size()];
            let info = reader.next_frame(&mut buf).unwrap();
            buf.truncate(info.buffer_size());
            (info.width, info.height, buf)
        };
        assert_eq!(decode(&dib_to_png(&dib).unwrap()), decode(&png));
    }
}
