//! How much of the picture a frame changed, from the capture API's dirty
//! rectangles. Shared by every capture source that reports them.

/// Below this share of the picture changed, a frame counts as a minor change.
pub const MINOR_CHANGE_SHARE: f64 = 0.01;

/// Whether `dirty_area` (in pixels of a `width x height` picture) is small.
/// An unknown dirty area counts as a major change.
pub fn is_minor_change(dirty_area: Option<f64>, width: u32, height: u32) -> bool {
    let total = f64::from(width) * f64::from(height);
    dirty_area.is_some_and(|area| total > 0.0 && area < total * MINOR_CHANGE_SHARE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_dirty_area_is_minor() {
        assert!(is_minor_change(Some(100.0), 1920, 1080));
        assert!(!is_minor_change(Some(1920.0 * 1080.0 * 0.02), 1920, 1080));
        assert!(!is_minor_change(None, 1920, 1080));
        assert!(!is_minor_change(Some(0.0), 0, 0));
    }
}
