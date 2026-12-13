//! Zero-copy per-app UDP payload staging store (`UdpPayloadStore`) and pooled connected
//! `127.0.0.1` loopback socket pair executor (`LoopbackUdpPairPool`) for
//! [`super::runtime::HostBridgeDispatcher`].
//!
//! Eliminates repeated 100+ KiB Base64 JSON serialization/decoding and per-RPC OS socket
//! `bind`/`setsockopt`/`close` + Tokio task/timer churn during continuous `.fapp` UDP broadcasts.

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::UdpSocket;
use tokio::time::Instant;

use super::runtime_types::{
    HostBridgeRequest, HostBridgeResponse, RPC_ERR_INTERNAL_ERROR, RPC_ERR_INVALID_PARAMS,
    RPC_ERR_INVALID_REQUEST, RPC_ERR_QUOTA_EXCEEDED,
};
use super::sync_store::{AppStorageStore, StorageNamespace, SyncStoreError};
use crate::security::udp_egress::tune_udp_socket_buffers;

/// Bounded per-dispatcher staged UDP payload LRU limits.
pub(super) const MAX_STAGED_UDP_PAYLOAD_ENTRIES: usize = 32;
pub(super) const MAX_STAGED_UDP_PAYLOAD_TOTAL_BYTES: usize = 8 * 1024 * 1024;

/// Safe loopback datagram payload ceiling for `127.0.0.1` (well below macOS `lo0` 16 KiB,
/// Linux `lo` 64 KiB, and Windows loopback limits; WAN public UDP stays at 1,400 B).
pub(super) const LOOPBACK_UDP_DATAGRAM_BYTES: usize = 8_192;
pub(super) const LOOPBACK_SOCKET_BUF_BYTES: usize = 1024 * 1024;

const MAX_POOLED_LOOPBACK_PAIRS: usize = 4;
const LOOPBACK_SEND_BATCH: usize = 8;
const LOOPBACK_YIELD_STRIDE: usize = 32;
const LOOPBACK_MAX_STALE_DRAIN_PACKETS: usize = 512;
const LOOPBACK_TOTAL_TIMEOUT: Duration = Duration::from_millis(2_000);
const LOOPBACK_INITIAL_WAIT_TIMEOUT: Duration = Duration::from_millis(250);
const LOOPBACK_TAIL_WAIT_TIMEOUT: Duration = Duration::from_millis(12);

/// Returns `true` when an OS UDP send/recv error reflects transient kernel buffer pressure
/// (`WouldBlock`, `Interrupted`, `ENOBUFS`, or `EAGAIN`).
pub(super) fn is_transient_udp_buffer_err(err: &std::io::Error) -> bool {
    if matches!(
        err.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
    ) {
        return true;
    }
    matches!(err.raw_os_error(), Some(11 | 35 | 55 | 105 | 10035 | 10055))
}

/// Metadata returned when staging an immutable payload buffer via `net.udp.stagePayload`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StagedUdpPayloadInfo {
    pub payload_ref: String,
    pub bytes: usize,
    pub sha256: String,
}

struct StagedUdpPayloadEntry {
    bytes: Arc<[u8]>,
    last_access_tick: u64,
}

#[derive(Default)]
struct UdpPayloadStoreInner {
    /// Strict two-level map `app_id -> payload_ref -> entry` so cross-app reads are impossible
    /// and lookups borrow `&str` with zero heap allocations.
    by_app: HashMap<String, HashMap<String, StagedUdpPayloadEntry>>,
    entry_count: usize,
    total_bytes: usize,
    access_tick: u64,
}

/// Bounded per-app-isolated LRU cache of immutable `Arc<[u8]>` payloads for `net.udp.*` RPCs.
pub(super) struct UdpPayloadStore {
    max_entries: usize,
    max_total_bytes: usize,
    inner: Mutex<UdpPayloadStoreInner>,
}

impl Default for UdpPayloadStore {
    fn default() -> Self {
        Self::new()
    }
}

impl UdpPayloadStore {
    pub(super) fn new() -> Self {
        Self::with_limits(
            MAX_STAGED_UDP_PAYLOAD_ENTRIES,
            MAX_STAGED_UDP_PAYLOAD_TOTAL_BYTES,
        )
    }

    pub(super) fn with_limits(max_entries: usize, max_total_bytes: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            max_total_bytes: max_total_bytes.max(1),
            inner: Mutex::new(UdpPayloadStoreInner::default()),
        }
    }

    /// Stages `bytes` under `app_id` and returns its deterministic content-addressed handle.
    pub(super) fn stage(&self, app_id: &str, bytes: Vec<u8>) -> StagedUdpPayloadInfo {
        let sha256 = hex::encode(Sha256::digest(&bytes));
        let payload_ref = format!("udp_{}", &sha256[..24]);
        let byte_len = bytes.len();

        let mut guard = self.inner.lock();
        let state = &mut *guard;
        let next_tick = state.access_tick.wrapping_add(1);
        state.access_tick = next_tick;

        if let Some(app_entries) = state.by_app.get_mut(app_id)
            && let Some(existing) = app_entries.get_mut(&payload_ref)
            && existing.bytes.as_ref() == bytes.as_slice()
        {
            existing.last_access_tick = next_tick;
            return StagedUdpPayloadInfo {
                payload_ref,
                bytes: byte_len,
                sha256,
            };
        }

        if let Some(app_entries) = state.by_app.get_mut(app_id)
            && let Some(replaced) = app_entries.remove(&payload_ref)
        {
            state.entry_count = state.entry_count.saturating_sub(1);
            state.total_bytes = state.total_bytes.saturating_sub(replaced.bytes.len());
        }

        while state.entry_count > 0
            && (state.entry_count >= self.max_entries
                || state.total_bytes.saturating_add(byte_len) > self.max_total_bytes)
        {
            let Some((evict_app, evict_ref)) = find_lru_entry(&state.by_app) else {
                break;
            };
            let mut remove_app_bucket = false;
            if let Some(bucket) = state.by_app.get_mut(&evict_app) {
                if let Some(evicted) = bucket.remove(&evict_ref) {
                    state.entry_count = state.entry_count.saturating_sub(1);
                    state.total_bytes = state.total_bytes.saturating_sub(evicted.bytes.len());
                }
                remove_app_bucket = bucket.is_empty();
            }
            if remove_app_bucket {
                state.by_app.remove(&evict_app);
            }
        }

        let arc_bytes: Arc<[u8]> = Arc::from(bytes);
        let bucket = state.by_app.entry(app_id.to_string()).or_default();
        bucket.insert(
            payload_ref.clone(),
            StagedUdpPayloadEntry {
                bytes: arc_bytes,
                last_access_tick: next_tick,
            },
        );
        state.entry_count = state.entry_count.saturating_add(1);
        state.total_bytes = state.total_bytes.saturating_add(byte_len);

        StagedUdpPayloadInfo {
            payload_ref,
            bytes: byte_len,
            sha256,
        }
    }

    /// Zero-allocation lookup of a staged payload strictly scoped to `app_id`.
    pub(super) fn get(&self, app_id: &str, payload_ref: &str) -> Option<Arc<[u8]>> {
        let mut guard = self.inner.lock();
        let state = &mut *guard;
        let next_tick = state.access_tick.wrapping_add(1);
        let entry = state.by_app.get_mut(app_id)?.get_mut(payload_ref)?;
        entry.last_access_tick = next_tick;
        let out = Arc::clone(&entry.bytes);
        state.access_tick = next_tick;
        Some(out)
    }

    #[cfg(test)]
    pub(super) fn stats(&self) -> (usize, usize) {
        let guard = self.inner.lock();
        (guard.entry_count, guard.total_bytes)
    }
}

fn find_lru_entry(
    by_app: &HashMap<String, HashMap<String, StagedUdpPayloadEntry>>,
) -> Option<(String, String)> {
    let mut oldest: Option<(&str, &str, u64)> = None;
    for (app_id, bucket) in by_app {
        for (payload_ref, entry) in bucket {
            match oldest {
                None => oldest = Some((app_id.as_str(), payload_ref.as_str(), entry.last_access_tick)),
                Some((_, _, tick)) if entry.last_access_tick < tick => {
                    oldest = Some((app_id.as_str(), payload_ref.as_str(), entry.last_access_tick));
                }
                _ => {}
            }
        }
    }
    oldest.map(|(app, pref, _)| (app.to_string(), pref.to_string()))
}

/// Real OS `127.0.0.1` loopback transfer counters returned by [`LoopbackUdpPairPool`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LoopbackDeliveryStats {
    pub endpoint: String,
    pub rounds_completed: usize,
    pub packets_sent: usize,
    pub bytes_sent: usize,
    pub packets_received: usize,
    pub bytes_received: usize,
    pub failed_packets: usize,
}

struct LoopbackUdpPair {
    sender: UdpSocket,
    receiver: UdpSocket,
    recv_addr: SocketAddr,
    recv_buf: Vec<u8>,
}

impl LoopbackUdpPair {
    async fn bind_connected() -> Result<Self, String> {
        let receiver = UdpSocket::bind("127.0.0.1:0")
            .await
            .map_err(|err| format!("failed to bind local UDP loopback receiver: {err}"))?;
        let recv_addr = receiver
            .local_addr()
            .map_err(|err| format!("failed to resolve local loopback receiver address: {err}"))?;
        let sender = UdpSocket::bind("127.0.0.1:0")
            .await
            .map_err(|err| format!("failed to bind local UDP loopback sender: {err}"))?;
        let sender_addr = sender
            .local_addr()
            .map_err(|err| format!("failed to resolve local loopback sender address: {err}"))?;

        tune_udp_socket_buffers(&receiver, LOOPBACK_SOCKET_BUF_BYTES);
        tune_udp_socket_buffers(&sender, LOOPBACK_SOCKET_BUF_BYTES);

        sender
            .connect(recv_addr)
            .await
            .map_err(|err| format!("failed to connect local UDP loopback sender: {err}"))?;
        receiver
            .connect(sender_addr)
            .await
            .map_err(|err| format!("failed to connect local UDP loopback receiver: {err}"))?;

        Ok(Self {
            sender,
            receiver,
            recv_addr,
            recv_buf: vec![0u8; LOOPBACK_UDP_DATAGRAM_BYTES + 64],
        })
    }

    fn drain_stale(&mut self) {
        for _ in 0..LOOPBACK_MAX_STALE_DRAIN_PACKETS {
            if self.receiver.try_recv(&mut self.recv_buf).is_err() {
                break;
            }
        }
    }

    fn drain_ready(&mut self, packets_received: &mut usize, bytes_received: &mut usize) -> usize {
        let mut drained = 0usize;
        while let Ok(n) = self.receiver.try_recv(&mut self.recv_buf) {
            if n > 0 {
                *packets_received = packets_received.saturating_add(1);
                *bytes_received = bytes_received.saturating_add(n);
                drained += 1;
            }
        }
        drained
    }
}

struct LoopbackPairLease<'a> {
    pool: &'a LoopbackUdpPairPool,
    pair: Option<LoopbackUdpPair>,
    healthy: bool,
}

impl Drop for LoopbackPairLease<'_> {
    fn drop(&mut self) {
        if self.healthy
            && let Some(pair) = self.pair.take()
        {
            let mut idle = self.pool.idle.lock();
            if idle.len() < MAX_POOLED_LOOPBACK_PAIRS {
                idle.push(pair);
            }
        }
    }
}

/// Reusable pool of connected `127.0.0.1` UDP loopback socket pairs.
#[derive(Default)]
pub(super) struct LoopbackUdpPairPool {
    idle: Mutex<Vec<LoopbackUdpPair>>,
    pairs_bound: AtomicU64,
}

impl LoopbackUdpPairPool {
    pub(super) fn new() -> Self {
        Self::default()
    }

    /// Number of OS loopback socket pairs actually bound over the pool's lifetime.
    #[cfg(test)]
    pub(super) fn pairs_bound_count(&self) -> u64 {
        self.pairs_bound.load(Ordering::Relaxed)
    }

    async fn acquire(&self) -> Result<LoopbackPairLease<'_>, String> {
        if let Some(pair) = self.idle.lock().pop() {
            return Ok(LoopbackPairLease {
                pool: self,
                pair: Some(pair),
                healthy: true,
            });
        }
        let pair = LoopbackUdpPair::bind_connected().await?;
        self.pairs_bound.fetch_add(1, Ordering::Relaxed);
        Ok(LoopbackPairLease {
            pool: self,
            pair: Some(pair),
            healthy: true,
        })
    }

    /// Transmits `rounds` real OS `127.0.0.1` UDP loopback cycles over a pooled connected
    /// socket pair using a single-task interleaved non-blocking `try_send` / `try_recv` pump
    /// (zero `tokio::spawn`, zero `oneshot`, zero per-datagram `tokio::time::timeout`).
    pub(super) async fn execute_loopback(
        &self,
        payload: &[u8],
        rounds: usize,
    ) -> Result<LoopbackDeliveryStats, String> {
        let mut lease = self.acquire().await?;
        let pair = lease
            .pair
            .as_mut()
            .expect("pooled loopback lease holds pair");
        pair.drain_stale();

        let mut packets_sent = 0usize;
        let mut bytes_sent = 0usize;
        let mut packets_received = 0usize;
        let mut bytes_received = 0usize;
        let mut failed_packets = 0usize;
        let mut rounds_completed = 0usize;
        let mut batch_sent = 0usize;

        for _ in 0..rounds {
            let mut round_bytes_sent = 0usize;
            for chunk in payload.chunks(LOOPBACK_UDP_DATAGRAM_BYTES) {
                let mut retries = 12usize;
                let mut backoff = Duration::from_millis(1);
                let mut delivered = false;
                loop {
                    match pair.sender.try_send(chunk) {
                        Ok(n) => {
                            packets_sent = packets_sent.saturating_add(1);
                            bytes_sent = bytes_sent.saturating_add(n);
                            round_bytes_sent = round_bytes_sent.saturating_add(n);
                            batch_sent = batch_sent.saturating_add(1);
                            delivered = true;
                            break;
                        }
                        Err(err) if is_transient_udp_buffer_err(&err) && retries > 0 => {
                            retries -= 1;
                            pair.drain_ready(&mut packets_received, &mut bytes_received);
                            if err.kind() == std::io::ErrorKind::WouldBlock {
                                let _ = tokio::time::timeout(
                                    Duration::from_millis(25),
                                    pair.sender.writable(),
                                )
                                .await;
                            } else {
                                tokio::time::sleep(backoff).await;
                                backoff = (backoff * 2).min(Duration::from_millis(16));
                            }
                        }
                        Err(_) => {
                            failed_packets = failed_packets.saturating_add(1);
                            lease.healthy = false;
                            break;
                        }
                    }
                }
                if delivered && batch_sent % LOOPBACK_SEND_BATCH == 0 {
                    pair.drain_ready(&mut packets_received, &mut bytes_received);
                }
                if delivered && batch_sent % LOOPBACK_YIELD_STRIDE == 0 {
                    tokio::task::yield_now().await;
                }
            }
            pair.drain_ready(&mut packets_received, &mut bytes_received);
            if round_bytes_sent > 0 {
                rounds_completed = rounds_completed.saturating_add(1);
            }
        }

        // Final non-blocking drain handles >99.9% of OS loopback deliveries with zero timers.
        pair.drain_ready(&mut packets_received, &mut bytes_received);

        if packets_received < packets_sent {
            let deadline = Instant::now() + LOOPBACK_TOTAL_TIMEOUT;
            while packets_received < packets_sent {
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                let wait = if packets_received == 0 {
                    LOOPBACK_INITIAL_WAIT_TIMEOUT
                } else {
                    LOOPBACK_TAIL_WAIT_TIMEOUT
                }
                .min(remaining);
                match tokio::time::timeout(wait, pair.receiver.readable()).await {
                    Ok(Ok(())) => {
                        let drained = pair.drain_ready(&mut packets_received, &mut bytes_received);
                        if drained == 0 {
                            tokio::task::yield_now().await;
                        }
                    }
                    Ok(Err(_)) => {
                        lease.healthy = false;
                        break;
                    }
                    Err(_) => break,
                }
            }
        }

        Ok(LoopbackDeliveryStats {
            endpoint: pair.recv_addr.to_string(),
            rounds_completed,
            packets_sent,
            bytes_sent,
            packets_received,
            bytes_received,
            failed_packets,
        })
    }
}

/// Parses a raw JSON `Value` into a [`HostBridgeRequest`] strictly bound to `bound_app_id`.
pub(super) fn parse_bound_bridge_request(
    bound_app_id: &str,
    req_val: Value,
) -> Result<HostBridgeRequest, HostBridgeResponse> {
    let mut req: HostBridgeRequest = serde_json::from_value(req_val).map_err(|err| {
        HostBridgeResponse::err(
            "invalid",
            RPC_ERR_INVALID_REQUEST,
            "INVALID_REQUEST",
            format!("invalid fabushi.host.v1 JSON-RPC request: {err}"),
            None,
        )
    })?;
    if !req.app_id.trim().is_empty() && req.app_id != bound_app_id {
        return Err(HostBridgeResponse::err(
            &req.id,
            RPC_ERR_INVALID_REQUEST,
            "INVALID_REQUEST",
            format!(
                "appId `{}` does not match authoritative container `{bound_app_id}`",
                req.app_id
            ),
            None,
        ));
    }
    req.app_id = bound_app_id.to_string();
    Ok(req)
}

/// Executes `storage.{local,sync}.*` RPCs on Tokio's blocking thread pool so SQLite WAL commits
/// never stall async UDP/HTTP worker threads.
pub(super) async fn handle_storage_rpc_blocking(
    storage: Arc<AppStorageStore>,
    req: &HostBridgeRequest,
    ns: StorageNamespace,
    params: &Value,
) -> HostBridgeResponse {
    enum StorageOp {
        Get(Vec<String>),
        Set(BTreeMap<String, String>),
        Remove(Vec<String>),
        Keys,
    }
    let bad_params = |msg: String| {
        HostBridgeResponse::err(&req.id, RPC_ERR_INVALID_PARAMS, "INVALID_PARAMS", msg, None)
    };
    let collect_keys = |params: &Value| -> Option<Vec<String>> {
        params.get("keys").and_then(Value::as_array).map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
    };

    let op = req.method.rsplit('.').next().unwrap_or("");
    let parsed = match op {
        "get" => match collect_keys(params) {
            Some(keys) => StorageOp::Get(keys),
            None => return bad_params("`keys` must be an array of strings".to_string()),
        },
        "set" => match params.get("items").and_then(Value::as_object) {
            Some(obj) => {
                let mut map = BTreeMap::new();
                for (k, v) in obj {
                    let Some(s) = v.as_str() else {
                        return bad_params(format!("value for key `{k}` must be a string"));
                    };
                    map.insert(k.clone(), s.to_string());
                }
                StorageOp::Set(map)
            }
            None => return bad_params("`items` must be a JSON object of string values".to_string()),
        },
        "remove" => match collect_keys(params) {
            Some(keys) => StorageOp::Remove(keys),
            None => return bad_params("`keys` must be an array of strings".to_string()),
        },
        "keys" => StorageOp::Keys,
        _ => unreachable!(),
    };

    let app_id = req.app_id.clone();
    let res = match tokio::task::spawn_blocking(move || match parsed {
        StorageOp::Get(keys) => storage
            .get_items(&app_id, ns, &keys)
            .map(|items| json!({ "items": items })),
        StorageOp::Set(map) => storage
            .set_items(&app_id, ns, &map)
            .map(|rev| json!({ "ok": true, "revision": rev })),
        StorageOp::Remove(keys) => storage
            .remove_items(&app_id, ns, &keys)
            .map(|rev| json!({ "ok": true, "revision": rev })),
        StorageOp::Keys => storage
            .list_keys(&app_id, ns)
            .map(|keys| json!({ "keys": keys })),
    })
    .await
    {
        Ok(inner) => inner,
        Err(err) => {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_INTERNAL_ERROR,
                "INTERNAL_ERROR",
                format!("storage worker join failed: {err}"),
                None,
            );
        }
    };

    match res {
        Ok(v) => HostBridgeResponse::ok(&req.id, v),
        Err(SyncStoreError::QuotaExceeded { reason, .. }) => {
            HostBridgeResponse::err(&req.id, RPC_ERR_QUOTA_EXCEEDED, "QUOTA_EXCEEDED", reason, None)
        }
        Err(SyncStoreError::InvalidKey { reason, .. }) => bad_params(reason),
        Err(e) => {
            HostBridgeResponse::err(&req.id, RPC_ERR_INTERNAL_ERROR, "INTERNAL_ERROR", e.to_string(), None)
        }
    }
}

