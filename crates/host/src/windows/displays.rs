//! Monitors attached to the desktop, as GDI reports them. Coordinates are in
//! physical pixels once the process is per-monitor DPI aware (`dpi.rs`).

use windows::core::BOOL;
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

/// DPI at 100% scaling.
const BASE_DPI: f32 = 96.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Monitor {
    /// GDI device name, e.g. `\\.\DISPLAY1`.
    pub device: String,
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
    /// Scaling factor (1.0 at 96 DPI).
    pub scale: f32,
}

/// Monitors with the primary first, then left to right.
pub fn monitors() -> Vec<Monitor> {
    let mut found: Vec<Monitor> = Vec::new();
    // SAFETY: the callback only runs during this call and gets a pointer to `found`.
    let ok = unsafe { EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut found as *mut Vec<Monitor> as isize)) };
    if !ok.as_bool() {
        tracing::warn!("EnumDisplayMonitors failed");
    }
    found.sort_by_key(|m| (!m.primary, m.left, m.top));
    found
}

unsafe extern "system" fn collect(monitor: HMONITOR, _dc: HDC, _rect: *mut RECT, data: LPARAM) -> BOOL {
    // SAFETY: `data` is the `&mut Vec<Monitor>` passed by `monitors`.
    let found = unsafe { &mut *(data.0 as *mut Vec<Monitor>) };
    if let Some(m) = describe(monitor) {
        found.push(m);
    }
    true.into()
}

fn describe(monitor: HMONITOR) -> Option<Monitor> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: MONITORINFOEXW starts with MONITORINFO and cbSize names the larger struct.
    if !unsafe { GetMonitorInfoW(monitor, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO) }.as_bool() {
        return None;
    }
    let (mut dpi_x, mut dpi_y) = (0, 0);
    // SAFETY: valid monitor handle and out-pointers.
    let scale = match unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) } {
        Ok(()) if dpi_x > 0 => dpi_x as f32 / BASE_DPI,
        _ => 1.0,
    };
    let r = info.monitorInfo.rcMonitor;
    let end = info.szDevice.iter().position(|&c| c == 0).unwrap_or(info.szDevice.len());
    Some(Monitor {
        device: String::from_utf16_lossy(&info.szDevice[..end]),
        left: r.left,
        top: r.top,
        width: (r.right - r.left).max(0) as u32,
        height: (r.bottom - r.top).max(0) as u32,
        primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        scale,
    })
}
