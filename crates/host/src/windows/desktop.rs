//! Following the input desktop. DXGI duplication and `SendInput` only reach
//! the desktop of the calling thread, so the capture and input threads move
//! themselves to whichever desktop receives input (`Default`, `Winlogon` for
//! the lock screen and UAC prompts, `Screen-saver`). Opening `Winlogon` needs
//! SYSTEM; a host running as the user stays where it is.
//! `SetThreadDesktop` fails on threads that own windows or hooks, so only
//! threads without them use `InputDesktop`.

/// Whether a thread attached to `attached` must attach again, given the
/// current input desktop `current` (`None`: cannot be read).
pub fn needs_attach(attached: Option<&str>, current: Option<&str>) -> bool {
    attached.is_none() || attached != current
}

/// Sends a batch through `send(start)` (which posts the inputs from index
/// `start` on and returns how many were accepted); when not all of
/// `requested` went through and `reattach` succeeds, sends the rest once
/// more. Returns the total accepted.
pub fn send_with_reattach(
    requested: usize,
    mut send: impl FnMut(usize) -> usize,
    reattach: impl FnOnce() -> bool,
) -> usize {
    let sent = send(0).min(requested);
    if sent == requested || !reattach() {
        return sent;
    }
    sent + send(sent).min(requested - sent)
}

#[cfg(windows)]
pub use imp::InputDesktop;

#[cfg(windows)]
mod imp {
    use windows::Win32::Foundation::GENERIC_ALL;
    use windows::Win32::System::StationsAndDesktops::{
        CloseDesktop, GetThreadDesktop, OpenInputDesktop, SetThreadDesktop, DESKTOP_ACCESS_FLAGS,
        DESKTOP_CONTROL_FLAGS, HDESK,
    };
    use windows::Win32::System::Threading::GetCurrentThreadId;

    use super::needs_attach;
    use crate::windows::session::{desktop_name, input_desktop_name};

    /// The calling thread's attachment to the input desktop. Holds raw
    /// desktop handles, so it is not `Send` and stays on the thread that
    /// created it.
    pub struct InputDesktop {
        /// Desktop the thread started on, restored before closing `handle`.
        original: Option<HDESK>,
        handle: Option<HDESK>,
        name: Option<String>,
        /// The last `attach` failed; repeats are logged at debug.
        failing: bool,
    }

    impl InputDesktop {
        /// Not attached yet; the thread stays on its current desktop.
        pub fn for_current_thread() -> Self {
            // SAFETY: plain calls; the returned handle is not closed (it is not ours).
            let original = unsafe { GetThreadDesktop(GetCurrentThreadId()) }.ok();
            InputDesktop { original, handle: None, name: None, failing: false }
        }

        /// Moves the calling thread to the desktop receiving input.
        pub fn attach(&mut self) -> windows::core::Result<()> {
            let result = self.switch();
            match &result {
                Ok(()) => self.failing = false,
                Err(e) if !std::mem::replace(&mut self.failing, true) => {
                    tracing::info!(error = %e, attached = ?self.name, "cannot attach to the input desktop")
                }
                Err(e) => tracing::debug!(error = %e, "cannot attach to the input desktop"),
            }
            result
        }

        /// The input desktop is no longer the attached one.
        pub fn changed(&self) -> bool {
            needs_attach(self.name.as_deref(), input_desktop_name().as_deref())
        }

        fn switch(&mut self) -> windows::core::Result<()> {
            // SAFETY: plain call; the handle is kept in `self.handle` or closed below.
            let desktop =
                unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(GENERIC_ALL.0)) }?;
            // SAFETY: `desktop` is open; fails without effect if the thread owns windows or hooks.
            if let Err(e) = unsafe { SetThreadDesktop(desktop) } {
                // SAFETY: opened above and not in use by any thread.
                let _ = unsafe { CloseDesktop(desktop) };
                return Err(e);
            }
            if let Some(previous) = self.handle.replace(desktop) {
                // SAFETY: opened by an earlier attach; this thread no longer uses it.
                let _ = unsafe { CloseDesktop(previous) };
            }
            let name = desktop_name(desktop);
            if name != self.name {
                tracing::info!(from = ?self.name, to = ?name, "attached to input desktop");
                self.name = name;
            }
            Ok(())
        }
    }

    impl Drop for InputDesktop {
        fn drop(&mut self) {
            let Some(handle) = self.handle.take() else { return };
            if let Some(original) = self.original {
                // SAFETY: `original` is the thread's own startup desktop, still open.
                let _ = unsafe { SetThreadDesktop(original) };
            }
            // SAFETY: opened by `attach`; fails harmlessly if the thread still uses it.
            let _ = unsafe { CloseDesktop(handle) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attaches_when_never_attached_or_desktop_changed() {
        assert!(needs_attach(None, Some("Default")));
        assert!(needs_attach(None, None));
        assert!(needs_attach(Some("Default"), Some("Winlogon")));
        assert!(needs_attach(Some("Winlogon"), Some("Default")));
        assert!(needs_attach(Some("Default"), None));
        assert!(!needs_attach(Some("Default"), Some("Default")));
        assert!(!needs_attach(Some("Winlogon"), Some("Winlogon")));
    }

    #[test]
    fn full_send_does_not_reattach() {
        let mut calls = Vec::new();
        let sent = send_with_reattach(3, |start| { calls.push(start); 3 }, || panic!("no reattach expected"));
        assert_eq!((sent, calls), (3, vec![0]));
    }

    #[test]
    fn refused_send_retries_the_rest_once_after_reattach() {
        let mut calls = Vec::new();
        let sent = send_with_reattach(3, |start| { calls.push(start); if start == 0 { 1 } else { 2 } }, || true);
        assert_eq!((sent, calls), (3, vec![0, 1]));
    }

    #[test]
    fn refused_send_is_not_retried_when_reattach_fails() {
        let mut calls = Vec::new();
        let sent = send_with_reattach(2, |start| { calls.push(start); 0 }, || false);
        assert_eq!((sent, calls), (0, vec![0]));
    }

    #[test]
    fn second_refusal_is_reported_not_retried_again() {
        let mut calls = Vec::new();
        let sent = send_with_reattach(2, |start| { calls.push(start); 0 }, || true);
        assert_eq!((sent, calls), (0, vec![0, 0]));
    }
}
