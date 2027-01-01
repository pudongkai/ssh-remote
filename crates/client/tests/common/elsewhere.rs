//! Claude sessions outside the session service, in a temporary home directory.

#[path = "../../../host/tests/term_support/fake_claude.rs"]
#[allow(dead_code)]
pub mod fake_claude;

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;

pub const WAIT: Duration = Duration::from_secs(20);

/// The `claude` that the session service starts: shows its arguments.
const CLAUDE: &str = "#!/bin/sh\n[ \"$1\" = --version ] && exit 0\necho \"args=[$*]\"\nwhile :; do sleep 0.1; done\n";

/// Lets shells of this home directory find the stand-in for `claude`.
pub fn install_claude(home: &Path) {
    let bin = home.join("bin");
    fs::create_dir(&bin).unwrap();
    fs::write(bin.join("claude"), CLAUDE).unwrap();
    fs::set_permissions(bin.join("claude"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(home.join(".zshrc"), "PATH=\"$HOME/bin:/usr/bin:/bin\"\nPS1='$ '\n").unwrap();
}

/// Record of a conversation as Claude Code writes it.
pub struct Conversation {
    file: PathBuf,
    cwd: PathBuf,
}

impl Conversation {
    pub fn start(home: &Path, session_id: &str, cwd: &Path, question: &str) -> Conversation {
        let dir = home.join(".claude/projects/-demo");
        fs::create_dir_all(&dir).unwrap();
        let conversation = Conversation { file: dir.join(format!("{session_id}.jsonl")), cwd: cwd.to_path_buf() };
        conversation.add("user", json!(question));
        conversation
    }

    pub fn answer(&self, text: &str) {
        self.add("assistant", json!([{"type": "text", "text": text}]));
    }

    pub fn use_tool(&self, name: &str, input: serde_json::Value) {
        self.add("assistant", json!([{"type": "tool_use", "name": name, "input": input}]));
    }

    fn add(&self, role: &str, content: serde_json::Value) {
        let record = json!({"type": role, "cwd": self.cwd, "message": {"role": role, "content": content}});
        let mut file = OpenOptions::new().create(true).append(true).open(&self.file).unwrap();
        writeln!(file, "{record}").unwrap();
    }
}
