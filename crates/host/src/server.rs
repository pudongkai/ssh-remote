//! `serve`: accept sessions on the per-user local channel (or, on Windows,
//! the system pipe), or run one over stdio.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use sshr_proto::crossbeam_channel::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use sshr_proto::local_ipc::{self, Endpoint, LocalListener, LocalStream};

use crate::platform::Platform;
use crate::session::{run_session, Transport};

/// Overrides the endpoint: a socket path on Unix, a pipe name on Windows
/// (tests, multiple instances).
pub const SOCKET_ENV: &str = "SSHR_SOCKET";

/// Upper bound on waiting for a replaced session to tear down.
const REPLACE_WAIT: Duration = Duration::from_secs(6);

/// Pause after a failed accept so a persistent error (e.g. fd exhaustion) does not spin.
const ACCEPT_ERROR_PAUSE: Duration = Duration::from_millis(100);

/// `$SSHR_SOCKET`, else the per-user default (`local_ipc::host_endpoint`).
pub fn endpoint() -> Result<Endpoint> {
    Endpoint::from_env_or(SOCKET_ENV, local_ipc::host_endpoint).context("host endpoint")
}

/// The local channel the host serves and `bridge` connects to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Channel {
    /// `endpoint()`; peers run as this user.
    User(Endpoint),
    /// The machine-wide pipe of the Windows system service; peers are
    /// administrators.
    #[cfg(windows)]
    System(Endpoint),
}

impl Channel {
    pub fn user() -> Result<Channel> {
        Ok(Channel::User(endpoint()?))
    }

    #[cfg(windows)]
    pub fn system() -> Channel {
        Channel::System(local_ipc::system_host_endpoint())
    }

    pub fn endpoint(&self) -> &Endpoint {
        match self {
            Channel::User(endpoint) => endpoint,
            #[cfg(windows)]
            Channel::System(endpoint) => endpoint,
        }
    }

    fn bind(&self) -> io::Result<LocalListener> {
        match self {
            Channel::User(endpoint) => LocalListener::bind(endpoint),
            #[cfg(windows)]
            Channel::System(endpoint) => LocalListener::bind_system(endpoint),
        }
    }
}

/// Where the service on `endpoint` records which build of the executable it
/// runs: `host.build` next to the socket.
#[cfg(unix)]
pub fn build_stamp_path(endpoint: &Endpoint) -> Result<PathBuf> {
    Ok(endpoint.path().with_extension("build"))
}

/// A pipe has no directory, so the stamp goes in the data directory. Only the
/// default endpoint has one; services on other pipes (tests) record nothing.
#[cfg(windows)]
pub fn build_stamp_path(endpoint: &Endpoint) -> Result<PathBuf> {
    if *endpoint != local_ipc::host_endpoint().context("host endpoint")? {
        anyhow::bail!("no build stamp for non-default endpoint {endpoint}");
    }
    Ok(sshr_proto::paths::data_dir().context("data directory")?.join("host.build"))
}

/// Identifies one copy of an executable file. Replacing the app (a new
/// version, or a rebuild) gives the file a new inode or mtime, so a service
/// started from the old file no longer matches.
#[cfg(unix)]
pub fn exe_fingerprint(exe: &Path) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata(exe).with_context(|| format!("stat {}", exe.display()))?;
    Ok(format!("{}:{}:{}:{}.{}", meta.dev(), meta.ino(), meta.len(), meta.mtime(), meta.mtime_nsec()))
}

/// Identifies one copy of an executable file by size and creation/write
/// times, which change when the file is replaced or rebuilt.
#[cfg(windows)]
pub fn exe_fingerprint(exe: &Path) -> Result<String> {
    use std::os::windows::fs::MetadataExt;
    let meta = fs::metadata(exe).with_context(|| format!("stat {}", exe.display()))?;
    Ok(format!("{}:{}:{}", meta.file_size(), meta.creation_time(), meta.last_write_time()))
}

/// Lets the app notice a service still running a replaced executable.
fn write_build_stamp(endpoint: &Endpoint) -> Result<()> {
    let exe = std::env::current_exe().context("current executable")?;
    let exe = exe.canonicalize().with_context(|| format!("resolve {}", exe.display()))?;
    let stamp = build_stamp_path(endpoint)?;
    if let Some(dir) = stamp.parent() {
        fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    fs::write(&stamp, exe_fingerprint(&exe)?).with_context(|| format!("write {}", stamp.display()))
}

/// Serves sessions on `channel` forever. A connection that completes the
/// handshake replaces the current session. Only the per-user channel records
/// a build stamp; the system service is compared by version instead.
pub fn serve_socket(channel: &Channel, platform: Arc<dyn Platform>) -> Result<()> {
    let endpoint = channel.endpoint();
    let mut listener = channel.bind().with_context(|| format!("listen on {endpoint}"))?;
    match channel {
        Channel::User(endpoint) => {
            if let Err(e) = write_build_stamp(endpoint) {
                tracing::warn!(error = %e, "cannot record service build");
            }
        }
        #[cfg(windows)]
        Channel::System(_) => {}
    }
    tracing::info!(%endpoint, "listening");
    let current: CurrentSession = Arc::default();
    let mut ids = 1u64..;
    loop {
        let stream = match listener.accept() {
            Ok(stream) => stream,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                tracing::warn!(error = %e, "rejected connection");
                continue;
            }
            Err(e) => {
                tracing::warn!(error = %e, "accept failed");
                thread::sleep(ACCEPT_ERROR_PAUSE);
                continue;
            }
        };
        let id = ids.next().expect("unbounded range");
        if let Err(e) = spawn_socket_session(id, stream, platform.clone(), current.clone()) {
            tracing::warn!(id, error = %e, "cannot start session, connection dropped");
        }
    }
}

/// Runs a single session over stdin/stdout.
pub fn serve_stdio(platform: Arc<dyn Platform>) -> Result<()> {
    let (stdin, stdout) = crate::bridge::stdio_files()?;
    let transport = Transport { reader: stdin, writer: stdout, socket: None };
    run_session(0, transport, platform.as_ref(), crossbeam_channel::never(), || {})?;
    Ok(())
}

/// The session that most recently completed its handshake.
type CurrentSession = Arc<Mutex<Option<ActiveSession>>>;

/// Control handle of a socket session.
struct ActiveSession {
    id: u64,
    stop: Sender<String>,
    /// Disconnects when the session thread finishes.
    done: Receiver<()>,
}

impl ActiveSession {
    /// Asks the session to say Bye and close, then waits for it to finish.
    fn replace(self, new_id: u64) {
        if let Err(TryRecvError::Disconnected) = self.done.try_recv() {
            return;
        }
        tracing::info!(old = self.id, new = new_id, "replacing session");
        let _ = self.stop.send("replaced by a new session".into());
        if let Err(RecvTimeoutError::Timeout) = self.done.recv_timeout(REPLACE_WAIT) {
            tracing::warn!(old = self.id, "replaced session did not finish in time");
        }
    }
}

fn spawn_socket_session(id: u64, stream: LocalStream, platform: Arc<dyn Platform>, current: CurrentSession) -> Result<()> {
    let (stop_tx, stop_rx) = crossbeam_channel::bounded(1);
    let (done_tx, done_rx) = crossbeam_channel::bounded::<()>(0);
    let me = ActiveSession { id, stop: stop_tx, done: done_rx };
    let reader = stream.try_clone().context("clone connection")?;
    let socket = stream.try_clone().context("clone connection")?;
    thread::Builder::new()
        .name(format!("session-{id}"))
        .spawn(move || {
            let _done = done_tx;
            // Only a client that got through the handshake displaces the current one,
            // so probes and stray connections cannot end an active session.
            let take_over = || {
                let previous = current.lock().unwrap_or_else(|e| e.into_inner()).replace(me);
                if let Some(prev) = previous {
                    prev.replace(id);
                }
            };
            let transport = Transport { reader, writer: stream, socket: Some(socket) };
            if let Err(e) = run_session(id, transport, platform.as_ref(), stop_rx, take_over) {
                tracing::warn!(id, error = %e, "session failed");
            }
        })
        .context("spawn session thread")?;
    Ok(())
}
