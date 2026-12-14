//! Settings remembered between launches: default video settings, recently
//! used targets, and per target the remote system and whether Ctrl and
//! Cmd/Win are swapped. Stored as `key=value` lines; per-target lines read
//! `key=<target> <value>`. Unknown lines are skipped, so older versions
//! still read the file.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

use sshr_proto::Quality;

use crate::cli::{parse_quality, quality_name, RemoteOs};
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
    /// System of each target that connected before (never `Auto`).
    remote_os: BTreeMap<String, RemoteOs>,
    /// Targets for which the user turned off swapping Ctrl and Cmd/Win (on by default).
    no_swap: BTreeSet<String>,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            quality: Quality::default(),
            fps: DEFAULT_FPS,
            recent: Vec::new(),
            remote_os: BTreeMap::new(),
            no_swap: BTreeSet::new(),
        }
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
        self.remote_os.remove(target);
        self.no_swap.remove(target);
    }

    /// The remembered system of `target`, `Auto` when unknown.
    pub fn remote_os(&self, target: &str) -> RemoteOs {
        self.remote_os.get(target).copied().unwrap_or(RemoteOs::Auto)
    }

    /// Records the system `target` reported; returns whether it changed.
    pub fn set_remote_os(&mut self, target: &str, os: RemoteOs) -> bool {
        if os == RemoteOs::Auto {
            return self.remote_os.remove(target).is_some();
        }
        self.remote_os.insert(target.to_string(), os) != Some(os)
    }

    /// Whether Ctrl and Cmd/Win are swapped when `target` runs the other system.
    pub fn swap_modifiers(&self, target: &str) -> bool {
        !self.no_swap.contains(target)
    }

    pub fn set_swap_modifiers(&mut self, target: &str, swap: bool) {
        if swap {
            self.no_swap.remove(target);
        } else {
            self.no_swap.insert(target.to_string());
        }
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
                "remote_os" => {
                    if let Some((target, os)) = per_target(value).and_then(|(t, v)| Some((t, RemoteOs::parse(v)?))) {
                        prefs.set_remote_os(&target, os);
                    }
                }
                "swap_modifiers" => match per_target(value) {
                    Some((target, "off")) => prefs.set_swap_modifiers(&target, false),
                    Some((target, "on")) => prefs.set_swap_modifiers(&target, true),
                    _ => {}
                },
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
        for (target, os) in &self.remote_os {
            text.push_str(&format!("remote_os={target} {}\n", os.name()));
        }
        for target in &self.no_swap {
            text.push_str(&format!("swap_modifiers={target} off\n"));
        }
        text
    }
}

/// Splits `<target> <value>`; the target must be valid.
fn per_target(value: &str) -> Option<(String, &str)> {
    let (target, value) = value.split_once(' ')?;
    Some((validate_target(target).ok()?, value.trim()))
}

fn prefs_dir() -> Option<PathBuf> {
    sshr_proto::paths::config_dir().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_skips_bad_lines() {
        let mut prefs = Prefs { quality: Quality::Original, fps: 60, recent: vec!["a@b".into(), "mini".into()], ..Prefs::default() };
        prefs.set_remote_os("a@b", RemoteOs::Windows);
        prefs.set_remote_os("mini", RemoteOs::Macos);
        prefs.set_swap_modifiers("a@b", false);
        assert_eq!(Prefs::parse(&prefs.render()), prefs);
        let parsed = Prefs::parse("quality=ultra\nfps=7\nrecent=has space\nrecent=-o\nrecent=ok\nrecent=ok\njunk\n");
        assert_eq!(parsed, Prefs { recent: vec!["ok".into()], ..Prefs::default() });
    }

    #[test]
    fn per_target_system_and_swap() {
        let text = "quality=high\nrecent=pc\nremote_os=pc windows\nremote_os=mac macos\nremote_os=bad auto\n\
                    remote_os=x linux\nremote_os=-o windows\nremote_os=nospace\nswap_modifiers=pc off\nswap_modifiers=mac maybe\n";
        let mut prefs = Prefs::parse(text);
        assert_eq!(prefs.remote_os("pc"), RemoteOs::Windows);
        assert_eq!(prefs.remote_os("mac"), RemoteOs::Macos);
        for unknown in ["bad", "x", "-o", "nospace", "new"] {
            assert_eq!(prefs.remote_os(unknown), RemoteOs::Auto, "{unknown}");
        }
        assert!(!prefs.swap_modifiers("pc"));
        assert!(prefs.swap_modifiers("mac"));
        assert!(!prefs.set_remote_os("pc", RemoteOs::Windows));
        assert!(prefs.set_remote_os("pc", RemoteOs::Macos));
        prefs.forget("pc");
        assert_eq!((prefs.remote_os("pc"), prefs.swap_modifiers("pc")), (RemoteOs::Auto, true));
    }

    /// Files of earlier versions have no per-target lines; files of this
    /// version only add lines that earlier parsers skip.
    #[test]
    fn older_files_still_parse() {
        let old = Prefs::parse("quality=standard\nfps=60\nrecent=me@box\n");
        assert_eq!(old, Prefs { quality: Quality::Standard, fps: 60, recent: vec!["me@box".into()], ..Prefs::default() });
        assert_eq!(old.remote_os("me@box"), RemoteOs::Auto);
        assert!(old.swap_modifiers("me@box"));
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
