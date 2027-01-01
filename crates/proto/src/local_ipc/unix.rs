//! Unix sockets: the socket sits in a 0700 directory and is itself 0600, and
//! both ends compare the peer's effective uid with their own.

use std::fs::{self, Permissions};
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use super::{cancelled_error, wrong_user_error, Endpoint};
use crate::ShutdownWrite;

/// `host.sock` in the data directory (`~/Library/Application Support/sshr`).
pub fn host_endpoint() -> io::Result<Endpoint> {
    Ok(Endpoint::new(crate::paths::data_dir()?.join("host.sock")))
}

/// `term.sock` of the terminal session service, in the data directory.
pub fn term_endpoint() -> io::Result<Endpoint> {
    Ok(Endpoint::new(crate::paths::data_dir()?.join("term.sock")))
}

/// A connected socket whose peer runs as the same user.
#[derive(Debug)]
pub struct LocalStream(UnixStream);

impl LocalStream {
    /// Connects and checks that the listening process runs as this user.
    pub fn connect(endpoint: &Endpoint) -> io::Result<LocalStream> {
        let stream = UnixStream::connect(endpoint.path())?;
        check_peer(&stream, own_uid())?;
        Ok(LocalStream(stream))
    }

    pub fn try_clone(&self) -> io::Result<LocalStream> {
        self.0.try_clone().map(LocalStream)
    }

    /// Makes reads on every handle of this connection return EOF; writes
    /// still go through.
    pub fn shutdown_read(&self) -> io::Result<()> {
        self.0.shutdown(Shutdown::Read)
    }

    /// Closes both directions, so blocked reads and writes on any handle return.
    pub fn shutdown(&self) -> io::Result<()> {
        self.0.shutdown(Shutdown::Both)
    }
}

impl Read for LocalStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Write for LocalStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl ShutdownWrite for LocalStream {
    fn shutdown_write(&mut self) -> io::Result<()> {
        self.0.shutdown(Shutdown::Write)
    }
}

impl ShutdownWrite for UnixStream {
    fn shutdown_write(&mut self) -> io::Result<()> {
        self.shutdown(Shutdown::Write)
    }
}

/// Listening socket that accepts only connections from this user.
pub struct LocalListener {
    listener: UnixListener,
    endpoint: Endpoint,
    uid: u32,
    cancelled: Arc<AtomicBool>,
    /// Private directory created by `bind_private`, removed on drop.
    private_dir: Option<PathBuf>,
}

impl LocalListener {
    /// Prepares the socket directory, clears a stale socket and binds a new
    /// one (0600). Fails if another process is already listening there.
    pub fn bind(endpoint: &Endpoint) -> io::Result<LocalListener> {
        let path = endpoint.path();
        let dir = path.parent().ok_or_else(|| invalid(format!("{} has no parent directory", path.display())))?;
        prepare_socket_dir(dir)?;
        remove_stale_socket(path)?;
        let listener = UnixListener::bind(path).map_err(|e| context(e, format!("bind {}", path.display())))?;
        fs::set_permissions(path, Permissions::from_mode(0o600)).map_err(|e| context(e, "chmod socket".into()))?;
        Ok(LocalListener::new(listener, endpoint.clone(), None))
    }

    /// Binds a one-off socket `<tag>.sock` in a fresh 0700 directory under
    /// the temp dir; the directory goes away with the listener.
    pub fn bind_private(tag: &str) -> io::Result<LocalListener> {
        let dir = private_dir(tag)?;
        let endpoint = Endpoint::new(dir.join(format!("{tag}.sock")));
        match UnixListener::bind(endpoint.path()) {
            Ok(listener) => Ok(LocalListener::new(listener, endpoint, Some(dir))),
            Err(e) => {
                let _ = fs::remove_dir_all(&dir);
                Err(e)
            }
        }
    }

    fn new(listener: UnixListener, endpoint: Endpoint, private_dir: Option<PathBuf>) -> LocalListener {
        LocalListener { listener, endpoint, uid: own_uid(), cancelled: Arc::default(), private_dir }
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Waits for the next connection. A peer running as another user is
    /// dropped and reported as `PermissionDenied`; after `Canceller::cancel`
    /// the error kind is `local_ipc::CANCELLED`.
    pub fn accept(&mut self) -> io::Result<LocalStream> {
        let (stream, _) = self.listener.accept()?;
        if self.cancelled.load(Ordering::SeqCst) {
            return Err(cancelled_error());
        }
        check_peer(&stream, self.uid)?;
        Ok(LocalStream(stream))
    }

    /// Lets another thread end a blocked `accept`.
    pub fn canceller(&self) -> Canceller {
        Canceller { cancelled: self.cancelled.clone(), endpoint: self.endpoint.clone() }
    }
}

impl Drop for LocalListener {
    fn drop(&mut self) {
        if let Some(dir) = &self.private_dir {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

/// Ends `LocalListener::accept` from another thread.
#[derive(Clone)]
pub struct Canceller {
    cancelled: Arc<AtomicBool>,
    endpoint: Endpoint,
}

impl Canceller {
    /// Marks the listener cancelled and connects once so a blocked `accept`
    /// wakes up and sees the mark.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(self.endpoint.path());
    }
}

/// Creates `dir` as 0700, or checks that an existing one is ours and private.
fn prepare_socket_dir(dir: &Path) -> io::Result<()> {
    match fs::metadata(dir) {
        Ok(meta) => {
            if !meta.is_dir() {
                return Err(invalid(format!("{} is not a directory", dir.display())));
            }
            let mode = meta.permissions().mode() & 0o777;
            if meta.uid() != own_uid() || mode & 0o077 != 0 {
                return Err(wrong_user_error(format!(
                    "{} must be owned by uid {} and inaccessible to others (owner {}, mode {mode:o})",
                    dir.display(),
                    own_uid(),
                    meta.uid()
                )));
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .map_err(|e| context(e, format!("create {}", dir.display())))?;
            // The umask may have dropped bits, never added any; set it explicitly anyway.
            fs::set_permissions(dir, Permissions::from_mode(0o700)).map_err(|e| context(e, format!("chmod {}", dir.display())))
        }
        Err(e) => Err(context(e, format!("stat {}", dir.display()))),
    }
}

/// Removes a leftover socket file, but only if nothing is listening on it.
fn remove_stale_socket(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_socket() => {}
        Ok(_) => return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{} exists and is not a socket", path.display()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(context(e, "stat socket path".into())),
    }
    match UnixStream::connect(path) {
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            format!("another sshr-host serve is already running on {}", path.display()),
        )),
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
            tracing::info!(path = %path.display(), "removing stale socket");
            fs::remove_file(path).map_err(|e| context(e, "remove stale socket".into()))
        }
        Err(e) => Err(context(e, format!("probe existing socket {}", path.display()))),
    }
}

/// A new directory only this user can enter, under the per-user temp dir.
/// The counter keeps names unique within the process: the clock alone can
/// repeat when several listeners start at the same moment.
fn private_dir(tag: &str) -> io::Result<PathBuf> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    let dir = std::env::temp_dir().join(format!("sshr-{tag}-{}-{seq}-{nanos}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    Ok(dir)
}

/// Effective uid of the process on the other end of a Unix socket.
fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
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
fn check_peer(stream: &UnixStream, expected_uid: u32) -> io::Result<()> {
    let uid = peer_uid(stream).map_err(|e| context(e, "getpeereid".into()))?;
    if uid != expected_uid {
        return Err(wrong_user_error(format!("peer uid {uid} does not match {expected_uid}")));
    }
    Ok(())
}

fn own_uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

/// Prefixes the error message with what was being done, keeping the kind.
fn context(e: io::Error, what: String) -> io::Error {
    io::Error::new(e.kind(), format!("{what}: {e}"))
}

#[cfg(test)]
mod tests {
    use std::thread;
    use std::time::Duration;

    use super::*;

    fn endpoint(path: PathBuf) -> Endpoint {
        Endpoint::new(path)
    }

    #[test]
    fn peer_uid_matches_own_uid() {
        let (a, _b) = UnixStream::pair().unwrap();
        assert_eq!(peer_uid(&a).unwrap(), own_uid());
        check_peer(&a, own_uid()).unwrap();
        let err = check_peer(&a, own_uid().wrapping_add(1)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn bind_sets_permissions_and_replaces_stale_socket() {
        let dir = tempfile::tempdir().unwrap();
        let ep = endpoint(dir.path().join("sub/host.sock"));
        drop(LocalListener::bind(&ep).unwrap());
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(ep.path()), 0o600);
        assert_eq!(mode(ep.path().parent().unwrap()), 0o700);
        // The listener is gone but the file remains: a stale socket. Programs
        // that other tests are starting may hold the old one for a moment.
        let mut attempts = 0;
        let _listener = loop {
            match LocalListener::bind(&ep) {
                Err(e) if e.kind() == io::ErrorKind::AddrInUse && attempts < 100 => attempts += 1,
                result => break result.unwrap(),
            }
            thread::sleep(Duration::from_millis(20));
        };
        LocalStream::connect(&ep).unwrap();
    }

    #[test]
    fn refuses_to_replace_non_socket() {
        let dir = tempfile::tempdir().unwrap();
        let ep = endpoint(dir.path().join("host.sock"));
        fs::write(ep.path(), b"x").unwrap();
        assert!(LocalListener::bind(&ep).is_err());
    }

    #[test]
    fn shutdown_read_unblocks_reader() {
        let (a, _b) = UnixStream::pair().unwrap();
        let a = LocalStream(a);
        let mut reader = a.try_clone().unwrap();
        let t = thread::spawn(move || reader.read(&mut [0u8; 8]).unwrap());
        thread::sleep(Duration::from_millis(50));
        a.shutdown_read().unwrap();
        assert_eq!(t.join().unwrap(), 0);
    }

    #[test]
    fn refuses_to_remove_live_socket() {
        let dir = tempfile::tempdir().unwrap();
        let ep = endpoint(dir.path().join("private/host.sock"));
        let _live = LocalListener::bind(&ep).unwrap();
        let err = LocalListener::bind(&ep).err().unwrap();
        assert!(err.to_string().contains("already running"), "{err}");
        LocalStream::connect(&ep).expect("live socket must survive");
    }

    #[test]
    fn refuses_shared_socket_dir() {
        let dir = tempfile::tempdir().unwrap();
        let shared = dir.path().join("shared");
        fs::create_dir(&shared).unwrap();
        fs::set_permissions(&shared, Permissions::from_mode(0o750)).unwrap();
        assert!(LocalListener::bind(&endpoint(shared.join("host.sock"))).is_err());
        // An existing directory is never chmodded.
        assert_eq!(fs::metadata(&shared).unwrap().permissions().mode() & 0o777, 0o750);
    }

    #[test]
    fn accepted_stream_carries_data_both_ways() {
        let dir = tempfile::tempdir().unwrap();
        let ep = endpoint(dir.path().join("s/host.sock"));
        let mut listener = LocalListener::bind(&ep).unwrap();
        let client = thread::spawn({
            let ep = ep.clone();
            move || {
                let mut s = LocalStream::connect(&ep).unwrap();
                s.write_all(b"ping").unwrap();
                s.shutdown_write().unwrap();
                let mut reply = String::new();
                s.read_to_string(&mut reply).unwrap();
                reply
            }
        });
        let mut server = listener.accept().unwrap();
        let mut got = String::new();
        server.read_to_string(&mut got).unwrap();
        assert_eq!(got, "ping");
        server.write_all(b"pong").unwrap();
        drop(server);
        assert_eq!(client.join().unwrap(), "pong");
    }

    #[test]
    fn private_listener_is_private_and_cleaned_up() {
        let listener = LocalListener::bind_private("test").unwrap();
        let dir = listener.endpoint().path().parent().unwrap().to_path_buf();
        assert_eq!(fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        drop(listener);
        assert!(!dir.exists());
    }

    #[test]
    fn cancel_unblocks_accept() {
        let mut listener = LocalListener::bind_private("cancel").unwrap();
        let canceller = listener.canceller();
        let t = thread::spawn(move || listener.accept().map(|_| ()));
        thread::sleep(Duration::from_millis(50));
        canceller.cancel();
        assert_eq!(t.join().unwrap().unwrap_err().kind(), crate::local_ipc::CANCELLED);
    }
}
