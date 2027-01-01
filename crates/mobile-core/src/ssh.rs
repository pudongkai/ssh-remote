//! One SSH connection that runs the bridge to the session service.

use std::collections::VecDeque;
use std::io::{self, Read};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::client::{self, AuthResult, Handle, Msg};
use russh::keys::{PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf, Disconnect};
use sshr_proto::host_command::{mac_command, TERM_BRIDGE};
use sshr_proto::term::client::Ended;
use sshr_proto::term::reconnect::Failure;
use sshr_proto::{encode_frame, FrameReader, ProtoError, TermMessage};
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::keys::fingerprint;

const TCP_TIMEOUT: Duration = Duration::from_secs(10);

/// Time to agree on keys, log in and reach the session service, which may
/// have to be started first.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(20);

/// Ends the connection's own task if the host falls silent. That task does
/// not notice a dropped `Link` while it waits for the host. Longer than
/// `IDLE_TIMEOUT`, which ends a connection in use.
const ABANDON_AFTER: Duration = Duration::from_secs(30);

/// SSH's number for stderr data.
const STDERR: u32 = 1;

/// The end of stderr that is kept to explain a failure.
const STDERR_LIMIT: usize = 8 * 1024;

pub(crate) enum Credentials {
    Key(PrivateKeyWithHashAlg),
    Password(String),
}

pub(crate) struct Target {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub credentials: Credentials,
}

/// Why no connection was made.
#[derive(Debug)]
pub(crate) enum OpenError {
    /// The host presented this key, and none is known for it yet.
    UnknownHostKey { fingerprint: String },
    Ended(Ended),
}

impl From<Ended> for OpenError {
    fn from(ended: Ended) -> OpenError {
        OpenError::Ended(ended)
    }
}

/// A channel on which the session service has answered. Dropping it closes
/// the connection.
pub(crate) struct Link {
    pub incoming: Incoming,
    pub outgoing: Outgoing,
    /// Keeps the connection open.
    _handle: Handle<HostKeyCheck>,
}

/// Logs in and waits for the first bytes of the session service. `host_key`
/// is the fingerprint the host must have.
pub(crate) async fn open(target: &Target, host_key: Option<&str>) -> Result<Link, OpenError> {
    let stream = timeout(TCP_TIMEOUT, TcpStream::connect((target.host.as_str(), target.port)))
        .await
        .map_err(|_| Ended::disconnected("连接超时，请检查网络和地址"))?
        .map_err(|e| Ended::disconnected(format!("连不上 {}:{}：{e}", target.host, target.port)))?;
    // Keystrokes are small packets that must not wait for each other.
    if let Err(e) = stream.set_nodelay(true) {
        tracing::warn!(error = %e, "cannot disable Nagle's algorithm");
    }
    timeout(LOGIN_TIMEOUT, start_bridge(stream, target, host_key)).await.map_err(|_| Ended::disconnected("登录超时"))?
}

async fn start_bridge(stream: TcpStream, target: &Target, host_key: Option<&str>) -> Result<Link, OpenError> {
    let mut handle = handshake(stream, host_key).await?;
    log_in(&mut handle, target).await?;
    let channel = handle.channel_open_session().await.map_err(broken)?;
    channel.exec(true, mac_command(TERM_BRIDGE)).await.map_err(broken)?;
    let (read, write) = channel.split();
    let mut incoming = Incoming::new(read);
    incoming.await_service().await?;
    Ok(Link { incoming, outgoing: Outgoing(write), _handle: handle })
}

fn broken(e: russh::Error) -> Ended {
    Ended::disconnected(format!("SSH 连接已断开：{e}"))
}

/// Compares the host's key with the known one and notes what it was.
struct HostKeyCheck {
    known: Option<String>,
    presented: Arc<Mutex<Option<String>>>,
}

impl client::Handler for HostKeyCheck {
    type Error = russh::Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, russh::Error> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = key else { return Ok(false) };
        let presented = fingerprint(key);
        let accepted = self.known.as_ref() == Some(&presented);
        *self.presented.lock().unwrap_or_else(|e| e.into_inner()) = Some(presented);
        Ok(accepted)
    }
}

/// Agrees on session keys. An unknown host is left again before logging in,
/// so the user can take any time to compare the fingerprint.
async fn handshake(stream: TcpStream, host_key: Option<&str>) -> Result<Handle<HostKeyCheck>, OpenError> {
    let presented = Arc::<Mutex<Option<String>>>::default();
    let check = HostKeyCheck { known: host_key.map(String::from), presented: presented.clone() };
    let mut config = client::Config::default();
    config.inactivity_timeout = Some(ABANDON_AFTER);
    let error = match client::connect_stream(Arc::new(config), stream, check).await {
        Ok(handle) => return Ok(handle),
        Err(e) => e,
    };
    let presented = presented.lock().unwrap_or_else(|e| e.into_inner()).take();
    match (error, presented, host_key) {
        (russh::Error::UnknownKey, Some(fingerprint), None) => Err(OpenError::UnknownHostKey { fingerprint }),
        (russh::Error::UnknownKey, Some(fingerprint), Some(_)) => {
            let message = format!("被控端的主机密钥和以前确认的不一致，已拒绝连接。现在的指纹是 {fingerprint}");
            Err(Ended::new(Failure::HostKeyMismatch, message).into())
        }
        (error, ..) => Err(broken(error).into()),
    }
}

async fn log_in(handle: &mut Handle<HostKeyCheck>, target: &Target) -> Result<(), Ended> {
    let (result, rejected) = match &target.credentials {
        Credentials::Key(key) => (
            handle.authenticate_publickey(&target.user, key.clone()).await,
            "登录失败：请检查用户名，并确认公钥已经加到被控端的 ~/.ssh/authorized_keys",
        ),
        Credentials::Password(password) => {
            (handle.authenticate_password(&target.user, password).await, "登录失败：用户名或密码不对")
        }
    };
    match result.map_err(broken)? {
        AuthResult::Success => Ok(()),
        // A connection lost while logging in is reported as a failure too.
        AuthResult::Failure { .. } if handle.is_closed() => Err(Ended::disconnected("登录时连接断开")),
        AuthResult::Failure { remaining_methods, .. } => {
            tracing::warn!(user = target.user, ?remaining_methods, "login refused");
            let _ = handle.disconnect(Disconnect::ByApplication, "", "").await;
            Err(Ended::new(Failure::AuthFailed, rejected))
        }
    }
}

/// Bytes received and not decoded yet. Reports `WouldBlock` when empty.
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

/// `None` if more bytes are needed.
fn if_complete<T>(result: Result<T, ProtoError>) -> Result<Option<T>, ProtoError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(ProtoError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
        Err(e) => Err(e),
    }
}

/// Messages of the host.
pub(crate) struct Incoming {
    channel: ChannelReadHalf,
    frames: FrameReader<Buffer, TermMessage>,
    stderr: Vec<u8>,
    exit_code: Option<i32>,
}

impl Incoming {
    fn new(channel: ChannelReadHalf) -> Incoming {
        Incoming { channel, frames: FrameReader::for_messages(Buffer::default()), stderr: Vec::new(), exit_code: None }
    }

    async fn await_service(&mut self) -> Result<(), Ended> {
        loop {
            match if_complete(self.frames.find_magic()) {
                Ok(Some(skipped)) => {
                    tracing::info!(skipped, "session service answered");
                    return Ok(());
                }
                Ok(None) => {}
                Err(ProtoError::WrongChannel) => return Err(Ended::wrong_channel()),
                Err(e) => return Err(Ended::disconnected(format!("被控端没有按协议应答：{e}"))),
            }
            if !self.receive().await {
                let stderr = String::from_utf8_lossy(&self.stderr);
                let lines: Vec<String> = stderr.lines().map(String::from).collect();
                tracing::warn!(exit_code = ?self.exit_code, %stderr, "the bridge ended without reaching the service");
                return Err(Ended::before_service(self.exit_code, &lines));
            }
        }
    }

    /// Waits until something arrives; returns whether the channel is still open.
    /// Can be cancelled without losing data.
    pub async fn receive(&mut self) -> bool {
        match self.channel.wait().await {
            Some(ChannelMsg::Data { data }) => self.frames.get_mut().0.extend(data.iter()),
            Some(ChannelMsg::ExtendedData { data, ext: STDERR }) => {
                self.stderr.extend_from_slice(&data);
                let excess = self.stderr.len().saturating_sub(STDERR_LIMIT);
                self.stderr.drain(..excess);
            }
            Some(ChannelMsg::ExitStatus { exit_status }) => self.exit_code = i32::try_from(exit_status).ok(),
            Some(ChannelMsg::Close) | None => return false,
            Some(_) => {}
        }
        true
    }

    /// The next message that has arrived completely.
    pub fn next_message(&mut self) -> Result<Option<TermMessage>, ProtoError> {
        if_complete(self.frames.read_message()).map(Option::flatten)
    }
}

/// Sends messages to the host.
pub(crate) struct Outgoing(ChannelWriteHalf<Msg>);

impl Outgoing {
    pub async fn send(&self, msg: &TermMessage) -> Result<(), Ended> {
        let frame = encode_frame(msg).map_err(|e| Ended::disconnected(format!("发送失败：{e}")))?;
        self.0.data_bytes(frame).await.map_err(broken)
    }
}
