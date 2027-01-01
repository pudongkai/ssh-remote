//! Claude Code processes on this computer, from the registrations they keep
//! in `~/.claude/sessions/<pid>.json`, checked against the kernel's process
//! table. Nothing there is ever modified.

use std::collections::{BTreeSet, HashMap};
use std::ffi::{CStr, CString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use serde_json::Value;
use sshr_proto::term::client::source_label;
use sshr_proto::term::{ExternalProcess, ExternalSession, ExternalStatus};

use super::{lock, printable};

/// `procStart` of a registration may differ this much from the kernel's time.
const START_TOLERANCE_SECS: u64 = 2;

/// A registration may be read while it is being written.
const REREAD_DELAY: Duration = Duration::from_millis(20);

const TITLE_CHARS: usize = 100;
const APP_CHARS: usize = 40;

/// Shown as what started a session of `claude --bg`.
const BACKGROUND: &str = "后台任务";

/// Ancestors looked at to find who started a process.
const MAX_DEPTH: usize = 64;

/// A registered Claude Code process that is running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registration {
    pub process: ExternalProcess,
    pub session_id: String,
    pub cwd: String,
    /// Name of the session unless it was only derived from the directory.
    name: Option<String>,
    /// What started the process.
    app: String,
    /// Whether it is not in the background, where another program manages the
    /// process and would start it again if it was ended.
    interactive: bool,
    /// What `claude stop` calls a background session.
    job: Option<String>,
    status: ExternalStatus,
    /// Session of this service the process belongs to.
    pub owner: Option<u64>,
    has_terminal: bool,
    stopped: bool,
}

pub struct Registry {
    dir: PathBuf,
    /// Kinds of trouble already logged.
    reported: Mutex<BTreeSet<&'static str>>,
}

impl Registry {
    pub fn new(home: &Path) -> Registry {
        Registry { dir: home.join(".claude/sessions"), reported: Mutex::default() }
    }

    /// Every registered process that is running, oldest first.
    pub fn read(&self, leaders: &Leaders) -> Vec<Registration> {
        let entries = fs::read_dir(&self.dir).into_iter().flatten().flatten().map(|entry| entry.path());
        let mut found: Vec<Registration> = entries
            .filter(|path| is_registration(path))
            .filter_map(|path| match read_json(&path)? {
                Ok(record) => registration(&record, leaders).unwrap_or_else(|trouble| self.report(trouble)),
                Err(trouble) => self.report(trouble),
            })
            .collect();
        found.sort_by_key(|r| (r.process.started_at, r.process.pid));
        found
    }

    fn report(&self, trouble: &'static str) -> Option<Registration> {
        if lock(&self.reported).insert(trouble) {
            tracing::warn!(dir = %self.dir.display(), trouble, "Claude Code registration skipped");
        }
        None
    }
}

fn is_registration(path: &Path) -> bool {
    let is_json = path.extension().is_some_and(|ext| ext == "json");
    is_json && path.file_stem().and_then(|stem| stem.to_str()).is_some_and(|stem| stem.parse::<u32>().is_ok())
}

/// `None` if the file is gone.
fn read_json(path: &Path) -> Option<Result<Value, &'static str>> {
    for last in [false, true] {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
            Err(_) => return Some(Err("unreadable file")),
        };
        if let Ok(record) = serde_json::from_slice(&bytes) {
            return Some(Ok(record));
        }
        if !last {
            thread::sleep(REREAD_DELAY);
        }
    }
    Some(Err("not JSON"))
}

/// `Ok(None)` for a process that ended without removing its registration.
fn registration(record: &Value, leaders: &Leaders) -> Result<Option<Registration>, &'static str> {
    let text = |key: &str| record[key].as_str();
    let pid = record["pid"].as_u64().and_then(|pid| u32::try_from(pid).ok()).filter(|&pid| pid > 1).ok_or("no pid")?;
    let session_id = text("sessionId").filter(|id| uuid::Uuid::parse_str(id).is_ok()).ok_or("no session id")?;
    let cwd = text("cwd").filter(|cwd| !cwd.is_empty()).ok_or("no directory")?;
    let entrypoint = text("entrypoint").ok_or("no entrypoint")?;
    let starter = other_starter(&record["kind"]);
    let registered_start = text("procStart").and_then(parse_start).ok_or("no start time")?;
    let Some(process) = ProcessInfo::of(pid).filter(ProcessInfo::is_ours) else { return Ok(None) };
    if process.started_at.abs_diff(registered_start) > START_TOLERANCE_SECS {
        return Ok(None);
    }
    Ok(Some(Registration {
        process: ExternalProcess { pid, started_at: process.started_at },
        session_id: session_id.to_string(),
        cwd: cwd.to_string(),
        name: text("name").filter(|_| text("nameSource") != Some("derived")).map(|name| printable(name, TITLE_CHARS)).filter(|n| !n.is_empty()),
        app: printable(starter.unwrap_or(entrypoint), APP_CHARS),
        interactive: starter.is_none(),
        job: text("jobId").filter(|id| is_job_id(id)).map(String::from),
        status: match text("status") {
            Some("busy") => ExternalStatus::Busy,
            Some("idle") => ExternalStatus::Idle,
            Some("waiting") => ExternalStatus::Waiting,
            _ => ExternalStatus::Unknown,
        },
        owner: leaders.owner(pid),
        has_terminal: process.has_terminal,
        stopped: process.stopped,
    }))
}

/// What started a process according to the `kind` of its registration; `None`
/// if it was not started in the background, which `entrypoint` does not tell.
fn other_starter(kind: &Value) -> Option<&str> {
    if kind.is_null() {
        return None;
    }
    match kind.as_str() {
        Some("interactive") => None,
        Some("bg") => Some(BACKGROUND),
        // `cli` would be shown as a terminal.
        Some("" | "cli") | None => Some("其他程序"),
        other => other,
    }
}

/// Whether the user can be told to type it in a command.
fn is_job_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= APP_CHARS && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// What clients are told about the processes that do not belong to this
/// service. `active` finds the running session that uses a Claude session,
/// `prompt` the first question asked in it.
pub fn describe(
    registrations: &[Registration],
    active: impl Fn(&str) -> Option<u64>,
    mut prompt: impl FnMut(&str) -> Option<String>,
) -> Vec<ExternalSession> {
    let external = || registrations.iter().filter(|r| r.owner.is_none());
    external()
        .map(|r| {
            let active_session = active(&r.session_id);
            let sharing = external().filter(|other| other.session_id == r.session_id).count();
            ExternalSession {
                process: r.process,
                claude_session_id: r.session_id.clone(),
                title: r.name.clone().or_else(|| prompt(&r.session_id)).unwrap_or_else(|| dir_name(&r.cwd)),
                cwd: r.cwd.clone(),
                app: r.app.clone(),
                status: r.status,
                active_session,
                take_over_blocked: take_over_blocked(r, active_session, sharing),
            }
        })
        .collect()
}

fn dir_name(cwd: &str) -> String {
    Path::new(cwd).file_name().map_or_else(|| cwd.to_string(), |name| name.to_string_lossy().into_owned())
}

/// Why the session cannot be continued here. `sharing` counts the processes
/// elsewhere that use it, this one included.
fn take_over_blocked(r: &Registration, active_session: Option<u64>, sharing: usize) -> Option<String> {
    let app = source_label(&r.app);
    if r.app == BACKGROUND {
        let stop = r.job.as_ref().map_or_else(|| "claude stop".to_string(), |job| format!("claude stop {job}"));
        return Some(format!("由{app}启动，只能查看。要在这里继续，先在电脑上运行 {stop} 停掉它，再从历史会话恢复"));
    }
    if !r.interactive || r.app != "cli" {
        return Some(format!("由 {app} 启动，只能查看。要在这里继续，先在 {app} 里结束它，再从历史会话恢复"));
    }
    if !r.has_terminal {
        return Some("没有终端，只能查看".into());
    }
    if r.stopped {
        return Some("原来的 claude 已被暂停，请先在原终端里恢复或退出它".into());
    }
    if let Some(id) = active_session {
        return Some(format!("同一会话也在 sshr 的会话 {id} 里运行，请先关掉其中一个"));
    }
    (sharing > 1).then(|| format!("同一会话有 {sharing} 个进程在运行，请先退出多余的"))
}

/// Shells started by this service, each the leader of its terminal's process
/// session. They stay known after their exit, because what they started may
/// outlive them.
#[derive(Default)]
pub struct Leaders(Mutex<HashMap<libc::pid_t, Leader>>);

struct Leader {
    started_at: u64,
    session: u64,
}

impl Leaders {
    pub fn add(&self, pid: libc::pid_t, session: u64) {
        let started_at = u32::try_from(pid).ok().and_then(ProcessInfo::of).map_or(0, |info| info.started_at);
        lock(&self.0).insert(pid, Leader { started_at, session });
    }

    /// The session whose terminal the process was started in.
    fn owner(&self, pid: u32) -> Option<u64> {
        let leaders = lock(&self.0);
        let led_by = |pid: u32| {
            let leader = leaders.get(&libc::pid_t::try_from(pid).ok()?)?;
            // The kernel does not reuse a pid while its process session has
            // members, but it may afterwards.
            let reused = ProcessInfo::of(pid).is_some_and(|info| info.started_at != leader.started_at);
            (!reused).then_some(leader.session)
        };
        // SAFETY: plain syscall; fails for a process that is gone.
        let sid = unsafe { libc::getsid(libc::pid_t::try_from(pid).ok()?) };
        if let Some(session) = u32::try_from(sid).ok().and_then(led_by) {
            return Some(session);
        }
        let parent = |pid: &u32| ProcessInfo::of(*pid).map(|info| info.parent).filter(|&parent| parent > 1);
        std::iter::successors(Some(pid), parent).take(MAX_DEPTH).find_map(led_by)
    }
}

/// What the kernel knows about a running process.
struct ProcessInfo {
    parent: u32,
    uid: libc::uid_t,
    /// Unix seconds.
    started_at: u64,
    has_terminal: bool,
    stopped: bool,
}

impl ProcessInfo {
    /// `None` for a process that has ended, even if nobody collected its exit
    /// status yet, or that may not be looked at.
    fn of(pid: u32) -> Option<ProcessInfo> {
        const NO_DEVICE: u32 = u32::MAX;
        let pid = libc::pid_t::try_from(pid).ok()?;
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // SAFETY: plain data, valid when zeroed; the kernel writes at most `size` bytes.
        let (info, written) = unsafe {
            let mut info: libc::proc_bsdinfo = std::mem::zeroed();
            let written = libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size);
            (info, written)
        };
        (written == size && info.pbi_status != libc::SZOMB).then_some(ProcessInfo {
            parent: info.pbi_ppid,
            uid: info.pbi_uid,
            started_at: info.pbi_start_tvsec,
            has_terminal: info.e_tdev != NO_DEVICE,
            stopped: info.pbi_status == libc::SSTOP,
        })
    }

    fn is_ours(&self) -> bool {
        // SAFETY: always succeeds.
        self.uid == unsafe { libc::geteuid() }
    }
}

/// Looks the process up; `None` once it has ended.
fn find(process: ExternalProcess) -> Option<ProcessInfo> {
    ProcessInfo::of(process.pid).filter(|info| info.is_ours() && info.started_at == process.started_at)
}

pub fn is_running(process: ExternalProcess) -> bool {
    find(process).is_some()
}

/// Asks exactly this process to exit. Does nothing if it has already ended,
/// even if its pid belongs to another process by now.
pub fn ask_to_exit(process: ExternalProcess) -> io::Result<()> {
    let Some(pid) = libc::pid_t::try_from(process.pid).ok().filter(|&pid| pid > 1 && is_running(process)) else {
        return Ok(());
    };
    // SAFETY: plain syscall; a positive pid addresses a single process.
    if unsafe { libc::kill(pid, libc::SIGTERM) } == 0 {
        return Ok(());
    }
    match io::Error::last_os_error() {
        e if e.raw_os_error() == Some(libc::ESRCH) => Ok(()),
        e => Err(e),
    }
}

/// `procStart` of a registration, e.g. `Thu Jan  1 04:23:00 2026`, in UTC.
fn parse_start(text: &str) -> Option<u64> {
    parse_utc(text, c"%a %b %e %H:%M:%S %Y")
}

/// Unix seconds of a UTC time in `format`; anything after it is ignored.
pub fn parse_utc(text: &str, format: &CStr) -> Option<u64> {
    let text = CString::new(text).ok()?;
    // SAFETY: both strings are terminated, and `tm` is plain data that is
    // valid when zeroed.
    let secs = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::strptime(text.as_ptr(), format.as_ptr(), &mut tm).is_null() {
            return None;
        }
        libc::timegm(&mut tm)
    };
    u64::try_from(secs).ok()
}

#[cfg(test)]
pub(super) mod tests {
    use std::process::{Command, Stdio};

    use sshr_proto::test_support::KillOnDrop;

    use super::*;

    const ID: &str = "00000000-0000-4000-8000-000000000001";

    fn sleeper() -> (KillOnDrop, ExternalProcess) {
        let child = Command::new("/bin/sleep").arg("60").stdin(Stdio::null()).spawn().unwrap();
        let pid = child.id();
        (KillOnDrop(child), ExternalProcess { pid, started_at: ProcessInfo::of(pid).unwrap().started_at })
    }

    /// `procStart` text of a time, as Claude Code writes it.
    fn start_text(secs: u64) -> String {
        let secs = secs as libc::time_t;
        let mut buf = [0u8; 64];
        // SAFETY: the buffer is larger than the 26 bytes asctime_r writes.
        unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            libc::gmtime_r(&secs, &mut tm);
            libc::strftime(buf.as_mut_ptr().cast(), buf.len(), c"%a %b %e %H:%M:%S %Y".as_ptr(), &tm);
        }
        CStr::from_bytes_until_nul(&buf).unwrap().to_str().unwrap().to_string()
    }

    fn record(process: ExternalProcess) -> Value {
        serde_json::json!({"pid": process.pid, "sessionId": ID, "cwd": "/tmp/项目", "name": "修 bug", "nameSource": "user",
            "status": "busy", "procStart": start_text(process.started_at), "entrypoint": "cli", "kind": "interactive"})
    }

    fn read(record: &Value) -> Result<Option<Registration>, &'static str> {
        registration(record, &Leaders::default())
    }

    #[test]
    fn times_are_read_as_utc() {
        assert_eq!(parse_start("Thu Jan  1 00:00:10 1970"), Some(10));
        assert_eq!(parse_start("Thu Dec 31 05:18:56 2026"), Some(1_798_694_336));
        assert_eq!(parse_utc("2026-12-31T05:18:56.123Z", c"%Y-%m-%dT%H:%M:%S"), Some(1_798_694_336));
        for bad in ["", "yesterday", "2026-12-31", "a\0b"] {
            assert_eq!(parse_start(bad), None, "{bad}");
        }
    }

    #[test]
    fn registrations_are_checked_field_by_field() {
        let (_child, process) = sleeper();
        let good = read(&record(process)).unwrap().unwrap();
        assert_eq!((good.process, good.session_id.as_str(), good.cwd.as_str()), (process, ID, "/tmp/项目"));
        assert_eq!((good.name.as_deref(), good.status, good.owner), (Some("修 bug"), ExternalStatus::Busy, None));

        for key in ["pid", "sessionId", "cwd", "procStart", "entrypoint"] {
            let mut bad = record(process);
            bad.as_object_mut().unwrap().remove(key);
            assert!(read(&bad).is_err(), "without {key}");
        }
        let with = |key: &str, value: Value| {
            let mut changed = record(process);
            changed[key] = value;
            read(&changed)
        };
        assert!(with("sessionId", "x; rm -rf /".into()).is_err());
        assert!(with("pid", 1.into()).is_err());
        assert!(with("pid", (-5).into()).is_err());
        assert_eq!(with("status", "dreaming".into()).unwrap().unwrap().status, ExternalStatus::Unknown);
        assert_eq!(with("nameSource", "derived".into()).unwrap().unwrap().name, None);
        assert_eq!(with("name", "a\u{1b}[2J\nb".into()).unwrap().unwrap().name.as_deref(), Some("a[2J b"));
        assert!(with("procStart", start_text(process.started_at + 2).into()).unwrap().is_some());
        assert_eq!(with("procStart", start_text(process.started_at + 3).into()), Ok(None), "the pid was reused");
    }

    #[test]
    fn ended_and_foreign_processes_are_not_found() {
        let (mut child, process) = sleeper();
        assert!(is_running(process));
        assert!(!is_running(ExternalProcess { started_at: process.started_at + 1, ..process }));
        child.0.kill().unwrap();
        let ended = || !is_running(process);
        assert!(sshr_proto::test_support::poll_until(Duration::from_secs(5), ended).is_some(), "not collected, but ended");
        child.0.wait().unwrap();
        assert_eq!(read(&record(process)), Ok(None));
        // launchd belongs to root.
        assert!(!ProcessInfo::of(1).is_some_and(|info| info.is_ours()));
    }

    #[test]
    fn terminal_and_pause_are_seen() {
        use std::os::unix::process::CommandExt;
        let mut command = Command::new("/bin/sleep");
        // SAFETY: setsid is async-signal-safe.
        unsafe { command.arg("60").pre_exec(|| if libc::setsid() < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }) };
        let child = KillOnDrop(command.spawn().unwrap());
        let info = || ProcessInfo::of(child.0.id()).unwrap();
        assert!(!info().has_terminal && !info().stopped);
        // SAFETY: signals the child started above.
        unsafe { libc::kill(child.0.id() as libc::pid_t, libc::SIGSTOP) };
        assert!(sshr_proto::test_support::poll_until(Duration::from_secs(5), || info().stopped).is_some());
    }

    #[test]
    fn only_the_confirmed_process_is_asked_to_exit() {
        let (mut child, process) = sleeper();
        ask_to_exit(ExternalProcess { started_at: process.started_at - 1, ..process }).unwrap();
        thread::sleep(Duration::from_millis(200));
        assert!(child.0.try_wait().unwrap().is_none());
        ask_to_exit(process).unwrap();
        assert!(!child.0.wait().unwrap().success());
        ask_to_exit(process).unwrap();
    }

    #[test]
    fn damaged_files_do_not_hide_the_others() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".claude/sessions");
        let registry = Registry::new(home.path());
        assert!(registry.read(&Leaders::default()).is_empty());
        fs::create_dir_all(&dir).unwrap();
        let (_child, process) = sleeper();
        fs::write(dir.join("7.json"), "{\"pid\": 7, ").unwrap();
        fs::write(dir.join("8.json"), "[]").unwrap();
        fs::write(dir.join(format!("{}.json", process.pid)), record(process).to_string()).unwrap();
        fs::write(dir.join("notes.json"), record(process).to_string()).unwrap();
        fs::write(dir.join("9.key"), "secret").unwrap();
        let found = registry.read(&Leaders::default());
        assert_eq!(found.iter().map(|r| r.process).collect::<Vec<_>>(), [process]);
    }

    #[test]
    fn processes_below_a_leader_belong_to_its_session() {
        let (_child, process) = sleeper();
        let leaders = Leaders::default();
        assert_eq!(leaders.owner(process.pid), None);
        // This test process started the sleeper.
        leaders.add(std::process::id() as libc::pid_t, 5);
        assert_eq!(leaders.owner(process.pid), Some(5));
        lock(&leaders.0).values_mut().for_each(|leader| leader.started_at -= 1);
        assert_eq!(leaders.owner(process.pid), None, "another process has the leader's pid now");
    }

    #[test]
    fn only_interactive_processes_may_be_taken_over() {
        let (_child, process) = sleeper();
        let listed = |changes: Value| {
            let mut record = record(process);
            record.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
            // The stand-in may run without a terminal.
            let r = Registration { has_terminal: true, ..read(&record).unwrap().unwrap() };
            let session = describe(&[r], |_| None, |_| None).remove(0);
            (session.source_label().to_string(), session.take_over_blocked.unwrap_or_default())
        };
        assert_eq!(listed(serde_json::json!({})), ("终端".into(), String::new()));
        assert_eq!(listed(serde_json::json!({"kind": null})), ("终端".into(), String::new()));

        let (label, reason) = listed(serde_json::json!({"kind": "bg", "jobId": "e3e5efa2"}));
        assert_eq!(label, "后台任务");
        assert!(reason.contains("由后台任务启动") && reason.contains("claude stop e3e5efa2 停掉"), "{reason}");
        for job in [Value::Null, "".into(), "x; rm -rf ~".into(), "-a".into()] {
            let (_, reason) = listed(serde_json::json!({"kind": "bg", "jobId": job}));
            assert!(reason.contains("claude stop 停掉"), "{reason}");
        }
        // Started in the background by a program that passes its name on.
        assert_eq!(listed(serde_json::json!({"kind": "bg", "entrypoint": "t3-code"})).0, "后台任务");

        let (label, reason) = listed(serde_json::json!({"kind": "robot"}));
        assert_eq!(label, "robot");
        assert!(reason.contains("由 robot 启动"), "{reason}");
        for kind in [Value::from(3), "".into(), "cli".into()] {
            let (label, reason) = listed(serde_json::json!({"kind": kind}));
            assert!(label != "终端" && !reason.is_empty(), "{label} {reason}");
        }
    }

    #[test]
    fn reasons_against_taking_over() {
        let process = ExternalProcess { pid: 10, started_at: 1 };
        let plain = Registration {
            process,
            session_id: ID.into(),
            cwd: "/tmp/项目".into(),
            name: None,
            app: "cli".into(),
            interactive: true,
            job: None,
            status: ExternalStatus::Idle,
            owner: None,
            has_terminal: true,
            stopped: false,
        };
        let blocked = |r: &Registration, active: Option<u64>| {
            describe(std::slice::from_ref(r), |_| active, |_| None)[0].take_over_blocked.clone().unwrap_or_default()
        };
        assert_eq!(blocked(&plain, None), "");
        assert!(blocked(&Registration { app: "t3-code".into(), ..plain.clone() }, None).contains("由 t3-code 启动"));
        assert!(blocked(&Registration { has_terminal: false, ..plain.clone() }, None).contains("没有终端"));
        assert!(blocked(&Registration { stopped: true, ..plain.clone() }, None).contains("暂停"));
        assert!(blocked(&plain, Some(4)).contains("会话 4"));

        let second = Registration { process: ExternalProcess { pid: 11, started_at: 1 }, ..plain.clone() };
        let own = Registration { owner: Some(1), ..second.clone() };
        let list = describe(&[plain.clone(), second, own], |_| None, |_| Some("第一个问题".into()));
        assert_eq!(list.len(), 2, "processes of this service are not listed");
        assert!(list.iter().all(|s| s.take_over_blocked.as_ref().unwrap().contains("2 个进程")));
        assert_eq!(list[0].title, "第一个问题");
        assert_eq!(describe(&[plain], |_| None, |_| None)[0].title, "项目");
    }
}
