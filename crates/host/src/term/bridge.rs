//! `term-bridge`: run by sshd; connects ssh's stdio to the session service.

use std::io;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use sshr_proto::local_ipc::{Endpoint, LocalStream};

use super::daemon;
use crate::bridge::{explain, forward};
use crate::install::sessiond;

/// How long to wait for the service to come up.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const RETRY_INTERVAL: Duration = Duration::from_millis(100);

/// Shown by the client, which prints the last line of stderr.
const NOT_RUNNING: &str = "sshr: 被控端的会话服务没有运行。请确认被控端已经登录桌面，并在 SSHRemote 主界面点“启用被控”。";

/// Forwards until either side closes. A service that is installed but not
/// running is started first.
pub fn run() -> Result<()> {
    let endpoint = daemon::endpoint()?;
    let socket = match LocalStream::connect(&endpoint) {
        Ok(socket) => socket,
        Err(e) => {
            tracing::info!(%endpoint, error = %e, "session service not reachable, starting it");
            // An overridden endpoint belongs to some other instance.
            if std::env::var_os(daemon::SOCKET_ENV).is_none() {
                if let Err(e) = sessiond::kickstart() {
                    tracing::warn!(error = format!("{e:#}"), "cannot start the session service");
                }
            }
            connect_within(&endpoint, CONNECT_TIMEOUT).map_err(|e| {
                tracing::warn!(%endpoint, error = %e, "session service did not come up");
                explain(NOT_RUNNING)
            })?
        }
    };
    forward(socket).map(drop)
}

fn connect_within(endpoint: &Endpoint, timeout: Duration) -> io::Result<LocalStream> {
    let deadline = Instant::now() + timeout;
    loop {
        match LocalStream::connect(endpoint) {
            Err(_) if Instant::now() < deadline => thread::sleep(RETRY_INTERVAL),
            result => return result,
        }
    }
}
