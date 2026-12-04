//! Keeps a window's content at the remote screen's aspect ratio while the user
//! resizes it, so the picture fills the window without bars. Full screen is
//! not affected; there the picture is letterboxed.

#[cfg(target_os = "macos")]
pub use native::lock_aspect_ratio;

#[cfg(target_os = "macos")]
mod native {
    use objc2::encode::{Encode, Encoding};
    use objc2::msg_send;
    use objc2::runtime::AnyObject;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::Window;

    #[repr(C)]
    struct NSSize {
        width: f64,
        height: f64,
    }

    // SAFETY: same layout and encoding as AppKit's NSSize (CGSize) on 64-bit.
    unsafe impl Encode for NSSize {
        const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
    }

    /// Sets the window's content aspect ratio to `width : height`. Must run on
    /// the main thread.
    pub fn lock_aspect_ratio(window: &Window, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        let Ok(handle) = window.window_handle() else { return };
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return };
        let view = handle.ns_view.as_ptr().cast::<AnyObject>();
        let ratio = NSSize { width: f64::from(width), height: f64::from(height) };
        // SAFETY: `view` is the window's live NSView; both messages exist on
        // NSView / NSWindow with these signatures, and we are on the main thread.
        unsafe {
            let ns_window: *mut AnyObject = msg_send![view, window];
            if let Some(ns_window) = ns_window.as_ref() {
                let _: () = msg_send![ns_window, setContentAspectRatio: ratio];
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn lock_aspect_ratio(_window: &winit::window::Window, _width: u32, _height: u32) {}
