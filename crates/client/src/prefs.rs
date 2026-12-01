//! Settings remembered between launches of the home window: default video
//! settings and recently used targets, stored as `key=value` lines.

use std::fs;
use std::path::{Path, PathBuf};

use sshr_proto::Quality;

use crate::cli::{parse_quality, quality_name};
use crate::launcher::validate_target;
use crate::menu::FPS_CHOICES;

/// Most recent targets kept.
const MAX_RECENT: usize = 8;
const DEFAULT_FPS: u32 = 30;

#[derive(Debug, Clone, PartialEq)]
pub struct Prefs {
    pub quality: Quality,
    pub fps: u32,
    /// Most recent first.
    pub recent: Vec<String>,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs { quality: Quality::default(), fps: DEFAULT_FPS, recent: Vec::new() }
    }
}

impl Prefs {
    /// Loads saved settings; a missing or unreadable file gives the defaults,
    /// plus the target remembered by earlier versions.
    pub fn load() -> Prefs {
        let Some(dir) = prefs_dir() else { return Prefs::default() };
        match fs::read_to_string(dir.join("client.conf")) {
            Ok(text) => Prefs::parse(&text),
            Err(_) => {
                let mut prefs = Prefs::default();
                if let Some(target) = fs::read_to_string(dir.join("last_target")).ok().and_then(|t| validate_target(&t).ok()) {
                    prefs.recent.push(target);
                }
                prefs
            }
        }
    }

    pub fn save(&self) {
        let Some(dir) = prefs_dir() else { return };
        let path = dir.join("client.conf");
        let result = fs::create_dir_all(&dir).and_then(|()| fs::write(&path, self.render()));
        if let Err(e) = result {
            tracing::warn!(path = %path.display(), error = %e, "cannot save settings");
        }
    }

    /// Moves `target` to the front of the recent list.
    pub fn remember(&mut self, target: &str) {
        self.recent.retain(|t| t != target);
        self.recent.insert(0, target.to_string());
        self.recent.truncate(MAX_RECENT);
    }

    pub fn forget(&mut self, target: &str) {
        self.recent.retain(|t| t != target);
    }

    /// Unknown keys and invalid values are skipped.
    fn parse(text: &str) -> Prefs {
        let mut prefs = Prefs::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            match key {
                "quality" => prefs.quality = parse_quality(value).unwrap_or(prefs.quality),
                "fps" => prefs.fps = value.parse().ok().filter(|f| FPS_CHOICES.contains(f)).unwrap_or(prefs.fps),
                "recent" => {
                    if let Ok(target) = validate_target(value) {
                        if !prefs.recent.contains(&target) && prefs.recent.len() < MAX_RECENT {
                            prefs.recent.push(target);
                        }
                    }
                }
                _ => {}
            }
        }
        prefs
    }

    fn render(&self) -> String {
        let mut text = format!("quality={}\nfps={}\n", quality_name(self.quality), self.fps);
        for target in &self.recent {
            text.push_str(&format!("recent={target}\n"));
        }
        text
    }
}

fn prefs_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(Path::new(&home).join("Library/Application Support/sshr"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_skips_bad_lines() {
        let prefs = Prefs { quality: Quality::Original, fps: 60, recent: vec!["a@b".into(), "mini".into()] };
        assert_eq!(Prefs::parse(&prefs.render()), prefs);
        let parsed = Prefs::parse("quality=ultra\nfps=7\nrecent=has space\nrecent=-o\nrecent=ok\nrecent=ok\njunk\n");
        assert_eq!(parsed, Prefs { recent: vec!["ok".into()], ..Prefs::default() });
    }

    #[test]
    fn recent_list_is_most_recent_first_and_bounded() {
        let mut prefs = Prefs::default();
        for i in 0..10 {
            prefs.remember(&format!("host{i}"));
        }
        prefs.remember("host5");
        assert_eq!(prefs.recent.len(), MAX_RECENT);
        assert_eq!(prefs.recent[0], "host5");
        assert_eq!(prefs.recent[1], "host9");
        prefs.forget("host5");
        assert_eq!(prefs.recent[0], "host9");
    }
}
