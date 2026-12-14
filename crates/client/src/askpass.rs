//! Answers ssh's interactive questions for connections started from the home
//! window, which has no terminal: the password, and whether to trust a host
//! key seen for the first time.
//!
//! ssh is started with `SSH_ASKPASS` pointing at this executable. ssh runs it
//! once per question with the prompt as its argument; that helper process
//! forwards the prompt over a private local channel to the `Responder` in
//! the app and prints the reply for ssh. The channel (a socket in a fresh
//! 0700 directory, or a pipe only this user may open) keeps the password out
//! of arguments and the environment.
//!
//! Requests and replies are length-prefixed messages, so neither side needs
//! the other to half-close the connection.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use sshr_proto::local_ipc::{self, Canceller, Endpoint, LocalListener, LocalStream};

/// Environment variable that turns `sshr` into the askpass helper. Its value
/// is the responder's socket path or pipe name.
pub const SOCKET_ENV: &str = "SSHR_ASKPASS_SOCKET";

/// Upper bound for one request or reply; prompts and passwords are far smaller.
const MAX_MESSAGE: usize = 64 * 1024;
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

/// Answers questions for one ssh process; stops and removes its channel on drop.
pub struct Responder {
    endpoint: Endpoint,
    canceller: Canceller,
    thread: Option<JoinHandle<()>>,
    state: Arc<Mutex<State>>,
}

impl Responder {
    pub fn start(target: &str, password: Option<String>) -> io::Result<Responder> {
        let listener = LocalListener::bind_private("askpass")?;
        let endpoint = listener.endpoint().clone();
        let canceller = listener.canceller();
        let state = Arc::new(Mutex::new(State {
            target: target.to_string(),
            password,
            password_sent: false,
            outcome: AskOutcome::default(),
        }));
        let thread = {
            let state = state.clone();
            thread::Builder::new().name("sshr-askpass".into()).spawn(move || serve(listener, state))?
        };
        Ok(Responder { endpoint, canceller, thread: Some(thread), state })
    }

    /// Environment that makes ssh ask this responder instead of a terminal.
    /// OpenSSH before 8.4 ignores `SSH_ASKPASS_REQUIRE` and uses askpass only
    /// without a terminal and with `DISPLAY` set, so Windows, whose system
    /// ssh may be that old, also gets a `DISPLAY`.
    pub fn env(&self) -> Vec<(String, OsString)> {
        let mut env = vec![
            ("SSH_ASKPASS".into(), helper_exe()),
            ("SSH_ASKPASS_REQUIRE".into(), "force".into()),
            (SOCKET_ENV.into(), self.endpoint.as_os_str().to_owned()),
        ];
        if cfg!(windows) {
            env.push(("DISPLAY".into(), "sshr".into()));
        }
        env
    }

    pub fn outcome(&self) -> AskOutcome {
        lock(&self.state).outcome
    }
}

/// The executable ssh runs as the askpass helper: this one, except that on
/// Windows the GUI `SSHRemote.exe` hands over to the console `sshr.exe` next
/// to it, the one meant for printing replies to ssh.
fn helper_exe() -> OsString {
    let Ok(exe) = std::env::current_exe() else { return "sshr".into() };
    let console = exe.with_file_name(sshr_proto::paths::WINDOWS_CONSOLE_EXE);
    if cfg!(windows) && console.is_file() {
        return console.into_os_string();
    }
    exe.into_os_string()
}

impl Drop for Responder {
    fn drop(&mut self) {
        self.canceller.cancel();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn lock(state: &Mutex<State>) -> std::sync::MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

/// Answers requests until cancelled; the listener (and with it the
/// channel) goes away when this returns.
fn serve(mut listener: LocalListener, state: Arc<Mutex<State>>) {
    loop {
        match listener.accept() {
            Ok(stream) => {
                if let Err(e) = handle(stream, &state) {
                    tracing::warn!(error = %e, "askpass request failed");
                }
            }
            Err(e) if e.kind() == local_ipc::CANCELLED => return,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                tracing::warn!(error = %e, "askpass connection rejected");
            }
            Err(e) => {
                tracing::warn!(error = %e, "askpass channel failed");
                return;
            }
        }
    }
}

/// Writes one message: 4-byte big-endian length, then the bytes.
fn write_message(mut w: impl Write, payload: &[u8]) -> io::Result<()> {
    if payload.len() > MAX_MESSAGE {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "askpass message too long"));
    }
    let mut bytes = (payload.len() as u32).to_be_bytes().to_vec();
    bytes.extend_from_slice(payload);
    w.write_all(&bytes)?;
    w.flush()
}

/// Reads one message written by `write_message`.
fn read_message(mut r: impl Read) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len) as usize;
    if len > MAX_MESSAGE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("askpass message of {len} bytes")));
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    Ok(payload)
}

fn handle(mut stream: LocalStream, state: &Mutex<State>) -> io::Result<()> {
    let prompt = String::from_utf8_lossy(&read_message(&mut stream)?).into_owned();
    let reply = answer(prompt.trim(), state);
    let mut bytes = vec![if reply.is_some() { ANSWER } else { DECLINE }];
    bytes.extend(reply.unwrap_or_default().into_bytes());
    write_message(&mut stream, &bytes)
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
pub fn helper_main(endpoint: &Endpoint, prompt: &str) -> ExitCode {
    match ask(endpoint, prompt) {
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

fn ask(endpoint: &Endpoint, prompt: &str) -> io::Result<Option<String>> {
    let mut stream = LocalStream::connect(endpoint)?;
    write_message(&mut stream, prompt.as_bytes())?;
    let reply = read_message(&mut stream)?;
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
        assert_eq!(ask(&responder.endpoint, "me@box's password: ").unwrap(), Some("secret".into()));
        assert_eq!(ask(&responder.endpoint, "me@box's password: ").unwrap(), None);
        assert_eq!(responder.outcome(), AskOutcome { password_rejected: true, ..AskOutcome::default() });
    }

    #[test]
    fn reports_missing_password_and_declines_other_questions() {
        let responder = Responder::start("me@box", None).unwrap();
        assert_eq!(ask(&responder.endpoint, "Enter passphrase for key 'k': ").unwrap(), None);
        assert_eq!(ask(&responder.endpoint, "me@box's password: ").unwrap(), None);
        assert_eq!(responder.outcome(), AskOutcome { password_needed: true, ..AskOutcome::default() });
    }

    #[test]
    #[cfg(unix)]
    fn removes_socket_dir_on_drop() {
        let responder = Responder::start("me@box", None).unwrap();
        let dir = responder.endpoint.path().parent().unwrap().to_path_buf();
        assert!(dir.exists());
        drop(responder);
        assert!(!dir.exists());
    }

    #[test]
    fn messages_are_length_prefixed() {
        let mut buf = Vec::new();
        write_message(&mut buf, "密码".as_bytes()).unwrap();
        write_message(&mut buf, b"").unwrap();
        assert_eq!(&buf[..4], &6u32.to_be_bytes());
        let mut r = buf.as_slice();
        assert_eq!(read_message(&mut r).unwrap(), "密码".as_bytes());
        assert_eq!(read_message(&mut r).unwrap(), b"");
        assert_eq!(read_message(&mut r).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn rejects_oversized_messages() {
        let too_long = vec![0u8; MAX_MESSAGE + 1];
        assert!(write_message(Vec::new(), &too_long).is_err());
        let header = ((MAX_MESSAGE + 1) as u32).to_be_bytes();
        assert_eq!(read_message(header.as_slice()).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
}
