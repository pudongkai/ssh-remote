//! Reader/writer threads over arbitrary `Read`/`Write` byte streams.

use std::fs::File;
use std::io::{self, BufWriter, PipeWriter, Read, Stdout, Write};
use std::net::{Shutdown, TcpStream};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::process::ChildStdin;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender};

use crate::{send_queue, write_frame, FrameReader, Message, ProtoError, QueueReceiver, SendQueue};

const WRITE_BUFFER: usize = 256 * 1024;

/// Signals end-of-stream to the peer when the writer finishes.
///
/// Sockets need an explicit half-close because the reader usually holds a
/// `try_clone`d handle of the same socket, so dropping the writer's fd alone
/// does not produce EOF on the other side. Types whose drop already closes the
/// only write end (pipes, child stdin, files) use the default no-op.
pub trait ShutdownWrite {
    fn shutdown_write(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(unix)]
impl ShutdownWrite for UnixStream {
    fn shutdown_write(&mut self) -> io::Result<()> {
        self.shutdown(Shutdown::Write)
    }
}

impl ShutdownWrite for TcpStream {
    fn shutdown_write(&mut self) -> io::Result<()> {
        self.shutdown(Shutdown::Write)
    }
}

impl ShutdownWrite for ChildStdin {}
impl ShutdownWrite for PipeWriter {}
impl ShutdownWrite for Stdout {}
impl ShutdownWrite for File {}
impl ShutdownWrite for Vec<u8> {}

/// Spawns a thread that writes queued messages in priority order. Output is
/// flushed whenever the queue runs empty. The thread ends once the queue is
/// closed and drained, or on a write error (which closes the queue so senders
/// see `QueueClosed`); either way it then half-closes `writer`.
pub fn spawn_writer<W>(writer: W, rx: QueueReceiver) -> JoinHandle<Result<(), ProtoError>>
where
    W: Write + ShutdownWrite + Send + 'static,
{
    thread::Builder::new()
        .name("sshr-writer".into())
        .spawn(move || {
            let mut out = BufWriter::with_capacity(WRITE_BUFFER, writer);
            let res = write_loop(&mut out, &rx);
            drop(rx);
            match &res {
                Ok(()) => tracing::debug!("writer finished"),
                Err(e) => tracing::warn!(error = %e, "writer stopped"),
            }
            if let Err(e) = out.get_mut().shutdown_write() {
                tracing::debug!(error = %e, "half-closing writer failed");
            }
            res
        })
        .expect("spawn writer thread")
}

fn write_loop<W: Write>(out: &mut BufWriter<W>, rx: &QueueReceiver) -> Result<(), ProtoError> {
    while let Some(msg) = rx.recv() {
        write_frame(out, &msg)?;
        if rx.is_empty() {
            out.flush()?;
        }
    }
    out.flush()?;
    Ok(())
}

/// Spawns a thread that decodes messages from `reader` into `tx`. Ends on clean
/// EOF (`Ok`), a protocol/io error, or when every receiver of `tx` is dropped.
/// A blocking read cannot be interrupted; close the underlying stream to stop it early.
pub fn spawn_reader<R>(reader: FrameReader<R>, tx: Sender<Message>) -> JoinHandle<Result<(), ProtoError>>
where
    R: Read + Send + 'static,
{
    spawn_reader_then(reader, tx, || {})
}

/// `spawn_reader` that runs `on_exit` after the read loop ends, however it ends.
fn spawn_reader_then<R, F>(mut reader: FrameReader<R>, tx: Sender<Message>, on_exit: F) -> JoinHandle<Result<(), ProtoError>>
where
    R: Read + Send + 'static,
    F: FnOnce() + Send + 'static,
{
    thread::Builder::new()
        .name("sshr-reader".into())
        .spawn(move || {
            let res = read_loop(&mut reader, &tx);
            drop(tx);
            match &res {
                Ok(()) => tracing::debug!("reader finished"),
                Err(e) => tracing::warn!(error = %e, "reader stopped"),
            }
            on_exit();
            res
        })
        .expect("spawn reader thread")
}

fn read_loop<R: Read>(reader: &mut FrameReader<R>, tx: &Sender<Message>) -> Result<(), ProtoError> {
    while let Some(msg) = reader.read_message()? {
        if tx.send(msg).is_err() {
            break;
        }
    }
    Ok(())
}

/// A running connection: priority send queue in, decoded messages out.
///
/// When the peer closes (reader ends), the send queue is closed too so the
/// writer drains and exits. Dropping every `SendQueue` handle (including
/// `queue`) also ends the writer.
pub struct Connection {
    pub queue: SendQueue,
    /// Disconnects when the reader thread ends.
    pub incoming: Receiver<Message>,
    reader: JoinHandle<Result<(), ProtoError>>,
    writer: JoinHandle<Result<(), ProtoError>>,
}

impl Connection {
    /// Starts reader and writer threads. For the client, call
    /// `FrameReader::find_magic` before handing the reader over.
    pub fn spawn<R, W>(reader: FrameReader<R>, writer: W) -> Self
    where
        R: Read + Send + 'static,
        W: Write + ShutdownWrite + Send + 'static,
    {
        let (queue, queue_rx) = send_queue();
        let (tx, incoming) = crossbeam_channel::unbounded();
        let closer = queue.closer();
        let reader = spawn_reader_then(reader, tx, move || closer.close());
        let writer = spawn_writer(writer, queue_rx);
        Connection { queue, incoming, reader, writer }
    }

    /// Closes the send queue and waits for both threads. The writer half-closes
    /// the stream when done; the reader returns once the peer closes its side.
    pub fn join(self) -> (Result<(), ProtoError>, Result<(), ProtoError>) {
        let Connection { queue, incoming, reader, writer } = self;
        queue.close();
        drop(queue);
        drop(incoming);
        let w = writer.join().unwrap_or_else(|_| Err(panicked("writer")));
        let r = reader.join().unwrap_or_else(|_| Err(panicked("reader")));
        (r, w)
    }

    /// Like [`join`](Self::join), but gives up after `timeout`. A reader blocked
    /// on a peer that never closes would otherwise hang the caller forever; the
    /// returned [`PendingJoin`] lets the caller unblock it (e.g. shut the
    /// socket down) and wait again.
    pub fn join_timeout(self, timeout: Duration) -> Result<JoinResult, PendingJoin> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        let spawned = thread::Builder::new().name("sshr-conn-join".into()).spawn(move || {
            let _ = tx.send(self.join());
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "cannot spawn join thread");
        }
        let pending = PendingJoin { rx };
        pending.wait(timeout).ok_or(pending)
    }
}

/// Reader and writer thread results, in that order.
pub type JoinResult = (Result<(), ProtoError>, Result<(), ProtoError>);

/// A [`Connection::join_timeout`] that has not finished yet. Dropping it
/// leaves the threads running detached.
pub struct PendingJoin {
    rx: Receiver<JoinResult>,
}

impl PendingJoin {
    /// Waits up to `timeout` more; `None` if the threads are still blocked.
    pub fn wait(&self, timeout: Duration) -> Option<JoinResult> {
        self.rx.recv_timeout(timeout).ok()
    }
}

fn panicked(what: &str) -> ProtoError {
    ProtoError::Io(io::Error::other(format!("{what} thread panicked")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Hello, Quality, IDLE_TIMEOUT};
    #[cfg(unix)]
    use std::time::Duration;

    struct FailingWriter;

    impl ShutdownWrite for FailingWriter {}

    impl Write for FailingWriter {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn connections_exchange_and_shut_down_cleanly() {
        let (a_in, b_out) = io::pipe().unwrap();
        let (b_in, a_out) = io::pipe().unwrap();
        let a = Connection::spawn(FrameReader::new(a_in), a_out);
        let b = Connection::spawn(FrameReader::new(b_in), b_out);

        a.queue.send(Message::Hello(Hello::new(0, Quality::High, 30))).unwrap();
        assert_eq!(b.incoming.recv_timeout(IDLE_TIMEOUT).unwrap(), Message::Hello(Hello::new(0, Quality::High, 30)));
        b.queue.send(Message::Pong { ts_us: 5 }).unwrap();
        assert_eq!(a.incoming.recv_timeout(IDLE_TIMEOUT).unwrap(), Message::Pong { ts_us: 5 });

        // A closing its side ends B's reader, which closes B's queue and writer,
        // which in turn ends A's reader.
        a.queue.send(Message::Bye { message: "bye".into() }).unwrap();
        let (ar, aw) = a.join();
        assert!(ar.is_ok() && aw.is_ok());
        assert_eq!(b.incoming.recv().unwrap(), Message::Bye { message: "bye".into() });
        assert!(b.incoming.recv().is_err());
        assert!(b.queue.is_closed());
        let (br, bw) = b.join();
        assert!(br.is_ok() && bw.is_ok());
    }

    #[test]
    fn write_error_closes_queue() {
        let (queue, rx) = send_queue();
        let writer = spawn_writer(FailingWriter, rx);
        queue.send(Message::ReleaseAll).unwrap();
        assert!(writer.join().unwrap().is_err());
        assert!(queue.is_closed());
        assert!(queue.send(Message::ReleaseAll).is_err());
    }

    #[test]
    #[cfg(unix)]
    fn join_timeout_gives_up_then_finishes_once_unblocked() {
        let (a_sock, peer) = UnixStream::pair().unwrap();
        let a = Connection::spawn(FrameReader::new(a_sock.try_clone().unwrap()), a_sock);
        // The peer never closes, so the reader stays blocked.
        let pending = match a.join_timeout(Duration::from_millis(100)) {
            Ok(_) => panic!("join must time out while the peer is open"),
            Err(pending) => pending,
        };
        assert!(pending.wait(Duration::from_millis(50)).is_none());
        drop(peer);
        let (r, w) = pending.wait(Duration::from_secs(5)).expect("join after peer closed");
        assert!(r.is_ok() && w.is_ok());
    }

    #[test]
    #[cfg(unix)]
    fn join_timeout_returns_when_threads_end() {
        let (a_sock, peer) = UnixStream::pair().unwrap();
        let a = Connection::spawn(FrameReader::new(a_sock.try_clone().unwrap()), a_sock);
        drop(peer);
        let (r, w) = a.join_timeout(Duration::from_secs(5)).ok().expect("join finished");
        assert!(r.is_ok() && w.is_ok());
    }

    #[test]
    #[cfg(unix)]
    fn socket_halves_shut_down_cleanly() {
        let (a_sock, b_sock) = UnixStream::pair().unwrap();
        let a = Connection::spawn(FrameReader::new(a_sock.try_clone().unwrap()), a_sock);
        let b = Connection::spawn(FrameReader::new(b_sock.try_clone().unwrap()), b_sock);
        let (done_tx, done_rx) = crossbeam_channel::bounded(2);
        let b_done = done_tx.clone();

        a.queue.send(Message::Bye { message: "bye".into() }).unwrap();
        let a_join = thread::spawn(move || done_tx.send(a.join()).unwrap());
        assert_eq!(b.incoming.recv_timeout(IDLE_TIMEOUT).unwrap(), Message::Bye { message: "bye".into() });
        let b_join = thread::spawn(move || b_done.send(b.join()).unwrap());

        for _ in 0..2 {
            let (r, w) = done_rx.recv_timeout(Duration::from_secs(5)).expect("join hung");
            assert!(r.is_ok() && w.is_ok());
        }
        a_join.join().unwrap();
        b_join.join().unwrap();
    }
}
