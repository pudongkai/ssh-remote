//! The Windows system service (`host service`): runs in session 0 as
//! LocalSystem and keeps one `host serve --system` worker running as SYSTEM
//! in the console session, restarting it after a failure or when the
//! console session changes.
//!
//! The supervision loop is generic over `Console` and builds on every OS, so
//! its tests run anywhere; the SCM glue, the console session query and the
//! worker process (`spawn`) are Windows only.

#[cfg(windows)]
mod spawn;

use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

/// Log file of the service, in the system log directory.
pub const SERVICE_LOG_FILE: &str = "sshr-service.log";

/// Arguments after the host command prefix that start the worker.
const WORKER_ARGS: [&str; 2] = ["serve", "--system"];

/// Command line of the worker: the quoted executable, `prefix` (how this
/// executable reaches the host commands, e.g. `["host"]`) and
/// `serve --system`. The program name is quoted verbatim, as Windows parses
/// it without escapes (a path cannot contain `"`); the other words are
/// fixed and need no quoting.
pub fn worker_command_line(exe: &Path, prefix: &[&str]) -> String {
    let words = prefix.iter().chain(WORKER_ARGS.iter());
    debug_assert!(prefix.iter().all(|w| !w.is_empty() && !w.contains([' ', '\t', '"'])));
    std::iter::once(format!("\"{}\"", exe.display())).chain(words.map(|w| w.to_string())).collect::<Vec<_>>().join(" ")
}

/// Delay before restarting a worker that exited: doubles from `initial` up
/// to `max` and starts over once a worker ran for `stable`.
#[derive(Debug, Clone)]
pub struct Backoff {
    initial: Duration,
    max: Duration,
    stable: Duration,
    next: Duration,
}

impl Backoff {
    pub const fn new(initial: Duration, max: Duration, stable: Duration) -> Backoff {
        Backoff { initial, max, stable, next: initial }
    }

    /// 1 s, 2 s, 4 s … up to 30 s; reset after 60 s of stable running.
    pub const fn standard() -> Backoff {
        Backoff::new(Duration::from_secs(1), Duration::from_secs(30), Duration::from_secs(60))
    }

    /// Delay before restarting a worker that ran for `ran_for`.
    pub fn delay_after(&mut self, ran_for: Duration) -> Duration {
        if ran_for >= self.stable {
            self.next = self.initial;
        }
        let delay = self.next;
        self.next = (self.next * 2).min(self.max);
        delay
    }
}

/// Requests from the service control handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// A logon, logoff, lock, unlock or console connect/disconnect.
    SessionChange,
    /// Stop or system shutdown.
    Stop,
}

/// Where workers run: the console session and how to start a worker in it.
pub trait Console {
    type Worker: Worker;
    /// The active console session, `None` while it is being switched.
    fn active_session(&self) -> Option<u32>;
    /// Starts a worker in `session`.
    fn spawn(&mut self, session: u32) -> anyhow::Result<Self::Worker>;
}

/// A started worker; dropping it ends the worker.
pub trait Worker {
    /// The exit code once the worker has exited, `None` while it runs.
    fn exit_code(&mut self) -> anyhow::Result<Option<u32>>;
}

/// Intervals of the supervision loop.
#[derive(Debug, Clone)]
pub struct Timing {
    /// Wait before asking again when there is no console session.
    pub session_retry: Duration,
    /// How often the worker is checked for having exited.
    pub poll: Duration,
    pub backoff: Backoff,
}

impl Timing {
    pub const fn standard() -> Timing {
        Timing { session_retry: Duration::from_secs(1), poll: Duration::from_millis(500), backoff: Backoff::standard() }
    }
}

struct Running<W> {
    worker: W,
    session: u32,
    started: Instant,
}

enum Watched {
    Exited(Option<u32>),
    SessionChange,
    Stop,
}

/// Keeps one worker running in the console session until `Event::Stop`
/// arrives or the event sender is dropped.
pub struct Supervisor<C: Console> {
    console: C,
    events: Receiver<Event>,
    timing: Timing,
}

impl<C: Console> Supervisor<C> {
    pub fn new(console: C, events: Receiver<Event>, timing: Timing) -> Supervisor<C> {
        Supervisor { console, events, timing }
    }

    /// Runs until stopped and returns the worker still running, so the
    /// caller can report the stop to the SCM before ending it.
    pub fn run(mut self) -> Option<C::Worker> {
        let mut current: Option<Running<C::Worker>> = None;
        while let Some(session) = self.wait_for_console() {
            if current.as_ref().is_none_or(|r| r.session != session) {
                if let Some(old) = current.take() {
                    tracing::info!(from = old.session, to = session, "console session changed, restarting worker");
                }
                match self.console.spawn(session) {
                    Ok(worker) => current = Some(Running { worker, session, started: Instant::now() }),
                    Err(e) => {
                        tracing::error!(session, error = format!("{e:#}"), "cannot start worker");
                        if !self.back_off(Duration::ZERO) {
                            break;
                        }
                        continue;
                    }
                }
            }
            let Some(running) = current.as_mut() else { continue };
            match self.watch(&mut running.worker) {
                Watched::Stop => break,
                Watched::SessionChange => {}
                Watched::Exited(code) => {
                    let ran_for = running.started.elapsed();
                    current = None;
                    tracing::warn!(?code, ran_secs = ran_for.as_secs(), "worker exited");
                    if !self.back_off(ran_for) {
                        break;
                    }
                }
            }
        }
        tracing::info!(worker_running = current.is_some(), "supervisor stopping");
        current.map(|r| r.worker)
    }

    /// The console session, waiting while there is none; `None` once stopped.
    fn wait_for_console(&mut self) -> Option<u32> {
        let mut logged = false;
        loop {
            if let Some(session) = self.console.active_session() {
                return Some(session);
            }
            if !logged {
                tracing::info!("no active console session, waiting");
                logged = true;
            }
            if !self.pause(self.timing.session_retry) {
                return None;
            }
        }
    }

    /// Waits until the worker exits, the session changes or a stop arrives.
    fn watch(&mut self, worker: &mut C::Worker) -> Watched {
        loop {
            match worker.exit_code() {
                Ok(Some(code)) => return Watched::Exited(Some(code)),
                Ok(None) => {}
                Err(e) => {
                    tracing::error!(error = format!("{e:#}"), "cannot query worker, restarting it");
                    return Watched::Exited(None);
                }
            }
            match self.events.recv_timeout(self.timing.poll) {
                Ok(Event::SessionChange) => return Watched::SessionChange,
                Ok(Event::Stop) | Err(RecvTimeoutError::Disconnected) => return Watched::Stop,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    /// Waits before restarting a worker that ran for `ran_for`; `false` once stopped.
    fn back_off(&mut self, ran_for: Duration) -> bool {
        let delay = self.timing.backoff.delay_after(ran_for);
        tracing::info!(delay_ms = delay.as_millis() as u64, "restarting worker after delay");
        self.pause(delay)
    }

    /// Sleeps for `delay`; session changes do not cut it short. `false` once stopped.
    fn pause(&mut self, delay: Duration) -> bool {
        let deadline = Instant::now() + delay;
        loop {
            match self.events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Event::SessionChange) => {}
                Ok(Event::Stop) | Err(RecvTimeoutError::Disconnected) => return false,
                Err(RecvTimeoutError::Timeout) => return true,
            }
        }
    }
}

#[cfg(windows)]
pub use self::windows_service_main::run;

#[cfg(windows)]
mod windows_service_main {
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::sync::OnceLock;
    use std::time::Duration;

    use anyhow::{bail, Context, Result};
    use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
    use windows_service::service::{
        ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType,
    };
    use windows_service::service_control_handler::{self, ServiceControlHandlerResult, ServiceStatusHandle};
    use windows_service::{define_windows_service, service_dispatcher};

    use super::spawn::WorkerProcess;
    use super::{worker_command_line, Console, Event, Supervisor, Timing, Worker, SERVICE_LOG_FILE};
    use crate::logging;
    use crate::windows::system_paths::SERVICE_NAME;

    /// `ERROR_FAILED_SERVICE_CONTROLLER_CONNECT`: not started by the SCM.
    const NOT_STARTED_BY_SCM: i32 = 1063;
    /// Time the SCM should allow for a start or stop step.
    const PENDING_HINT: Duration = Duration::from_secs(10);

    /// Host command prefix of this executable, for the worker's command line.
    static PREFIX: OnceLock<Vec<String>> = OnceLock::new();

    define_windows_service!(ffi_service_main, service_main);

    /// `host service`: hands this thread to the SCM's dispatcher until the
    /// service stops. `prefix` is how this executable reaches the host commands.
    pub fn run(prefix: &[&str]) -> Result<()> {
        logging::init_file_or_stderr(logging::system_log_file(SERVICE_LOG_FILE), false);
        let _ = PREFIX.set(prefix.iter().map(|s| s.to_string()).collect());
        tracing::info!(version = env!("CARGO_PKG_VERSION"), "service process started");
        match service_dispatcher::start(SERVICE_NAME, ffi_service_main) {
            Ok(()) => Ok(()),
            Err(windows_service::Error::Winapi(e)) if e.raw_os_error() == Some(NOT_STARTED_BY_SCM) => {
                let message =
                    format!("`host service` only runs as the {SERVICE_NAME} Windows service (sc start {SERVICE_NAME})");
                eprintln!("{message}");
                bail!(message)
            }
            Err(e) => Err(e).context("StartServiceCtrlDispatcher"),
        }
    }

    fn service_main(_args: Vec<OsString>) {
        if let Err(e) = run_service() {
            tracing::error!(error = format!("{e:#}"), "service failed");
        }
    }

    fn run_service() -> Result<()> {
        let (events, received) = mpsc::channel();
        let status = service_control_handler::register(SERVICE_NAME, move |control| handle_control(&events, control))
            .context("RegisterServiceCtrlHandlerEx")?;
        report(status, ServiceState::StartPending, ServiceExitCode::NO_ERROR)?;
        let result = supervise(status, received);
        let exit_code = if result.is_ok() { ServiceExitCode::NO_ERROR } else { ServiceExitCode::ServiceSpecific(1) };
        report(status, ServiceState::Stopped, exit_code)?;
        tracing::info!("service stopped");
        result
    }

    /// Reports `Running`, supervises the worker until a stop request, then
    /// reports `StopPending` and ends the worker.
    fn supervise(status: ServiceStatusHandle, events: Receiver<Event>) -> Result<()> {
        let console = WindowsConsole::new()?;
        report(status, ServiceState::Running, ServiceExitCode::NO_ERROR)?;
        tracing::info!("service running");
        let worker = Supervisor::new(console, events, Timing::standard()).run();
        report(status, ServiceState::StopPending, ServiceExitCode::NO_ERROR)?;
        drop(worker);
        Ok(())
    }

    fn handle_control(events: &Sender<Event>, control: ServiceControl) -> ServiceControlHandlerResult {
        match control {
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            ServiceControl::Stop | ServiceControl::Shutdown => {
                tracing::info!(?control, "stop requested");
                let _ = events.send(Event::Stop);
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::SessionChange(change) => {
                tracing::info!(reason = ?change.reason, session = change.notification.session_id, "session change");
                let _ = events.send(Event::SessionChange);
                ServiceControlHandlerResult::NoError
            }
            _ => ServiceControlHandlerResult::NotImplemented,
        }
    }

    fn report(status: ServiceStatusHandle, state: ServiceState, exit_code: ServiceExitCode) -> Result<()> {
        let controls_accepted = if state == ServiceState::Running {
            ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN | ServiceControlAccept::SESSION_CHANGE
        } else {
            ServiceControlAccept::empty()
        };
        let pending = matches!(state, ServiceState::StartPending | ServiceState::StopPending);
        status
            .set_service_status(ServiceStatus {
                service_type: ServiceType::OWN_PROCESS,
                current_state: state,
                controls_accepted,
                exit_code,
                checkpoint: 0,
                wait_hint: if pending { PENDING_HINT } else { Duration::ZERO },
                process_id: None,
            })
            .with_context(|| format!("SetServiceStatus({state:?})"))
    }

    /// Workers run this executable (the copy under Program Files).
    struct WindowsConsole {
        exe: PathBuf,
        command_line: String,
    }

    impl WindowsConsole {
        fn new() -> Result<WindowsConsole> {
            let exe = std::env::current_exe().context("current executable")?;
            let prefix: Vec<&str> = PREFIX.get().map(|p| p.iter().map(String::as_str).collect()).unwrap_or_default();
            let command_line = worker_command_line(&exe, &prefix);
            tracing::info!(command_line, "worker command line");
            Ok(WindowsConsole { exe, command_line })
        }
    }

    impl Console for WindowsConsole {
        type Worker = WorkerProcess;

        fn active_session(&self) -> Option<u32> {
            // SAFETY: no arguments; returns 0xFFFFFFFF while the console session is being switched.
            // Session 0 never hosts a desktop the worker could show.
            let session = unsafe { WTSGetActiveConsoleSessionId() };
            (session != u32::MAX && session != 0).then_some(session)
        }

        fn spawn(&mut self, session: u32) -> Result<WorkerProcess> {
            WorkerProcess::spawn(&self.exe, &self.command_line, session)
        }
    }

    impl Worker for WorkerProcess {
        fn exit_code(&mut self) -> Result<Option<u32>> {
            WorkerProcess::exit_code(self)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;
    use std::sync::mpsc::{self, Sender};

    use super::*;

    #[test]
    fn backoff_doubles_up_to_the_cap() {
        let mut backoff = Backoff::standard();
        let delays: Vec<u64> = (0..8).map(|_| backoff.delay_after(Duration::from_secs(1)).as_secs()).collect();
        assert_eq!(delays, [1, 2, 4, 8, 16, 30, 30, 30]);
    }

    #[test]
    fn backoff_resets_only_after_a_stable_run() {
        let mut backoff = Backoff::standard();
        backoff.delay_after(Duration::ZERO);
        backoff.delay_after(Duration::ZERO);
        assert_eq!(backoff.delay_after(Duration::from_secs(59)), Duration::from_secs(4));
        assert_eq!(backoff.delay_after(Duration::from_secs(60)), Duration::from_secs(1));
        assert_eq!(backoff.delay_after(Duration::ZERO), Duration::from_secs(2));
    }

    #[test]
    fn worker_command_line_quotes_the_program() {
        let exe = Path::new(r"C:\Program Files\SSHRemote\sshr.exe");
        assert_eq!(worker_command_line(exe, &["host"]), r#""C:\Program Files\SSHRemote\sshr.exe" host serve --system"#);
        assert_eq!(worker_command_line(Path::new(r"C:\bin\sshr-host.exe"), &[]), r#""C:\bin\sshr-host.exe" serve --system"#);
    }

    /// What the fake console did, shared with the test.
    #[derive(Default)]
    struct Record {
        spawned: Vec<u32>,
        ended: Vec<u32>,
    }

    struct FakeWorker {
        session: u32,
        exit: Option<u32>,
        record: Rc<RefCell<Record>>,
    }

    impl Worker for FakeWorker {
        fn exit_code(&mut self) -> anyhow::Result<Option<u32>> {
            Ok(self.exit)
        }
    }

    impl Drop for FakeWorker {
        fn drop(&mut self) {
            self.record.borrow_mut().ended.push(self.session);
        }
    }

    /// Console sessions are taken from `sessions` (the last one repeats);
    /// the `n`-th worker exits with `exits[n]` (runs when missing); `Stop` is
    /// sent once `stop_after` workers were spawned.
    struct FakeConsole {
        sessions: RefCell<VecDeque<Option<u32>>>,
        exits: Vec<Option<u32>>,
        stop_after: usize,
        events: Sender<Event>,
        record: Rc<RefCell<Record>>,
    }

    impl Console for FakeConsole {
        type Worker = FakeWorker;

        fn active_session(&self) -> Option<u32> {
            let mut sessions = self.sessions.borrow_mut();
            if sessions.len() > 1 {
                sessions.pop_front().unwrap()
            } else {
                sessions[0]
            }
        }

        fn spawn(&mut self, session: u32) -> anyhow::Result<FakeWorker> {
            let mut record = self.record.borrow_mut();
            let exit = self.exits.get(record.spawned.len()).copied().flatten();
            record.spawned.push(session);
            if record.spawned.len() == self.stop_after {
                self.events.send(Event::Stop).unwrap();
            }
            Ok(FakeWorker { session, exit, record: self.record.clone() })
        }
    }

    fn fast_timing() -> Timing {
        let ms = Duration::from_millis;
        Timing { session_retry: ms(1), poll: ms(1), backoff: Backoff::new(ms(1), ms(4), ms(1000)) }
    }

    /// Runs a supervisor over `sessions` after queueing `queued` events.
    fn supervise(
        sessions: &[Option<u32>],
        exits: &[Option<u32>],
        stop_after: usize,
        queued: &[Event],
    ) -> (Option<u32>, Rc<RefCell<Record>>) {
        let (events, received) = mpsc::channel();
        for event in queued {
            events.send(*event).unwrap();
        }
        let record = Rc::new(RefCell::new(Record::default()));
        let console = FakeConsole {
            sessions: RefCell::new(sessions.iter().copied().collect()),
            exits: exits.to_vec(),
            stop_after,
            events,
            record: record.clone(),
        };
        let left = Supervisor::new(console, received, fast_timing()).run();
        let left_session = left.as_ref().map(|w| w.session);
        drop(left);
        (left_session, record)
    }

    #[test]
    fn stop_returns_the_running_worker() {
        let (left, record) = supervise(&[Some(1)], &[], 1, &[]);
        assert_eq!(left, Some(1));
        assert_eq!(record.borrow().spawned, [1]);
    }

    #[test]
    fn session_change_without_a_new_session_keeps_the_worker() {
        let (left, record) = supervise(&[Some(1)], &[], 0, &[Event::SessionChange, Event::Stop]);
        assert_eq!(left, Some(1));
        assert_eq!(record.borrow().spawned, [1]);
    }

    #[test]
    fn new_console_session_restarts_the_worker_there() {
        let (left, record) = supervise(&[Some(1), Some(2)], &[], 0, &[Event::SessionChange, Event::Stop]);
        assert_eq!(left, Some(2));
        assert_eq!(record.borrow().spawned, [1, 2]);
        assert_eq!(record.borrow().ended, [1, 2]);
    }

    #[test]
    fn exited_worker_is_restarted() {
        let (left, record) = supervise(&[Some(1)], &[Some(3), Some(4)], 3, &[]);
        assert_eq!(left, Some(1));
        assert_eq!(record.borrow().spawned, [1, 1, 1]);
    }

    #[test]
    fn waits_for_a_console_session() {
        let (left, record) = supervise(&[None, None, Some(5)], &[], 1, &[]);
        assert_eq!(left, Some(5));
        assert_eq!(record.borrow().spawned, [5]);
    }

    #[test]
    fn dropped_sender_stops_the_supervisor() {
        let (events, received) = mpsc::channel::<Event>();
        drop(events);
        let record = Rc::new(RefCell::new(Record::default()));
        let (unused, _) = mpsc::channel();
        let console = FakeConsole {
            sessions: RefCell::new([None].into_iter().collect()),
            exits: Vec::new(),
            stop_after: 0,
            events: unused,
            record: record.clone(),
        };
        assert!(Supervisor::new(console, received, fast_timing()).run().is_none());
        assert!(record.borrow().spawned.is_empty());
    }
}
