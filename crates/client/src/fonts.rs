//! System fonts for the egui windows, matching native macOS text: SF Pro for
//! Latin letters and digits, PingFang SC for Chinese (Hiragino Sans GB when
//! PingFang is missing), each in a regular and a semibold weight. egui's own
//! fonts have no Chinese glyphs and stay as the last fallback for symbols.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::epaint::text::VariationCoords;
use egui::{FontData, FontDefinitions, FontFamily, FontTweak};

const SF_PRO: &str = "/System/Library/Fonts/SFNS.ttf";

/// PingFang ships as a downloadable system asset whose directory name is a
/// hash, so it is looked up under this root.
const ASSET_ROOT: &str = "/System/Library/AssetsV2";

/// A face inside a font collection, with the downward shift (as a fraction of
/// the font size) that centres it in egui's line box next to SF Pro.
struct Cjk {
    path: PathBuf,
    regular: u32,
    semibold: u32,
    y_offset: f32,
}

pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let mut regular = Vec::new();
    let mut semibold = Vec::new();

    if let Ok(bytes) = std::fs::read(SF_PRO) {
        fonts.font_data.insert("sf".into(), Arc::new(sf_face(&bytes, 400.0)));
        fonts.font_data.insert("sf-semibold".into(), Arc::new(sf_face(&bytes, 600.0)));
        regular.push("sf".to_string());
        semibold.push("sf-semibold".to_string());
    } else {
        tracing::warn!("SF Pro not found; Latin text uses the Chinese font");
    }

    match find_cjk().and_then(|cjk| Some((std::fs::read(&cjk.path).ok()?, cjk))) {
        Some((bytes, cjk)) => {
            let face = |index| {
                let tweak = FontTweak { y_offset_factor: cjk.y_offset, ..FontTweak::default() };
                FontData { index, tweak, ..FontData::from_owned(bytes.clone()) }
            };
            fonts.font_data.insert("cjk".into(), Arc::new(face(cjk.regular)));
            fonts.font_data.insert("cjk-semibold".into(), Arc::new(face(cjk.semibold)));
            regular.push("cjk".to_string());
            semibold.push("cjk-semibold".to_string());
            tracing::debug!(path = %cjk.path.display(), "CJK font loaded");
        }
        None => tracing::warn!("no CJK system font found; Chinese text will not render"),
    }

    let fallback = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let proportional = regular.iter().cloned().chain(fallback.iter().cloned()).collect();
    let bold = semibold.into_iter().chain(fallback).collect();
    fonts.families.insert(FontFamily::Proportional, proportional);
    fonts.families.insert(FontFamily::Name(crate::theme::BOLD.into()), bold);
    // Monospace keeps egui's font for Latin and borrows the Chinese one.
    if regular.last().is_some_and(|f| f == "cjk") {
        let mono = fonts.families.entry(FontFamily::Monospace).or_default();
        mono.insert(mono.len().min(1), "cjk".into());
    }
    ctx.set_fonts(fonts);
}

/// SF Pro is a variable font; the weight is chosen with the `wght` axis.
fn sf_face(bytes: &[u8], weight: f32) -> FontData {
    let tweak = FontTweak { coords: VariationCoords::new([("wght", weight)]), ..FontTweak::default() };
    FontData { tweak, ..FontData::from_owned(bytes.to_vec()) }
}

fn find_cjk() -> Option<Cjk> {
    if let Some(path) = find_pingfang(Path::new(ASSET_ROOT)) {
        // PingFang.ttc: HK, MO, TC, SC for each weight; SC Regular is 3, SC Semibold 11.
        return Some(Cjk { path, regular: 3, semibold: 11, y_offset: 0.06 });
    }
    let hiragino = PathBuf::from("/System/Library/Fonts/Hiragino Sans GB.ttc");
    hiragino.exists().then_some(Cjk { path: hiragino, regular: 0, semibold: 2, y_offset: 0.16 })
}

/// `<root>/com_apple_MobileAsset_Font*/<hash>.asset/AssetData/PingFang.ttc`
fn find_pingfang(root: &Path) -> Option<PathBuf> {
    let font_dirs = std::fs::read_dir(root).ok()?.flatten().filter(|e| e.file_name().to_string_lossy().starts_with("com_apple_MobileAsset_Font"));
    font_dirs
        .filter_map(|dir| std::fs::read_dir(dir.path()).ok())
        .flat_map(|assets| assets.flatten())
        .map(|asset| asset.path().join("AssetData/PingFang.ttc"))
        .find(|path| path.exists())
}
