//! Named pipes. The pipe's DACL lists only the current user's SID, and both
//! ends compare the SID of the process on the other end with their own.
//!
//! Handles are opened for overlapped I/O: on a synchronous handle Windows
//! runs I/O on one file object one call at a time, so a thread blocked in
//! `read` would hold up every `write` from another thread. Each operation
//! here starts an overlapped request and waits for its own event, which
//! keeps the blocking `Read`/`Write` interface while reads and writes run
//! side by side.

use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    GetLastError, LocalFree, ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA,
    ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, ERROR_SEM_TIMEOUT,
    GENERIC_READ, GENERIC_WRITE, HANDLE, HLOCAL, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
use windows::Win32::Security::{
    EqualSid, GetTokenInformation, RevertToSelf, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
    FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
    GetNamedPipeServerProcessId, ImpersonateNamedPipeClient, WaitNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentThread, OpenProcess, OpenProcessToken, OpenThreadToken, SetEvent,
    WaitForMultipleObjects,
    WaitForSingleObject, INFINITE, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use super::{cancelled_error, pipe_name_for, private_pipe_name, wrong_user_error, Endpoint};
use crate::win_str::to_wide;
use crate::ShutdownWrite;

/// Kernel buffer size per direction of one pipe instance.
const PIPE_BUFFER: u32 = 64 * 1024;

/// How long `connect` keeps retrying while every instance is busy.
const BUSY_WAIT: Duration = Duration::from_secs(2);

/// `\\.\pipe\sshr-host-<SID>`.
pub fn host_endpoint() -> io::Result<Endpoint> {
    Ok(Endpoint::new(pipe_name_for(&current_user_sid()?, "host")))
}

/// Whether a server is listening on `endpoint`, without connecting: a
/// probe connection would start a session on the server. An existing pipe
/// whose instances are all busy still counts.
pub fn endpoint_exists(endpoint: &Endpoint) -> bool {
    let name = to_wide(endpoint.as_os_str());
    // SAFETY: `name` is NUL-terminated and outlives the call.
    if unsafe { WaitNamedPipeW(PCWSTR(name.as_ptr()), 1) }.as_bool() {
        return true;
    }
    // SAFETY: reads this thread's last error, set by the call above.
    let error = unsafe { GetLastError() };
    error == ERROR_SEM_TIMEOUT
}

/// String form (`S-1-5-21-...`) of the current user's SID, for names that
/// must differ between users of one machine.
pub fn current_user_sid() -> io::Result<String> {
    TokenUserInfo::current()?.sid_string()
}

// ---------------------------------------------------------------------------
// Streams

/// State shared by all clones of one connection.
#[derive(Debug)]
struct Shared {
    pipe: OwnedHandle,
    /// Manual-reset events: once set, pending and future reads (writes) end.
    read_stop: OwnedHandle,
    write_stop: OwnedHandle,
}

/// A connected pipe whose peer runs as the same user.
#[derive(Debug)]
pub struct LocalStream {
    shared: Arc<Shared>,
    /// Per-handle completion events, so a read on this handle and a write on
    /// a clone never share one.
    read_event: OwnedHandle,
    write_event: OwnedHandle,
}

impl LocalStream {
    fn new(pipe: OwnedHandle) -> io::Result<LocalStream> {
        let shared = Shared { pipe, read_stop: new_event()?, write_stop: new_event()? };
        LocalStream::with_shared(Arc::new(shared))
    }

    fn with_shared(shared: Arc<Shared>) -> io::Result<LocalStream> {
        Ok(LocalStream { shared, read_event: new_event()?, write_event: new_event()? })
    }

    /// Opens the pipe and checks that the serving process runs as this user.
    /// Waits up to two seconds while all instances are busy.
    pub fn connect(endpoint: &Endpoint) -> io::Result<LocalStream> {
        let name = to_wide(endpoint.as_os_str());
        let deadline = Instant::now() + BUSY_WAIT;
        let pipe = loop {
            match open_pipe(&name) {
                Ok(pipe) => break pipe,
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) && Instant::now() < deadline => {
                    // SAFETY: `name` is NUL-terminated and outlives the call.
                    let _ = unsafe { WaitNamedPipeW(PCWSTR(name.as_ptr()), BUSY_WAIT.as_millis() as u32) };
                }
                Err(e) => return Err(e),
            }
        };
        let mut pid = 0;
        // SAFETY: valid pipe handle and out-pointer.
        unsafe { GetNamedPipeServerProcessId(raw(&pipe), &mut pid) }.map_err(io_error)?;
        check_peer_pid(pid, "server")?;
        LocalStream::new(pipe)
    }

    /// Another handle to the same connection with its own events.
    pub fn try_clone(&self) -> io::Result<LocalStream> {
        LocalStream::with_shared(self.shared.clone())
    }

    /// Ends pending and future reads on every handle with EOF; writes still
    /// go through.
    pub fn shutdown_read(&self) -> io::Result<()> {
        set_event(&self.shared.read_stop)
    }

    /// Ends pending and future reads and writes on every handle. The pipe
    /// closes once the last handle is dropped; the peer can still read what
    /// was written before that, then gets EOF.
    pub fn shutdown(&self) -> io::Result<()> {
        set_event(&self.shared.read_stop)?;
        set_event(&self.shared.write_stop)
    }

    /// Runs one overlapped request and waits for it, or for `stop`, in which
    /// case the request is cancelled. Returns the bytes transferred.
    fn overlapped(
        &self,
        event: &OwnedHandle,
        stop: &OwnedHandle,
        start: impl FnOnce(HANDLE, *mut OVERLAPPED) -> windows::core::Result<()>,
    ) -> io::Result<u32> {
        let pipe = raw(&self.shared.pipe);
        if is_set(stop) {
            return Err(stopped_error());
        }
        let mut ov = OVERLAPPED { hEvent: raw(event), ..Default::default() };
        match start(pipe, &mut ov) {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {}
            Err(e) => return Err(io_error(e)),
        }
        // SAFETY: both handles are live events.
        let woke = unsafe { WaitForMultipleObjects(&[raw(event), raw(stop)], false, INFINITE) };
        if woke.0 == WAIT_OBJECT_0.0 + 1 {
            // SAFETY: `ov` belongs to the request started above on `pipe`.
            let _ = unsafe { CancelIoEx(pipe, Some(&ov)) };
        }
        let mut done = 0;
        // Waiting here keeps `ov` and the buffer alive until the kernel is done with them.
        // SAFETY: `ov` was used to start a request on `pipe`.
        unsafe { GetOverlappedResult(pipe, &ov, &mut done, true) }.map_err(io_error)?;
        Ok(done)
    }
}

impl Read for LocalStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let len = buf.len().min(u32::MAX as usize);
        let result = self.overlapped(&self.read_event, &self.shared.read_stop, |pipe, ov| {
            // SAFETY: `buf` stays borrowed until `overlapped` has waited for completion.
            unsafe { ReadFile(pipe, Some(&mut buf[..len]), None, Some(ov)) }
        });
        match result {
            Ok(n) => Ok(n as usize),
            Err(e) if is_end_of_stream(&e) => Ok(0),
            Err(e) => Err(e),
        }
    }
}

impl Write for LocalStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let len = buf.len().min(u32::MAX as usize);
        let n = self.overlapped(&self.write_event, &self.shared.write_stop, |pipe, ov| {
            // SAFETY: `buf` stays borrowed until `overlapped` has waited for completion.
            unsafe { WriteFile(pipe, Some(&buf[..len]), None, Some(ov)) }
        })?;
        Ok(n as usize)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Pipes have no half-close. Ending a connection is left to `shutdown` and
/// dropping the handles, after the writer has written everything.
impl ShutdownWrite for LocalStream {}

/// Read errors that just mean the connection is over.
fn is_end_of_stream(e: &io::Error) -> bool {
    let ended = [ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED, ERROR_OPERATION_ABORTED, ERROR_NO_DATA];
    e.kind() == io::ErrorKind::BrokenPipe || ended.iter().any(|code| e.raw_os_error() == Some(code.0 as i32))
}

fn stopped_error() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "connection shut down")
}

fn open_pipe(name: &[u16]) -> io::Result<OwnedHandle> {
    // Identification level only: the server may learn who we are but cannot
    // act as us.
    let flags = FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION;
    // SAFETY: `name` is NUL-terminated and outlives the call.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(name.as_ptr()),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            flags,
            None,
        )
    }
    .map_err(io_error)?;
    Ok(owned(handle))
}

// ---------------------------------------------------------------------------
// Listener

/// Pipe server that accepts only connections from this user. One instance is
/// always waiting; `accept` creates the next before handing out the current.
pub struct LocalListener {
    endpoint: Endpoint,
    name: Vec<u16>,
    security: PipeSecurity,
    waiting: OwnedHandle,
    /// Manual-reset event set by `Canceller::cancel`.
    cancel: Arc<OwnedHandle>,
}

impl LocalListener {
    /// Creates the first instance of the pipe. Fails if the name exists,
    /// which for the host pipe means another `serve` is already running.
    pub fn bind(endpoint: &Endpoint) -> io::Result<LocalListener> {
        let user = TokenUserInfo::current()?;
        let security = PipeSecurity::only(&user.sid_string()?)?;
        let name = to_wide(endpoint.as_os_str());
        let waiting = create_instance(&name, &security, true).map_err(|e| {
            if e.raw_os_error() == Some(ERROR_ACCESS_DENIED.0 as i32) {
                io::Error::new(
                    io::ErrorKind::AddrInUse,
                    format!("another sshr-host serve is already running on {endpoint} (or the pipe name is taken)"),
                )
            } else {
                e
            }
        })?;
        Ok(LocalListener { endpoint: endpoint.clone(), name, security, waiting, cancel: Arc::new(new_event()?) })
    }

    /// A one-off pipe with a random name, e.g. for askpass.
    pub fn bind_private(tag: &str) -> io::Result<LocalListener> {
        let sid = TokenUserInfo::current()?.sid_string()?;
        let name = private_pipe_name(tag, &sid, std::process::id(), &random_nonce()?);
        LocalListener::bind(&Endpoint::new(name))
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Waits for the next connection. A peer running as another user is
    /// dropped and reported as `PermissionDenied`; after `Canceller::cancel`
    /// the error kind is `local_ipc::CANCELLED`.
    pub fn accept(&mut self) -> io::Result<LocalStream> {
        self.wait_for_client()?;
        let next = match create_instance(&self.name, &self.security, false) {
            Ok(next) => next,
            Err(e) => {
                // Keep the current instance for the next attempt.
                // SAFETY: valid pipe handle.
                let _ = unsafe { DisconnectNamedPipe(raw(&self.waiting)) };
                return Err(e);
            }
        };
        let pipe = std::mem::replace(&mut self.waiting, next);
        let mut pid = 0;
        // SAFETY: valid pipe handle and out-pointer.
        unsafe { GetNamedPipeClientProcessId(raw(&pipe), &mut pid) }.map_err(io_error)?;
        check_pipe_client(raw(&pipe), pid)?;
        LocalStream::new(pipe)
    }

    fn wait_for_client(&self) -> io::Result<()> {
        if is_set(&self.cancel) {
            return Err(cancelled_error());
        }
        let pipe = raw(&self.waiting);
        let event = new_event()?;
        let mut ov = OVERLAPPED { hEvent: raw(&event), ..Default::default() };
        // SAFETY: `ov` and `event` live until the request completes below.
        match unsafe { ConnectNamedPipe(pipe, Some(&mut ov)) } {
            Ok(()) => return Ok(()),
            Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => return Ok(()),
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {}
            Err(e) => return Err(io_error(e)),
        }
        // SAFETY: both handles are live events.
        let woke = unsafe { WaitForMultipleObjects(&[raw(&event), raw(&self.cancel)], false, INFINITE) };
        let cancelled = woke.0 == WAIT_OBJECT_0.0 + 1;
        if cancelled {
            // SAFETY: `ov` belongs to the request started above on `pipe`.
            let _ = unsafe { CancelIoEx(pipe, Some(&ov)) };
        }
        let mut unused = 0;
        // SAFETY: `ov` was used to start a request on `pipe`.
        let result = unsafe { GetOverlappedResult(pipe, &ov, &mut unused, true) };
        match result {
            // A client may have connected just before the cancel landed; still cancelled.
            _ if cancelled => Err(cancelled_error()),
            Ok(()) => Ok(()),
            Err(e) => Err(io_error(e)),
        }
    }

    /// Lets another thread end a blocked `accept`.
    pub fn canceller(&self) -> Canceller {
        Canceller { cancel: self.cancel.clone() }
    }
}

/// Ends `LocalListener::accept` from another thread.
#[derive(Clone)]
pub struct Canceller {
    cancel: Arc<OwnedHandle>,
}

impl Canceller {
    pub fn cancel(&self) {
        let _ = set_event(&self.cancel);
    }
}

fn create_instance(name: &[u16], security: &PipeSecurity, first: bool) -> io::Result<OwnedHandle> {
    let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
    if first {
        // Fails if any process already created this name, so nobody can
        // squat on the pipe and pose as the server.
        open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    let pipe_mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
    let attributes = security.attributes();
    // SAFETY: `name` is NUL-terminated; `attributes` points into `security`, alive for the call.
    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(open_mode.0),
            pipe_mode,
            PIPE_UNLIMITED_INSTANCES,
            PIPE_BUFFER,
            PIPE_BUFFER,
            0,
            Some(&attributes),
        )
    };
    if handle.is_invalid() {
        return Err(io::Error::last_os_error());
    }
    Ok(owned(handle))
}

/// Security descriptor `D:P(A;;GA;;;<sid>)`: a protected DACL granting the
/// given SID full access and nobody else anything, administrators and
/// SYSTEM included.
struct PipeSecurity(PSECURITY_DESCRIPTOR);

// SAFETY: the descriptor is immutable after creation and freed only on drop.
unsafe impl Send for PipeSecurity {}

impl PipeSecurity {
    fn only(sid: &str) -> io::Result<PipeSecurity> {
        let sddl = to_wide(format!("D:P(A;;GA;;;{sid})"));
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `sddl` is NUL-terminated; `sd` receives a LocalAlloc'd descriptor.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(sddl.as_ptr()), SDDL_REVISION_1, &mut sd, None)
        }
        .map_err(io_error)?;
        Ok(PipeSecurity(sd))
    }

    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0 .0,
            bInheritHandle: false.into(),
        }
    }
}

impl Drop for PipeSecurity {
    fn drop(&mut self) {
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe { LocalFree(Some(HLOCAL(self.0 .0))) };
    }
}

// ---------------------------------------------------------------------------
// Users

/// The `TOKEN_USER` of a process: its user SID.
struct TokenUserInfo(Vec<u64>);

impl TokenUserInfo {
    fn current() -> io::Result<TokenUserInfo> {
        // SAFETY: the pseudo handle of the current process needs no closing.
        TokenUserInfo::of_process(unsafe { GetCurrentProcess() })
    }

    fn of_pid(pid: u32) -> io::Result<TokenUserInfo> {
        // SAFETY: plain call; the handle is owned right away.
        let process = owned(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.map_err(io_error)?);
        TokenUserInfo::of_process(raw(&process))
    }

    fn of_process(process: HANDLE) -> io::Result<TokenUserInfo> {
        let mut token = HANDLE::default();
        // SAFETY: valid process handle and out-pointer.
        unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.map_err(io_error)?;
        TokenUserInfo::of_token(&owned(token))
    }

    /// The client of a connected server pipe, read from the identification
    /// token the pipe hands out rather than from the client's process: an
    /// elevated client (an administrator logged in over ssh) has a process a
    /// non-elevated service may not open.
    fn of_pipe_client(pipe: HANDLE) -> io::Result<TokenUserInfo> {
        // SAFETY: valid, connected server pipe handle.
        unsafe { ImpersonateNamedPipeClient(pipe) }.map_err(io_error)?;
        let mut token = HANDLE::default();
        // SAFETY: pseudo handle of this thread and a valid out-pointer.
        let opened = unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut token) };
        // SAFETY: plain call. A thread left acting as the client must not go on.
        unsafe { RevertToSelf() }.expect("RevertToSelf");
        opened.map_err(io_error)?;
        TokenUserInfo::of_token(&owned(token))
    }

    fn of_token(token: &OwnedHandle) -> io::Result<TokenUserInfo> {
        let mut len = 0;
        // SAFETY: size query with no buffer; it fails with ERROR_INSUFFICIENT_BUFFER and sets `len`.
        let _ = unsafe { GetTokenInformation(raw(token), TokenUser, None, 0, &mut len) };
        // u64 elements keep the buffer aligned for TOKEN_USER.
        let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
        // SAFETY: `buf` holds at least `len` bytes.
        unsafe { GetTokenInformation(raw(token), TokenUser, Some(buf.as_mut_ptr().cast()), len, &mut len) }
            .map_err(io_error)?;
        Ok(TokenUserInfo(buf))
    }

    fn sid(&self) -> windows::Win32::Security::PSID {
        // SAFETY: the buffer was filled by GetTokenInformation(TokenUser) and is aligned.
        unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    fn sid_string(&self) -> io::Result<String> {
        let mut text = windows::core::PWSTR::null();
        // SAFETY: valid SID; `text` receives a LocalAlloc'd string freed below.
        unsafe { ConvertSidToStringSidW(self.sid(), &mut text) }.map_err(io_error)?;
        // SAFETY: NUL-terminated string from the call above.
        let result = unsafe { text.to_string() };
        // SAFETY: allocated by ConvertSidToStringSidW.
        unsafe { LocalFree(Some(HLOCAL(text.0.cast()))) };
        result.map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    fn same_user(&self, other: &TokenUserInfo) -> bool {
        // SAFETY: both SIDs are valid for the lifetime of their buffers.
        unsafe { EqualSid(self.sid(), other.sid()) }.is_ok()
    }
}

/// Fails unless the client on `pipe` (process `pid`, for the message) runs as the current user.
fn check_pipe_client(pipe: HANDLE, pid: u32) -> io::Result<()> {
    let peer = TokenUserInfo::of_pipe_client(pipe)
        .map_err(|e| wrong_user_error(format!("cannot identify client pid {pid}: {e}")))?;
    check_same_user(&peer, &format!("client pid {pid}"))
}

/// Fails unless process `pid` runs as the current user.
fn check_peer_pid(pid: u32, role: &str) -> io::Result<()> {
    let peer = TokenUserInfo::of_pid(pid).map_err(|e| wrong_user_error(format!("cannot identify {role} pid {pid}: {e}")))?;
    check_same_user(&peer, &format!("{role} pid {pid}"))
}

fn check_same_user(peer: &TokenUserInfo, who: &str) -> io::Result<()> {
    if !TokenUserInfo::current()?.same_user(peer) {
        let sid = peer.sid_string().unwrap_or_else(|_| "?".into());
        return Err(wrong_user_error(format!("{who} runs as {sid}, not as this user")));
    }
    Ok(())
}

fn random_nonce() -> io::Result<[u8; 16]> {
    let mut nonce = [0u8; 16];
    // SAFETY: valid output buffer.
    unsafe { BCryptGenRandom(None, &mut nonce, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.ok().map_err(io_error)?;
    Ok(nonce)
}

// ---------------------------------------------------------------------------
// Small helpers

fn new_event() -> io::Result<OwnedHandle> {
    // SAFETY: unnamed manual-reset event, initially unset.
    let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map_err(io_error)?;
    Ok(owned(event))
}

fn set_event(event: &OwnedHandle) -> io::Result<()> {
    // SAFETY: valid event handle.
    unsafe { SetEvent(raw(event)) }.map_err(io_error)
}

fn is_set(event: &OwnedHandle) -> bool {
    // SAFETY: valid event handle; a zero timeout only polls.
    let state = unsafe { WaitForSingleObject(raw(event), 0) };
    state == WAIT_OBJECT_0
}

fn raw(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

fn owned(handle: HANDLE) -> OwnedHandle {
    // SAFETY: callers pass a freshly created handle that nothing else owns.
    unsafe { OwnedHandle::from_raw_handle(handle.0) }
}

/// Converts an HRESULT that wraps a Win32 error back into that error, so
/// `io::Error::kind` and `raw_os_error` work as for std's own calls.
fn io_error(e: windows::core::Error) -> io::Error {
    let code = e.code().0 as u32;
    if code & 0xFFFF_0000 == 0x8007_0000 {
        io::Error::from_raw_os_error((code & 0xFFFF) as i32)
    } else {
        io::Error::other(e)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread;

    use super::*;
    use crate::local_ipc::CANCELLED;

    fn test_endpoint(tag: &str) -> Endpoint {
        let sid = TokenUserInfo::current().unwrap().sid_string().unwrap();
        Endpoint::new(private_pipe_name(tag, &sid, std::process::id(), &random_nonce().unwrap()))
    }

    /// A listener and a connected (server, client) pair.
    fn pair(tag: &str) -> (LocalListener, LocalStream, LocalStream) {
        let ep = test_endpoint(tag);
        let mut listener = LocalListener::bind(&ep).unwrap();
        let client = thread::spawn(move || LocalStream::connect(&ep).unwrap());
        let server = listener.accept().unwrap();
        (listener, server, client.join().unwrap())
    }

    #[test]
    fn sid_string_looks_like_a_sid() {
        let sid = TokenUserInfo::current().unwrap().sid_string().unwrap();
        assert!(sid.starts_with("S-1-"), "{sid}");
    }

    #[test]
    fn data_flows_both_ways() {
        let (_listener, mut server, mut client) = pair("flow");
        client.write_all(b"ping").unwrap();
        let mut buf = [0u8; 4];
        server.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ping");
        server.write_all(b"pong").unwrap();
        client.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"pong");
    }

    #[test]
    fn write_proceeds_while_another_thread_is_blocked_reading() {
        let (_listener, server, mut client) = pair("concurrent");
        let mut reader = server.try_clone().unwrap();
        let (tx, rx) = mpsc::channel();
        let t = thread::spawn(move || {
            let mut buf = [0u8; 5];
            reader.read_exact(&mut buf).unwrap();
            tx.send(buf).unwrap();
        });
        thread::sleep(Duration::from_millis(100));
        // The reader is blocked; a write on another handle must not wait for it.
        let mut writer = server;
        let payload = vec![7u8; 1024 * 1024];
        let echo = thread::spawn(move || {
            let mut got = vec![0u8; 1024 * 1024];
            client.read_exact(&mut got).unwrap();
            client.write_all(b"hello").unwrap();
            got
        });
        writer.write_all(&payload).unwrap();
        assert_eq!(echo.join().unwrap(), payload);
        assert_eq!(&rx.recv_timeout(Duration::from_secs(5)).unwrap(), b"hello");
        t.join().unwrap();
    }

    #[test]
    fn shutdown_unblocks_reader_with_eof() {
        let (_listener, server, _client) = pair("shutdown");
        let mut reader = server.try_clone().unwrap();
        let t = thread::spawn(move || reader.read(&mut [0u8; 8]).unwrap());
        thread::sleep(Duration::from_millis(100));
        server.shutdown().unwrap();
        assert_eq!(t.join().unwrap(), 0);
    }

    #[test]
    fn peer_sees_eof_after_data_when_handles_close() {
        let (_listener, mut server, mut client) = pair("eof");
        server.write_all(b"bye").unwrap();
        drop(server);
        let mut got = Vec::new();
        client.read_to_end(&mut got).unwrap();
        assert_eq!(got, b"bye");
    }

    #[test]
    fn second_bind_reports_already_running() {
        let ep = test_endpoint("first");
        let _first = LocalListener::bind(&ep).unwrap();
        let err = LocalListener::bind(&ep).err().unwrap();
        assert!(err.to_string().contains("already running"), "{err}");
    }

    #[test]
    fn listener_keeps_accepting() {
        let ep = test_endpoint("many");
        let mut listener = LocalListener::bind(&ep).unwrap();
        for _ in 0..3 {
            let ep = ep.clone();
            let client = thread::spawn(move || LocalStream::connect(&ep).unwrap());
            listener.accept().unwrap();
            client.join().unwrap();
        }
    }

    #[test]
    fn cancel_unblocks_accept() {
        let mut listener = LocalListener::bind_private("cancel").unwrap();
        let canceller = listener.canceller();
        let t = thread::spawn(move || listener.accept().map(|_| ()));
        thread::sleep(Duration::from_millis(100));
        canceller.cancel();
        assert_eq!(t.join().unwrap().unwrap_err().kind(), CANCELLED);
    }
}
