//! Keeps a client connected.

use std::future::Future;
use std::pin::pin;
use std::time::Duration;

use sshr_proto::term::client::Ended;
use sshr_proto::term::reconnect::{Failure, Retry};
use tokio::sync::watch;
use tokio::time::{sleep, timeout, Instant};

use crate::client::{Run, NETWORK_GRACE};
use crate::ssh::{self, OpenError};
use crate::ConnectionState;

/// Connects again and again until the task is aborted or trying is pointless.
pub(crate) async fn supervise(run: Run, mut network: watch::Receiver<()>) {
    run.report(ConnectionState::Connecting);
    let mut retry = Retry::default();
    loop {
        let started = Instant::now();
        let host_key = run.host_key();
        let opening = ssh::open(&run.shared.target, host_key.as_deref());
        let (ended, connected_for) = match unless_network_changes(&mut network, opening).await {
            None => {
                tracing::info!("network changed while connecting, starting over");
                retry = Retry::default();
                continue;
            }
            Some(Err(OpenError::UnknownHostKey { fingerprint })) => {
                if run.confirm_host_key(fingerprint).await {
                    continue;
                }
                (Ended::new(Failure::HostKeyMismatch, "没有确认被控端的主机密钥"), Duration::ZERO)
            }
            Some(Err(OpenError::Ended(ended))) => (ended, Duration::ZERO),
            Some(Ok(link)) => {
                let connected = Instant::now();
                let end = run.talk(link, &mut network).await;
                if end.network_changed {
                    retry = Retry::default();
                }
                (end.ended, connected.elapsed())
            }
        };
        tracing::warn!(failure = ?ended.failure, message = ended.message, ?connected_for, "connection ended");
        if !ended.failure.should_retry() {
            run.fail(ended);
            return;
        }
        run.report(ConnectionState::Reconnecting { reason: ended.message });
        let wait = retry.next(started.elapsed(), connected_for);
        tokio::select! {
            () = sleep(wait) => {}
            _ = network.changed() => retry = Retry::default(),
        }
    }
}

/// Runs `work`. If the network changes from now on it must finish soon after
/// that, or `None` is returned: it may be waiting for answers that were sent
/// to the old address.
async fn unless_network_changes<T>(network: &mut watch::Receiver<()>, work: impl Future<Output = T>) -> Option<T> {
    network.mark_unchanged();
    let mut work = pin!(work);
    tokio::select! {
        result = &mut work => return Some(result),
        _ = network.changed() => {}
    }
    timeout(NETWORK_GRACE, work).await.ok()
}
