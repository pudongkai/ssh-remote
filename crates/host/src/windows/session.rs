//! Where this process runs, which takes the place of macOS permissions:
//! capture and input only reach the desktop from the active console session,
//! and only while the normal desktop (not the lock screen or a UAC prompt)
//! receives input.

use windows::Win32::System::RemoteDesktop::{ProcessIdToSessionId, WTSGetActiveConsoleSessionId};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, HDESK, UOI_NAME,
};
use sshr_proto::win_str::from_wide;
use windows::Win32::Foundation::HANDLE;

/// Name of the desktop users work on.
const DEFAULT_DESKTOP: &str = "Default";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionState {
    /// Session of this process; 0 is the services session.
    pub process_session: Option<u32>,
    /// Session attached to the physical console, `u32::MAX` when none is.
    pub console_session: u32,
    /// Name of the desktop receiving input, `None` when it cannot be opened
    /// (a secure desktop such as the lock screen or a UAC prompt).
    pub input_desktop: Option<String>,
}

impl SessionState {
    pub fn current() -> SessionState {
        let mut session = 0;
        // SAFETY: valid out-pointer to a live local.
        let process_session =
            unsafe { ProcessIdToSessionId(std::process::id(), &mut session) }.ok().map(|()| session);
        // SAFETY: no arguments, no preconditions.
        let console_session = unsafe { WTSGetActiveConsoleSessionId() };
        SessionState { process_session, console_session, input_desktop: input_desktop_name() }
    }

    /// In the session shown on this computer's screen, not session 0, a
    /// remote desktop session or a user switched to the background.
    pub fn on_console(&self) -> bool {
        self.process_session.is_some_and(|s| s != 0 && s == self.console_session)
    }

    /// The normal desktop receives input.
    pub fn desktop_usable(&self) -> bool {
        self.input_desktop.as_deref() == Some(DEFAULT_DESKTOP)
    }
}

/// Name of the desktop receiving input (`Default`, `Winlogon`,
/// `Screen-saver`); `None` when it cannot be opened.
pub(crate) fn input_desktop_name() -> Option<String> {
    // SAFETY: plain call; the handle is closed below.
    let desktop = unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) }.ok()?;
    let name = desktop_name(desktop);
    // SAFETY: `desktop` came from OpenInputDesktop and is closed once.
    let _ = unsafe { CloseDesktop(desktop) };
    name
}

/// Name of an open desktop.
pub(crate) fn desktop_name(desktop: HDESK) -> Option<String> {
    let mut buf = [0u16; 256];
    let mut needed = 0;
    // SAFETY: `desktop` is an open handle; `buf` is writable for its full byte size.
    unsafe {
        GetUserObjectInformationW(
            HANDLE(desktop.0),
            UOI_NAME,
            Some(buf.as_mut_ptr().cast()),
            std::mem::size_of_val(&buf) as u32,
            Some(&mut needed),
        )
    }
    .ok()?;
    Some(from_wide(&buf))
}
