//! `sshr term`: session list and session view in the user's own terminal.

use std::io::{self, Write};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use crossbeam_channel::{unbounded, Receiver, RecvTimeoutError, Sender};
use sshr_proto::term::client::{history_without_external, running_here, session_of, supports_external, TAKE_OVER_UNANSWERED, TAKE_OVER_WAIT};
use sshr_proto::term::{ClientKind, ExternalProcess, ExternalSession, HistoryItem, SessionInfo, SessionKind, SessionState, TermHello, SNAPSHOT_RESET};
use sshr_proto::TermMessage;

use super::cli::TermArgs;
use super::conn::{ConnState, TermClient, TermEvent};
use super::external::remove_created;
use super::list::{external_detail, kind_name, shorten};
use super::local_tty::{self, Keyboard};
use crate::remote::RemoteProcess;

mod watch;

use watch::{changes, Watched};

/// Ctrl+] as a plain byte, and as sent under the kitty and xterm keyboard
/// protocols that the remote program may have turned on.
const DETACH_KEYS: [&[u8]; 3] = [b"\x1d", b"\x1b[93;5u", b"\x1b[27;5;93~"];

/// Clears the screen without touching the user's scrollback.
const CLEAR: &str = "\x1b[?1049l\x1b[r\x1b[m\x1b[H\x1b[2J";

/// How often the terminal size is compared.
const SIZE_CHECK: Duration = Duration::from_millis(200);

/// History entries offered in the list.
const HISTORY_SHOWN: usize = 15;

enum Event {
    Term(TermEvent),
    Keys(Vec<u8>),
}

/// Longest wait before ssh starts again although the terminal was not given
/// back.
const RELEASE_TIMEOUT: Duration = Duration::from_secs(1);

/// Nothing more can be done; the reason is already printed.
struct Quit(ExitCode);

/// Why a session is no longer shown.
enum Left {
    Detached,
    /// With an explanation to print above the list.
    Ended(String),
}

/// What the user picked from the list.
#[derive(Debug, PartialEq, Eq)]
enum Choice {
    Open(u64),
    Watch(usize),
    Resume(usize),
    NewClaude,
    NewShell,
    Close(u64),
    Refresh,
    Quit,
}

pub fn run(args: &TermArgs) -> ExitCode {
    let request = match Request::from_args(args) {
        Ok(request) => request,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::from(2);
        }
    };
    local_tty::prepare();
    let (tx, events) = unbounded();
    let keys = tx.clone();
    let command = args.connection().term_command(false);
    let (release, released) = unbounded();
    let mut first = true;
    let connect = move || {
        // ssh may ask for a password, so it has to find the terminal unused.
        if !std::mem::take(&mut first) {
            let _ = released.recv_timeout(RELEASE_TIMEOUT);
        }
        RemoteProcess::spawn_quiet(&command, &[])
    };
    let client = TermClient::start(
        Box::new(connect),
        TermHello::new("sshr term", ClientKind::Cli),
        Box::new(move |event| drop(tx.send(Event::Term(event)))),
    );
    let keyboard = Keyboard::start(move |bytes| drop(keys.send(Event::Keys(bytes.to_vec()))));
    let mut shell = Shell {
        client,
        events,
        keyboard,
        release,
        connected: false,
        sessions: Vec::new(),
        history: Vec::new(),
        supported: false,
        external: None,
        watched: None,
        listing: false,
        home: String::new(),
    };
    let Err(Quit(code)) = shell.run(request);
    code
}

/// A session to open.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Request {
    /// Show the list first.
    List,
    Attach(u64),
    Restart(u64),
    Create { kind: SessionKind, cwd: String, resume: Option<String> },
    /// Show the progress of a session that runs elsewhere.
    Watch(ExternalSession),
    /// End the process, which the user agreed to, and go on here.
    TakeOver { claude_session_id: String, process: ExternalProcess },
}

impl Request {
    fn from_args(args: &TermArgs) -> Result<Request, String> {
        if let Some(id) = args.attach {
            return Ok(Request::Attach(id));
        }
        let words: Vec<&str> = args.new.iter().flatten().map(String::as_str).collect();
        let (kind, cwd) = match words[..] {
            [] => return Ok(Request::List),
            ["claude", dir] => (SessionKind::Claude, dir),
            ["claude"] => return Err("--new claude 后面要写被控端上的项目目录，例如 --new claude '~/work/demo'".into()),
            ["shell"] => (SessionKind::Shell, "~"),
            ["shell", dir] => (SessionKind::Shell, dir),
            _ => return Err("--new 后面只能是 claude <目录> 或 shell [目录]".into()),
        };
        Ok(Request::Create { kind, cwd: cwd.into(), resume: None })
    }
}

struct Shell {
    client: TermClient,
    events: Receiver<Event>,
    keyboard: Keyboard,
    /// Told once per lost connection that ssh may use the terminal.
    release: Sender<()>,
    connected: bool,
    sessions: Vec<SessionInfo>,
    history: Vec<HistoryItem>,
    /// The host knows about Claude sessions that run elsewhere.
    supported: bool,
    /// Those sessions; `None` until the current connection reported them.
    external: Option<Vec<ExternalSession>>,
    /// The one whose progress is shown.
    watched: Option<Watched>,
    /// The user is asked to choose from the list.
    listing: bool,
    home: String,
}

impl Shell {
    fn run(&mut self, first: Request) -> Result<std::convert::Infallible, Quit> {
        let mut request = first;
        loop {
            self.wait_until(|shell, _| shell.connected)?;
            let left = match request {
                Request::List => None,
                request => Some(self.open(request)?),
            };
            if let Some(Left::Ended(message)) = left {
                println!("{}\n", plain(&message));
            }
            request = self.choose()?;
        }
    }

    /// Handles events until `done` holds after one of them, or already does.
    fn wait_until(&mut self, done: impl FnMut(&Shell, Option<&TermMessage>) -> bool) -> Result<(), Quit> {
        self.wait_until_or(None, done)
    }

    /// Like `wait_until`, but only until `deadline`.
    fn wait_until_or(
        &mut self,
        deadline: Option<Instant>,
        mut done: impl FnMut(&Shell, Option<&TermMessage>) -> bool,
    ) -> Result<(), Quit> {
        while !done(self, None) {
            let event = match deadline {
                Some(deadline) => self.events.recv_deadline(deadline),
                None => self.events.recv().map_err(RecvTimeoutError::from),
            };
            let event = match event {
                Ok(event) => event,
                Err(RecvTimeoutError::Timeout) => return Ok(()),
                Err(RecvTimeoutError::Disconnected) => return Err(Quit(ExitCode::FAILURE)),
            };
            let Event::Term(event) = event else { continue };
            self.update(&event);
            match &event {
                TermEvent::State(state) => self.announce(state)?,
                TermEvent::Message(msg) if done(self, Some(msg)) => return Ok(()),
                TermEvent::Message(_) => {}
            }
        }
        Ok(())
    }

    /// Prints connection changes while no session is shown.
    fn announce(&self, state: &ConnState) -> Result<(), Quit> {
        match state {
            ConnState::Connecting => println!("正在连接…"),
            ConnState::Reconnecting { reason } => {
                self.release_terminal();
                println!("{reason}，重连中…（Ctrl+C 退出）");
            }
            ConnState::Connected(_) | ConnState::Failed { .. } => {}
        }
        announce_failure(state)
    }

    /// Lets the next ssh use the terminal. Call when not in raw mode.
    fn release_terminal(&self) {
        local_tty::restore_settings();
        let _ = self.release.send(());
    }

    /// Keeps the lists and the connection state current.
    fn update(&mut self, event: &TermEvent) {
        match event {
            TermEvent::State(state) => {
                self.connected = matches!(state, ConnState::Connected(_));
                self.external = None;
                if let ConnState::Connected(ack) = state {
                    self.supported = supports_external(&ack.host_version);
                    self.home = ack.home_dir.clone();
                }
            }
            TermEvent::Message(TermMessage::Sessions(list)) => self.sessions = list.clone(),
            TermEvent::Message(TermMessage::History(items)) => self.history = items.clone(),
            TermEvent::Message(msg @ (TermMessage::SessionChanged(info) | TermMessage::Created(info))) => {
                if let (TermMessage::Created(_), Some(external)) = (msg, &mut self.external) {
                    remove_created(external, info);
                }
                match self.sessions.iter_mut().find(|s| s.id == info.id) {
                    Some(known) => *known = info.clone(),
                    None => self.sessions.push(info.clone()),
                }
            }
            TermEvent::Message(TermMessage::Removed { id }) => self.sessions.retain(|s| s.id != *id),
            TermEvent::Message(TermMessage::ExternalSessions(list)) => self.external = Some(list.clone()),
            TermEvent::Message(msg) => {
                if let Some(watched) = &mut self.watched {
                    watched.on_message(msg);
                }
            }
        }
    }

    fn external(&self) -> &[ExternalSession] {
        self.external.as_deref().unwrap_or_default()
    }

    /// The process elsewhere that uses this Claude session.
    fn elsewhere(&self, claude_session_id: &str) -> Option<&ExternalSession> {
        self.external().iter().find(|s| s.claude_session_id == claude_session_id)
    }

    /// Shows the list until the user picks something to open.
    fn choose(&mut self) -> Result<Request, Quit> {
        loop {
            self.refresh()?;
            // Numbers mean what was printed, whatever changes meanwhile.
            let external = self.external().to_vec();
            let history = history_without_external(&self.history, &external);
            print!("{}", render_list(&self.sessions, &external, &history, &self.home, self.supported));
            let _ = io::stdout().flush();
            self.listing = true;
            let line = self.read_line();
            self.listing = false;
            let Some(line) = line? else { continue };
            match parse_choice(&line, &self.sessions, external.len(), history.len().min(HISTORY_SHOWN)) {
                None => println!("看不懂这个输入，请按列表里的编号或字母输入。\n"),
                Some(Choice::Quit) => return Err(Quit(ExitCode::SUCCESS)),
                Some(Choice::Refresh) => {}
                Some(Choice::Close(id)) => {
                    self.client.send(TermMessage::Close { id });
                }
                Some(Choice::Open(id)) => return Ok(self.open_request(id)),
                Some(Choice::Watch(index)) => return Ok(Request::Watch(external[index].clone())),
                Some(Choice::Resume(index)) => {
                    let elsewhere = self.elsewhere(&history[index].claude_session_id);
                    return Ok(elsewhere.map_or_else(|| resume_request(&history[index], &self.sessions), |s| Request::Watch(s.clone())));
                }
                Some(Choice::NewShell) => {
                    return Ok(Request::Create { kind: SessionKind::Shell, cwd: "~".into(), resume: None });
                }
                Some(Choice::NewClaude) => {
                    if let Some(cwd) = self.ask_directory()? {
                        return Ok(Request::Create { kind: SessionKind::Claude, cwd, resume: None });
                    }
                }
            }
        }
    }

    /// Starts a finished session again, unless its Claude session runs
    /// elsewhere by now.
    fn open_request(&self, id: u64) -> Request {
        let finished = self.sessions.iter().find(|s| s.id == id && s.state != SessionState::Running);
        let Some(finished) = finished else { return Request::Attach(id) };
        let elsewhere = finished.claude_session_id.as_deref().and_then(|claude| self.elsewhere(claude));
        elsewhere.map_or(Request::Restart(id), |s| Request::Watch(s.clone()))
    }

    /// Reads a line. `None` if the connection was lost meanwhile: then ssh
    /// may ask for a password on the same terminal.
    fn read_line(&mut self) -> Result<Option<String>, Quit> {
        self.read_line_with(|_| {})
    }

    /// Like `read_line`, calling `on_events` after the events of each moment.
    fn read_line_with(&mut self, mut on_events: impl FnMut(&mut Shell)) -> Result<Option<String>, Quit> {
        loop {
            let mut lost = !self.connected;
            while let Ok(event) = self.events.try_recv() {
                let Event::Term(event) = event else { continue };
                if let TermEvent::Message(TermMessage::ExternalSessions(list)) = &event {
                    self.report_changes(list);
                }
                self.update(&event);
                if let TermEvent::State(state) = &event {
                    if !lost {
                        println!();
                    }
                    lost = true;
                    self.announce(state)?;
                }
            }
            if lost {
                return Ok(None);
            }
            on_events(self);
            if local_tty::input_ready() {
                return local_tty::read_line().map(Some).ok_or(Quit(ExitCode::SUCCESS));
            }
        }
    }

    /// Prints how sessions elsewhere differ from what was known before.
    fn report_changes(&self, list: &[ExternalSession]) {
        let Some(known) = &self.external else { return };
        let only = self.watched.as_ref().map(Watched::process);
        let lines = changes(known, list, only);
        if !lines.is_empty() {
            println!("\n{}", lines.join("\n"));
            if self.listing {
                println!("（按回车刷新列表）");
            }
        }
    }

    /// Fetches the lists.
    fn refresh(&mut self) -> Result<(), Quit> {
        loop {
            self.wait_until(|shell, _| shell.connected)?;
            self.client.send(TermMessage::ListSessions);
            self.client.send(TermMessage::ListHistory);
            // The history arrives after the sessions. After a disconnect it has to be asked for again.
            let mut arrived = false;
            self.wait_until(|shell, msg| {
                arrived |= matches!(msg, Some(TermMessage::History(_)));
                let complete = arrived && (shell.external.is_some() || !shell.supported);
                complete || (msg.is_none() && !shell.connected)
            })?;
            if arrived {
                return Ok(());
            }
        }
    }

    fn ask_directory(&mut self) -> Result<Option<String>, Quit> {
        self.client.send(TermMessage::ListDirs { path: None });
        let mut recent = Vec::new();
        self.wait_until(|shell, msg| {
            if let Some(TermMessage::Dirs { recent: dirs, .. }) = msg {
                recent = dirs.clone();
                return true;
            }
            !shell.connected
        })?;
        println!("\n最近的项目目录：");
        for (i, dir) in recent.iter().enumerate() {
            println!("  {}) {}", i + 1, plain(&shorten(dir, &self.home)));
        }
        print!("输入编号，或被控端上的目录（留空取消）：");
        let _ = io::stdout().flush();
        let Some(line) = self.read_line()? else { return Ok(None) };
        let picked = line.parse::<usize>().ok().and_then(|n| recent.get(n.checked_sub(1)?).cloned());
        Ok(picked.or((!line.is_empty()).then_some(line)))
    }

    /// Opens a session and shows it until the user leaves or it ends.
    fn open(&mut self, request: Request) -> Result<Left, Quit> {
        let taken_over = match &request {
            Request::Watch(session) => return self.watch(session),
            Request::TakeOver { claude_session_id, .. } => Some(claude_session_id.clone()),
            _ => None,
        };
        let (cols, rows) = local_tty::size();
        let mut id = match &request {
            Request::Attach(id) | Request::Restart(id) => Some(*id),
            _ => None,
        };
        // The host shows a restarted session to its earlier viewers before it
        // answers; only the picture after the answer belongs to the request.
        let mut answered = matches!(request, Request::Attach(_));
        let msg = match request {
            Request::Attach(id) => TermMessage::Attach { id, cols, rows },
            Request::Restart(id) => TermMessage::Restart { id },
            Request::Create { kind, cwd, resume } => TermMessage::Create { kind, cwd, resume, cols, rows },
            Request::TakeOver { claude_session_id, process } => {
                let ExternalProcess { pid, started_at } = process;
                tracing::info!(pid, started_at, claude_session_id, cols, rows, "taking a session over");
                TermMessage::TakeOver { claude_session_id, process, cols, rows }
            }
            Request::List | Request::Watch(_) => return Ok(Left::Detached),
        };
        self.client.send(msg);
        // Wait for the first picture; until then errors belong to the request.
        let mut outcome = None;
        self.wait_until(|shell, msg| {
            match msg {
                Some(TermMessage::Created(info)) => {
                    id = Some(info.id);
                    answered = true;
                }
                Some(TermMessage::Snapshot { id: shown, data }) if answered && Some(*shown) == id => outcome = Some(Ok(data.clone())),
                Some(TermMessage::Error { message, .. }) => outcome = Some(Err(message.clone())),
                Some(TermMessage::TakeOverFailed { claude_session_id, message }) if taken_over.as_ref() == Some(claude_session_id) => {
                    tracing::warn!(claude_session_id, message, "session not taken over");
                    outcome = Some(Err(message.clone()));
                }
                None if !shell.connected => outcome = Some(Err("连接断开，请重新选择会话".into())),
                _ => {}
            }
            outcome.is_some()
        })?;
        match (outcome, id) {
            (Some(Ok(snapshot)), Some(id)) => self.view(id, &snapshot, (cols, rows)),
            (Some(Err(message)), id) => {
                if let Some(id) = id.filter(|_| !self.connected) {
                    // Not to be opened by the next connection, unseen.
                    self.client.send(TermMessage::Detach { id });
                }
                match taken_over.filter(|_| !self.connected) {
                    Some(claude_session_id) => self.resolve_take_over(&claude_session_id),
                    None => Ok(Left::Ended(message)),
                }
            }
            _ => Ok(Left::Detached),
        }
    }

    /// Finds out after a reconnect how a `TakeOver` went whose answer was
    /// lost with the connection. The host may still be working on it.
    fn resolve_take_over(&mut self, claude_session_id: &str) -> Result<Left, Quit> {
        let find = |shell: &Shell| running_here(&shell.sessions, claude_session_id).map(|s| s.id);
        loop {
            self.refresh()?;
            if find(self).is_none() {
                println!("连接断开过，还不知道继续的结果。会话出现就自动打开，最多等 30 秒…");
            }
            let give_up_at = Instant::now() + TAKE_OVER_WAIT;
            self.wait_until_or(Some(give_up_at), |shell, _| !shell.connected || find(shell).is_some())?;
            if !self.connected {
                continue;
            }
            let found = find(self);
            tracing::info!(claude_session_id, id = found, "looked for the session after a lost answer");
            return match found {
                Some(id) => self.open(Request::Attach(id)),
                None => Ok(Left::Ended(TAKE_OVER_UNANSWERED.into())),
            };
        }
    }

    fn view(&mut self, id: u64, snapshot: &[u8], size: (u16, u16)) -> Result<Left, Quit> {
        if let Some(left) = self.finished(id) {
            self.client.send(TermMessage::Detach { id });
            return Ok(left);
        }
        let mut view = View { id, size, live: false, error: None };
        self.show(&mut view, snapshot);
        if let Some(info) = self.sessions.iter().find(|s| s.id == id) {
            if (info.cols, info.rows) != size {
                self.client.send(TermMessage::Resize { id, cols: size.0, rows: size.1 });
            }
        }
        let result = loop {
            match self.events.recv_timeout(SIZE_CHECK) {
                Ok(Event::Keys(keys)) => {
                    if let Some(left) = self.type_keys(&view, keys) {
                        break Ok(left);
                    }
                }
                Ok(Event::Term(event)) => {
                    self.update(&event);
                    match self.show_event(&mut view, &event) {
                        Ok(None) => {}
                        Ok(Some(left)) => break Ok(left),
                        Err(quit) => break Err(quit),
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break Err(Quit(ExitCode::FAILURE)),
            }
            let now = local_tty::size();
            if view.live && now != view.size {
                view.size = now;
                self.client.send(TermMessage::Resize { id, cols: now.0, rows: now.1 });
            }
        };
        self.suspend(&mut view);
        if result.is_ok() {
            if self.sessions.iter().any(|s| s.id == id) {
                self.client.send(TermMessage::Detach { id });
            }
            local_tty::leave_screen();
        }
        result
    }

    /// Set if the program of the session has ended.
    fn finished(&self, id: u64) -> Option<Left> {
        match self.sessions.iter().find(|s| s.id == id)?.state {
            SessionState::Exited { code } => Some(Left::Ended(exited(code))),
            _ => None,
        }
    }

    /// Draws a snapshot and lets the user type.
    fn show(&self, view: &mut View, snapshot: &[u8]) {
        if !view.live {
            local_tty::enter_raw();
            self.keyboard.resume();
            view.live = true;
        }
        let content = snapshot.strip_prefix(SNAPSHOT_RESET.as_bytes()).unwrap_or(snapshot);
        write_out(CLEAR.as_bytes());
        write_out(content);
    }

    /// Gives the terminal back, for good or while there is no connection, so
    /// that ssh can ask for a password and Ctrl+C works.
    fn suspend(&self, view: &mut View) {
        if view.live {
            self.keyboard.pause();
            local_tty::leave_raw();
            view.live = false;
        }
    }

    fn type_keys(&self, view: &View, keys: Vec<u8>) -> Option<Left> {
        if keys.is_empty() {
            return Some(Left::Detached);
        }
        let detach = DETACH_KEYS.iter().filter_map(|key| keys.windows(key.len()).position(|w| w == *key)).min();
        let typed = &keys[..detach.unwrap_or(keys.len())];
        // Keys typed without a connection are dropped, so that a pile of
        // them is not executed blindly afterwards.
        if !typed.is_empty() && view.live {
            self.client.send(TermMessage::Input { id: view.id, data: typed.to_vec() });
        }
        detach.map(|_| Left::Detached)
    }

    fn show_event(&self, view: &mut View, event: &TermEvent) -> Result<Option<Left>, Quit> {
        let msg = match event {
            TermEvent::State(ConnState::Reconnecting { reason }) => {
                self.suspend(view);
                self.release_terminal();
                write_out(format!("\x1b[999;1H\x1b[2K\x1b[7m {reason}，重连中…（Ctrl+C 退出）\x1b[m").as_bytes());
                return Ok(None);
            }
            TermEvent::State(state) => {
                if let ConnState::Failed { .. } = state {
                    self.suspend(view);
                    local_tty::leave_screen();
                }
                return announce_failure(state).map(|()| None);
            }
            TermEvent::Message(msg) => msg,
        };
        let ended = |view: &View, text: &str| Ok(Some(Left::Ended(view.error.clone().unwrap_or_else(|| text.into()))));
        match msg {
            TermMessage::Snapshot { id, data } if *id == view.id => self.show(view, data),
            TermMessage::Output { id, data } if *id == view.id => write_out(data),
            TermMessage::Error { message, .. } => view.error = Some(message.clone()),
            TermMessage::Removed { id } if *id == view.id => return ended(view, "会话已关闭"),
            TermMessage::SessionChanged(info) if info.id == view.id => {
                if let SessionState::Exited { code } = info.state {
                    return ended(view, &exited(code));
                }
            }
            TermMessage::Sessions(list) => match list.iter().find(|s| s.id == view.id).map(|s| s.state) {
                Some(SessionState::Lost) => return ended(view, "被控端的会话服务重启过，会话已结束，可以从列表里恢复"),
                None => return ended(view, "会话已关闭"),
                // It ended while there was no connection.
                Some(SessionState::Exited { code }) => return ended(view, &exited(code)),
                Some(_) => {}
            },
            _ => {}
        }
        Ok(None)
    }
}

/// The session on screen.
struct View {
    id: u64,
    size: (u16, u16),
    /// Connected: raw mode is on and keys go to the session.
    live: bool,
    /// Last error from the host, shown when the session ends.
    error: Option<String>,
}

fn exited(code: i32) -> String {
    format!("会话已结束（退出码 {code}）")
}

/// `text` from the host without control characters, which would act on the
/// user's terminal.
fn plain(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

fn write_out(bytes: &[u8]) {
    let mut out = io::stdout();
    let _ = out.write_all(bytes).and_then(|()| out.flush());
}

fn announce_failure(state: &ConnState) -> Result<(), Quit> {
    let ConnState::Failed { message, .. } = state else { return Ok(()) };
    local_tty::restore_settings();
    eprintln!("{message}");
    Err(Quit(ExitCode::FAILURE))
}

/// Opens the session that already runs this conversation, if there is one.
fn resume_request(item: &HistoryItem, sessions: &[SessionInfo]) -> Request {
    match session_of(item, sessions) {
        Some(id) => Request::Attach(id),
        None => {
            Request::Create { kind: SessionKind::Claude, cwd: item.cwd.clone(), resume: Some(item.claude_session_id.clone()) }
        }
    }
}

/// `supported`: the host lists sessions that run elsewhere, and does not
/// resume them a second time.
fn render_list(
    sessions: &[SessionInfo],
    external: &[ExternalSession],
    history: &[HistoryItem],
    home: &str,
    supported: bool,
) -> String {
    let mut out = String::from("会话：\n");
    if sessions.is_empty() {
        out.push_str("  （还没有会话）\n");
    }
    let (running, finished): (Vec<_>, Vec<_>) = sessions.iter().partition(|s| s.state == SessionState::Running);
    let row = |s: &SessionInfo, state: &str| {
        format!("  {}) [{}] {}  {}  ({state})\n", s.id, kind_name(s.kind), plain(&s.title), plain(&shorten(&s.cwd, home)))
    };
    out.extend(running.into_iter().map(|s| row(s, "运行中")));
    if !external.is_empty() {
        out.push_str("其他位置运行中（不是在 sshr 里打开的 Claude 会话，输入编号看进度，也可以在那里选择继续）：\n");
    }
    for (i, s) in external.iter().enumerate() {
        out.push_str(&format!("  x{}) {}  {}\n", i + 1, plain(&s.title), plain(&external_detail(s, external, home))));
    }
    if !finished.is_empty() {
        out.push_str("已结束：\n");
    }
    out.extend(finished.into_iter().map(|s| row(s, "已结束，输入编号恢复")));
    if !history.is_empty() {
        out.push_str(if supported {
            "Claude 历史会话（输入编号恢复；正在别处运行的列在“其他位置运行中”，到那里继续）：\n"
        } else {
            "Claude 历史会话（还在别的终端里运行的，请先在那边关掉再恢复）：\n"
        });
    }
    for (i, item) in history.iter().take(HISTORY_SHOWN).enumerate() {
        let state = if session_of(item, sessions).is_some() { "  (运行中，输入编号直接进入)" } else { "" };
        out.push_str(&format!("  h{}) {}  {}{state}\n", i + 1, plain(&item.title), plain(&shorten(&item.cwd, home))));
    }
    out.push_str("n) 新建 Claude 会话  s) 新建终端  d <编号>) 关闭会话  r) 刷新  q) 退出\n请选择：");
    out
}

/// `line` as typed below the list, which has `external` and `history`
/// numbered entries.
fn parse_choice(line: &str, sessions: &[SessionInfo], external: usize, history: usize) -> Option<Choice> {
    let index = |text: &str, count: usize| text.parse::<usize>().ok().filter(|n| (1..=count).contains(n)).map(|n| n - 1);
    let session = |text: &str| text.trim().parse().ok().filter(|id| sessions.iter().any(|s| s.id == *id));
    match line {
        "" | "r" => Some(Choice::Refresh),
        "q" => Some(Choice::Quit),
        "n" => Some(Choice::NewClaude),
        "s" => Some(Choice::NewShell),
        _ => {
            if let Some(rest) = line.strip_prefix('d') {
                return session(rest).map(Choice::Close);
            }
            if let Some(rest) = line.strip_prefix('x') {
                return index(rest, external).map(Choice::Watch);
            }
            if let Some(rest) = line.strip_prefix('h') {
                return index(rest, history).map(Choice::Resume);
            }
            session(line).map(Choice::Open)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(id: u64, state: SessionState) -> SessionInfo {
        SessionInfo {
            id,
            kind: SessionKind::Shell,
            cwd: "/Users/me/demo".into(),
            claude_session_id: None,
            title: "shell · demo".into(),
            created_at: 0,
            last_active_at: 0,
            state,
            cols: 80,
            rows: 24,
        }
    }

    #[test]
    fn choices() {
        let sessions = [session(3, SessionState::Running), session(12, SessionState::Lost)];
        let parse = |line: &str| parse_choice(line, &sessions, 1, 2);
        assert_eq!(parse("3"), Some(Choice::Open(3)));
        assert_eq!(parse("d 12"), Some(Choice::Close(12)));
        assert_eq!(parse("d12"), Some(Choice::Close(12)));
        assert_eq!(parse("h2"), Some(Choice::Resume(1)));
        assert_eq!(parse("x1"), Some(Choice::Watch(0)));
        assert_eq!((parse("n"), parse("s"), parse("q")), (Some(Choice::NewClaude), Some(Choice::NewShell), Some(Choice::Quit)));
        for bad in ["4", "h0", "h3", "d", "d 9", "x", "x0", "x2"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn list_shows_state_and_short_paths() {
        let text = render_list(&[session(3, SessionState::Running), session(4, SessionState::Exited { code: 0 })], &[], &[], "/Users/me", true);
        assert!(text.contains("3) [终端] shell · demo  ~/demo  (运行中)"), "{text}");
        assert!(text.contains("(已结束，输入编号恢复)"), "{text}");
        let odd = SessionInfo { cwd: "/tmp/a\x1b[2Jb".into(), ..session(5, SessionState::Running) };
        assert!(!render_list(&[odd], &[], &[], "", true).contains('\x1b'));
    }

    #[test]
    fn history_tells_what_is_running() {
        let item = |title: &str, active_session| HistoryItem {
            claude_session_id: title.into(),
            cwd: "/src".into(),
            title: title.into(),
            updated_at: 0,
            active_session,
        };
        let history = [item("一", Some(3)), item("二", None)];
        let text = render_list(&[session(3, SessionState::Running)], &[], &history, "", true);
        assert!(text.contains("h1) 一  /src  (运行中，输入编号直接进入)\n") && text.contains("h2) 二  /src\n"), "{text}");
        assert!(text.contains("其他位置运行中") && !text.contains("先在那边关掉"), "{text}");
        assert!(render_list(&[], &[], &history, "", false).contains("先在那边关掉"), "an old host does not check");
    }
}
