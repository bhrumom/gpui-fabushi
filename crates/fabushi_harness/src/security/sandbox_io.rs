//! Bounded subprocess stream collection and Unix process-group termination helpers
//! shared by [`super`].

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::oneshot;

const STREAM_CHUNK_BYTES: usize = 4096;
pub(super) const STREAM_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Resolves ONLY when at least one pipe actually emits a first byte (`Ok(())`).
/// If one or both pipes close with EOF (0 bytes), this future remains pending so `wait_fut`,
/// `first_byte_timeout`, or `total_timeout` decides cleanly.
pub(super) async fn await_any_first_byte(
    mut rx_out: oneshot::Receiver<()>,
    mut rx_err: oneshot::Receiver<()>,
) {
    tokio::select! {
        res = &mut rx_out => {
            if res.is_ok() {
                return;
            }
            if rx_err.await.is_ok() {
                return;
            }
        }
        res = &mut rx_err => {
            if res.is_ok() {
                return;
            }
            if rx_out.await.is_ok() {
                return;
            }
        }
    }
    std::future::pending::<()>().await;
}

pub(super) async fn drain_bounded_task(
    mut handle: tokio::task::JoinHandle<()>,
    shared: &Arc<Mutex<(Vec<u8>, bool)>>,
    pgid: Option<u32>,
) -> (Vec<u8>, bool) {
    let mut drain_timed_out = false;
    match tokio::time::timeout(STREAM_DRAIN_TIMEOUT, &mut handle).await {
        Ok(Ok(())) => {}
        Ok(Err(join_err)) => {
            tracing::warn!(error = %join_err, "sandbox stream reader task failed");
            drain_timed_out = true;
        }
        Err(_) => {
            // An orphaned descendant may still be holding the pipe open; kill pgid and abort task.
            if let Some(pid) = pgid {
                kill_pid_group(pid);
            }
            handle.abort();
            drain_timed_out = true;
        }
    }
    let mut guard = shared.lock();
    let bytes = std::mem::take(&mut guard.0);
    let truncated = guard.1 || drain_timed_out;
    (bytes, truncated)
}

#[cfg(unix)]
pub(super) fn kill_pid_group(pid: u32) {
    if pid == 0 {
        return;
    }
    let pgid = pid as libc::pid_t;
    if pgid > 0 {
        // SAFETY: `pgid` was created with `process_group(0)` for this child process.
        unsafe {
            let _ = libc::killpg(pgid, libc::SIGKILL);
        }
    }
}

#[cfg(not(unix))]
pub(super) fn kill_pid_group(_pid: u32) {}

pub(super) async fn read_stream_bounded<R: AsyncRead + Unpin>(
    mut reader: R,
    max_bytes: usize,
    mut first_byte_tx: Option<oneshot::Sender<()>>,
    shared: Arc<Mutex<(Vec<u8>, bool)>>,
) {
    let mut chunk = [0u8; STREAM_CHUNK_BYTES];

    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                if let Some(tx) = first_byte_tx.take() {
                    let _ = tx.send(());
                }
                let mut guard = shared.lock();
                if guard.0.len() < max_bytes {
                    let remaining = max_bytes - guard.0.len();
                    let take = n.min(remaining);
                    guard.0.extend_from_slice(&chunk[..take]);
                    if take < n {
                        guard.1 = true;
                    }
                } else {
                    guard.1 = true;
                }
            }
            Err(err) => {
                tracing::debug!(error = %err, "sandbox stream read ended with IO error");
                break;
            }
        }
    }
}
