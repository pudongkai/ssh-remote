//! Turning, scaling and BGRA -> NV12 conversion on the graphics card that
//! holds the desktop image, so only the encoder touches the result.

#[cfg(windows)]
mod converter;
#[cfg(windows)]
mod texture;

#[cfg(windows)]
pub use converter::Converter;
#[cfg(windows)]
pub use texture::{create_texture, texture_desc, Nv12Texture};

/// Environment variable that turns one GPU stage off, for testing the fallbacks.
const DISABLE_ENV: &str = "SSHR_DISABLE_GPU";

/// A stage named by `SSHR_DISABLE_GPU`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuStage {
    /// Hardware encoding.
    Encoder,
    /// Conversion on the GPU, and with it hardware encoding.
    Convert,
}

fn parse_stage(value: &str) -> Option<GpuStage> {
    match value.trim() {
        "encoder" => Some(GpuStage::Encoder),
        "convert" => Some(GpuStage::Convert),
        _ => None,
    }
}

/// The stage turned off for this process; unknown values are logged and ignored.
pub fn disabled_stage() -> Option<GpuStage> {
    let value = std::env::var(DISABLE_ENV).ok().filter(|v| !v.is_empty())?;
    let stage = parse_stage(&value);
    if stage.is_none() {
        tracing::warn!(value, "ignoring {DISABLE_ENV}: expected `encoder` or `convert`");
    }
    stage
}

#[cfg(all(test, windows))]
pub(super) mod test_support;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_known_stages_only() {
        assert_eq!(parse_stage("encoder"), Some(GpuStage::Encoder));
        assert_eq!(parse_stage(" convert "), Some(GpuStage::Convert));
        assert_eq!(parse_stage("1"), None);
    }
}
