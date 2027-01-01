//! Running an install step as administrator. An administrator's programs
//! normally run with a filtered token, and only an elevated process may
//! register or delete a task that runs with the highest privileges.

use std::mem::size_of;

use anyhow::{bail, Context, Result};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, HANDLE};
use windows::Win32::Security::{
    GetTokenInformation, TokenElevationType, TokenElevationTypeLimited, TOKEN_ELEVATION_TYPE, TOKEN_QUERY,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, WaitForSingleObject, INFINITE,
};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

use super::command_line;

/// Whether this process runs with an administrator's filtered token, so
/// that running elevated would give it more rights.
pub fn can_elevate() -> Result<bool> {
    let mut token = HANDLE::default();
    // SAFETY: pseudo handle of this process and a valid out-pointer.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.context("OpenProcessToken")?;
    let mut kind = TOKEN_ELEVATION_TYPE::default();
    let mut len = 0;
    // SAFETY: `kind` has room for the TOKEN_ELEVATION_TYPE the call writes.
    let queried = unsafe {
        GetTokenInformation(
            token,
            TokenElevationType,
            Some((&raw mut kind).cast()),
            size_of::<TOKEN_ELEVATION_TYPE>() as u32,
            &mut len,
        )
    };
    // SAFETY: `token` was opened above and is closed once.
    let _ = unsafe { CloseHandle(token) };
    queried.context("GetTokenInformation(TokenElevationType)")?;
    Ok(kind == TokenElevationTypeLimited)
}

/// Runs this executable with `args` as administrator, which shows one UAC
/// prompt, waits for it and returns its exit code.
pub fn run_elevated(args: &[&str]) -> Result<u32> {
    let exe = std::env::current_exe().context("current executable")?;
    let file = HSTRING::from(exe.as_os_str());
    let params = HSTRING::from(command_line(args));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: `info` and the strings it points to live until the call returns.
    if let Err(e) = unsafe { ShellExecuteExW(&mut info) } {
        if e.code() == ERROR_CANCELLED.to_hresult() {
            bail!("需要管理员权限：请在弹出的“用户账户控制”窗口里点“是”。");
        }
        return Err(e).context("以管理员身份运行");
    }
    let process = info.hProcess;
    // SAFETY: SEE_MASK_NOCLOSEPROCESS hands over a process handle, waited on
    // and closed once here.
    let code = unsafe {
        WaitForSingleObject(process, INFINITE);
        let mut code = 0;
        let read = GetExitCodeProcess(process, &mut code);
        let _ = CloseHandle(process);
        read.map(|()| code)
    };
    code.context("GetExitCodeProcess")
}
