//! Asks a running session service what it runs, as a client on this computer.

use std::thread;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use sshr_proto::crossbeam_channel::bounded;
use sshr_proto::local_ipc::{Endpoint, LocalStream};
use sshr_proto::term::{ClientKind, SessionState, TermHello};
use sshr_proto::{write_frame, FrameReader, TermMessage};

/// A service that takes longer counts as not answering.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);

/// Number of sessions whose program is still running. Fails if the service
/// at `endpoint` does not tell.
pub fn running_sessions(endpoint: &Endpoint) -> Result<usize> {
    let stream = LocalStream::connect(endpoint).with_context(|| format!("connect to {endpoint}"))?;
    let connection = stream.try_clone()?;
    let (tx, rx) = bounded(1);
    thread::Builder::new().name("sshr-term-query".into()).spawn(move || {
        let _ = tx.send(ask(stream));
    })?;
    let answer = rx.recv_timeout(ANSWER_TIMEOUT);
    // Also ends the thread if it still waits for an answer.
    let _ = connection.shutdown();
    answer.context("no answer from the session service")?
}

fn ask(mut stream: LocalStream) -> Result<usize> {
    let mut reader = FrameReader::<_, TermMessage>::for_messages(stream.try_clone()?);
    reader.find_magic()?;
    write_frame(&mut stream, &TermMessage::Hello(TermHello::new("local query", ClientKind::Desktop)))?;
    write_frame(&mut stream, &TermMessage::ListSessions)?;
    while let Some(msg) = reader.read_message()? {
        match msg {
            TermMessage::Sessions(list) => return Ok(list.iter().filter(|s| s.state == SessionState::Running).count()),
            TermMessage::Error { code, message } => bail!("{code:?}: {message}"),
            _ => {}
        }
    }
    bail!("the session service closed the connection")
}
