//! `bridge`: run by sshd; copies stdin to the host's local channel and the
//! channel to stdout without parsing anything.

use std::fs::File;
use std::io::{self, Read, Write};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use sshr_proto::crossbeam_channel;
use sshr_proto::local_ipc::LocalStream;
use sshr_proto::ShutdownWrite;

#[cfg(windows)]
use crate::server;
use crate::server::Channel;

/// After stdin closes, how long to wait for the host to finish sending.
///
/// Unix half-closes the socket, so the host sees EOF while its last replies
/// can still arrive. Named pipes cannot half-close; on Windows stdin ending
/// means the client is gone anyway, so the bridge closes the pipe and exits
/// right away, and the host sees EOF from that.
const DRAIN_GRACE: Duration = if cfg!(windows) { Duration::ZERO } else { Duration::from_secs(5) };

/// After a write to the host failed, how long to wait for the host side to
/// report how it ended.
const HOST_CLOSE_WAIT: Duration = Duration::from_secs(1);

enum Side {
    /// stdin → host finished.
    Upstream(io::Result<u64>),
    /// host → stdout finished.
    Downstream(io::Result<u64>),
}

/// How each direction ended; `None` if it was still running when the bridge stopped.
#[derive(Debug, Default)]
pub(crate) struct Ends {
    stdin: Option<io::Result<u64>>,
    host: Option<io::Result<u64>>,
}

impl Ends {
    fn log(&self) {
        for (side, end) in [("stdin", &self.stdin), ("host", &self.host)] {
            if let Some(res) = end {
                log_end(side, res);
            }
        }
    }
}

/// A failure already explained to the controller on stderr; the caller only
/// sets the exit status.
#[derive(Debug)]
pub struct Explained;

impl std::fmt::Display for Explained {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("explained on stderr")
    }
}

impl std::error::Error for Explained {}

/// Prints `hint` as stderr's last line; the error only sets the exit status.
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn explain(hint: &str) -> anyhow::Error {
    eprintln!("{hint}");
    anyhow::Error::new(Explained)
}

/// The channel to forward to: the system service's pipe when that service is
/// installed and `$SSHR_SOCKET` names no other, else this user's.
pub fn channel() -> Result<Channel> {
    #[cfg(windows)]
    {
        let overridden = std::env::var_os(server::SOCKET_ENV).is_some_and(|value| !value.is_empty());
        if !overridden && crate::windows::system_paths::system_service_installed() {
            tracing::info!("system service installed, using the system pipe");
            return Ok(Channel::system());
        }
    }
    Channel::user()
}

/// Forwards until the host side closes, or stdin closes and the host then finishes.
pub fn run_bridge(channel: &Channel) -> Result<()> {
    match channel {
        Channel::User(endpoint) => {
            let socket = LocalStream::connect(endpoint)
                .with_context(|| format!("connect {endpoint} (is `sshr-host serve` running?)"))?;
            forward(socket).map(drop)
        }
        #[cfg(windows)]
        Channel::System(endpoint) => system_pipe::run(endpoint),
    }
}

/// Copies between stdio and `socket` until either side is done.
pub(crate) fn forward(socket: LocalStream) -> Result<Ends> {
    let (stdin, stdout) = stdio_files()?;
    let (tx, rx) = crossbeam_channel::bounded(2);

    let mut sock_up = socket.try_clone()?;
    let up_tx = tx.clone();
    thread::spawn(move || {
        let res = pump(stdin, &mut sock_up);
        let _ = sock_up.shutdown_write();
        let _ = up_tx.send(Side::Upstream(res));
    });
    thread::spawn(move || {
        let _ = tx.send(Side::Downstream(pump(socket, stdout)));
    });

    let mut ends = Ends::default();
    match rx.recv().context("bridge threads vanished")? {
        Side::Downstream(res) => ends.host = Some(res),
        Side::Upstream(res) => {
            // A failed write means the host closed the pipe; its side ends
            // right away, and waiting for it tells how the host ended.
            let wait = if res.is_err() { DRAIN_GRACE.max(HOST_CLOSE_WAIT) } else { DRAIN_GRACE };
            ends.stdin = Some(res);
            if let Ok(Side::Downstream(res)) = rx.recv_timeout(wait) {
                ends.host = Some(res);
            }
        }
    }
    ends.log();
    Ok(ends)
}

/// stdin and stdout as plain files. `Stdin`/`Stdout` add line buffering and
/// locking that only get in the way of the framed binary stream.
pub fn stdio_files() -> io::Result<(File, File)> {
    #[cfg(unix)]
    {
        use std::os::fd::AsFd;
        Ok((File::from(io::stdin().as_fd().try_clone_to_owned()?), File::from(io::stdout().as_fd().try_clone_to_owned()?)))
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsHandle;
        Ok((
            File::from(io::stdin().as_handle().try_clone_to_owned()?),
            File::from(io::stdout().as_handle().try_clone_to_owned()?),
        ))
    }
}

fn pump<R: Read, W: Write>(mut from: R, mut to: W) -> io::Result<u64> {
    let n = io::copy(&mut from, &mut to)?;
    to.flush()?;
    Ok(n)
}

fn log_end(side: &str, res: &io::Result<u64>) {
    match res {
        Ok(bytes) => tracing::debug!(side, bytes, "stream ended"),
        Err(e) => tracing::debug!(side, error = %e, "stream failed"),
    }
}

/// Connecting to the system service's pipe, and what to tell the controller
/// when that fails. The bridge's stderr travels back over ssh, and the
/// controller shows its last line, so each hint is printed last.
#[cfg(any(windows, test))]
mod system_pipe {
    use std::io;
    use std::time::Duration;

    use crate::windows::system_paths::SERVICE_NAME;

    /// How long to keep trying while the pipe is missing or busy, e.g. while
    /// the service restarts its host.
    pub(super) const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
    pub(super) const RETRY_INTERVAL: Duration = Duration::from_millis(500);

    // Win32 error codes as `io::Error::raw_os_error` reports them, kept as
    // plain numbers so the hint logic is testable on every OS.
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_PIPE_BUSY: i32 = 231;

    fn admin_only() -> String {
        let account = std::env::var("USERNAME").unwrap_or_default();
        format!("sshr: 被控端只允许本机管理员账户连接，当前账户 {account} 不是管理员。")
    }

    /// Whether connecting may succeed later: the pipe does not exist yet or
    /// all its instances are busy.
    pub(super) fn should_retry(e: &io::Error) -> bool {
        matches!(e.raw_os_error(), Some(ERROR_FILE_NOT_FOUND | ERROR_PIPE_BUSY))
    }

    /// What to tell the controller when connecting failed with `e` after
    /// the retries; `None` when there is nothing more useful than `e` itself.
    pub(super) fn connect_hint(e: &io::Error) -> Option<String> {
        if should_retry(e) {
            let secs = CONNECT_TIMEOUT.as_secs();
            return Some(format!("sshr: 被控端服务没有运行（系统服务 {SERVICE_NAME} 已安装，但 {secs} 秒内没有连上）。"));
        }
        if e.raw_os_error() == Some(ERROR_ACCESS_DENIED) {
            return Some(admin_only());
        }
        if e.kind() == io::ErrorKind::PermissionDenied {
            return Some("sshr: 被控端管道的所有者不是 SYSTEM，可能有其他程序冒充被控端，已拒绝连接。".into());
        }
        None
    }

    /// What to tell the controller when the host closed the connection
    /// before replying. The host turns away clients that are not
    /// administrators; `is_admin` is this process's own answer to that check.
    pub(super) fn rejected_hint(is_admin: Option<bool>) -> String {
        match is_admin {
            Some(false) => admin_only(),
            Some(true) => "sshr: 被控端连上后立即断开了连接，可能正在重启，请稍后重试。".into(),
            None => "sshr: 被控端连上后立即断开了连接：被控端只允许本机管理员账户连接，当前账户可能不是管理员；也可能是被控端正在重启，请稍后重试。".into(),
        }
    }

    /// The host closed the connection without sending anything while the
    /// controller was still talking.
    pub(super) fn closed_without_reply(ends: &super::Ends) -> bool {
        let stdin_closed = matches!(ends.stdin, Some(Ok(_)));
        !stdin_closed && matches!(ends.host, Some(Ok(0)))
    }

    #[cfg(windows)]
    pub(super) use self::windows_only::run;

    #[cfg(windows)]
    mod windows_only {
        use std::io;
        use std::thread;
        use std::time::Instant;

        use anyhow::Result;
        use sshr_proto::local_ipc::{self, Endpoint, LocalStream};

        use super::{closed_without_reply, connect_hint, rejected_hint, should_retry, CONNECT_TIMEOUT, RETRY_INTERVAL};
        use crate::bridge::{explain, forward};

        /// Connects to the system pipe and forwards, explaining on stderr
        /// why the connection failed or was turned away.
        pub fn run(endpoint: &Endpoint) -> Result<()> {
            let socket = match connect(endpoint) {
                Ok(socket) => socket,
                Err(e) => {
                    tracing::warn!(%endpoint, error = %e, "cannot connect to the system pipe");
                    return Err(match connect_hint(&e) {
                        Some(hint) => explain(&hint),
                        None => anyhow::Error::new(e).context(format!("connect {endpoint}")),
                    });
                }
            };
            let ends = forward(socket)?;
            if closed_without_reply(&ends) {
                tracing::warn!(%endpoint, "host closed the connection before replying");
                let is_admin = local_ipc::is_administrator().ok();
                return Err(explain(&rejected_hint(is_admin)));
            }
            Ok(())
        }

        /// Retries every `RETRY_INTERVAL` for up to `CONNECT_TIMEOUT` while
        /// `should_retry`; a pipe with the wrong owner fails at once.
        fn connect(endpoint: &Endpoint) -> io::Result<LocalStream> {
            let deadline = Instant::now() + CONNECT_TIMEOUT;
            loop {
                match LocalStream::connect_system(endpoint) {
                    Err(e) if should_retry(&e) && Instant::now() + RETRY_INTERVAL < deadline => {
                        tracing::debug!(error = %e, "system pipe not ready, retrying");
                        thread::sleep(RETRY_INTERVAL);
                    }
                    result => return result,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::system_pipe::*;
    use super::Ends;

    fn os_error(code: i32) -> io::Error {
        io::Error::from_raw_os_error(code)
    }

    #[test]
    fn retries_only_while_the_pipe_is_missing_or_busy() {
        assert!(should_retry(&os_error(2)), "ERROR_FILE_NOT_FOUND");
        assert!(should_retry(&os_error(231)), "ERROR_PIPE_BUSY");
        assert!(!should_retry(&os_error(5)), "ERROR_ACCESS_DENIED");
        let wrong_owner = io::Error::new(io::ErrorKind::PermissionDenied, "owned by S-1-5-21-1, not by SYSTEM");
        assert!(!should_retry(&wrong_owner));
        assert!(RETRY_INTERVAL < CONNECT_TIMEOUT);
    }

    #[test]
    fn connect_hints_name_the_cause() {
        let timeout = connect_hint(&os_error(2)).unwrap();
        assert!(timeout.contains("SSHRemoteHost") && timeout.contains("15 秒"), "{timeout}");
        assert!(connect_hint(&os_error(5)).unwrap().contains("不是管理员"));
        let wrong_owner = io::Error::new(io::ErrorKind::PermissionDenied, "not by SYSTEM");
        assert!(connect_hint(&wrong_owner).unwrap().contains("冒充"));
        assert_eq!(connect_hint(&io::Error::other("something else")), None);
    }

    #[test]
    fn rejection_hint_follows_the_local_admin_check() {
        assert!(rejected_hint(Some(false)).contains("不是管理员"));
        assert!(rejected_hint(Some(true)).contains("重启"));
        let unknown = rejected_hint(None);
        assert!(unknown.contains("管理员") && unknown.contains("重启"), "{unknown}");
    }

    #[test]
    fn closed_without_reply_only_when_the_host_hung_up_first() {
        let ends = |stdin: Option<io::Result<u64>>, host: Option<io::Result<u64>>| Ends { stdin, host };
        assert!(closed_without_reply(&ends(None, Some(Ok(0)))));
        assert!(closed_without_reply(&ends(Some(Err(io::ErrorKind::BrokenPipe.into())), Some(Ok(0)))));
        assert!(!closed_without_reply(&ends(None, Some(Ok(42)))), "host replied");
        assert!(!closed_without_reply(&ends(Some(Ok(10)), Some(Ok(0)))), "controller hung up first");
        assert!(!closed_without_reply(&ends(Some(Err(io::ErrorKind::BrokenPipe.into())), None)));
    }
}
