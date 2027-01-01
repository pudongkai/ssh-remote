//! One session: its program, its screen and the clients watching it.

use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::{bail, Context, Result};
use sshr_proto::term::{ErrorCode, SessionInfo, SessionKind, SessionState, MAX_INPUT_LEN};

use super::outbox::Outbox;
use super::pty::{group_exists, ClaudeStart, Pty, PtyOutput};
use super::screen::{clamp_size, TermScreen};
use super::{lock, now_secs, printable, Refusal};

const READ_BUFFER: usize = 64 * 1024;

/// Reported while the session's program runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    TitleChanged,
    Exited { code: i32 },
}

/// One client's subscription.
struct Watcher {
    connection: u64,
    outbox: Arc<Outbox>,
    cols: u16,
    rows: u16,
}

struct Inner {
    info: SessionInfo,
    /// First question asked in a Claude session, once it is known.
    prompt: Option<String>,
    /// `None` for a session left over from an earlier run of the service.
    screen: Option<TermScreen>,
    /// `None` once the program has ended.
    pty: Option<Pty>,
    watchers: Vec<Watcher>,
    /// Taken off the list; it must not be started again.
    closed: bool,
    /// Process groups that were told to end when the session was closed.
    ending: Vec<libc::pid_t>,
}

pub struct Session {
    pub id: u64,
    inner: Mutex<Inner>,
}

impl Session {
    /// A session without a program: loaded from disk, or about to be started.
    pub fn new(info: SessionInfo) -> Arc<Session> {
        let inner = Inner { info, prompt: None, screen: None, pty: None, watchers: Vec::new(), closed: false, ending: Vec::new() };
        Arc::new(Session { id: inner.info.id, inner: Mutex::new(inner) })
    }

    pub fn info(&self) -> SessionInfo {
        lock(&self.inner).info.clone()
    }

    /// Starts the program on an empty screen. `resume` continues the Claude
    /// session instead of creating it. `notify` runs on the session's thread.
    /// Returns the pid of the program's shell.
    pub fn start(self: &Arc<Self>, resume: bool, notify: impl Fn(Event) + Send + 'static) -> Result<libc::pid_t> {
        let mut inner = lock(&self.inner);
        if inner.closed {
            bail!("会话已经关闭");
        }
        let info = &inner.info;
        let claude = info.claude_session_id.as_deref().map(if resume { ClaudeStart::Resume } else { ClaudeStart::New });
        let (pty, output) = Pty::spawn(info.kind, Path::new(&info.cwd), claude, info.cols, info.rows)?;
        let leader = pty.leader();
        inner.screen = Some(TermScreen::new(info.cols, info.rows));
        inner.pty = Some(pty);
        inner.info.state = SessionState::Running;
        inner.info.last_active_at = now_secs();
        inner.send_snapshots();
        drop(inner);
        let session = self.clone();
        thread::Builder::new()
            .name(format!("term-{}", self.id))
            .spawn(move || session.follow(output, notify))
            .context("start session thread")?;
        Ok(leader)
    }

    /// Feeds the program's output to the screen and the watchers until it ends.
    fn follow(&self, mut output: PtyOutput, notify: impl Fn(Event)) {
        let mut buf = vec![0u8; READ_BUFFER];
        loop {
            match output.reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if self.handle_output(&buf[..n]) {
                        notify(Event::TitleChanged);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => {
                    tracing::warn!(id = self.id, error = %e, "reading the terminal failed");
                    break;
                }
            }
        }
        let code = match output.child.wait() {
            Ok(status) => i32::try_from(status.exit_code()).unwrap_or(-1),
            Err(e) => {
                tracing::warn!(id = self.id, error = %e, "cannot get the exit status");
                -1
            }
        };
        tracing::info!(id = self.id, code, "session program ended");
        let mut inner = lock(&self.inner);
        inner.pty = None;
        inner.info.state = SessionState::Exited { code };
        drop(inner);
        notify(Event::Exited { code });
    }

    /// Returns whether the title changed.
    fn handle_output(&self, bytes: &[u8]) -> bool {
        let mut inner = lock(&self.inner);
        if let Some(screen) = &mut inner.screen {
            screen.process(bytes);
        }
        inner.watchers.iter().for_each(|w| w.outbox.push_output(self.id, bytes));
        inner.info.last_active_at = now_secs();
        inner.update_title()
    }

    /// Subscribes a client, replacing its earlier subscription, and queues a
    /// snapshot for it. Returns whether the terminal size changed.
    pub fn attach(&self, connection: u64, outbox: &Arc<Outbox>, cols: u16, rows: u16) -> Result<bool, Refusal> {
        let (cols, rows) = clamp_size(cols, rows);
        let mut inner = lock(&self.inner);
        if inner.screen.is_none() {
            return Err(Refusal::new(ErrorCode::InvalidRequest, "会话服务重启过，这个会话的画面没有保留，请先恢复会话"));
        }
        let resized = inner.resize(cols, rows);
        inner.watchers.retain(|w| w.connection != connection);
        // Snapshot and subscription happen under one lock, so output that
        // follows is neither lost nor sent twice.
        if let Some(screen) = &mut inner.screen {
            outbox.push_snapshot(self.id, screen.snapshot());
        }
        inner.watchers.push(Watcher { connection, outbox: outbox.clone(), cols, rows });
        Ok(resized)
    }

    pub fn detach(&self, connection: u64) {
        let mut inner = lock(&self.inner);
        inner.watchers.iter().filter(|w| w.connection == connection).for_each(|w| w.outbox.forget(self.id));
        inner.watchers.retain(|w| w.connection != connection);
    }

    /// Queues a new snapshot for a client that fell behind.
    pub fn resync(&self, connection: u64) {
        let mut inner = lock(&self.inner);
        let Inner { screen, watchers, .. } = &mut *inner;
        if let (Some(screen), Some(watcher)) = (screen, watchers.iter().find(|w| w.connection == connection)) {
            watcher.outbox.push_snapshot(self.id, screen.snapshot());
        }
    }

    /// Sends input to the program. The terminal takes the size of the client
    /// that typed last; returns whether that changed it.
    pub fn input(&self, connection: u64, data: Vec<u8>) -> Result<bool, Refusal> {
        if data.len() > MAX_INPUT_LEN {
            return Err(Refusal::new(ErrorCode::InvalidRequest, format!("一次输入不能超过 {} KB", MAX_INPUT_LEN / 1024)));
        }
        let mut inner = lock(&self.inner);
        let size = inner.watchers.iter().find(|w| w.connection == connection).map(|w| (w.cols, w.rows));
        let resized = size.is_some_and(|(cols, rows)| inner.resize(cols, rows));
        let Some(pty) = &inner.pty else {
            return Err(Refusal::new(ErrorCode::InvalidRequest, "会话已结束，不能输入"));
        };
        pty.write(data).map_err(|e| Refusal::new(ErrorCode::Io, format!("输入没有写入会话：{e}")))?;
        inner.info.last_active_at = now_secs();
        Ok(resized)
    }

    /// Records a client's new size and applies it. Returns whether the
    /// terminal size changed.
    pub fn set_size(&self, connection: u64, cols: u16, rows: u16) -> bool {
        let (cols, rows) = clamp_size(cols, rows);
        let mut inner = lock(&self.inner);
        if let Some(watcher) = inner.watchers.iter_mut().find(|w| w.connection == connection) {
            (watcher.cols, watcher.rows) = (cols, rows);
        }
        inner.resize(cols, rows)
    }

    /// Asks the program to finish because the service stops. Returns its
    /// process groups.
    pub fn hang_up(&self) -> Vec<libc::pid_t> {
        lock(&self.inner).pty.as_ref().map(Pty::hang_up).unwrap_or_default()
    }

    /// Closes the session unless its program runs; returns whether it did.
    pub fn close_if_finished(&self) -> bool {
        let mut inner = lock(&self.inner);
        inner.closed |= inner.pty.is_none();
        inner.closed
    }

    /// Ends the program for good and drops all subscriptions.
    pub fn close(&self) {
        let mut inner = lock(&self.inner);
        inner.closed = true;
        inner.watchers.iter().for_each(|w| w.outbox.forget(self.id));
        inner.watchers.clear();
        if let Some(pty) = inner.pty.take() {
            inner.ending = pty.terminate();
        }
    }

    /// Whether programs of the closed session are still running.
    pub fn is_ending(&self) -> bool {
        lock(&self.inner).ending.iter().any(|&pgid| group_exists(pgid))
    }

    /// Id of a Claude session that has no title of its own yet.
    pub fn needs_prompt(&self) -> Option<String> {
        let info = &lock(&self.inner).info;
        info.claude_session_id.clone().filter(|_| info.title == default_title(info.kind, &info.cwd))
    }

    /// Returns whether the title changed.
    pub fn set_prompt(&self, prompt: String) -> bool {
        let mut inner = lock(&self.inner);
        inner.prompt = Some(prompt);
        inner.update_title()
    }
}

impl Inner {
    fn resize(&mut self, cols: u16, rows: u16) -> bool {
        // Nothing would redraw the parts of a finished session's last screen
        // that a smaller size cuts off.
        let Some(pty) = &self.pty else { return false };
        if (self.info.cols, self.info.rows) == (cols, rows) {
            return false;
        }
        (self.info.cols, self.info.rows) = (cols, rows);
        if let Some(screen) = &mut self.screen {
            screen.resize(cols, rows);
        }
        pty.resize(cols, rows);
        true
    }

    fn send_snapshots(&mut self) {
        let Inner { info, screen: Some(screen), watchers, .. } = self else { return };
        for watcher in watchers {
            watcher.outbox.push_snapshot(info.id, screen.snapshot());
        }
    }

    fn update_title(&mut self) -> bool {
        let from_program = self.screen.as_ref().and_then(TermScreen::title).and_then(clean_title);
        let Some(title) = from_program.or_else(|| self.prompt.clone()) else {
            return false;
        };
        if title == self.info.title {
            return false;
        }
        self.info.title = title;
        true
    }
}

/// Title until the program or the conversation provides a better one.
pub fn default_title(kind: SessionKind, cwd: &str) -> String {
    let dir = Path::new(cwd).file_name().map_or_else(|| cwd.to_string(), |name| name.to_string_lossy().into_owned());
    match kind {
        SessionKind::Claude => dir,
        SessionKind::Shell => format!("shell · {dir}"),
    }
}

/// Window title without the status symbol Claude Code animates in front of
/// it; `None` when nothing specific to the session is left.
fn clean_title(title: &str) -> Option<String> {
    const GENERIC: &str = "Claude Code";
    const MAX_CHARS: usize = 100;
    let title = match title.split_once(' ') {
        Some((symbol, rest)) if is_status_symbol(symbol) => rest,
        _ => title,
    };
    let title = printable(title, MAX_CHARS);
    (title != GENERIC && title.chars().any(char::is_alphanumeric)).then_some(title)
}

/// A single symbol such as `✳` or a braille spinner frame.
fn is_status_symbol(word: &str) -> bool {
    let mut chars = word.chars();
    matches!((chars.next(), chars.next()), (Some(c), None) if !c.is_ascii() && !c.is_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles() {
        assert_eq!(default_title(SessionKind::Claude, "/Users/me/项目"), "项目");
        assert_eq!(default_title(SessionKind::Shell, "/"), "shell · /");
        assert_eq!(clean_title("✳ Claude Code"), None);
        assert_eq!(clean_title("⠐ 修复登录问题"), Some("修复登录问题".into()));
        assert_eq!(clean_title("vim main.rs"), Some("vim main.rs".into()));
        assert_eq!(clean_title("改 bug"), Some("改 bug".into()));
        assert_eq!(clean_title(" "), None);
        assert_eq!(clean_title("a\x1b[2J b"), Some("a[2J b".into()));
        assert_eq!(clean_title(&"x".repeat(500)).unwrap().len(), 100);
    }
}
