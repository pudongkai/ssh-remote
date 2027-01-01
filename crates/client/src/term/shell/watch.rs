//! Progress of a Claude session that runs elsewhere, printed line by line,
//! and continuing that session here.

use std::io::{self, Write};

use sshr_proto::term::client::{ProgressLog, MAX_PROGRESS_ITEMS};
use sshr_proto::term::{ExternalProcess, ExternalSession, ProgressItem, ProgressKind, ProgressState};
use sshr_proto::TermMessage;

use super::{external_detail, plain, Left, Quit, Request, Shell};
use crate::term::external::{state_note, READ_ONLY_NOTE};

const CONFIRM: &str = "输入 y 加回车确认，直接按回车取消：";

const HELP: &str = "按回车返回列表；输入 c 加回车继续会话（结束那边的 claude，在这里接着对话，会先让你确认）。";

/// Progress received and not printed yet.
pub struct Watched {
    log: ProgressLog,
    unprinted: Vec<ProgressItem>,
    /// Something was printed, so content that replaces it needs a remark.
    printed: bool,
    replaced: bool,
    printed_state: Option<ProgressState>,
}

impl Watched {
    fn new(process: ExternalProcess) -> Watched {
        Watched { log: ProgressLog::new(process), unprinted: Vec::new(), printed: false, replaced: false, printed_state: None }
    }

    pub fn process(&self) -> ExternalProcess {
        self.log.process()
    }

    pub fn on_message(&mut self, msg: &TermMessage) {
        let Some(change) = self.log.apply(msg) else { return };
        if change.cleared {
            self.unprinted.clear();
            self.replaced = self.printed;
        }
        self.unprinted.extend(change.added);
        let excess = self.unprinted.len().saturating_sub(MAX_PROGRESS_ITEMS);
        self.unprinted.drain(..excess);
    }

    /// What to print for everything that arrived since the last call.
    fn take_text(&mut self) -> String {
        let mut out = String::new();
        if std::mem::take(&mut self.replaced) {
            out.push_str("\n—— 重新读取了最近的内容 ——\n");
        }
        for item in std::mem::take(&mut self.unprinted) {
            out.push_str(&render_item(&item));
            self.printed = true;
        }
        let state = self.log.state();
        if state != self.printed_state {
            self.printed_state = state;
            if let Some(note) = state_note(state) {
                out.push_str(&format!("\n（{note}）\n"));
            }
        }
        out
    }
}

fn render_item(item: &ProgressItem) -> String {
    let text = item.text.replace('\t', "    ").lines().map(plain).collect::<Vec<_>>().join("\n");
    match item.kind {
        ProgressKind::User => format!("\n[用户] {text}\n"),
        ProgressKind::Assistant => format!("\n[Claude] {text}\n"),
        ProgressKind::Tool => format!("  [工具] {text}\n"),
        ProgressKind::ToolError => format!("  [工具出错] {text}\n"),
        ProgressKind::Notice => format!("\n（{text}）\n"),
    }
}

/// Lines about sessions that started, ended or do something else now. `only`
/// limits them to one process.
pub fn changes(before: &[ExternalSession], now: &[ExternalSession], only: Option<ExternalProcess>) -> Vec<String> {
    let line = |s: &ExternalSession, state: &str| format!("其他位置的会话：{} {state}", plain(&s.title));
    let find = |list: &[ExternalSession], process| list.iter().find(|s| s.process == process).map(|s| s.status);
    let started_or_changed = now.iter().filter(|s| find(before, s.process) != Some(s.status));
    let ended = before.iter().filter(|s| find(now, s.process).is_none());
    let wanted = |s: &&ExternalSession| only.is_none_or(|process| process == s.process);
    let current = started_or_changed.filter(wanted).map(|s| line(s, s.status_label().unwrap_or("运行中")));
    current.chain(ended.filter(wanted).map(|s| line(s, "已结束"))).collect()
}

impl Shell {
    /// Prints the progress of `session` until the user goes back to the list
    /// or continues the session here.
    pub(super) fn watch(&mut self, session: &ExternalSession) -> Result<Left, Quit> {
        let process = session.process;
        println!("\n{}  {}", plain(&session.title), plain(&external_detail(session, self.external(), &self.home)));
        println!("这个会话不是在 sshr 里打开的。这里是{READ_ONLY_NOTE}\n{HELP}");
        self.watched = Some(Watched::new(process));
        self.client.send(TermMessage::OpenProgress { process });
        let next = self.watch_until_left(process);
        self.watched = None;
        self.client.send(TermMessage::CloseProgress);
        match next? {
            Some(take_over) => {
                println!("正在结束原来的 claude，等它退出后在这里打开，最多等十几秒…");
                self.open(take_over)
            }
            None => Ok(Left::Detached),
        }
    }

    /// Returns the request to continue the session, if the user wants that.
    fn watch_until_left(&mut self, process: ExternalProcess) -> Result<Option<Request>, Quit> {
        loop {
            // The connection asks for the progress again by itself.
            self.wait_until(|shell, _| shell.connected && (shell.external.is_some() || !shell.supported))?;
            if !self.supported {
                println!("被控端换成了不支持查看其他位置会话的版本。\n");
                return Ok(None);
            }
            match self.read_line_with(Shell::print_progress)?.as_deref() {
                None => {}
                Some("") => return Ok(None),
                Some("c") => {
                    if let Some(request) = self.confirm_take_over(process)? {
                        return Ok(Some(request));
                    }
                }
                Some(_) => println!("这里只能看，不能输入内容。{HELP}"),
            }
        }
    }

    fn print_progress(&mut self) {
        let text = self.watched.as_mut().map(Watched::take_text).unwrap_or_default();
        print!("{text}");
        let _ = io::stdout().flush();
    }

    fn confirm_take_over(&mut self, process: ExternalProcess) -> Result<Option<Request>, Quit> {
        let Some(session) = self.ready_for_take_over(process) else { return Ok(None) };
        let claude_session_id = session.claude_session_id.clone();
        let mut warning = session.take_over_warning();
        print!("\n{}\n{CONFIRM}", session.take_over_prompt().lines().map(plain).collect::<Vec<_>>().join("\n"));
        let _ = io::stdout().flush();
        let answer = self.read_line_with(|shell| {
            let Some(session) = shell.external().iter().find(|s| s.process == process) else { return };
            let now = session.take_over_warning();
            if now != std::mem::replace(&mut warning, now) {
                print!("{}\n{CONFIRM}", now.unwrap_or("它现在已空闲，可以继续。"));
                let _ = io::stdout().flush();
            }
        });
        match answer?.as_deref() {
            Some("y") => {}
            Some(_) => {
                println!("没有继续。{HELP}");
                return Ok(None);
            }
            // ssh may be asking for a password by now.
            None => return Ok(None),
        }
        let Some(now) = self.ready_for_take_over(process) else { return Ok(None) };
        if now.claude_session_id != claude_session_id {
            println!("原来的 claude 换了会话，没有继续。{HELP}");
            return Ok(None);
        }
        Ok(Some(Request::TakeOver { claude_session_id, process }))
    }

    /// The session if it can be continued here; prints why otherwise.
    fn ready_for_take_over(&self, process: ExternalProcess) -> Option<&ExternalSession> {
        let session = self.external().iter().find(|s| s.process == process);
        let problem = match session.map(|s| &s.take_over_blocked) {
            Some(None) => return session,
            Some(Some(reason)) => reason.as_str(),
            None => "它已经不在运行了，可以从历史会话里恢复",
        };
        println!("不能在这里继续：{}", plain(problem));
        None
    }
}

#[cfg(test)]
mod tests {
    use sshr_proto::term::ExternalStatus;

    use super::*;

    const PROCESS: ExternalProcess = ExternalProcess { pid: 7, started_at: 1 };

    fn session(pid: u32, status: ExternalStatus) -> ExternalSession {
        ExternalSession {
            process: ExternalProcess { pid, ..PROCESS },
            claude_session_id: "a".into(),
            title: format!("任务{pid}\x1b"),
            cwd: "/src".into(),
            app: "cli".into(),
            status,
            active_session: None,
            take_over_blocked: None,
        }
    }

    #[test]
    fn changes_are_described() {
        use ExternalStatus::{Busy, Idle};
        let before = [session(7, Busy), session(8, Idle), session(9, Idle)];
        let now = [session(7, Idle), session(8, Idle), session(10, Busy)];
        let all = changes(&before, &now, None);
        assert_eq!(all, ["其他位置的会话：任务7 空闲", "其他位置的会话：任务10 忙", "其他位置的会话：任务9 已结束"]);
        assert_eq!(changes(&before, &now, Some(PROCESS)).len(), 1);
        assert!(changes(&now, &now, None).is_empty());
    }

    #[test]
    fn progress_is_printed_once() {
        let message = |reset, state, texts: &[&str]| {
            let item = |text: &&str| ProgressItem { at: 0, kind: ProgressKind::Assistant, text: text.to_string() };
            TermMessage::Progress { process: PROCESS, reset, state, items: texts.iter().map(item).collect() }
        };
        let mut watched = Watched::new(PROCESS);
        assert_eq!(watched.take_text(), "");
        watched.on_message(&message(true, ProgressState::NoRecord, &[]));
        assert!(watched.take_text().contains("还没有对话内容"));
        watched.on_message(&message(true, ProgressState::Live, &["一\n\t二\x1b[2J"]));
        assert_eq!(watched.take_text(), "\n[Claude] 一\n    二[2J\n");
        assert_eq!(watched.take_text(), "");
        watched.on_message(&message(true, ProgressState::Live, &["三"]));
        assert!(watched.take_text().contains("重新读取"));
        watched.on_message(&message(false, ProgressState::Ended, &["四"]));
        let text = watched.take_text();
        assert!(text.contains("四") && text.contains("已经结束"), "{text}");
    }
}
