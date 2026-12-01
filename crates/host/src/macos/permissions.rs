//! TCC permission queries and requests. The query functions only read the
//! current state; the `request_*` functions may show a system prompt and are
//! only used by the Finder launch mode.

use core_foundation::base::TCFType;
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
use core_foundation::string::{CFString, CFStringRef};
use core_graphics::access::ScreenCaptureAccess;
use sshr_proto::Permissions;

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> bool;
    static kAXTrustedCheckOptionPrompt: CFStringRef;
}

/// Screen Recording permission (CGPreflightScreenCaptureAccess).
pub fn screen_capture_granted() -> bool {
    ScreenCaptureAccess.preflight()
}

/// Accessibility permission, needed for CGEvent injection to take effect.
pub fn accessibility_trusted() -> bool {
    // SAFETY: argument-less query with no preconditions; callable from any thread.
    unsafe { AXIsProcessTrusted() }
}

pub fn current() -> Permissions {
    let perms = Permissions { screen: screen_capture_granted(), accessibility: accessibility_trusted() };
    if !perms.screen {
        tracing::warn!("screen recording permission not granted");
    }
    if !perms.accessibility {
        tracing::warn!("accessibility permission not granted");
    }
    perms
}

/// Adds the app to the Screen Recording list and shows the system prompt
/// (only the first time). Returns the current state.
pub fn request_screen_capture() -> bool {
    ScreenCaptureAccess.request()
}

/// Adds the app to the Accessibility list and shows the system prompt that
/// links to System Settings. Returns the current state.
pub fn request_accessibility() -> bool {
    // SAFETY: kAXTrustedCheckOptionPrompt is an immutable CFString constant
    // owned by the framework; get-rule wrapping retains it for our use.
    let key = unsafe { CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt) };
    let options = CFDictionary::from_CFType_pairs(&[(key, CFBoolean::true_value())]);
    // SAFETY: `options` is a valid CFDictionary that outlives the call.
    unsafe { AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef()) }
}
