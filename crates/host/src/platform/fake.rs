//! Platform used with `--fake-capture`: synthetic video, input only logged, and
//! clipboard synced only with a private pasteboard named by `SSHR_PASTEBOARD`.

use anyhow::Result;
use sshr_clipboard::{pasteboard_from_env, ClipboardSync, NativeClipboard};
use sshr_proto::{ClipboardChunk, DisplayInfo, Permissions};

use super::{FrameSource, InputEvent, InputInjector, Platform, SelectedDisplay};
use crate::video::FakeSource;

/// One virtual display of `width` x `height` points at scale 1.
pub struct FakePlatform {
    pub width: u32,
    pub height: u32,
}

impl Default for FakePlatform {
    fn default() -> Self {
        FakePlatform { width: 1280, height: 720 }
    }
}

impl Platform for FakePlatform {
    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        Ok(vec![DisplayInfo { id: 1, width_pt: self.width, height_pt: self.height, scale: 1.0 }])
    }

    fn permissions(&self) -> Permissions {
        Permissions { screen: true, accessibility: true }
    }

    fn frame_source(&self) -> Result<Box<dyn FrameSource>> {
        Ok(Box::new(FakeSource::new(self.width, self.height)))
    }

    fn input_injector(&self, display: &SelectedDisplay) -> Result<Box<dyn InputInjector>> {
        Ok(Box::new(NoopInjector { display: display.clone() }))
    }

    fn clipboard(&self) -> Box<dyn ClipboardSync> {
        // Never the system clipboard: fake hosts run next to a client on the same machine.
        match pasteboard_from_env() {
            Some(name) => Box::new(NativeClipboard::new(Some(name))),
            None => Box::new(LogClipboard),
        }
    }
}

/// Logs input instead of injecting it.
pub struct NoopInjector {
    pub display: SelectedDisplay,
}

impl InputInjector for NoopInjector {
    fn inject(&mut self, event: InputEvent) -> Result<()> {
        tracing::debug!(display = self.display.index, ?event, "input (not injected)");
        Ok(())
    }

    fn release_all(&mut self) {
        tracing::debug!(display = self.display.index, "release all (not injected)");
    }
}

/// Logs received clipboard transfers and never sends local changes.
pub struct LogClipboard;

impl ClipboardSync for LogClipboard {
    fn on_remote_chunk(&mut self, chunk: ClipboardChunk) {
        if chunk.offset == 0 {
            tracing::info!(seq = chunk.seq, kind = ?chunk.kind, bytes = chunk.total_len, "clipboard received (not applied)");
        }
    }
}
