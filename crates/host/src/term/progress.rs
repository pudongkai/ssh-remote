//! Follows the conversation of a Claude Code process in
//! `~/.claude/projects/*/<session>.jsonl` and turns it into short entries.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde_json::Value;
use sshr_proto::term::{ExternalProcess, ProgressItem, ProgressKind, ProgressState};
use sshr_proto::TermMessage;

use super::external::{is_running, parse_utc};
use super::history::typed_texts;
use super::printable;

/// Entries shown of what was said before.
const FIRST_ITEMS: usize = 200;

/// Parts of the file's end tried in turn until they hold `FIRST_ITEMS`.
const FIRST_READS: [u64; 3] = [256 * 1024, 1024 * 1024, MAX_LINE as u64];

/// Longer lines are skipped.
const MAX_LINE: usize = 8 * 1024 * 1024;

const MAX_TEXT: usize = 16 * 1024;
const SUMMARY_CHARS: usize = 200;

/// Text in one `Progress`.
const MAX_MESSAGE: usize = 256 * 1024;

/// Arguments that tell best what a tool call does, most telling first.
const MAIN_ARGUMENTS: [&str; 10] =
    ["command", "file_path", "notebook_path", "path", "pattern", "query", "url", "description", "skill", "prompt"];

/// Watches one process for one client.
pub struct Follower {
    process: ExternalProcess,
    session_id: Option<String>,
    tail: Option<Tail>,
    reported: Option<ProgressState>,
}

impl Follower {
    pub fn new(process: ExternalProcess) -> Follower {
        Follower { process, session_id: None, tail: None, reported: None }
    }

    pub fn process(&self) -> ExternalProcess {
        self.process
    }

    /// What to tell the client now. `session_id` is the Claude session the
    /// process is registered with at the moment, if that could be read, and
    /// `file` finds its conversation.
    pub fn step(&mut self, session_id: Option<&str>, file: impl FnOnce(&str) -> Option<PathBuf>) -> Vec<TermMessage> {
        // Before reading, so that nothing said at the end is missed.
        let running = is_running(self.process);
        if session_id.is_some() && self.session_id.as_deref() != session_id {
            self.session_id = session_id.map(String::from);
            self.tail = None;
            self.reported = None;
        }
        let path = self.session_id.as_deref().and_then(file);
        let (reopened, items) = self.read(path.as_deref());
        let state = match &self.tail {
            _ if !running => ProgressState::Ended,
            None => ProgressState::NoRecord,
            Some(tail) => tail.state(),
        };
        // A client that connects again keeps what it has of an ended process.
        let reset = reopened || (self.reported.is_none() && running);
        if !reset && items.is_empty() && self.reported == Some(state) {
            return Vec::new();
        }
        self.reported = Some(state);
        messages(self.process, reset, state, items)
    }

    pub fn has_ended(&self) -> bool {
        self.reported == Some(ProgressState::Ended)
    }

    /// New entries, and whether they replace the earlier ones.
    fn read(&mut self, path: Option<&Path>) -> (bool, Vec<ProgressItem>) {
        let Some(path) = path else { return (self.tail.take().is_some(), Vec::new()) };
        let result = match self.tail.as_mut().filter(|tail| tail.is_current(path)) {
            Some(tail) => tail.read_new().map(|items| (false, items)),
            None => Tail::open(path).map(|(tail, items)| {
                self.tail = Some(tail);
                (true, items)
            }),
        };
        result.unwrap_or_else(|e| {
            tracing::debug!(path = %path.display(), error = %e, "cannot read conversation");
            (self.tail.take().is_some(), Vec::new())
        })
    }
}

/// Splits entries into messages of limited size.
fn messages(process: ExternalProcess, reset: bool, state: ProgressState, items: Vec<ProgressItem>) -> Vec<TermMessage> {
    let mut parts: Vec<Vec<ProgressItem>> = vec![Vec::new()];
    let mut size = 0;
    for item in items {
        size += item.text.len();
        if size > MAX_MESSAGE {
            size = item.text.len();
            parts.push(Vec::new());
        }
        parts.last_mut().expect("starts with one part").push(item);
    }
    let last = parts.len() - 1;
    let message = |(i, items)| TermMessage::Progress {
        process,
        reset: reset && i == 0,
        // `Ended` announces that nothing more follows.
        state: if i < last { ProgressState::Live } else { state },
        items,
    };
    parts.into_iter().enumerate().map(message).collect()
}

/// A conversation file, read up to some point.
struct Tail {
    path: PathBuf,
    file: File,
    inode: (u64, u64),
    offset: u64,
    /// Start of a line whose end is not written yet.
    partial: Vec<u8>,
    /// The current line is ignored up to its end.
    skipping: bool,
    any_line: bool,
    any_record: bool,
    any_item: bool,
}

impl Tail {
    /// Opens a file and returns the last entries in it.
    fn open(path: &Path) -> io::Result<(Tail, Vec<ProgressItem>)> {
        let mut reads = FIRST_READS.into_iter();
        loop {
            let length = reads.next().unwrap_or(u64::MAX);
            let (mut tail, complete) = Tail::open_at_end(path, length)?;
            let mut items = tail.read_new()?;
            if complete || items.len() >= FIRST_ITEMS || reads.len() == 0 {
                items.drain(..items.len().saturating_sub(FIRST_ITEMS));
                return Ok((tail, items));
            }
        }
    }

    /// Positioned to read about the last `length` bytes; also returns whether
    /// that is the whole file.
    fn open_at_end(path: &Path, length: u64) -> io::Result<(Tail, bool)> {
        let mut file = File::open(path)?;
        let meta = file.metadata()?;
        let start = meta.len().saturating_sub(length);
        // One byte more shows whether a line starts right at `start`.
        let offset = file.seek(SeekFrom::Start(start.saturating_sub(1)))?;
        let tail = Tail {
            path: path.to_path_buf(),
            file,
            inode: (meta.dev(), meta.ino()),
            offset,
            partial: Vec::new(),
            skipping: start > 0,
            any_line: false,
            any_record: false,
            any_item: false,
        };
        Ok((tail, start == 0))
    }

    /// Whether `path` still is this file and only grew.
    fn is_current(&self, path: &Path) -> bool {
        let same = |meta: fs::Metadata| (meta.dev(), meta.ino()) == self.inode && meta.len() >= self.offset;
        self.path == path && fs::metadata(path).is_ok_and(same)
    }

    fn read_new(&mut self) -> io::Result<Vec<ProgressItem>> {
        let mut items = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match self.file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    self.offset += n as u64;
                    self.feed(&buf[..n], &mut items);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        self.any_item |= !items.is_empty();
        Ok(items)
    }

    fn feed(&mut self, bytes: &[u8], items: &mut Vec<ProgressItem>) {
        for piece in bytes.split_inclusive(|&b| b == b'\n') {
            if self.partial.len() + piece.len() > MAX_LINE {
                self.skipping = true;
                self.partial = Vec::new();
            }
            if !self.skipping {
                self.partial.extend_from_slice(piece);
            }
            if piece.ends_with(b"\n") {
                if !self.skipping {
                    self.take_line(items);
                }
                self.skipping = false;
            }
        }
    }

    fn take_line(&mut self, items: &mut Vec<ProgressItem>) {
        let record = serde_json::from_slice::<Value>(&self.partial).ok().filter(|record| record["type"].is_string());
        self.any_line |= !self.partial.trim_ascii().is_empty();
        self.partial.clear();
        if let Some(record) = record {
            self.any_record = true;
            items.extend(items_of(&record));
        }
    }

    fn state(&self) -> ProgressState {
        match (self.any_item, self.any_line && !self.any_record) {
            (true, _) => ProgressState::Live,
            (false, true) => ProgressState::Unreadable,
            (false, false) => ProgressState::NoRecord,
        }
    }
}

/// Entries for one line of a conversation.
fn items_of(record: &Value) -> Vec<ProgressItem> {
    // What subagents say among themselves.
    if record["isSidechain"] == true {
        return Vec::new();
    }
    let at = record["timestamp"].as_str().and_then(|time| parse_utc(time, c"%Y-%m-%dT%H:%M:%S")).unwrap_or(0);
    let parts = record["message"]["content"].as_array().map(Vec::as_slice).unwrap_or_default();
    let found: Vec<(ProgressKind, String)> = match record["type"].as_str() {
        Some("user") if record["isCompactSummary"] == true => Vec::new(),
        Some("user") => {
            let typed = typed_texts(record).into_iter().map(|text| (ProgressKind::User, clean(text)));
            typed.chain(parts.iter().filter_map(failed_result).map(|text| (ProgressKind::ToolError, text))).collect()
        }
        Some("assistant") => parts.iter().filter_map(assistant_part).collect(),
        Some("system") if record["subtype"] == "compact_boundary" => vec![(ProgressKind::Notice, "对话已压缩".into())],
        _ => Vec::new(),
    };
    found.into_iter().filter(|(_, text)| !text.is_empty()).map(|(kind, text)| ProgressItem { at, kind, text }).collect()
}

fn assistant_part(part: &Value) -> Option<(ProgressKind, String)> {
    match part["type"].as_str()? {
        "text" => Some((ProgressKind::Assistant, clean(part["text"].as_str()?))),
        "tool_use" => {
            let name = part["name"].as_str()?;
            let argument = MAIN_ARGUMENTS.iter().find_map(|key| first_line(part["input"][key].as_str()?));
            let summary = argument.map_or_else(|| name.to_string(), |argument| format!("{name}: {argument}"));
            Some((ProgressKind::Tool, printable(&summary, SUMMARY_CHARS)))
        }
        _ => None,
    }
}

fn failed_result(part: &Value) -> Option<String> {
    if part["type"] != "tool_result" || part["is_error"] != true {
        return None;
    }
    let content = &part["content"];
    let text = match content.as_array() {
        Some(parts) => parts.iter().find_map(|part| part["text"].as_str())?,
        None => content.as_str()?,
    };
    let text = text.trim().trim_start_matches("<tool_use_error>").trim_end_matches("</tool_use_error>");
    first_line(text).map(|line| printable(line, SUMMARY_CHARS))
}

fn first_line(text: &str) -> Option<&str> {
    text.lines().find(|line| !line.trim().is_empty())
}

/// `text` without control characters other than line breaks and tabs, and
/// cut to `MAX_TEXT` bytes.
fn clean(text: &str) -> String {
    let mut out = String::new();
    for c in text.trim().chars().filter(|&c| !c.is_control() || c == '\n' || c == '\t') {
        if out.len() + c.len_utf8() > MAX_TEXT {
            out.push_str("\n…（内容太长，后面的没有显示）");
            break;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use serde_json::json;

    use super::*;

    fn user(text: &str) -> Value {
        json!({"type": "user", "timestamp": "1970-01-01T00:00:10.5Z", "message": {"content": text}})
    }

    fn texts(items: &[ProgressItem]) -> Vec<&str> {
        items.iter().map(|item| item.text.as_str()).collect()
    }

    #[test]
    fn records_become_entries() {
        let assistant = |part: Value| json!({"type": "assistant", "message": {"content": [part]}});
        let result = |content: Value, failed: bool| {
            json!({"type": "user", "message": {"content": [{"type": "tool_result", "is_error": failed, "content": content}]}})
        };
        let cases = [
            (user("问题\u{1b}[2J\n第二行"), vec![(ProgressKind::User, "问题[2J\n第二行")]),
            (user("<command-name>/clear</command-name>"), vec![]),
            (json!({"type": "user", "isMeta": true, "message": {"content": "x"}}), vec![]),
            (json!({"type": "user", "isCompactSummary": true, "message": {"content": "summary"}}), vec![]),
            (json!({"type": "user", "isSidechain": true, "message": {"content": "x"}}), vec![]),
            (assistant(json!({"type": "text", "text": "回答"})), vec![(ProgressKind::Assistant, "回答")]),
            (assistant(json!({"type": "thinking", "thinking": "x"})), vec![]),
            (
                assistant(json!({"type": "tool_use", "name": "Bash", "input": {"description": "d", "command": "\ncargo test\nmore"}})),
                vec![(ProgressKind::Tool, "Bash: cargo test")],
            ),
            (assistant(json!({"type": "tool_use", "name": "Todo", "input": {"n": 1}})), vec![(ProgressKind::Tool, "Todo")]),
            (result(json!("fine"), false), vec![]),
            (result(json!("<tool_use_error>坏了\nmore</tool_use_error>"), true), vec![(ProgressKind::ToolError, "坏了")]),
            (result(json!([{"type": "text", "text": "Exit code 1\nx"}]), true), vec![(ProgressKind::ToolError, "Exit code 1")]),
            (json!({"type": "system", "subtype": "compact_boundary"}), vec![(ProgressKind::Notice, "对话已压缩")]),
            (json!({"type": "file-history-snapshot"}), vec![]),
        ];
        for (record, expected) in cases {
            let items = items_of(&record);
            let got: Vec<_> = items.iter().map(|item| (item.kind, item.text.as_str())).collect();
            assert_eq!(got, expected, "{record}");
        }
        assert_eq!(items_of(&user("x"))[0].at, 10);
    }

    #[test]
    fn long_texts_are_cut() {
        let item = &items_of(&user(&"长".repeat(10_000)))[0];
        assert!(item.text.len() < MAX_TEXT + 100 && item.text.ends_with("没有显示）"), "{}", item.text.len());
        let command = json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "name": "Bash", "input": {"command": "x".repeat(1000)}}]}});
        assert_eq!(items_of(&command)[0].text.chars().count(), SUMMARY_CHARS);
    }

    /// Follows this test process, which has a conversation file.
    struct Conversation {
        dir: tempfile::TempDir,
        follower: Follower,
    }

    impl Conversation {
        fn new() -> Conversation {
            let pid = std::process::id();
            let started_at = (0..).map(|ago| super::super::now_secs() - ago);
            let process = started_at.map(|started_at| ExternalProcess { pid, started_at }).find(|p| is_running(*p)).unwrap();
            Conversation { dir: tempfile::tempdir().unwrap(), follower: Follower::new(process) }
        }

        fn append(&self, name: &str, text: &str) {
            let path = self.dir.path().join(name);
            File::options().create(true).append(true).open(path).unwrap().write_all(text.as_bytes()).unwrap();
        }

        /// `None` if there is nothing to tell.
        fn step(&mut self, id: &str) -> Option<(bool, ProgressState, Vec<ProgressItem>)> {
            let dir = self.dir.path().to_path_buf();
            let mut messages = self.follower.step(Some(id), |id| Some(dir.join(id)).filter(|path| path.exists()));
            assert!(messages.len() <= 1);
            match messages.pop()? {
                TermMessage::Progress { reset, state, items, .. } => Some((reset, state, items)),
                other => panic!("{other:?}"),
            }
        }

        fn expect(&mut self, id: &str, reset: bool, state: ProgressState, expected: &[&str]) {
            let (got_reset, got_state, items) = self.step(id).expect("something to tell");
            assert_eq!((got_reset, got_state, texts(&items)), (reset, state, expected.to_vec()));
        }
    }

    #[test]
    fn a_growing_file_is_followed() {
        use ProgressState::*;
        let mut talk = Conversation::new();
        talk.expect("a", true, NoRecord, &[]);
        assert!(talk.step("a").is_none());
        talk.append("a", "{\"type\":\"mode\"}\n");
        talk.expect("a", true, NoRecord, &[]);
        let line = user("one").to_string();
        talk.append("a", &line[..20]);
        assert!(talk.step("a").is_none());
        talk.append("a", &format!("{}\n{}\n", &line[20..], user("two")));
        talk.expect("a", false, Live, &["one", "two"]);
        assert!(talk.step("a").is_none());

        // The file is rewritten shorter, then replaced.
        fs::write(talk.dir.path().join("a"), format!("{}\n", user("new"))).unwrap();
        talk.expect("a", true, Live, &["new"]);
        talk.append("b", &format!("{}\n{}\n", user("new"), user("other file")));
        fs::rename(talk.dir.path().join("b"), talk.dir.path().join("a")).unwrap();
        talk.expect("a", true, Live, &["new", "other file"]);

        // Another conversation in the same process.
        talk.expect("c", true, NoRecord, &[]);
        talk.append("c", &format!("{}\n", user("after clear")));
        talk.expect("c", true, Live, &["after clear"]);
    }

    #[test]
    fn unknown_formats_are_reported() {
        let mut talk = Conversation::new();
        talk.append("a", "v2 something\n{\"kind\":\"user\"}\n");
        talk.expect("a", true, ProgressState::Unreadable, &[]);
        talk.append("a", &format!("{}\n", user("readable again")));
        talk.expect("a", false, ProgressState::Live, &["readable again"]);
    }

    #[test]
    fn only_the_end_of_a_large_file_is_read() {
        let mut talk = Conversation::new();
        let filler = json!({"type": "attachment", "data": "x".repeat(10_000)});
        for n in 0..500 {
            talk.append("a", &format!("{}\n{filler}\n", user(&n.to_string())));
        }
        let (reset, state, items) = talk.step("a").unwrap();
        assert_eq!((reset, state, items.len()), (true, ProgressState::Live, FIRST_ITEMS));
        assert_eq!((items[0].text.as_str(), items[199].text.as_str()), ("300", "499"));

        // A line over the limit is left out, also while it is being written.
        talk.append("a", &"y".repeat(MAX_LINE));
        assert!(talk.step("a").is_none());
        talk.append("a", &format!("yy\n{}\n", user("after the long line")));
        talk.expect("a", false, ProgressState::Live, &["after the long line"]);
        assert!(talk.follower.tail.as_ref().unwrap().partial.capacity() < MAX_LINE);
    }

    #[test]
    fn an_ended_process_is_reported_once_read() {
        let mut talk = Conversation::new();
        talk.append("a", &format!("{}\n", user("last words")));
        talk.follower.process.started_at -= 1;
        talk.expect("a", true, ProgressState::Ended, &["last words"]);
        assert!(talk.follower.has_ended());

        // Not registered any more when the client asks again.
        let mut again = Follower::new(talk.follower.process);
        let ended = TermMessage::Progress { process: again.process, reset: false, state: ProgressState::Ended, items: vec![] };
        assert_eq!(again.step(None, |_| None), [ended]);
    }

    #[test]
    fn large_updates_are_split() {
        let process = ExternalProcess { pid: 1, started_at: 1 };
        let item = ProgressItem { at: 0, kind: ProgressKind::User, text: "x".repeat(100 * 1024) };
        let summary: Vec<_> = messages(process, true, ProgressState::Ended, vec![item; 5])
            .iter()
            .map(|msg| match msg {
                TermMessage::Progress { reset, state, items, .. } => (*reset, *state, items.len()),
                other => panic!("{other:?}"),
            })
            .collect();
        use ProgressState::{Ended, Live};
        assert_eq!(summary, [(true, Live, 2), (false, Live, 2), (false, Ended, 1)]);
    }
}
