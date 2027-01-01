//! Rules that every client of the session service follows, whatever carries
//! its connection.

use std::collections::BTreeMap;

use super::reconnect::Failure;
use super::{ErrorCode, SessionInfo, SessionState, TermHelloAck};
use crate::host_command::{rejected_by_windows_shell, HOST_MISSING_STATUS};
use crate::TermMessage;

const PASTE_START: &str = "\x1b[200~";
const PASTE_END: &str = "\x1b[201~";

/// How a connection ended, with a message for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    pub failure: Failure,
    pub message: String,
}

impl Ended {
    pub fn new(failure: Failure, message: impl Into<String>) -> Ended {
        Ended { failure, message: message.into() }
    }

    /// An end after which the client connects again.
    pub fn disconnected(message: impl Into<String>) -> Ended {
        Ended::new(Failure::Disconnected, message)
    }

    /// The other protocol's magic arrived.
    pub fn wrong_channel() -> Ended {
        Ended::new(Failure::HostTooOld, "连到了远程桌面服务，不是会话服务")
    }

    /// Why the remote command (`host_command::mac_command`) ended without
    /// reaching the service.
    pub fn before_service(exit_code: Option<i32>, stderr: &[String]) -> Ended {
        let last = stderr.iter().rev().find(|line| !line.trim().is_empty()).cloned().unwrap_or_default();
        if stderr.iter().any(|line| line.contains("unrecognized subcommand")) {
            return Ended::new(Failure::HostTooOld, "被控端版本过低，请升级到 0.4.0 以上");
        }
        if rejected_by_windows_shell(exit_code, stderr) {
            return Ended::new(Failure::HostTooOld, "被控端是 Windows，终端会话目前只支持 Mac 被控端");
        }
        if exit_code == Some(HOST_MISSING_STATUS) {
            return Ended::new(Failure::HostTooOld, last);
        }
        Ended::disconnected(if last.is_empty() { "连接失败".to_string() } else { last })
    }
}

/// Checks the reply to `Hello`.
pub fn accept_hello(msg: TermMessage) -> Result<TermHelloAck, Ended> {
    match msg {
        TermMessage::HelloAck(ack) => Ok(ack),
        TermMessage::Error { code: ErrorCode::VersionMismatch, message } => Err(Ended::new(Failure::VersionMismatch, message)),
        TermMessage::Error { message, .. } => Err(Ended::disconnected(message)),
        _ => Err(Ended::disconnected("被控端没有按协议应答")),
    }
}

/// Sessions to attach again after a reconnect, with this client's size.
#[derive(Debug, Default)]
pub struct Subscriptions(BTreeMap<u64, (u16, u16)>);

impl Subscriptions {
    /// Follows a request of the client, sent or not: an `Attach` without a
    /// connection takes effect with the next one.
    pub fn on_request(&mut self, msg: &TermMessage) {
        match msg {
            TermMessage::Attach { id, cols, rows } => {
                self.0.insert(*id, (*cols, *rows));
            }
            TermMessage::Resize { id, cols, rows } => {
                if let Some(size) = self.0.get_mut(id) {
                    *size = (*cols, *rows);
                }
            }
            TermMessage::Detach { id } | TermMessage::Close { id } => {
                self.0.remove(id);
            }
            _ => {}
        }
    }

    /// Follows a message of the host, which subscribes a client to the
    /// sessions it starts.
    pub fn on_message(&mut self, msg: &TermMessage) {
        match msg {
            TermMessage::Created(info) => {
                self.0.insert(info.id, (info.cols, info.rows));
            }
            TermMessage::Removed { id } => {
                self.0.remove(id);
            }
            _ => {}
        }
    }

    /// Requests that attach the sessions again on a new connection. Those
    /// the host has no screen for any more are forgotten.
    pub fn reattach(&mut self, list: &[SessionInfo]) -> Vec<TermMessage> {
        self.0.retain(|id, _| list.iter().any(|s| s.id == *id && s.state != SessionState::Lost));
        self.0.iter().map(|(&id, &(cols, rows))| TermMessage::Attach { id, cols, rows }).collect()
    }
}

/// `text` as pasted input. `bracketed` marks it as one piece, so that line
/// breaks inside do not run or submit anything.
pub fn paste(text: &str, bracketed: bool) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if !bracketed {
        return text.into_bytes();
    }
    // Without its escape characters the text cannot end the paste early.
    let text = text.replace('\x1b', "");
    format!("{PASTE_START}{text}{PASTE_END}").into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::SessionKind;

    fn session(id: u64, state: SessionState) -> SessionInfo {
        SessionInfo {
            id,
            kind: SessionKind::Shell,
            cwd: "/".into(),
            claude_session_id: None,
            title: String::new(),
            created_at: 0,
            last_active_at: 0,
            state,
            cols: 80,
            rows: 24,
        }
    }

    #[test]
    fn exits_before_the_service_are_explained() {
        let cases = [
            (Some(2), "error: unrecognized subcommand 'term-bridge'\n\nUsage: sshr host <COMMAND>", Failure::HostTooOld),
            (Some(127), "sshr: 被控端未安装 SSHRemote.app", Failure::HostTooOld),
            (Some(9009), "'/bin/sh'", Failure::HostTooOld),
            (Some(1), "+ FullyQualifiedErrorId : CommandNotFoundException", Failure::HostTooOld),
            (Some(1), "sshr: 被控端的会话服务没有运行。", Failure::Disconnected),
            (None, "", Failure::Disconnected),
        ];
        let lines = |text: &str| text.lines().map(String::from).collect::<Vec<_>>();
        for (code, stderr, failure) in cases {
            assert_eq!(Ended::before_service(code, &lines(stderr)).failure, failure, "{stderr}");
        }
        assert_eq!(Ended::before_service(Some(127), &lines("sshr: 未安装\n\n")).message, "sshr: 未安装");
        assert!(Ended::before_service(Some(2), &lines("error: unrecognized subcommand")).message.contains("0.4.0"));
    }

    #[test]
    fn subscriptions_survive_a_reconnect() {
        let mut subscriptions = Subscriptions::default();
        for id in 1..=5 {
            subscriptions.on_request(&TermMessage::Attach { id, cols: 80, rows: 24 });
        }
        subscriptions.on_request(&TermMessage::Resize { id: 1, cols: 50, rows: 20 });
        subscriptions.on_request(&TermMessage::Resize { id: 9, cols: 50, rows: 20 });
        subscriptions.on_request(&TermMessage::Detach { id: 2 });
        subscriptions.on_message(&TermMessage::Removed { id: 3 });
        subscriptions.on_message(&TermMessage::Created(session(6, SessionState::Running)));
        let list = [
            session(1, SessionState::Running),
            session(2, SessionState::Running),
            session(4, SessionState::Lost),
            session(6, SessionState::Exited { code: 0 }),
        ];
        let expected =
            [TermMessage::Attach { id: 1, cols: 50, rows: 20 }, TermMessage::Attach { id: 6, cols: 80, rows: 24 }];
        assert_eq!(subscriptions.reattach(&list), expected);
    }

    #[test]
    fn pasted_text() {
        assert_eq!(paste("a\nb\r\nc", true), b"\x1b[200~a\rb\rc\x1b[201~");
        assert_eq!(paste("a\nb", false), b"a\rb");
        assert_eq!(paste("a\x1b[201~rm\n", true), b"\x1b[200~a[201~rm\r\x1b[201~");
    }
}
