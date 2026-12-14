//! System fonts for the egui windows, matching native text: on macOS SF Pro
//! for Latin letters and digits and PingFang SC for Chinese (Hiragino Sans GB
//! when PingFang is missing); on Windows Segoe UI and Microsoft YaHei UI.
//! Each comes in a regular and a semibold (or bold) weight. egui's own fonts
//! have no Chinese glyphs and stay as the last fallback for symbols.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::epaint::text::VariationCoords;
use egui::{FontData, FontDefinitions, FontFamily, FontTweak};

const SF_PRO: &str = "/System/Library/Fonts/SFNS.ttf";

/// PingFang ships as a downloadable system asset whose directory name is a
/// hash, so it is looked up under this root.
const ASSET_ROOT: &str = "/System/Library/AssetsV2";

/// One face of a font file.
#[derive(Debug, Clone, PartialEq)]
struct Face {
    path: PathBuf,
    /// Index inside a font collection (`.ttc`).
    index: u32,
    /// `wght` axis value for a variable font.
    weight: Option<f32>,
    /// Downward shift, as a fraction of the font size, that centres the face
    /// in egui's line box next to the Latin font.
    y_offset: f32,
}

impl Face {
    fn new(path: PathBuf, index: u32) -> Face {
        Face { path, index, weight: None, y_offset: 0.0 }
    }
}

/// Regular and semibold faces of one script.
#[derive(Debug, Clone, PartialEq)]
struct Pair {
    regular: Face,
    semibold: Face,
}

/// The fonts to load, Latin first.
#[derive(Debug, Clone, PartialEq)]
struct Plan {
    latin: Option<Pair>,
    cjk: Option<Pair>,
}

pub fn install(ctx: &egui::Context) {
    let plan = if cfg!(windows) { windows_plan(&windows_dir()) } else { mac_plan() };
    let mut fonts = FontDefinitions::default();
    let mut files = FontFiles::default();
    let mut regular = Vec::new();
    let mut semibold = Vec::new();
    for (name, pair) in [("latin", &plan.latin), ("cjk", &plan.cjk)] {
        let Some(pair) = pair else { continue };
        let (Some(r), Some(b)) = (files.face(&pair.regular), files.face(&pair.semibold)) else {
            tracing::warn!(script = name, path = %pair.regular.path.display(), "system font not found");
            continue;
        };
        fonts.font_data.insert(name.into(), Arc::new(r));
        fonts.font_data.insert(format!("{name}-semibold"), Arc::new(b));
        regular.push(name.to_string());
        semibold.push(format!("{name}-semibold"));
        tracing::debug!(script = name, path = %pair.regular.path.display(), "font loaded");
    }
    if !regular.iter().any(|f| f == "cjk") {
        tracing::warn!("no CJK system font found; Chinese text will not render");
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

/// Font files read so far; a collection or variable font serves several faces.
#[derive(Default)]
struct FontFiles(HashMap<PathBuf, Option<Vec<u8>>>);

impl FontFiles {
    fn face(&mut self, face: &Face) -> Option<FontData> {
        let bytes = self.0.entry(face.path.clone()).or_insert_with(|| std::fs::read(&face.path).ok()).clone()?;
        let mut tweak = FontTweak { y_offset_factor: face.y_offset, ..FontTweak::default() };
        if let Some(weight) = face.weight {
            tweak.coords = VariationCoords::new([("wght", weight)]);
        }
        Some(FontData { index: face.index, tweak, ..FontData::from_owned(bytes) })
    }
}

/// SF Pro (a variable font, weight chosen with the `wght` axis) and PingFang
/// SC or Hiragino Sans GB.
fn mac_plan() -> Plan {
    let sf = |weight| Face { weight: Some(weight), ..Face::new(SF_PRO.into(), 0) };
    let latin = Some(Pair { regular: sf(400.0), semibold: sf(600.0) });
    let cjk_face = |path: &PathBuf, index, y_offset| Face { y_offset, ..Face::new(path.clone(), index) };
    let cjk = if let Some(path) = find_pingfang(Path::new(ASSET_ROOT)) {
        // PingFang.ttc: HK, MO, TC, SC for each weight; SC Regular is 3, SC Semibold 11.
        Some(Pair { regular: cjk_face(&path, 3, 0.06), semibold: cjk_face(&path, 11, 0.06) })
    } else {
        let hiragino = PathBuf::from("/System/Library/Fonts/Hiragino Sans GB.ttc");
        hiragino.exists().then(|| Pair { regular: cjk_face(&hiragino, 0, 0.16), semibold: cjk_face(&hiragino, 2, 0.16) })
    };
    Plan { latin, cjk }
}

/// Segoe UI (`segoeui.ttf`, `seguisb.ttf`) and Microsoft YaHei UI, which is
/// face 1 of `msyh.ttc` / `msyhbd.ttc` (face 0 is Microsoft YaHei).
fn windows_plan(windir: &Path) -> Plan {
    let fonts = windir.join("Fonts");
    let face = |file: &str, index| Face::new(fonts.join(file), index);
    Plan {
        latin: Some(Pair { regular: face("segoeui.ttf", 0), semibold: face("seguisb.ttf", 0) }),
        cjk: Some(Pair { regular: face("msyh.ttc", 1), semibold: face("msyhbd.ttc", 1) }),
    }
}

/// `%WINDIR%`, else `%SystemRoot%`, else `C:\Windows`.
fn windows_dir() -> PathBuf {
    std::env::var_os("WINDIR").or_else(|| std::env::var_os("SystemRoot")).map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_fonts_come_from_the_fonts_folder() {
        let windir = Path::new("C:/Windows");
        let plan = windows_plan(windir);
        let latin = plan.latin.unwrap();
        let cjk = plan.cjk.unwrap();
        assert_eq!(latin.regular.path, windir.join("Fonts").join("segoeui.ttf"));
        assert_eq!(latin.semibold.path, windir.join("Fonts").join("seguisb.ttf"));
        assert_eq!((cjk.regular.path.file_name().unwrap(), cjk.regular.index), ("msyh.ttc".as_ref(), 1));
        assert_eq!((cjk.semibold.path.file_name().unwrap(), cjk.semibold.index), ("msyhbd.ttc".as_ref(), 1));
        assert!(latin.regular.weight.is_none() && cjk.regular.weight.is_none());
    }

    #[test]
    fn mac_latin_font_is_variable_sf_pro() {
        let latin = mac_plan().latin.unwrap();
        assert_eq!(latin.regular.path, Path::new(SF_PRO));
        assert_eq!((latin.regular.weight, latin.semibold.weight), (Some(400.0), Some(600.0)));
    }
}
