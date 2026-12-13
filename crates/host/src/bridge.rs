//! `bridge`: run by sshd; copies stdin to the host's local channel and the
//! channel to stdout without parsing anything.

use std::fs::File;
use std::io::{self, Read, Write};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use sshr_proto::crossbeam_channel;
use sshr_proto::local_ipc::{Endpoint, LocalStream};
use sshr_proto::ShutdownWrite;

/// After stdin closes, how long to wait for the host to finish sending.
///
/// Unix half-closes the socket, so the host sees EOF while its last replies
/// can still arrive. Named pipes cannot half-close; on Windows stdin ending
/// means the client is gone anyway, so the bridge closes the pipe and exits
/// right away, and the host sees EOF from that.
const DRAIN_GRACE: Duration = if cfg!(windows) { Duration::ZERO } else { Duration::from_secs(5) };

enum Side {
    /// stdin → host finished.
    Upstream(io::Result<u64>),
    /// host → stdout finished.
    Downstream(io::Result<u64>),
}

/// Forwards until the host side closes, or stdin closes and the host then finishes.
pub fn run_bridge(endpoint: &Endpoint) -> Result<()> {
    let socket = LocalStream::connect(endpoint)
        .with_context(|| format!("connect {endpoint} (is `sshr-host serve` running?)"))?;
    let (stdin, stdout) = stdio_files()?;
    let (tx, rx) = crossbeam_channel::bounded(2);

    let mut sock_up = socket.try_clone()?;
    let up_tx = tx.clone();
    thread::spawn(move || {
        let res = pump(stdin, &mut sock_up);
        let _ = sock_up.shutdown_write();
        let _ = up_tx.send(Side::Upstream(res));
    });
    thread::spawn(move || {
        let _ = tx.send(Side::Downstream(pump(socket, stdout)));
    });

    match rx.recv().context("bridge threads vanished")? {
        Side::Downstream(res) => log_end("host", res),
        Side::Upstream(res) => {
            log_end("stdin", res);
            if let Ok(Side::Downstream(res)) = rx.recv_timeout(DRAIN_GRACE) {
                log_end("host", res);
            }
        }
    }
    Ok(())
}

/// stdin and stdout as plain files. `Stdin`/`Stdout` add line buffering and
/// locking that only get in the way of the framed binary stream.
pub fn stdio_files() -> io::Result<(File, File)> {
    #[cfg(unix)]
    {
        use std::os::fd::AsFd;
        Ok((File::from(io::stdin().as_fd().try_clone_to_owned()?), File::from(io::stdout().as_fd().try_clone_to_owned()?)))
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsHandle;
        Ok((
            File::from(io::stdin().as_handle().try_clone_to_owned()?),
            File::from(io::stdout().as_handle().try_clone_to_owned()?),
        ))
    }
}

fn pump<R: Read, W: Write>(mut from: R, mut to: W) -> io::Result<u64> {
    let n = io::copy(&mut from, &mut to)?;
    to.flush()?;
    Ok(n)
}

fn log_end(side: &str, res: io::Result<u64>) {
    match res {
        Ok(bytes) => tracing::debug!(side, bytes, "stream ended"),
        Err(e) => tracing::debug!(side, error = %e, "stream failed"),
    }
}
