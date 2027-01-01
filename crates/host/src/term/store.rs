//! `sessions.json`: session list kept across restarts of the service.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sshr_proto::term::{SessionInfo, SessionState, MAX_FINISHED_SESSIONS};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    /// Ids are never reused, even after the newest session was closed.
    pub next_id: u64,
    pub sessions: Vec<SessionInfo>,
}

impl Default for Saved {
    fn default() -> Self {
        Saved { next_id: 1, sessions: Vec::new() }
    }
}

pub struct Store {
    path: PathBuf,
}

impl Store {
    pub fn new(path: PathBuf) -> Store {
        Store { path }
    }

    /// Reads the list; sessions that were running are `Lost` now. An
    /// unreadable file is set aside and the list starts empty, because the
    /// service must come up regardless.
    pub fn load(&self) -> Saved {
        match self.read() {
            Ok(mut saved) => {
                for session in &mut saved.sessions {
                    if session.state == SessionState::Running {
                        session.state = SessionState::Lost;
                    }
                    saved.next_id = saved.next_id.max(session.id + 1);
                }
                saved
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Saved::default(),
            Err(e) => {
                let aside = self.path.with_extension("json.bad");
                tracing::error!(path = %self.path.display(), error = %e, "session list unreadable, starting empty");
                if let Err(e) = fs::rename(&self.path, &aside) {
                    tracing::warn!(error = %e, "cannot set the unreadable session list aside");
                }
                Saved::default()
            }
        }
    }

    fn read(&self) -> io::Result<Saved> {
        Ok(serde_json::from_slice(&fs::read(&self.path)?)?)
    }

    /// Replaces the file atomically.
    pub fn save(&self, saved: &Saved) -> Result<()> {
        let temp = self.path.with_extension("json.tmp");
        fs::write(&temp, serde_json::to_vec_pretty(saved)?).with_context(|| format!("write {}", temp.display()))?;
        fs::rename(&temp, &self.path).with_context(|| format!("replace {}", self.path.display()))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Finished sessions beyond the limit, oldest activity first.
pub fn surplus(sessions: &[SessionInfo]) -> Vec<u64> {
    let mut finished: Vec<_> =
        sessions.iter().filter(|s| s.state != SessionState::Running).map(|s| (s.last_active_at, s.id)).collect();
    finished.sort_unstable();
    let excess = finished.len().saturating_sub(MAX_FINISHED_SESSIONS);
    finished.into_iter().take(excess).map(|(_, id)| id).collect()
}

#[cfg(test)]
pub(super) mod tests {
    use sshr_proto::term::SessionKind;

    use super::*;

    pub fn session(id: u64, state: SessionState) -> SessionInfo {
        SessionInfo {
            id,
            kind: SessionKind::Shell,
            cwd: "/tmp/项目".into(),
            claude_session_id: None,
            title: "t".into(),
            created_at: 1,
            last_active_at: id,
            state,
            cols: 80,
            rows: 24,
        }
    }

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("sessions.json"));
        (dir, store)
    }

    #[test]
    fn running_sessions_are_lost_after_a_restart() {
        let (_dir, store) = store();
        let sessions = vec![session(3, SessionState::Running), session(5, SessionState::Exited { code: 7 })];
        store.save(&Saved { next_id: 9, sessions }).unwrap();
        let loaded = store.load();
        assert_eq!(loaded.next_id, 9);
        assert_eq!(loaded.sessions, [session(3, SessionState::Lost), session(5, SessionState::Exited { code: 7 })]);
        assert!(!store.path().with_extension("json.tmp").exists());
    }

    #[test]
    fn missing_or_damaged_file_gives_an_empty_list() {
        let (_dir, store) = store();
        assert_eq!(store.load(), Saved::default());

        store.save(&Saved { next_id: 2, sessions: vec![session(1, SessionState::Running)] }).unwrap();
        let bytes = fs::read(store.path()).unwrap();
        fs::write(store.path(), &bytes[..bytes.len() / 2]).unwrap();
        assert_eq!(store.load(), Saved::default());
        assert!(store.path().with_extension("json.bad").exists());
        store.save(&Saved::default()).unwrap();
        assert_eq!(store.load(), Saved::default());
    }

    #[test]
    fn oldest_finished_sessions_are_surplus() {
        let mut sessions: Vec<_> = (1..=51).map(|id| session(id, SessionState::Lost)).collect();
        sessions.push(session(0, SessionState::Running));
        assert_eq!(surplus(&sessions), [1]);
        assert!(surplus(&sessions[1..]).is_empty());
    }
}
