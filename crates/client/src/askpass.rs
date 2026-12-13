//! Answers ssh's interactive questions for connections started from the home
//! window, which has no terminal: the password, and whether to trust a host
//! key seen for the first time.
//!
//! ssh is started with `SSH_ASKPASS` pointing at this executable. ssh runs it
//! once per question with the prompt as its argument; that helper process
//! forwards the prompt over a Unix socket to the `Responder` in the app and
//! prints the reply for ssh. The socket sits in a fresh 0700 directory, so the
//! password never appears in arguments or the environment.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Environment variable that turns `sshr` into the askpass helper.
pub const SOCKET_ENV: &str = "SSHR_ASKPASS_SOCKET";

const POLL_INTERVAL: Duration = Duration::from_millis(50);
/// Reply bytes: an answer follows, or the question is declined.
const ANSWER: u8 = b'1';
const DECLINE: u8 = b'0';

/// What the answers to ssh's questions say about a failed connection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AskOutcome {
    /// ssh asked for a password but none was given.
    pub password_needed: bool,
    /// ssh asked again after the password was sent, so it was wrong.
    pub password_rejected: bool,
    /// The user did not trust the host key.
    pub host_key_declined: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Question {
    Password,
    HostKey,
    Other,
}

fn classify(prompt: &str) -> Question {
    let lower = prompt.to_lowercase();
    if lower.contains("continue connecting") {
        Question::HostKey
    } else if lower.contains("password") && !lower.contains("passphrase") {
        Question::Password
    } else {
        Question::Other
    }
}

struct State {
    target: String,
    /// Taken when sent, so a second password prompt means it was rejected.
    password: Option<String>,
    password_sent: bool,
    outcome: AskOutcome,
}

/// Answers questions for one ssh process; stops and removes its socket on drop.
pub struct Responder {
    dir: PathBuf,
    socket: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    state: Arc<Mutex<State>>,
}

impl Responder {
    pub fn start(target: &str, password: Option<String>) -> io::Result<Responder> {
        let dir = private_dir()?;
        let socket = dir.join("askpass.sock");
        let listener = UnixListener::bind(&socket).inspect_err(|_| {
            let _ = std::fs::remove_dir_all(&dir);
        })?;
        listener.set_nonblocking(true)?;
        let state = Arc::new(Mutex::new(State {
            target: target.to_string(),
            password,
            password_sent: false,
            outcome: AskOutcome::default(),
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (state, stop) = (state.clone(), stop.clone());
            thread::Builder::new().name("sshr-askpass".into()).spawn(move || serve(listener, state, stop))?
        };
        Ok(Responder { dir, socket, stop, thread: Some(thread), state })
    }

    /// Environment that makes ssh ask this responder instead of a terminal.
    pub fn env(&self) -> Vec<(String, OsString)> {
        let exe = std::env::current_exe().map(OsString::from).unwrap_or_else(|_| "sshr".into());
        vec![
            ("SSH_ASKPASS".into(), exe),
            ("SSH_ASKPASS_REQUIRE".into(), "force".into()),
            (SOCKET_ENV.into(), self.socket.clone().into()),
        ]
    }

    pub fn outcome(&self) -> AskOutcome {
        lock(&self.state).outcome
    }
}

impl Drop for Responder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn lock(state: &Mutex<State>) -> std::sync::MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

/// A new directory only this user can enter, under the per-user temp dir.
/// The counter keeps names unique within the process: the clock alone can
/// repeat when several responders start at the same moment.
fn private_dir() -> io::Result<PathBuf> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    let dir = std::env::temp_dir().join(format!("sshr-askpass-{}-{seq}-{nanos}", std::process::id()));
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    Ok(dir)
}

fn serve(listener: UnixListener, state: Arc<Mutex<State>>, stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                if let Err(e) = handle(stream, &state) {
                    tracing::warn!(error = %e, "askpass request failed");
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => thread::sleep(POLL_INTERVAL),
            Err(e) => {
                tracing::warn!(error = %e, "askpass socket failed");
                return;
            }
        }
    }
}

fn handle(mut stream: UnixStream, state: &Mutex<State>) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    let mut prompt = String::new();
    stream.read_to_string(&mut prompt)?;
    let reply = answer(prompt.trim(), state);
    let mut bytes = vec![if reply.is_some() { ANSWER } else { DECLINE }];
    bytes.extend(reply.unwrap_or_default().into_bytes());
    stream.write_all(&bytes)
}

/// The reply to one prompt; `None` declines it, which makes ssh give up on
/// that question.
fn answer(prompt: &str, state: &Mutex<State>) -> Option<String> {
    let question = classify(prompt);
    tracing::info!(?question, "ssh asked a question");
    match question {
        Question::Password => {
            let mut s = lock(state);
            if s.password_sent {
                s.outcome.password_rejected = true;
                return None;
            }
            let password = s.password.take();
            s.password_sent = password.is_some();
            s.outcome.password_needed = password.is_none();
            password
        }
        Question::HostKey => {
            let target = lock(state).target.clone();
            let trusted = confirm_host_key(&target, prompt);
            lock(state).outcome.host_key_declined = !trusted;
            trusted.then(|| "yes".to_string())
        }
        Question::Other => None,
    }
}

fn confirm_host_key(target: &str, prompt: &str) -> bool {
    let message = format!(
        "第一次连接 {target}，无法确认这台主机的身份。\n\n{prompt}\n\n\
         确认指纹无误后点“信任并连接”，以后不再询问。"
    );
    sshr_proto::dialog::confirm("SSH Remote", &message, "信任并连接").unwrap_or_else(|e| {
        tracing::warn!(error = %e, "cannot show host key dialog");
        false
    })
}

/// Entry point when ssh runs `sshr` as its askpass program: forwards the
/// prompt and prints the answer. A non-zero exit tells ssh the question was
/// declined.
pub fn helper_main(socket: &Path, prompt: &str) -> ExitCode {
    match ask(socket, prompt) {
        Ok(Some(answer)) => {
            println!("{answer}");
            ExitCode::SUCCESS
        }
        Ok(None) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("sshr askpass: {e}");
            ExitCode::FAILURE
        }
    }
}

fn ask(socket: &Path, prompt: &str) -> io::Result<Option<String>> {
    let mut stream = UnixStream::connect(socket)?;
    stream.write_all(prompt.as_bytes())?;
    stream.shutdown(std::net::Shutdown::Write)?;
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply)?;
    match reply.split_first() {
        Some((&ANSWER, rest)) => Ok(Some(String::from_utf8_lossy(rest).into_owned())),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_prompts() {
        assert_eq!(classify("me@box's password: "), Question::Password);
        assert_eq!(classify("(me@box) Password:"), Question::Password);
        assert_eq!(classify("Enter passphrase for key '/Users/me/.ssh/id_ed25519': "), Question::Other);
        let host_key = "The authenticity of host 'box (10.0.0.2)' can't be established.\n\
                        ED25519 key fingerprint is SHA256:abc.\n\
                        Are you sure you want to continue connecting (yes/no/[fingerprint])? ";
        assert_eq!(classify(host_key), Question::HostKey);
    }

    #[test]
    fn sends_password_once_then_reports_rejection() {
        let responder = Responder::start("me@box", Some("secret".into())).unwrap();
        assert_eq!(ask(&responder.socket, "me@box's password: ").unwrap(), Some("secret".into()));
        assert_eq!(ask(&responder.socket, "me@box's password: ").unwrap(), None);
        assert_eq!(responder.outcome(), AskOutcome { password_rejected: true, ..AskOutcome::default() });
    }

    #[test]
    fn reports_missing_password_and_declines_other_questions() {
        let responder = Responder::start("me@box", None).unwrap();
        assert_eq!(ask(&responder.socket, "Enter passphrase for key 'k': ").unwrap(), None);
        assert_eq!(ask(&responder.socket, "me@box's password: ").unwrap(), None);
        assert_eq!(responder.outcome(), AskOutcome { password_needed: true, ..AskOutcome::default() });
    }

    #[test]
    fn removes_socket_dir_on_drop() {
        let responder = Responder::start("me@box", None).unwrap();
        let dir = responder.dir.clone();
        assert!(dir.exists());
        drop(responder);
        assert!(!dir.exists());
    }
}

