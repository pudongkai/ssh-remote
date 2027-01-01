//! The user's own terminal while a remote session is shown in it: raw mode,
//! size, keyboard input, and putting everything back afterwards.

use std::io::{self, IsTerminal, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

/// Turns off everything a remote program may have turned on, except the
/// alternate screen.
const RESET_MODES: &[u8] =
    b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1004l\x1b[?2004l\x1b[?1l\x1b>\x1b[<9u\x1b[>4;0m\x1b[?25h\x1b[0 q\x1b[m";
/// Back to the main screen, below what is already there.
const LEAVE_SCREEN: &[u8] = b"\x1b[?1049l\x1b[r\x1b[999;1H\r\n";

const POLL_MS: libc::c_int = 100;
const DEFAULT_SIZE: (u16, u16) = (80, 24);

/// Terminal settings from before raw mode, for the signal handler too.
static ORIGINAL: OnceLock<libc::termios> = OnceLock::new();

/// Columns and rows.
pub fn size() -> (u16, u16) {
    let mut size = MaybeUninit::<libc::winsize>::zeroed();
    // SAFETY: TIOCGWINSZ fills the struct; it stays zeroed on failure.
    let size = unsafe {
        libc::ioctl(io::stdout().as_raw_fd(), libc::TIOCGWINSZ, size.as_mut_ptr());
        size.assume_init()
    };
    if size.ws_col == 0 || size.ws_row == 0 {
        return DEFAULT_SIZE;
    }
    (size.ws_col, size.ws_row)
}

/// Saves the terminal settings and restores them if the program is ended by
/// a signal. Call once before the first `enter_raw`.
pub fn prepare() {
    if !io::stdin().is_terminal() {
        return;
    }
    let mut termios = MaybeUninit::<libc::termios>::uninit();
    // SAFETY: the struct is read only after tcgetattr filled it; the handler
    // uses only async-signal-safe calls.
    unsafe {
        if libc::tcgetattr(libc::STDIN_FILENO, termios.as_mut_ptr()) != 0 {
            return;
        }
        let _ = ORIGINAL.set(termios.assume_init());
        let handler = restore_and_exit as extern "C" fn(libc::c_int);
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            libc::signal(signal, handler as libc::sighandler_t);
        }
    }
}

extern "C" fn restore_and_exit(signal: libc::c_int) {
    // SAFETY: write, tcsetattr and _exit are async-signal-safe.
    unsafe {
        for bytes in [RESET_MODES, LEAVE_SCREEN] {
            libc::write(libc::STDOUT_FILENO, bytes.as_ptr().cast(), bytes.len());
        }
        if let Some(original) = ORIGINAL.get() {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, original);
        }
        libc::_exit(128 + signal);
    }
}

/// Raw mode, dropping keys typed before it.
pub fn enter_raw() {
    let Some(original) = ORIGINAL.get() else { return };
    let mut raw = *original;
    // SAFETY: valid termios structs and descriptor.
    unsafe {
        libc::cfmakeraw(&mut raw);
        libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &raw);
    }
}

/// Ends raw mode and the remote program's modes; its screen stays visible.
pub fn leave_raw() {
    let mut out = io::stdout();
    let _ = out.write_all(RESET_MODES).and_then(|()| out.flush());
    if let Some(original) = ORIGINAL.get() {
        // SAFETY: as above.
        unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, original) };
    }
}

/// Undoes what an ssh that was stopped at its password prompt did to the
/// terminal. Not for use in raw mode.
pub fn restore_settings() {
    if let Some(original) = ORIGINAL.get() {
        // SAFETY: as above.
        unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, original) };
    }
}

/// Goes back to the user's own screen.
pub fn leave_screen() {
    let mut out = io::stdout();
    let _ = out.write_all(LEAVE_SCREEN).and_then(|()| out.flush());
}

/// Reads the keyboard on a thread, but only while switched on, so prompts
/// (ours and ssh's) can read it in between.
pub struct Keyboard {
    active: Arc<AtomicBool>,
    /// Held by the thread while it may be reading.
    reading: Arc<Mutex<()>>,
}

impl Keyboard {
    /// `on_input` gets the bytes read; an empty slice means end of input.
    pub fn start(on_input: impl Fn(&[u8]) + Send + 'static) -> Keyboard {
        let keyboard = Keyboard { active: Arc::default(), reading: Arc::default() };
        let (active, reading) = (keyboard.active.clone(), keyboard.reading.clone());
        thread::spawn(move || {
            let mut buf = [0u8; 16 * 1024];
            loop {
                let guard = reading.lock().unwrap_or_else(|e| e.into_inner());
                let read = if active.load(Ordering::SeqCst) { read_ready(&mut buf) } else { None };
                drop(guard);
                match read {
                    Some(n) => {
                        on_input(&buf[..n]);
                        if n == 0 {
                            return;
                        }
                    }
                    None if active.load(Ordering::SeqCst) => {}
                    None => thread::sleep(Duration::from_millis(20)),
                }
            }
        });
        keyboard
    }

    pub fn resume(&self) {
        self.active.store(true, Ordering::SeqCst);
    }

    /// Returns once the thread is certain not to read any more.
    pub fn pause(&self) {
        self.active.store(false, Ordering::SeqCst);
        drop(self.reading.lock());
    }
}

/// Waits a moment for input, or its end. Outside raw mode input is ready once
/// a whole line was typed.
pub fn input_ready() -> bool {
    let mut fd = libc::pollfd { fd: libc::STDIN_FILENO, events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd.
    unsafe { libc::poll(&mut fd, 1, POLL_MS) > 0 }
}

/// Bytes read into `buf`, or `None` if nothing was typed for a moment.
fn read_ready(buf: &mut [u8]) -> Option<usize> {
    if !input_ready() {
        return None;
    }
    match unbuffered_stdin().read(buf) {
        Ok(n) => Some(n),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => None,
        Err(_) => Some(0),
    }
}

/// Reads one line without taking anything after it. `None` at end of input.
pub fn read_line() -> Option<String> {
    let mut line = Vec::new();
    let mut byte = [0u8];
    loop {
        match unbuffered_stdin().read(&mut byte) {
            Ok(0) if line.is_empty() => return None,
            Ok(0) => break,
            Ok(_) if byte[0] == b'\n' => break,
            Ok(_) => line.push(byte[0]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    Some(String::from_utf8_lossy(&line).trim().to_string())
}

/// Stdin without the buffer of `io::Stdin`, which would swallow keys meant
/// for the session.
fn unbuffered_stdin() -> std::mem::ManuallyDrop<std::fs::File> {
    use std::os::fd::FromRawFd;
    // SAFETY: stdin stays open for the life of the process, and the wrapper
    // keeps this handle from closing it.
    std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(libc::STDIN_FILENO) })
}
