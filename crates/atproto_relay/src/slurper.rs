//! Multi-PDS upstream WebSocket `Slurper` managing persistent `subscribeRepos` connections,
//! sliding-window rate limits, cursor checkpointing, and exponential backoff reconnects.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use tokio::task::JoinHandle;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use atproto_core::lexicon::com_atproto::sync::{
    FirehoseFrame, HostStatus, SubscribeReposMessage, decode_firehose_frame,
};

use crate::security::is_domain_banned;
use crate::service::RelayService;

/// Manages background upstream WebSocket tasks consuming `com.atproto.sync.subscribeRepos` from PDS hosts.
#[derive(Clone, Default)]
pub struct Slurper {
    tasks: Arc<Mutex<HashMap<String, JoinHandle<()>>>>,
}

impl Slurper {
    /// Creates an empty upstream slurper registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts (or ensures running) an upstream WebSocket consumer task for normalized `hostname`.
    pub fn ensure_host_task(&self, service: RelayService, hostname: String) {
        let mut map = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = map.get(&hostname)
            && !existing.is_finished()
        {
            return;
        }
        let host_key = hostname.clone();
        let handle = tokio::spawn(run_host_slurper(service, hostname));
        map.insert(host_key, handle);
    }

    /// Immediately aborts and removes the upstream WebSocket task for `hostname` (if running).
    pub fn stop_host(&self, hostname: &str) {
        if let Some(handle) = self
            .tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(hostname)
        {
            handle.abort();
        }
    }

    /// Aborts all active upstream WebSocket tasks (called during graceful shutdown).
    pub fn stop_all(&self) {
        let mut map = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        for (_, handle) in map.drain() {
            handle.abort();
        }
    }

    /// Returns the list of currently active (non-finished) upstream PDS hostnames.
    pub fn active_upstreams(&self) -> Vec<String> {
        let mut map = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, h| !h.is_finished());
        let mut hosts: Vec<String> = map.keys().cloned().collect();
        hosts.sort();
        hosts
    }
}

async fn run_host_slurper(service: RelayService, hostname: String) {
    const MAX_UNTRUSTED_FAILURES: u32 = 8;
    let mut backoff_ms: u64 = 200;
    let mut consecutive_failures: u32 = 0;

    loop {
        let host_record = match service.store().get_host(&hostname) {
            Ok(Some(rec)) => rec,
            Ok(None) => return,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                backoff_ms = (backoff_ms * 2).min(10_000);
                continue;
            }
        };

        if host_record.status == HostStatus::Banned {
            return;
        }
        if let Ok(bans) = service.store().banned_domain_names()
            && is_domain_banned(&hostname, &bans)
        {
            let _ = service.store().update_host_status(&hostname, HostStatus::Banned);
            return;
        }

        let scheme = if service.config().dev_mode { "ws" } else { "wss" };
        let ws_url = format!(
            "{scheme}://{hostname}/xrpc/com.atproto.sync.subscribeRepos?cursor={}",
            host_record.last_seq
        );

        if let Err(err) =
            crate::security::validate_outbound_url_with_dns(&ws_url, service.config().dev_mode)
                .await
        {
            tracing::warn!(
                host = %hostname,
                error = %err,
                "blocked or unresolvable upstream PDS host in slurper DNS-SSRF guard"
            );
            let _ = service.store().update_host_status(&hostname, HostStatus::Offline);
            if matches!(err, crate::error::RelayError::InvalidRequest(_)) {
                return;
            }
            consecutive_failures = consecutive_failures.saturating_add(1);
            if !host_record.trusted && consecutive_failures >= MAX_UNTRUSTED_FAILURES {
                return;
            }
            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
            backoff_ms = (backoff_ms * 2).min(10_000);
            continue;
        }

        match connect_async(&ws_url).await {
            Ok((mut ws_stream, _)) => {
                backoff_ms = 200;
                consecutive_failures = 0;
                let _ = service.store().update_host_status(&hostname, HostStatus::Active);

                while let Some(frame_res) = ws_stream.next().await {
                    // Re-check ban state so `/admin/pds/block` or domain ban halts promptly.
                    if let Ok(Some(cur)) = service.store().get_host(&hostname)
                        && cur.status == HostStatus::Banned
                    {
                        return;
                    }

                    match frame_res {
                        Ok(WsMessage::Binary(bytes)) => {
                            match decode_firehose_frame(&bytes) {
                                Ok(FirehoseFrame::Message(msg)) => {
                                    let upstream_seq = extract_message_seq(&msg);
                                    if matches!(msg, SubscribeReposMessage::Info(_)) {
                                        continue;
                                    }

                                    let limits = service
                                        .store()
                                        .get_host(&hostname)
                                        .ok()
                                        .flatten()
                                        .map(|h| h.rate_limits())
                                        .unwrap_or(service.config().baseline_limits);

                                    if let Err(win) =
                                        service.limiter().check_and_record(&hostname, limits)
                                    {
                                        tracing::warn!(
                                            host = %hostname,
                                            window = %win,
                                            "upstream PDS exceeded sliding-window rate limit"
                                        );
                                        let _ = service
                                            .store()
                                            .update_host_status(&hostname, HostStatus::Throttled);
                                        continue;
                                    }

                                    match service.ingest_local_event(&hostname, &msg, None).await {
                                        Ok(_) => {
                                            if let Some(seq) = upstream_seq {
                                                let _ = service
                                                    .store()
                                                    .update_host_last_seq(&hostname, seq);
                                            }
                                        }
                                        Err(err) => {
                                            tracing::warn!(
                                                host = %hostname,
                                                error = %err,
                                                "rejected upstream firehose event"
                                            );
                                            if let Some(seq) = upstream_seq {
                                                let _ = service
                                                    .store()
                                                    .update_host_last_seq(&hostname, seq);
                                            }
                                        }
                                    }
                                }
                                Ok(FirehoseFrame::Error(err_frame)) => {
                                    tracing::warn!(
                                        host = %hostname,
                                        error = %err_frame.error,
                                        message = ?err_frame.message,
                                        "upstream PDS returned firehose error frame"
                                    );
                                    if err_frame.error == "FutureCursor" {
                                        let _ = service.store().update_host_last_seq(&hostname, 0);
                                    }
                                    break;
                                }
                                Err(err) => {
                                    tracing::warn!(
                                        host = %hostname,
                                        error = %err,
                                        "malformed binary DRISL-CBOR frame from upstream PDS"
                                    );
                                    break;
                                }
                            }
                        }
                        Ok(WsMessage::Ping(_)) | Ok(WsMessage::Pong(_)) | Ok(WsMessage::Text(_)) => {}
                        Ok(WsMessage::Close(_)) | Err(_) => break,
                        Ok(WsMessage::Frame(_)) => {}
                    }
                }

                if let Ok(Some(cur)) = service.store().get_host(&hostname)
                    && cur.status != HostStatus::Banned
                    && cur.status != HostStatus::Throttled
                {
                    let _ = service.store().update_host_status(&hostname, HostStatus::Offline);
                }
            }
            Err(err) => {
                tracing::debug!(
                    host = %hostname,
                    error = %err,
                    "failed connecting to upstream PDS subscribeRepos; retrying"
                );
                if let Ok(Some(cur)) = service.store().get_host(&hostname)
                    && cur.status != HostStatus::Banned
                {
                    let _ = service.store().update_host_status(&hostname, HostStatus::Offline);
                }
                consecutive_failures = consecutive_failures.saturating_add(1);
                if !host_record.trusted && consecutive_failures >= MAX_UNTRUSTED_FAILURES {
                    return;
                }
            }
        }

        tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
        backoff_ms = (backoff_ms * 2).min(15_000);
    }
}

fn extract_message_seq(msg: &SubscribeReposMessage) -> Option<i64> {
    match msg {
        SubscribeReposMessage::Commit(c) => Some(c.seq),
        SubscribeReposMessage::Sync(s) => Some(s.seq),
        SubscribeReposMessage::Identity(i) => Some(i.seq),
        SubscribeReposMessage::Account(a) => Some(a.seq),
        SubscribeReposMessage::Info(_) => None,
    }
}
