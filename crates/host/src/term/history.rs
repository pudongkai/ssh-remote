//! Past Claude Code sessions, read from `~/.claude/projects/*/*.jsonl`.
//! Nothing there is ever modified.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use sshr_proto::term::HistoryItem;

use super::printable;

/// Only sessions used within this time are listed.
const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 3600);
const MAX_ITEMS: usize = 100;
/// The working directory and first question are near the start of a file.
const HEAD_LEN: u64 = 64 * 1024;
const TITLE_CHARS: usize = 40;
const CACHE_TIME: Duration = Duration::from_secs(30);

/// Scans the projects directory, remembering the result for a while.
pub struct History {
    projects: PathBuf,
    cache: Option<(Instant, Vec<HistoryItem>)>,
}

impl History {
    pub fn new(home: &Path) -> History {
        History { projects: home.join(".claude/projects"), cache: None }
    }

    /// Newest first. `active_session` is left empty.
    pub fn items(&mut self) -> &[HistoryItem] {
        if !self.cache.as_ref().is_some_and(|(at, _)| at.elapsed() < CACHE_TIME) {
            self.cache = Some((Instant::now(), scan(&self.projects, SystemTime::now())));
        }
        self.cache.as_ref().map_or(&[], |(_, items)| items)
    }

    /// First question asked in a session, once there is one.
    pub fn prompt(&self, session_id: &str) -> Option<String> {
        read_head(&self.file(session_id)?).ok()?.prompt
    }

    /// Whether Claude Code certainly has no conversation to resume for the
    /// session. Without a projects directory it may keep them elsewhere.
    pub fn never_used(&self, session_id: &str) -> bool {
        self.projects.is_dir() && self.file(session_id).is_none()
    }

    /// Directory the session was started in, which is where Claude Code can
    /// resume it.
    pub fn cwd(&self, session_id: &str) -> Option<String> {
        read_head(&self.file(session_id)?).ok()?.cwd
    }

    /// The session's conversation. Of several files in different projects the
    /// newest one counts.
    pub fn file(&self, session_id: &str) -> Option<PathBuf> {
        let name = format!("{session_id}.jsonl");
        let modified = |path: &PathBuf| fs::metadata(path).ok().filter(|meta| meta.is_file())?.modified().ok();
        let files = subdirs(&self.projects).map(|dir| dir.join(&name)).filter_map(|path| Some((modified(&path)?, path)));
        files.max().map(|(_, path)| path)
    }
}

fn subdirs(projects: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(projects).into_iter().flatten().flatten().map(|entry| entry.path()).filter(|path| path.is_dir())
}

fn scan(projects: &Path, now: SystemTime) -> Vec<HistoryItem> {
    let mut files: Vec<(SystemTime, PathBuf)> = subdirs(projects)
        .flat_map(|dir| fs::read_dir(dir).into_iter().flatten().flatten())
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .filter(|(modified, path)| {
            session_id(path).is_some() && now.duration_since(*modified).unwrap_or_default() <= MAX_AGE
        })
        .collect();
    files.sort_unstable_by(|a, b| b.cmp(a));
    // A session can have files in several projects; the newest one counts.
    let mut listed = HashSet::new();
    let items = files.iter().filter_map(|(modified, path)| history_item(*modified, path));
    items.filter(|item| listed.insert(item.claude_session_id.clone())).take(MAX_ITEMS).collect()
}

/// The file name, if it is one of a session (others belong to subagents).
fn session_id(path: &Path) -> Option<&str> {
    let is_jsonl = path.extension().is_some_and(|ext| ext == "jsonl");
    path.file_stem()?.to_str().filter(|stem| is_jsonl && uuid::Uuid::parse_str(stem).is_ok())
}

fn history_item(modified: SystemTime, path: &Path) -> Option<HistoryItem> {
    let head = match read_head(path) {
        Ok(head) => head,
        Err(e) => {
            tracing::debug!(path = %path.display(), error = %e, "skipping history file");
            return None;
        }
    };
    let cwd = head.cwd?;
    let title = match head.prompt {
        Some(prompt) => prompt,
        // A complete file without a question has nothing to resume.
        None if !head.truncated => return None,
        None => Path::new(&cwd).file_name()?.to_string_lossy().into_owned(),
    };
    Some(HistoryItem {
        claude_session_id: session_id(path)?.to_string(),
        cwd,
        title,
        updated_at: modified.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
        active_session: None,
    })
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Head {
    cwd: Option<String>,
    prompt: Option<String>,
    /// The file goes on after the part that was read.
    truncated: bool,
}

fn read_head(path: &Path) -> io::Result<Head> {
    let mut bytes = Vec::new();
    File::open(path)?.take(HEAD_LEN).read_to_end(&mut bytes)?;
    let mut head = Head { truncated: bytes.len() as u64 == HEAD_LEN, ..Head::default() };
    for line in bytes.split(|&b| b == b'\n') {
        // Damaged lines and the cut-off last one are skipped.
        let Ok(record) = serde_json::from_slice::<Value>(line) else { continue };
        if head.cwd.is_none() {
            head.cwd = record["cwd"].as_str().map(String::from);
        }
        if head.prompt.is_none() {
            head.prompt = prompt_of(&record);
        }
        if head.cwd.is_some() && head.prompt.is_some() {
            break;
        }
    }
    Ok(head)
}

/// Start of a question typed by the user.
fn prompt_of(record: &Value) -> Option<String> {
    typed_texts(record).first().map(|text| printable(text, TITLE_CHARS))
}

/// What the user typed in this record. Records Claude Code adds itself
/// (command output, reminders) are marked as meta or start with a tag.
pub fn typed_texts(record: &Value) -> Vec<&str> {
    if record["type"] != "user" || record["isMeta"] == true {
        return Vec::new();
    }
    let content = &record["message"]["content"];
    match content.as_array() {
        Some(parts) => parts.iter().filter(|part| part["type"] == "text").filter_map(|part| typed_text(part["text"].as_str()?)).collect(),
        None => content.as_str().and_then(typed_text).into_iter().collect(),
    }
}

fn typed_text(text: &str) -> Option<&str> {
    let text = text.trim();
    (!text.is_empty() && !text.starts_with('<')).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: Duration = Duration::from_secs(24 * 3600);

    fn id(n: usize) -> String {
        format!("00000000-0000-4000-8000-{n:012}")
    }

    fn user(cwd: &str, text: &str) -> String {
        serde_json::json!({"type": "user", "cwd": cwd, "message": {"role": "user", "content": text}}).to_string()
    }

    struct Projects(tempfile::TempDir);

    impl Projects {
        fn new() -> Projects {
            let home = tempfile::tempdir().unwrap();
            Projects(home)
        }

        fn add(&self, name: &str, content: &str, age: Duration) {
            self.add_to("-tmp-demo", name, content, age);
        }

        fn add_to(&self, project: &str, name: &str, content: &str, age: Duration) {
            let dir = self.0.path().join(".claude/projects").join(project);
            fs::create_dir_all(&dir).unwrap();
            let path = dir.join(format!("{name}.jsonl"));
            fs::write(&path, content).unwrap();
            File::options().write(true).open(&path).unwrap().set_modified(SystemTime::now() - age).unwrap();
        }

        fn history(&self) -> History {
            History::new(self.0.path())
        }
    }

    #[test]
    fn lists_recent_sessions_and_skips_broken_files() {
        let projects = Projects::new();
        let long = "长".repeat(41);
        projects.add(&id(1), &user("/tmp/a", &long), DAY * 29);
        projects.add(&id(2), &user("/tmp/b", "too old"), DAY * 31);
        projects.add(&id(3), "{\"type\":\"user\",\"cwd\":\"/tmp", DAY);
        projects.add(&id(4), &serde_json::json!({"type": "user", "message": {"content": "no cwd"}}).to_string(), DAY);
        projects.add("agent-1234", &user("/tmp/c", "subagent"), DAY);
        projects.add(&id(5), &format!("not json\n{}", user("/tmp/d", "second line\n is fine")), DAY * 2);
        let mut history = projects.history();
        let items = history.items();
        let summary: Vec<_> = items.iter().map(|i| (i.claude_session_id.clone(), i.cwd.as_str(), i.title.as_str())).collect();
        let first_40: String = long.chars().take(40).collect();
        assert_eq!(summary, [(id(5), "/tmp/d", "second line is fine"), (id(1), "/tmp/a", first_40.as_str())]);
        assert!(items[0].updated_at > items[1].updated_at);
    }

    #[test]
    fn large_files_are_listed_from_their_start() {
        let projects = Projects::new();
        let filler = user("/tmp/a", &"x".repeat(200_000));
        projects.add(&id(1), &format!("{}\n{filler}", user("/tmp/a", "question")), DAY);
        // The question itself does not fit into the part that is read.
        let meta = serde_json::json!({"type": "system", "cwd": "/tmp/project"});
        projects.add(&id(2), &format!("{meta}\n{filler}"), DAY * 2);
        let mut history = projects.history();
        let titles: Vec<_> = history.items().iter().map(|i| i.title.as_str()).collect();
        assert_eq!(titles, ["question", "project"]);
    }

    #[test]
    fn a_session_in_several_projects_is_listed_once() {
        let projects = Projects::new();
        projects.add_to("-tmp-a", &id(1), &user("/tmp/a", "old copy"), DAY * 3);
        projects.add_to("-tmp-b", &id(1), &user("/tmp/b", "newest copy"), DAY);
        projects.add_to("-tmp-c", &id(2), &user("/tmp/c", "other"), DAY * 2);
        // A copy that cannot be listed does not hide the others.
        projects.add_to("-tmp-d", &id(2), "broken", DAY);
        let mut history = projects.history();
        let items: Vec<_> = history.items().iter().map(|i| (i.cwd.as_str(), i.title.as_str())).collect();
        assert_eq!(items, [("/tmp/b", "newest copy"), ("/tmp/c", "other")]);
        assert_eq!(history.cwd(&id(1)), Some("/tmp/b".into()));
    }

    #[test]
    fn at_most_100_newest_items() {
        let projects = Projects::new();
        (0..101).for_each(|n| projects.add(&id(n), &user("/tmp/a", &n.to_string()), Duration::from_secs(n as u64 * 60)));
        let mut history = projects.history();
        let items = history.items();
        assert_eq!(items.len(), 100);
        assert_eq!((items[0].title.as_str(), items[99].title.as_str()), ("0", "99"));
    }

    #[test]
    fn prompt_skips_records_the_user_did_not_type() {
        let projects = Projects::new();
        let meta = serde_json::json!({"type": "user", "isMeta": true, "cwd": "/a", "message": {"content": "meta"}});
        let parts = serde_json::json!({"type": "user", "cwd": "/a", "message": {"content": [
            {"type": "tool_result", "content": "x"}, {"type": "text", "text": "real question"}]}});
        projects.add(&id(1), &format!("{meta}\n{}\n{parts}\n", user("/a", "<command-name>/clear</command-name>")), DAY);
        assert_eq!(projects.history().prompt(&id(1)), Some("real question".into()));
        assert_eq!(projects.history().prompt(&id(2)), None);
    }

    #[test]
    fn missing_projects_directory_is_empty() {
        let home = tempfile::tempdir().unwrap();
        assert!(History::new(home.path()).items().is_empty());
    }
}
