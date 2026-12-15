//! Starting the host worker as SYSTEM in another session: the service's own
//! LocalSystem token, duplicated and moved to that session, runs the worker
//! on its interactive desktop. The worker lives in a job object that ends
//! it when the job handle closes, including when the service process dies.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use sshr_proto::win_str::to_wide;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Security::{
    DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TokenPrimary, TokenSessionId, TOKEN_ACCESS_MASK,
    TOKEN_ADJUST_DEFAULT, TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
    TerminateJobObject, JOBOBJECT_BASIC_LIMIT_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Threading::{
    CreateProcessAsUserW, GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, ResumeThread, TerminateProcess,
    WaitForSingleObject, CREATE_NO_WINDOW, CREATE_SUSPENDED, PROCESS_INFORMATION, STARTUPINFOW,
};

/// Interactive desktop of the target session.
const DESKTOP: &str = "winsta0\\default";
/// Exit code given to a worker the service ends.
const STOPPED_EXIT_CODE: u32 = 1;
/// How long ending a worker waits for it to be gone, so a new worker can
/// create the system pipe.
const END_WAIT: Duration = Duration::from_secs(5);

/// A worker process in its own kill-on-close job; dropping it ends the worker.
pub struct WorkerProcess {
    job: OwnedHandle,
    process: OwnedHandle,
    pid: u32,
    session: u32,
}

impl WorkerProcess {
    /// Runs `exe` with `command_line` as SYSTEM in `session`.
    pub fn spawn(exe: &Path, command_line: &str, session: u32) -> Result<WorkerProcess> {
        let token = session_token(session)?;
        let job = kill_on_close_job()?;
        let info = create_suspended(&token, exe, command_line)?;
        let process = owned(info.hProcess);
        let thread = owned(info.hThread);
        // SAFETY: both handles were just created and stay open for the call.
        if let Err(e) = unsafe { AssignProcessToJobObject(raw(&job), raw(&process)) } {
            // SAFETY: the suspended process is ours to end; the handle is open.
            let _ = unsafe { TerminateProcess(raw(&process), STOPPED_EXIT_CODE) };
            return Err(e).context("AssignProcessToJobObject");
        }
        let worker = WorkerProcess { job, process, pid: info.dwProcessId, session };
        // SAFETY: `thread` is the open handle of the process's suspended main thread.
        if unsafe { ResumeThread(raw(&thread)) } == u32::MAX {
            return Err(std::io::Error::last_os_error()).context("ResumeThread");
        }
        tracing::info!(pid = worker.pid, session, "worker started");
        Ok(worker)
    }

    /// The exit code once the worker has exited, `None` while it runs.
    pub fn exit_code(&mut self) -> Result<Option<u32>> {
        // SAFETY: `process` is an open process handle; a zero timeout only polls.
        let waited = unsafe { WaitForSingleObject(raw(&self.process), 0) };
        if waited == WAIT_TIMEOUT {
            return Ok(None);
        }
        if waited != WAIT_OBJECT_0 {
            return Err(std::io::Error::last_os_error()).context("WaitForSingleObject(worker)");
        }
        let mut code = 0;
        // SAFETY: open process handle and a valid out-pointer.
        unsafe { GetExitCodeProcess(raw(&self.process), &mut code) }.context("GetExitCodeProcess")?;
        tracing::info!(pid = self.pid, session = self.session, exit_code = code, "worker exited");
        Ok(Some(code))
    }
}

impl Drop for WorkerProcess {
    fn drop(&mut self) {
        // SAFETY: `job` and `process` are open handles owned by `self`.
        let ended = unsafe {
            let terminated = TerminateJobObject(raw(&self.job), STOPPED_EXIT_CODE);
            let waited = WaitForSingleObject(raw(&self.process), END_WAIT.as_millis() as u32);
            terminated.is_ok() && waited == WAIT_OBJECT_0
        };
        if ended {
            tracing::info!(pid = self.pid, session = self.session, "worker ended");
        } else {
            tracing::warn!(pid = self.pid, session = self.session, "worker did not end in time");
        }
    }
}

/// Rights the service's token and its duplicate need to be moved to
/// another session and start a process there.
fn token_rights() -> TOKEN_ACCESS_MASK {
    TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ADJUST_SESSIONID | TOKEN_ADJUST_DEFAULT | TOKEN_ASSIGN_PRIMARY
}

/// A primary copy of this process's LocalSystem token, set to `session`.
/// Changing the session takes SeTcbPrivilege, which LocalSystem holds enabled.
fn session_token(session: u32) -> Result<OwnedHandle> {
    let mut own = HANDLE::default();
    // SAFETY: pseudo handle of this process and a valid out-pointer.
    unsafe { OpenProcessToken(GetCurrentProcess(), token_rights(), &mut own) }.context("OpenProcessToken")?;
    let own = owned(own);
    let mut copy = HANDLE::default();
    // SAFETY: `own` is an open token handle with TOKEN_DUPLICATE; valid out-pointer.
    unsafe { DuplicateTokenEx(raw(&own), token_rights(), None, SecurityImpersonation, TokenPrimary, &mut copy) }
        .context("DuplicateTokenEx")?;
    let copy = owned(copy);
    // SAFETY: `copy` is an open token with TOKEN_ADJUST_SESSIONID; `session` is a u32 alive for the call.
    unsafe {
        SetTokenInformation(raw(&copy), TokenSessionId, (&raw const session).cast(), size_of::<u32>() as u32)
    }
    .with_context(|| format!("SetTokenInformation(TokenSessionId = {session})"))?;
    Ok(copy)
}

/// A job object that ends its processes when its last handle closes.
fn kill_on_close_job() -> Result<OwnedHandle> {
    // SAFETY: no attributes and no name.
    let job = owned(unsafe { CreateJobObjectW(None, PCWSTR::null()) }.context("CreateJobObjectW")?);
    let limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
        BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
            LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: `limits` is the structure JobObjectExtendedLimitInformation expects, with its size.
    unsafe {
        SetInformationJobObject(
            raw(&job),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    }
    .context("SetInformationJobObject(KILL_ON_JOB_CLOSE)")?;
    Ok(job)
}

/// Starts `exe` suspended with `token` on the session's interactive desktop.
fn create_suspended(token: &OwnedHandle, exe: &Path, command_line: &str) -> Result<PROCESS_INFORMATION> {
    let application = to_wide(exe);
    // CreateProcessAsUserW may write to the command line buffer.
    let mut command_line = to_wide(command_line);
    let mut desktop = to_wide(DESKTOP);
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        lpDesktop: PWSTR(desktop.as_mut_ptr()),
        ..Default::default()
    };
    let mut info = PROCESS_INFORMATION::default();
    // A null environment passes on the service's own block, which already is
    // LocalSystem's environment, the account the token belongs to.
    // SAFETY: the strings are NUL-terminated and, like `startup`, outlive the
    // call; `token` is an open primary token with TOKEN_ASSIGN_PRIMARY.
    unsafe {
        CreateProcessAsUserW(
            Some(raw(token)),
            PCWSTR(application.as_ptr()),
            Some(PWSTR(command_line.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NO_WINDOW | CREATE_SUSPENDED,
            None,
            PCWSTR::null(),
            &startup,
            &mut info,
        )
    }
    .with_context(|| format!("CreateProcessAsUserW({})", exe.display()))?;
    Ok(info)
}

fn owned(handle: HANDLE) -> OwnedHandle {
    // SAFETY: callers pass a freshly created handle that nothing else owns.
    unsafe { OwnedHandle::from_raw_handle(handle.0) }
}

fn raw(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}
