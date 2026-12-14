//! One home window per user. macOS already reopens the running app instead
//! of starting a second one. On Windows a named mutex
//! (`Local\sshr-client-<SID>`) tells a new process that one is running; it
//! then asks that one over a private pipe to bring its window to the front,
//! and exits.

/// Result of `acquire`.
pub enum Instance {
    /// No other home window is running; keep the guard while the app runs.
    Primary(Guard),
    /// Another one is running and was asked to come to the front.
    #[cfg_attr(not(windows), allow(dead_code))]
    Secondary,
}

#[cfg(not(windows))]
pub use other::{acquire, Guard};

#[cfg(windows)]
pub use self::windows::{acquire, Guard};

#[cfg(not(windows))]
mod other {
    use super::Instance;

    pub struct Guard;

    impl Guard {
        /// Nothing to listen for: the system handles a second launch.
        pub fn listen(&mut self, _on_activate: impl Fn() + Send + 'static) {}
    }

    pub fn acquire() -> Instance {
        Instance::Primary(Guard)
    }
}

#[cfg(windows)]
mod windows {
    use std::io::{self, Read, Write};
    use std::os::windows::io::{FromRawHandle, OwnedHandle};

    use sshr_proto::local_ipc::{self, pipe_name_for, Canceller, Endpoint, LocalListener, LocalStream};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};

    use super::Instance;

    /// Holds the mutex and the pipe the next launch knocks on; empty when
    /// the check could not be done.
    #[derive(Default)]
    pub struct Guard {
        _mutex: Option<OwnedHandle>,
        listener: Option<LocalListener>,
        canceller: Option<Canceller>,
    }

    impl Guard {
        /// Calls `on_activate` on a background thread whenever another launch asks for the window.
        pub fn listen(&mut self, on_activate: impl Fn() + Send + 'static) {
            let Some(mut listener) = self.listener.take() else { return };
            let spawned = std::thread::Builder::new().name("sshr-single-instance".into()).spawn(move || loop {
                match listener.accept() {
                    Ok(mut stream) => {
                        let mut byte = [0u8; 1];
                        let _ = stream.read(&mut byte);
                        tracing::info!("another launch asked for the home window");
                        on_activate();
                    }
                    Err(e) if e.kind() == local_ipc::CANCELLED => return,
                    Err(e) if e.kind() == io::ErrorKind::PermissionDenied => tracing::warn!(error = %e, "activation request rejected"),
                    Err(e) => {
                        tracing::warn!(error = %e, "activation pipe failed, no longer listening");
                        return;
                    }
                }
            });
            if let Err(e) = spawned {
                tracing::warn!(error = %e, "cannot start activation listener");
            }
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(canceller) = &self.canceller {
                canceller.cancel();
            }
        }
    }

    /// Takes the per-user mutex, or hands over to the process that holds it.
    /// Failures to set this up are logged and the app runs anyway.
    pub fn acquire() -> Instance {
        match try_acquire() {
            Ok(instance) => instance,
            Err(e) => {
                tracing::warn!(error = %e, "single instance check failed, running anyway");
                Instance::Primary(Guard::default())
            }
        }
    }

    fn try_acquire() -> io::Result<Instance> {
        let sid = local_ipc::current_user_sid()?;
        let endpoint = Endpoint::new(pipe_name_for(&sid, "client"));
        let name: Vec<u16> = format!(r"Local\sshr-client-{sid}").encode_utf16().chain([0]).collect();
        // SAFETY: NUL-terminated name; the handle is owned right away.
        let mutex = unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) }.map_err(io::Error::from)?;
        // SAFETY: read right after the call that set it.
        let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        // SAFETY: a fresh handle from CreateMutexW that nothing else owns.
        let mutex = unsafe { OwnedHandle::from_raw_handle(mutex.0) };
        if existed {
            tracing::info!("home window already running, asking it to come to the front");
            activate_running(&endpoint);
            return Ok(Instance::Secondary);
        }
        let listener = LocalListener::bind(&endpoint)?;
        let canceller = listener.canceller();
        Ok(Instance::Primary(Guard { _mutex: Some(mutex), listener: Some(listener), canceller: Some(canceller) }))
    }

    /// Lets the running process take the foreground (this process, just
    /// started by the user, may give it away) and knocks on its pipe.
    fn activate_running(endpoint: &Endpoint) {
        // SAFETY: plain call.
        let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
        let result = LocalStream::connect(endpoint).and_then(|mut stream| stream.write_all(b"1"));
        if let Err(e) = result {
            tracing::warn!(error = %e, "cannot reach the running home window");
        }
    }
}
