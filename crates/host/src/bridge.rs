//! `bridge`: run by sshd; copies stdin to the host socket and the socket to
//! stdout without parsing anything.

use std::fs::File;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use sshr_proto::crossbeam_channel;

/// After stdin closes, how long to wait for the host to finish sending.
const DRAIN_GRACE: Duration = Duration::from_secs(5);

enum Side {
    /// stdin → socket finished.
    Upstream(io::Result<u64>),
    /// socket → stdout finished.
    Downstream(io::Result<u64>),
}

/// Forwards until the host side closes, or stdin closes and the host then finishes.
pub fn run_bridge(path: &Path) -> Result<()> {
    let socket = UnixStream::connect(path)
        .with_context(|| format!("connect {} (is `sshr-host serve` running?)", path.display()))?;
    let stdin = File::from(io::stdin().as_fd().try_clone_to_owned()?);
    let stdout = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    let (tx, rx) = crossbeam_channel::bounded(2);

    let mut sock_up = socket.try_clone()?;
    let up_tx = tx.clone();
    thread::spawn(move || {
        let res = pump(stdin, &mut sock_up);
        // Half-close so the host sees EOF while its replies can still arrive.
        let _ = sock_up.shutdown(Shutdown::Write);
        let _ = up_tx.send(Side::Upstream(res));
    });
    thread::spawn(move || {
        let _ = tx.send(Side::Downstream(pump(socket, stdout)));
    });

    match rx.recv().context("bridge threads vanished")? {
        Side::Downstream(res) => log_end("socket", res),
        Side::Upstream(res) => {
            log_end("stdin", res);
            if let Ok(Side::Downstream(res)) = rx.recv_timeout(DRAIN_GRACE) {
                log_end("socket", res);
            }
        }
    }
    Ok(())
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
