//! An SSH server and a session service made up here. It runs no commands and
//! has only invented sessions.

use std::collections::VecDeque;
use std::io::{self, Read};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::keys::{Algorithm, HashAlg, PrivateKey};
use russh::server::{self, Auth as Decision, ChannelOpenHandle, Handle, Msg, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId};
use sshr_mobile_core::{Auth, Config, ErrorCode, SessionInfo, SessionKind, SessionState};
use sshr_proto::host_command::{mac_command, TERM_BRIDGE};
use sshr_proto::term::TermHelloAck;
use sshr_proto::{encode_frame, FrameReader, Message, TermMessage, WireMessage};

use super::Proxy;

const PASSWORD: &str = "right";

/// What the remote command does.
#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Service,
    /// Fails like a host app from before terminal sessions.
    OldHost,
    /// Answers like the remote desktop service.
    Desktop,
    /// Accepts the login and then says nothing.
    Silent,
}

/// Answers a request; `None` leaves that to the server.
pub type Script = Box<dyn Fn(&Host, &TermMessage) -> Option<Vec<TermMessage>> + Send + Sync>;

pub struct Host {
    pub mode: Mutex<Mode>,
    pub version: Mutex<String>,
    key: PrivateKey,
    script: Script,
    /// Public keys that may log in.
    pub authorized: Mutex<Vec<String>>,
    /// Passwords received.
    pub passwords: Mutex<Vec<String>>,
    pub sessions: Mutex<Vec<SessionInfo>>,
    /// Requests received, without pings.
    pub requests: Mutex<Vec<TermMessage>>,
    /// Clients that have started the remote command.
    clients: Mutex<Vec<(Handle, ChannelId)>>,
    runtime: tokio::runtime::Handle,
}

impl Host {
    /// Sends a message to all clients. Not for scripts, which run where
    /// nothing may block.
    pub fn push(&self, msg: &TermMessage) {
        let (frame, clients) = (encode_frame(msg).unwrap(), self.clients.lock().unwrap().clone());
        for (client, channel) in clients {
            // Fails for those that are gone.
            let _ = self.runtime.block_on(client.data(channel, frame.clone()));
        }
    }
}

pub fn session(id: u64, state: SessionState) -> SessionInfo {
    SessionInfo {
        id,
        kind: SessionKind::Shell,
        cwd: "/tmp".into(),
        claude_session_id: None,
        title: format!("session {id}"),
        created_at: 1,
        last_active_at: 2,
        state,
        cols: 80,
        rows: 24,
    }
}

struct Connection {
    host: Arc<Host>,
    frames: FrameReader<Buffer, TermMessage>,
}

#[derive(Default)]
struct Buffer(VecDeque<u8>);

impl Read for Buffer {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.0.is_empty() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        self.0.read(out)
    }
}

impl Connection {
    fn answer(&self, msg: TermMessage) -> Vec<TermMessage> {
        if !matches!(msg, TermMessage::Ping { .. } | TermMessage::Hello(_)) {
            self.host.requests.lock().unwrap().push(msg.clone());
        }
        if let Some(answers) = (self.host.script)(&self.host, &msg) {
            return answers;
        }
        match msg {
            TermMessage::Hello(_) => vec![TermMessage::HelloAck(TermHelloAck {
                proto_version: 1,
                host_version: self.host.version.lock().unwrap().clone(),
                home_dir: "/Users/me".into(),
                user: "me".into(),
            })],
            TermMessage::ListSessions => vec![TermMessage::Sessions(self.host.sessions.lock().unwrap().clone())],
            TermMessage::Attach { id, cols, .. } => {
                vec![TermMessage::Snapshot { id, data: format!("screen {id} at {cols}").into_bytes() }]
            }
            TermMessage::Input { id, data } => vec![TermMessage::Output { id, data }],
            TermMessage::Create { kind, cwd, .. } => {
                let mut sessions = self.host.sessions.lock().unwrap();
                let id = sessions.iter().map(|s| s.id + 1).fold(7, u64::max);
                let info = SessionInfo { kind, cwd, ..session(id, SessionState::Running) };
                sessions.push(info.clone());
                vec![
                    TermMessage::SessionChanged(info.clone()),
                    TermMessage::Created(info),
                    TermMessage::Snapshot { id, data: b"new".to_vec() },
                ]
            }
            TermMessage::Close { id } => {
                self.host.sessions.lock().unwrap().retain(|s| s.id != id);
                vec![TermMessage::Removed { id }]
            }
            TermMessage::ListDirs { path } => {
                vec![TermMessage::Dirs { recent: vec!["/a".into()], path, entries: vec!["b".into()] }]
            }
            TermMessage::ListHistory => vec![TermMessage::History(Vec::new())],
            TermMessage::Restart { id } => {
                vec![TermMessage::Error { code: ErrorCode::NoSuchSession, message: format!("没有会话 {id}") }]
            }
            TermMessage::Ping { seq } => vec![TermMessage::Pong { seq }],
            _ => Vec::new(),
        }
    }
}

impl server::Handler for Connection {
    type Error = russh::Error;

    async fn auth_password(&mut self, _user: &str, password: &str) -> Result<Decision, russh::Error> {
        self.host.passwords.lock().unwrap().push(password.into());
        Ok(if password == PASSWORD { Decision::Accept } else { Decision::reject() })
    }

    async fn auth_publickey(&mut self, _user: &str, key: VerifiedPublicKey<'_>) -> Result<Decision, russh::Error> {
        let known =
            |line: &String| russh::keys::PublicKey::from_openssh(line).unwrap().key_data() == key.public_key.key_data();
        let accepted = self.host.authorized.lock().unwrap().iter().any(known);
        Ok(if accepted { Decision::Accept } else { Decision::reject() })
    }

    async fn channel_open_session(
        &mut self,
        _channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), russh::Error> {
        reply.accept().await;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        command: &[u8],
        session: &mut Session,
    ) -> Result<(), russh::Error> {
        assert_eq!(String::from_utf8_lossy(command), mac_command(TERM_BRIDGE));
        session.channel_success(channel)?;
        let mode = *self.host.mode.lock().unwrap();
        self.host.clients.lock().unwrap().push((session.handle(), channel));
        match mode {
            Mode::Service => session.data(channel, [b"Last login: today\n", &TermMessage::MAGIC[..]].concat())?,
            Mode::Desktop => session.data(channel, Message::MAGIC.to_vec())?,
            Mode::Silent => {}
            Mode::OldHost => {
                session.extended_data(
                    channel,
                    1,
                    b"error: unrecognized subcommand 'term-bridge'\n\nUsage: sshr\n".to_vec(),
                )?;
                session.exit_status_request(channel, 2)?;
                session.eof(channel)?;
                session.close(channel)?;
            }
        }
        Ok(())
    }

    async fn data(&mut self, channel: ChannelId, data: &[u8], session: &mut Session) -> Result<(), russh::Error> {
        self.frames.get_mut().0.extend(data);
        while let Ok(Some(msg)) = self.frames.read_message() {
            for reply in self.answer(msg) {
                session.data(channel, encode_frame(&reply).unwrap())?;
            }
        }
        Ok(())
    }
}

pub struct Fake {
    pub host: Arc<Host>,
    /// The client connects through this.
    pub proxy: Proxy,
    _runtime: tokio::runtime::Runtime,
}

impl Fake {
    pub fn start(mode: Mode) -> Fake {
        Self::with_script(mode, Box::new(|_, _| None))
    }

    pub fn with_script(mode: Mode, script: Script) -> Fake {
        let key = PrivateKey::random(&mut russh::keys::key::safe_rng(), Algorithm::Ed25519).unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let host = Arc::new(Host {
            mode: Mutex::new(mode),
            version: Mutex::new("9.9".into()),
            key: key.clone(),
            script,
            authorized: Mutex::default(),
            passwords: Mutex::default(),
            sessions: Mutex::new(vec![session(1, SessionState::Running), session(2, SessionState::Exited { code: 0 })]),
            requests: Mutex::default(),
            clients: Mutex::default(),
            runtime: runtime.handle().clone(),
        });
        let mut config = server::Config::default();
        config.keys = vec![key];
        config.auth_rejection_time = Duration::from_millis(10);
        let config = Arc::new(config);
        let socket = runtime.block_on(tokio::net::TcpListener::bind(("127.0.0.1", 0))).unwrap();
        let proxy = Proxy::start(socket.local_addr().unwrap().to_string());
        let accept_host = host.clone();
        runtime.spawn(async move {
            while let Ok((stream, _)) = socket.accept().await {
                let connection =
                    Connection { host: accept_host.clone(), frames: FrameReader::for_messages(Buffer::default()) };
                let config = config.clone();
                tokio::spawn(async move {
                    if let Ok(running) = server::run_stream(config, stream, connection).await {
                        let _ = running.await;
                    }
                });
            }
        });
        Fake { host, proxy, _runtime: runtime }
    }

    pub fn fingerprint(&self) -> String {
        self.host.key.public_key().fingerprint(HashAlg::Sha256).to_string()
    }

    pub fn config(&self) -> Config {
        Config {
            host: "127.0.0.1".into(),
            port: self.proxy.port,
            user: "me".into(),
            auth: Auth::Password { password: PASSWORD.into() },
            host_key: Some(self.fingerprint()),
            device_name: "test".into(),
        }
    }
}
