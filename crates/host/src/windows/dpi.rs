//! Per-monitor DPI awareness. Without it Windows scales coordinates and
//! monitor sizes for this process, so capture sizes and input positions
//! would be wrong on monitors with different scaling.

use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, GetThreadDpiAwarenessContext, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    DPI_AWARENESS_CONTEXT_SYSTEM_AWARE, DPI_AWARENESS_CONTEXT_UNAWARE, DPI_AWARENESS_CONTEXT_UNAWARE_GDISCALED,
};

/// Makes the process per-monitor (v2) DPI aware. Must run before any window
/// or display API call; it fails harmlessly when the manifest already set it.
pub fn set_per_monitor_v2() {
    // SAFETY: plain call with a predefined context.
    match unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) } {
        Ok(()) => tracing::debug!("DPI awareness set to per-monitor v2"),
        Err(e) => tracing::debug!(error = %e, awareness = describe(), "DPI awareness not changed"),
    }
}

/// The calling thread's DPI awareness, for diagnostics.
pub fn describe() -> &'static str {
    // SAFETY: no arguments; the returned context is only compared.
    let current = unsafe { GetThreadDpiAwarenessContext() };
    let known: [(DPI_AWARENESS_CONTEXT, &str); 5] = [
        (DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, "per-monitor v2"),
        (DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE, "per-monitor"),
        (DPI_AWARENESS_CONTEXT_SYSTEM_AWARE, "system"),
        (DPI_AWARENESS_CONTEXT_UNAWARE_GDISCALED, "unaware (GDI scaled)"),
        (DPI_AWARENESS_CONTEXT_UNAWARE, "unaware"),
    ];
    known
        .into_iter()
        // SAFETY: comparing two valid awareness contexts.
        .find(|(context, _)| unsafe { AreDpiAwarenessContextsEqual(current, *context) }.as_bool())
        .map_or("unknown", |(_, name)| name)
}
