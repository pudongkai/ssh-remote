//! Reads ScreenCaptureKit's per-frame attachments: frame status and the
//! rectangles that changed since the previous frame.

use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CFString, CGRect};
use objc2_core_graphics::CGRectMakeWithDictionaryRepresentation;
use objc2_core_media::CMSampleBuffer;
use objc2_screen_capture_kit::{SCFrameStatus, SCStreamFrameInfoDirtyRects, SCStreamFrameInfoStatus};

/// Below this share of the picture changed, a frame counts as a minor change.
pub const MINOR_CHANGE_SHARE: f64 = 0.01;

pub struct FrameInfo {
    pub status: SCFrameStatus,
    /// Total dirty area in output pixels; None when ScreenCaptureKit gave no rects.
    pub dirty_area: Option<f64>,
}

impl FrameInfo {
    /// Whether the changed area is small against a `width x height` picture.
    /// Unknown dirty areas count as major changes.
    pub fn is_minor_change(&self, width: u32, height: u32) -> bool {
        let total = f64::from(width) * f64::from(height);
        self.dirty_area.is_some_and(|area| total > 0.0 && area < total * MINOR_CHANGE_SHARE)
    }
}

/// The first attachment dictionary's frame info, if the sample carries one.
pub fn frame_info(sample: &CMSampleBuffer) -> Option<FrameInfo> {
    // SAFETY: valid sample buffer; the array holds CFDictionary attachments.
    let attachments = unsafe { sample.sample_attachments_array(false) }?;
    if attachments.is_empty() {
        return None;
    }
    // SAFETY: element 0 exists and is a CFDictionary.
    let dict = unsafe { &*(attachments.value_at_index(0) as *const CFDictionary) };
    // SAFETY: the key is a static NSString, toll-free bridged to CFString; when
    // present the value is a CFNumber.
    let status = unsafe { value::<CFNumber>(dict, SCStreamFrameInfoStatus) }?.as_i64()?;
    // SAFETY: as above; the value is a CFArray of CGRect dictionaries.
    let rects = unsafe { value::<CFArray>(dict, SCStreamFrameInfoDirtyRects) };
    Some(FrameInfo { status: SCFrameStatus(status as isize), dirty_area: rects.map(|r| dirty_area(&r)) })
}

/// # Safety
/// When present, the value for `key` must be a `T`.
unsafe fn value<T: objc2_core_foundation::Type>(dict: &CFDictionary, key: &objc2_foundation::NSString) -> Option<CFRetained<T>> {
    let key = (key as *const objc2_foundation::NSString).cast::<CFString>();
    // SAFETY: valid dictionary and key.
    let value = unsafe { dict.value(key.cast()) };
    let value = std::ptr::NonNull::new(value as *mut T)?;
    // SAFETY: a borrowed (+0) object of type `T`, retained here.
    Some(unsafe { CFRetained::retain(value) })
}

fn dirty_area(rects: &CFArray) -> f64 {
    (0..rects.len())
        .filter_map(|i| {
            // SAFETY: `i` is in bounds and each element is a CFDictionary.
            let dict = unsafe { &*(rects.value_at_index(i as isize) as *const CFDictionary) };
            let mut rect = CGRect::default();
            // SAFETY: valid dictionary and out pointer.
            unsafe { CGRectMakeWithDictionaryRepresentation(Some(dict), &mut rect) }.then_some(rect)
        })
        .map(|r| r.size.width.max(0.0) * r.size.height.max(0.0))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_dirty_area_is_minor() {
        let info = |area| FrameInfo { status: SCFrameStatus::Complete, dirty_area: area };
        assert!(info(Some(100.0)).is_minor_change(1920, 1080));
        assert!(!info(Some(1920.0 * 1080.0 * 0.02)).is_minor_change(1920, 1080));
        assert!(!info(None).is_minor_change(1920, 1080));
        assert!(!info(Some(0.0)).is_minor_change(0, 0));
    }
}
