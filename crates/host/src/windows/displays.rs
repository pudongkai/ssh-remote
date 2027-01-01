//! Monitors attached to the desktop, from DXGI: every output's adapter,
//! desktop rectangle (physical pixels once the process is per-monitor DPI
//! aware, see `dpi.rs`), rotation and scale. The list order is the display
//! index the client picks; capture opens the output by device name and input
//! injection maps onto the same device's desktop rectangle (`monitor_named`).

use sshr_proto::DisplayInfo;

use super::convert::Rotation;

#[derive(Debug, Clone, PartialEq)]
pub struct Monitor {
    /// GDI device name, e.g. `\\.\DISPLAY1`.
    pub device: String,
    /// Description of the adapter the monitor is attached to.
    pub adapter: String,
    /// Desktop rectangle in physical pixels, upright (after rotation).
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    /// How the desktop is turned on this monitor.
    pub rotation: Rotation,
    /// Scaling factor (1.0 at 96 DPI).
    pub scale: f32,
}

impl Monitor {
    /// The primary monitor holds the desktop origin.
    pub fn is_primary(&self) -> bool {
        let contains = |start: i32, len: u32| start <= 0 && 0 < i64::from(start) + i64::from(len);
        contains(self.left, self.width) && contains(self.top, self.height)
    }

    /// The protocol's view: size in points (pixels / scale) like macOS, so
    /// the client sizes windows the same way for both.
    pub fn display_info(&self, id: u32) -> DisplayInfo {
        let scale = if self.scale.is_finite() && self.scale > 0.0 { self.scale } else { 1.0 };
        let points = |px: u32| (px as f32 / scale).round() as u32;
        DisplayInfo { id, width_pt: points(self.width), height_pt: points(self.height), scale }
    }
}

/// Orders `items` by their monitor: primary first, like display 0 on macOS,
/// then left to right (top to bottom for monitors at the same left edge).
pub fn sort_by_position<T>(items: &mut [T], monitor: impl Fn(&T) -> &Monitor) {
    items.sort_by_key(|item| {
        let m = monitor(item);
        (!m.is_primary(), m.left, m.top)
    });
}

#[cfg(windows)]
pub use dxgi::{adapter_name, adapters, enumerate, monitor_at, monitor_named, monitors, outputs, rotation, Output};

#[cfg(windows)]
mod dxgi {
    use sshr_proto::win_str::from_wide;
    use windows::core::Result;
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_MODE_ROTATION, DXGI_MODE_ROTATION_ROTATE180, DXGI_MODE_ROTATION_ROTATE270, DXGI_MODE_ROTATION_ROTATE90,
    };
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput};
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

    use super::{sort_by_position, Monitor, Rotation};

    /// DPI at 100% scaling.
    const BASE_DPI: f32 = 96.0;

    /// A desktop output with the DXGI objects capture needs.
    pub struct Output {
        pub adapter: IDXGIAdapter1,
        /// Position of `adapter` in `adapters()`.
        pub adapter_index: usize,
        pub output: IDXGIOutput,
        pub monitor: Monitor,
    }

    /// Every adapter, in DXGI order.
    pub fn adapters() -> Result<Vec<IDXGIAdapter1>> {
        // SAFETY: plain factory creation.
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }?;
        // SAFETY: enumeration stops at the first index DXGI rejects (DXGI_ERROR_NOT_FOUND).
        Ok((0..).map_while(|i| unsafe { factory.EnumAdapters1(i) }.ok()).collect())
    }

    /// Outputs attached to the desktop, in display-index order (`sort_by_position`).
    pub fn outputs() -> Result<Vec<Output>> {
        let mut found = Vec::new();
        for (adapter_index, adapter) in adapters()?.into_iter().enumerate() {
            let name = adapter_name(&adapter);
            // SAFETY: valid adapter; stops at DXGI_ERROR_NOT_FOUND.
            for output in (0..).map_while(|i| unsafe { adapter.EnumOutputs(i) }.ok()) {
                if let Some(monitor) = describe(&output, &name) {
                    found.push(Output { adapter: adapter.clone(), adapter_index, output, monitor });
                }
            }
        }
        sort_by_position(&mut found, |o| &o.monitor);
        Ok(found)
    }

    /// Desktop monitors in display-index order.
    pub fn enumerate() -> Result<Vec<Monitor>> {
        Ok(outputs()?.into_iter().map(|o| o.monitor).collect())
    }

    /// Like `enumerate`, empty (and logged) when DXGI fails.
    pub fn monitors() -> Vec<Monitor> {
        enumerate().unwrap_or_else(|e| {
            tracing::warn!(error = %e, "cannot list monitors through DXGI");
            Vec::new()
        })
    }

    /// The monitor with display index `index`.
    pub fn monitor_at(index: usize) -> Option<Monitor> {
        monitors().into_iter().nth(index)
    }

    /// The monitor whose GDI device name is `device`; capture opens its
    /// output by the same name.
    pub fn monitor_named(device: &str) -> Option<Monitor> {
        monitors().into_iter().find(|m| m.device == device)
    }

    fn describe(output: &IDXGIOutput, adapter: &str) -> Option<Monitor> {
        // SAFETY: valid output.
        let desc = unsafe { output.GetDesc() }.ok()?;
        if !desc.AttachedToDesktop.as_bool() {
            return None;
        }
        let (mut dpi_x, mut dpi_y) = (0, 0);
        // SAFETY: valid monitor handle and out-pointers.
        let scale = match unsafe { GetDpiForMonitor(desc.Monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) } {
            Ok(()) if dpi_x > 0 => dpi_x as f32 / BASE_DPI,
            _ => 1.0,
        };
        let r = desc.DesktopCoordinates;
        Some(Monitor {
            device: from_wide(&desc.DeviceName),
            adapter: adapter.to_string(),
            left: r.left,
            top: r.top,
            width: (r.right - r.left).max(0) as u32,
            height: (r.bottom - r.top).max(0) as u32,
            rotation: rotation(desc.Rotation),
            scale,
        })
    }

    /// The adapter's description, e.g. its GPU model.
    pub fn adapter_name(adapter: &IDXGIAdapter1) -> String {
        // SAFETY: valid adapter.
        unsafe { adapter.GetDesc1() }.map(|d| from_wide(&d.Description)).unwrap_or_else(|_| "unknown".into())
    }

    /// DXGI rotation as `Rotation`; unspecified counts as upright.
    pub fn rotation(value: DXGI_MODE_ROTATION) -> Rotation {
        match value {
            DXGI_MODE_ROTATION_ROTATE90 => Rotation::Rotate90,
            DXGI_MODE_ROTATION_ROTATE180 => Rotation::Rotate180,
            DXGI_MODE_ROTATION_ROTATE270 => Rotation::Rotate270,
            _ => Rotation::Identity,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(device: &str, left: i32, top: i32, width: u32, height: u32) -> Monitor {
        Monitor {
            device: device.into(),
            adapter: "gpu".into(),
            left,
            top,
            width,
            height,
            rotation: Rotation::Identity,
            scale: 1.0,
        }
    }

    fn order(mut monitors: Vec<Monitor>) -> Vec<String> {
        sort_by_position(&mut monitors, |m| m);
        monitors.into_iter().map(|m| m.device).collect()
    }

    #[test]
    fn primary_first_then_left_to_right() {
        let monitors = vec![
            monitor("right", 1920, 0, 2560, 1440),
            monitor("left", -1280, 100, 1280, 1024),
            monitor("primary", 0, 0, 1920, 1080),
            monitor("far-left", -3200, 0, 1920, 1080),
        ];
        assert_eq!(order(monitors), ["primary", "far-left", "left", "right"]);
    }

    #[test]
    fn stacked_monitors_go_top_to_bottom() {
        let monitors = vec![
            monitor("below", 0, 1080, 1920, 1080),
            monitor("above", 0, -1080, 1920, 1080),
            monitor("main", 0, 0, 1920, 1080),
        ];
        assert_eq!(order(monitors), ["main", "above", "below"]);
    }

    #[test]
    fn primary_holds_the_origin() {
        assert!(monitor("a", 0, 0, 1920, 1080).is_primary());
        assert!(!monitor("b", 1920, 0, 1920, 1080).is_primary());
        assert!(!monitor("c", -1920, 0, 1920, 1080).is_primary());
        assert!(!monitor("d", 0, 1080, 1920, 1080).is_primary());
    }

    #[test]
    fn display_info_is_in_points() {
        let mut m = monitor("a", 0, 0, 2880, 1620);
        m.scale = 1.5;
        assert_eq!(m.display_info(3), DisplayInfo { id: 3, width_pt: 1920, height_pt: 1080, scale: 1.5 });
        // A turned monitor reports its upright size.
        let mut turned = monitor("b", 0, 0, 1080, 1920);
        turned.rotation = Rotation::Rotate90;
        assert_eq!(turned.display_info(0), DisplayInfo { id: 0, width_pt: 1080, height_pt: 1920, scale: 1.0 });
        turned.scale = 0.0;
        assert_eq!(turned.display_info(0).scale, 1.0);
    }
}
