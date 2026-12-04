//! `serve`: accept sessions on the per-user Unix socket, or run one over stdio.

use std::fs::{self, File, Permissions};
use std::io;
use std::os::fd::AsFd;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use sshr_proto::crossbeam_channel::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};

use crate::platform::Platform;
use crate::session::{run_session, Transport};

/// Overrides the socket path (tests, multiple instances).
pub const SOCKET_ENV: &str = "SSHR_SOCKET";

/// Upper bound on waiting for a replaced session to tear down.
const REPLACE_WAIT: Duration = Duration::from_secs(6);

/// Pause after a failed accept so a persistent error (e.g. fd exhaustion) does not spin.
const ACCEPT_ERROR_PAUSE: Duration = Duration::from_millis(100);

/// `$SSHR_SOCKET`, else `~/Library/Application Support/sshr/host.sock`.
pub fn socket_path() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os(SOCKET_ENV) {
        return Ok(PathBuf::from(path));
    }
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join("Library/Application Support/sshr/host.sock"))
}

/// Where the service records which build of the executable it runs:
/// `host.build` next to the socket.
pub fn build_stamp_path(socket: &Path) -> PathBuf {
    socket.with_extension("build")
}

/// Identifies one copy of an executable file. Replacing the app (a new
/// version, or a rebuild) gives the file a new inode or mtime, so a service
/// started from the old file no longer matches.
pub fn exe_fingerprint(exe: &Path) -> Result<String> {
    let meta = fs::metadata(exe).with_context(|| format!("stat {}", exe.display()))?;
    Ok(format!("{}:{}:{}:{}.{}", meta.dev(), meta.ino(), meta.len(), meta.mtime(), meta.mtime_nsec()))
}

/// Lets the app notice a service still running a replaced executable.
fn write_build_stamp(socket: &Path) -> Result<()> {
    let exe = std::env::current_exe().context("current executable")?;
    let exe = exe.canonicalize().with_context(|| format!("resolve {}", exe.display()))?;
    let stamp = build_stamp_path(socket);
    fs::write(&stamp, exe_fingerprint(&exe)?).with_context(|| format!("write {}", stamp.display()))
}

/// Prepares the socket directory, clears a stale socket and binds a new one (0600).
/// Fails if another server is already listening on `path`.
pub fn bind_socket(path: &Path) -> Result<UnixListener> {
    let dir = path.parent().context("socket path has no parent directory")?;
    prepare_socket_dir(dir)?;
    remove_stale_socket(path)?;
    let listener = UnixListener::bind(path).with_context(|| format!("bind {}", path.display()))?;
    fs::set_permissions(path, Permissions::from_mode(0o600)).context("chmod socket")?;
    Ok(listener)
}

/// Creates `dir` as 0700, or checks that an existing one is ours and private.
fn prepare_socket_dir(dir: &Path) -> Result<()> {
    match fs::metadata(dir) {
        Ok(meta) => {
            if !meta.is_dir() {
                bail!("{} is not a directory", dir.display());
            }
            let mode = meta.permissions().mode() & 0o777;
            if meta.uid() != own_uid() || mode & 0o077 != 0 {
                bail!(
                    "{} must be owned by uid {} and inaccessible to others (owner {}, mode {mode:o})",
                    dir.display(),
                    own_uid(),
                    meta.uid()
                );
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .with_context(|| format!("create {}", dir.display()))?;
            // The umask may have dropped bits, never added any; set it explicitly anyway.
            fs::set_permissions(dir, Permissions::from_mode(0o700)).with_context(|| format!("chmod {}", dir.display()))
        }
        Err(e) => Err(e).with_context(|| format!("stat {}", dir.display())),
    }
}

/// Removes a leftover socket file, but only if nothing is listening on it.
fn remove_stale_socket(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_socket() => {}
        Ok(_) => bail!("{} exists and is not a socket", path.display()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).context("stat socket path"),
    }
    match UnixStream::connect(path) {
        Ok(_) => bail!("another sshr-host serve is already running on {}", path.display()),
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
            tracing::info!(path = %path.display(), "removing stale socket");
            fs::remove_file(path).context("remove stale socket")
        }
        Err(e) => Err(e).with_context(|| format!("probe existing socket {}", path.display())),
    }
}

/// Effective uid of the process on the other end of a Unix socket.
pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    use std::os::fd::AsRawFd;
    let mut uid: libc::uid_t = 0;
    let mut gid: libc::gid_t = 0;
    // SAFETY: valid socket fd and out-pointers to live locals.
    let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(uid)
}

/// Accepts only peers running as `expected_uid`.
pub fn check_peer(stream: &UnixStream, expected_uid: u32) -> Result<()> {
    let uid = peer_uid(stream).context("getpeereid")?;
    if uid != expected_uid {
        bail!("peer uid {uid} does not match {expected_uid}");
    }
    Ok(())
}

pub fn own_uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

/// Serves sessions on `path` forever. A connection that completes the
/// handshake replaces the current session.
pub fn serve_socket(path: &Path, platform: Arc<dyn Platform>) -> Result<()> {
    let listener = bind_socket(path)?;
    if let Err(e) = write_build_stamp(path) {
        tracing::warn!(error = %e, "cannot record service build");
    }
    let uid = own_uid();
    tracing::info!(path = %path.display(), uid, "listening");
    let current: CurrentSession = Arc::default();
    for (id, conn) in (1u64..).zip(listener.incoming()) {
        let stream = match conn {
            Ok(stream) => stream,
            Err(e) => {
                tracing::warn!(error = %e, "accept failed");
                thread::sleep(ACCEPT_ERROR_PAUSE);
                continue;
            }
        };
        if let Err(e) = check_peer(&stream, uid) {
            tracing::warn!(error = %e, "rejected connection");
            continue;
        }
        if let Err(e) = spawn_socket_session(id, stream, platform.clone(), current.clone()) {
            tracing::warn!(id, error = %e, "cannot start session, connection dropped");
        }
    }
    Ok(())
}

/// Runs a single session over stdin/stdout.
pub fn serve_stdio(platform: Arc<dyn Platform>) -> Result<()> {
    // Raw fds instead of `Stdin`/`Stdout`: those add line buffering and locking
    // that only get in the way of the framed binary stream.
    let stdin = File::from(io::stdin().as_fd().try_clone_to_owned()?);
    let stdout = File::from(io::stdout().as_fd().try_clone_to_owned()?);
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

fn spawn_socket_session(id: u64, stream: UnixStream, platform: Arc<dyn Platform>, current: CurrentSession) -> Result<()> {
    let (stop_tx, stop_rx) = crossbeam_channel::bounded(1);
    let (done_tx, done_rx) = crossbeam_channel::bounded::<()>(0);
    let me = ActiveSession { id, stop: stop_tx, done: done_rx };
    let reader = stream.try_clone().context("clone socket")?;
    let socket = stream.try_clone().context("clone socket")?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_uid_matches_own_uid() {
        let (a, _b) = UnixStream::pair().unwrap();
        assert_eq!(peer_uid(&a).unwrap(), own_uid());
        check_peer(&a, own_uid()).unwrap();
        assert!(check_peer(&a, own_uid().wrapping_add(1)).is_err());
    }

    #[test]
    fn bind_sets_permissions_and_replaces_stale_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/host.sock");
        drop(bind_socket(&path).unwrap());
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
        // The listener is gone but the file remains: a stale socket.
        let listener = bind_socket(&path).unwrap();
        UnixStream::connect(&path).unwrap();
        drop(listener);
    }

    #[test]
    fn refuses_to_replace_non_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("host.sock");
        fs::write(&path, b"x").unwrap();
        assert!(bind_socket(&path).is_err());
    }

    #[test]
    fn shutdown_read_unblocks_reader() {
        use std::io::Read;
        let (a, _b) = UnixStream::pair().unwrap();
        let mut reader = a.try_clone().unwrap();
        let t = thread::spawn(move || reader.read(&mut [0u8; 8]).unwrap());
        thread::sleep(Duration::from_millis(50));
        a.shutdown(std::net::Shutdown::Read).unwrap();
        assert_eq!(t.join().unwrap(), 0);
    }

    #[test]
    fn refuses_to_remove_live_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private/host.sock");
        let _live = bind_socket(&path).unwrap();
        let err = bind_socket(&path).unwrap_err();
        assert!(format!("{err:#}").contains("already running"), "{err:#}");
        UnixStream::connect(&path).expect("live socket must survive");
    }

    #[test]
    fn refuses_shared_socket_dir() {
        let dir = tempfile::tempdir().unwrap();
        let shared = dir.path().join("shared");
        fs::create_dir(&shared).unwrap();
        fs::set_permissions(&shared, Permissions::from_mode(0o750)).unwrap();
        assert!(bind_socket(&shared.join("host.sock")).is_err());
        // An existing directory is never chmodded.
        assert_eq!(fs::metadata(&shared).unwrap().permissions().mode() & 0o777, 0o750);
    }
}
