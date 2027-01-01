//! Directories offered when a client starts a session.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use sshr_proto::term::{ErrorCode, MAX_DIR_ENTRIES};

use super::Refusal;

const MAX_RECENT: usize = 50;

/// `path` as an absolute, existing directory. `~` stands for `home`.
pub fn resolve(path: &str, home: &Path) -> Result<PathBuf, Refusal> {
    let path = path.trim();
    let resolved = match path.strip_prefix('~') {
        Some("") => home.to_path_buf(),
        Some(rest) if rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
        _ => PathBuf::from(path),
    };
    if resolved.is_absolute() && resolved.is_dir() {
        Ok(resolved)
    } else {
        Err(Refusal::new(ErrorCode::BadDirectory, format!("目录不存在或不是绝对路径：{path}")))
    }
}

/// Names of the visible subdirectories of `dir`, sorted.
pub fn subdirectories(dir: &Path) -> Result<Vec<String>, Refusal> {
    let read = || -> io::Result<Vec<String>> {
        let mut names: Vec<String> = fs::read_dir(dir)?
            .flatten()
            .filter_map(|entry| Some((entry.file_name().into_string().ok()?, entry)))
            .filter(|(name, entry)| !name.starts_with('.') && entry.path().is_dir())
            .map(|(name, _)| name)
            .collect();
        names.sort_unstable_by_key(|name| name.to_lowercase());
        names.truncate(MAX_DIR_ENTRIES);
        Ok(names)
    };
    read().map_err(|e| Refusal::new(ErrorCode::BadDirectory, format!("不能读取目录 {}：{e}", dir.display())))
}

/// Distinct directories that still exist, most recently used first.
/// `used` holds each directory with the time of its use.
pub fn recent(mut used: Vec<(u64, String)>) -> Vec<String> {
    used.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    let mut seen = HashSet::new();
    used.into_iter()
        .map(|(_, dir)| dir)
        .filter(|dir| seen.insert(dir.clone()) && Path::new(dir).is_dir())
        .take(MAX_RECENT)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_only_visible_directories() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["b", "A", ".hidden", "中文 目录"] {
            fs::create_dir(dir.path().join(name)).unwrap();
        }
        fs::write(dir.path().join("file"), "").unwrap();
        assert_eq!(subdirectories(dir.path()).unwrap(), ["A", "b", "中文 目录"]);
        let err = subdirectories(&dir.path().join("missing")).unwrap_err();
        assert_eq!(err.code, ErrorCode::BadDirectory);
    }

    #[test]
    fn listing_is_limited() {
        let dir = tempfile::tempdir().unwrap();
        (0..501).for_each(|n| fs::create_dir(dir.path().join(n.to_string())).unwrap());
        assert_eq!(subdirectories(dir.path()).unwrap().len(), 500);
    }

    #[test]
    fn resolves_home_and_rejects_the_rest() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join("src")).unwrap();
        fs::write(home.path().join("file"), "").unwrap();
        assert_eq!(resolve("~", home.path()).unwrap(), home.path());
        assert_eq!(resolve("~/src", home.path()).unwrap(), home.path().join("src"));
        for bad in ["src", "", "~other", "~/missing", "~/file"] {
            assert_eq!(resolve(bad, home.path()).unwrap_err().code, ErrorCode::BadDirectory, "{bad}");
        }
    }

    #[test]
    fn recent_directories_are_distinct_and_ordered() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let path = |d: &tempfile::TempDir| d.path().to_str().unwrap().to_string();
        let used = vec![(1, path(&a)), (2, path(&b)), (3, path(&a)), (9, "/no/such/dir".into())];
        assert_eq!(recent(used), [path(&a), path(&b)]);
    }
}
