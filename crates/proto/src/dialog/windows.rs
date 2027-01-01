//! Dialogs shown with `MessageBoxW`, and `TaskDialogIndirect` where custom
//! button text is needed.
//!
//! `TaskDialogIndirect` exists only in Common Controls v6, which a process
//! gets through its manifest. It is looked up at run time so an executable
//! without that manifest still starts and falls back to `MessageBoxW`.

use std::io;

use windows::core::{s, w, HSTRING, PCWSTR};
use windows::Win32::Foundation::FARPROC;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Controls::{TASKDIALOGCONFIG, TASKDIALOG_BUTTON, TDCBF_CANCEL_BUTTON, TDF_ALLOW_DIALOG_CANCELLATION};
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, IDOK, MB_DEFBUTTON2, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_OKCANCEL,
    MB_SETFOREGROUND, MB_TOPMOST, MESSAGEBOX_STYLE,
};

use super::AlertStyle;

/// Dialogs may come from a background thread (askpass) while another
/// window is active, so they ask to be in front.
const FRONT: MESSAGEBOX_STYLE = MESSAGEBOX_STYLE(MB_SETFOREGROUND.0 | MB_TOPMOST.0);

/// Button id of the custom confirm button; Cancel is the common `IDCANCEL`.
const CONFIRM_BUTTON_ID: i32 = 100;

type TaskDialogIndirectFn = unsafe extern "system" fn(
    *const TASKDIALOGCONFIG,
    *mut i32,
    *mut i32,
    *mut windows::core::BOOL,
) -> windows::core::HRESULT;

/// Asks the user to confirm. Returns false if the user pressed Cancel.
pub fn confirm(title: &str, message: &str, ok: &str) -> io::Result<bool> {
    match task_dialog_confirm(title, message, ok) {
        Ok(confirmed) => Ok(confirmed),
        Err(e) => {
            tracing::info!(error = %e, "task dialog unavailable, using a message box");
            let style = MESSAGEBOX_STYLE(MB_OKCANCEL.0 | MB_ICONQUESTION.0 | MB_DEFBUTTON2.0 | FRONT.0);
            let message = format!("{message}\n\n按“确定”{ok}。");
            Ok(message_box(title, &message, style)? == IDOK.0)
        }
    }
}

/// Shows an alert and waits until it is dismissed.
pub fn alert(title: &str, message: &str, style: AlertStyle) -> io::Result<()> {
    let icon = match style {
        AlertStyle::Informational => MB_ICONINFORMATION,
        AlertStyle::Critical => MB_ICONERROR,
    };
    message_box(title, message, MESSAGEBOX_STYLE(MB_OK.0 | icon.0 | FRONT.0)).map(drop)
}

fn message_box(title: &str, message: &str, style: MESSAGEBOX_STYLE) -> io::Result<i32> {
    let (title, message) = (HSTRING::from(title), HSTRING::from(message));
    // SAFETY: both strings are NUL-terminated and outlive the call.
    let result = unsafe { MessageBoxW(None, &message, &title, style) };
    if result.0 == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(result.0)
}

fn task_dialog_confirm(title: &str, message: &str, ok: &str) -> io::Result<bool> {
    let task_dialog = load_task_dialog()?;
    let (title, message, ok) = (HSTRING::from(title), HSTRING::from(message), HSTRING::from(ok));
    let buttons = [TASKDIALOG_BUTTON { nButtonID: CONFIRM_BUTTON_ID, pszButtonText: PCWSTR(ok.as_ptr()) }];
    let config = TASKDIALOGCONFIG {
        cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION,
        dwCommonButtons: TDCBF_CANCEL_BUTTON,
        pszWindowTitle: PCWSTR(title.as_ptr()),
        pszContent: PCWSTR(message.as_ptr()),
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        nDefaultButton: CONFIRM_BUTTON_ID,
        ..Default::default()
    };
    let mut pressed = 0i32;
    // SAFETY: `config` and everything it points to live until the call returns.
    let hr = unsafe { task_dialog(&config, &mut pressed, std::ptr::null_mut(), std::ptr::null_mut()) };
    hr.ok().map_err(io::Error::other)?;
    Ok(pressed == CONFIRM_BUTTON_ID)
}

fn load_task_dialog() -> io::Result<TaskDialogIndirectFn> {
    // SAFETY: comctl32 stays loaded for the life of the process; the symbol
    // has the documented TaskDialogIndirect signature.
    unsafe {
        let module = LoadLibraryW(w!("comctl32.dll")).map_err(io::Error::other)?;
        let proc: FARPROC = GetProcAddress(module, s!("TaskDialogIndirect"));
        let proc = proc.ok_or_else(|| io::Error::other("TaskDialogIndirect not found (Common Controls v6 missing)"))?;
        Ok(std::mem::transmute::<unsafe extern "system" fn() -> isize, TaskDialogIndirectFn>(proc))
    }
}
