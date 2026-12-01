//! Clicking the Dock icon while no window is visible: macOS asks the app
//! delegate `applicationShouldHandleReopen:hasVisibleWindows:`. winit's
//! delegate has no such method and no event for it, so one is added to its
//! class at runtime.

#[cfg(target_os = "macos")]
pub use native::install;

#[cfg(target_os = "macos")]
mod native {
    use std::ffi::CString;
    use std::sync::OnceLock;

    use objc2::encode::Encode;
    use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
    use objc2::{ffi, sel};

    /// winit's `NSApplicationDelegate` class (winit 0.30).
    const DELEGATE_CLASS: &std::ffi::CStr = c"WinitApplicationDelegate";

    type Callback = Box<dyn Fn() + Send + Sync>;
    static ON_REOPEN: OnceLock<Callback> = OnceLock::new();

    extern "C-unwind" fn should_handle_reopen(_this: *mut AnyObject, _cmd: Sel, _app: *mut AnyObject, _visible: Bool) -> Bool {
        if let Some(callback) = ON_REOPEN.get() {
            callback();
        }
        Bool::YES
    }

    /// Calls `on_reopen` on each Dock icon click. Call after the event loop
    /// is built (which registers winit's delegate class); only the first call counts.
    pub fn install(on_reopen: impl Fn() + Send + Sync + 'static) {
        if ON_REOPEN.set(Box::new(on_reopen)).is_err() {
            return;
        }
        let Some(class) = AnyClass::get(DELEGATE_CLASS) else {
            tracing::warn!("winit app delegate class not found; Dock icon cannot reopen the window");
            return;
        };
        let types = format!(
            "{}{}{}{}{}",
            Bool::ENCODING,
            <*mut AnyObject>::ENCODING,
            Sel::ENCODING,
            <*mut AnyObject>::ENCODING,
            Bool::ENCODING
        );
        let types = CString::new(types).expect("encodings contain no NUL");
        let function: extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, Bool) -> Bool = should_handle_reopen;
        // SAFETY: the function matches the selector's signature and the type
        // encoding describes it; class_addMethod only adds, never replaces.
        let added = unsafe {
            let imp: Imp = std::mem::transmute(function);
            let class = class as *const AnyClass as *mut AnyClass;
            ffi::class_addMethod(class, sel!(applicationShouldHandleReopen:hasVisibleWindows:), imp, types.as_ptr())
        };
        if !added.as_bool() {
            tracing::warn!("cannot add Dock reopen handler to the app delegate");
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn install(_on_reopen: impl Fn() + Send + Sync + 'static) {}
