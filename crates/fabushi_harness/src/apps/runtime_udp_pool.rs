//! Zero-copy per-app UDP payload staging handlers (`net.udp.stage*`), range-slice payload
//! resolution, and pooled connected `127.0.0.1` loopback socket pair executor
//! (`LoopbackUdpPairPool`) for [`super::runtime::HostBridgeDispatcher`].
//!
//! Eliminates repeated 100+ KiB Base64 JSON serialization/decoding and per-RPC OS socket
//! `bind`/`setsockopt`/`close` + Tokio task/timer churn during continuous `.fapp` UDP broadcasts.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::net::UdpSocket;
use tokio::time::Instant;

use super::runtime::HostBridgeDispatcher;
use super::runtime_types::{
    HostBridgeRequest, HostBridgeResponse, RPC_ERR_INTEGRITY_FAILED, RPC_ERR_INTERNAL_ERROR,
    RPC_ERR_INVALID_PARAMS, RPC_ERR_INVALID_REQUEST, RPC_ERR_QUOTA_EXCEEDED,
};
pub(super) use super::runtime_udp_stage::{
    MAX_STAGED_UDP_FILE_BYTES, StagedUdpSlice, UdpPayloadStore, UdpStageReadError,
};
use super::sync_store::{AppStorageStore, StorageNamespace, SyncStoreError};
use crate::security::udp_egress::tune_udp_socket_buffers;

/// Safe loopback datagram payload ceiling for `127.0.0.1` (well below macOS `lo0` 16 KiB,
/// Linux `lo` 64 KiB, and Windows loopback limits; WAN public UDP stays at 1,400 B).
pub(super) const LOOPBACK_UDP_DATAGRAM_BYTES: usize = 8_192;
pub(super) const LOOPBACK_SOCKET_BUF_BYTES: usize = 1024 * 1024;
const MAX_STAGE_CHUNK_BYTES: usize = 1024 * 1024;

const MAX_POOLED_LOOPBACK_PAIRS: usize = 4;
const LOOPBACK_SEND_BATCH: usize = 1;
const LOOPBACK_YIELD_STRIDE: usize = 8;
const LOOPBACK_MAX_IN_FLIGHT: usize = 2;
const LOOPBACK_MAX_STALE_DRAIN_PACKETS: usize = 512;
const LOOPBACK_TOTAL_TIMEOUT: Duration = Duration::from_millis(10_000);
const LOOPBACK_INITIAL_WAIT_TIMEOUT: Duration = Duration::from_millis(500);
const LOOPBACK_TAIL_WAIT_TIMEOUT: Duration = Duration::from_millis(250);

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

fn extract_inline_udp_bytes(params: &Value, max_bytes: usize) -> Result<Vec<u8>, String> {
    let bytes = if let Some(b64) = params
        .get("payloadBase64")
        .or_else(|| params.get("payload_base64"))
        .or_else(|| params.get("chunkBase64"))
        .or_else(|| params.get("chunk_base64"))
        .and_then(Value::as_str)
    {
        BASE64_STANDARD
            .decode(b64.trim())
            .map_err(|e| format!("invalid `payloadBase64`: {e}"))?
    } else if let Some(text) = params
        .get("payloadText")
        .or_else(|| params.get("payload_text"))
        .or_else(|| params.get("payload"))
        .and_then(Value::as_str)
    {
        text.as_bytes().to_vec()
    } else {
        return Err("`payloadRef`, `payloadBase64`, or `payloadText` string is required".to_string());
    };
    if bytes.is_empty() {
        return Err("UDP payload must not be empty".to_string());
    }
    if bytes.len() > max_bytes {
        return Err(format!(
            "UDP payload size {} exceeds maximum {} bytes per call",
            bytes.len(),
            max_bytes
        ));
    }
    Ok(bytes)
}

pub(super) fn extract_optional_u64(
    params: &Value,
    camel: &str,
    snake: &str,
) -> Result<Option<u64>, String> {
    let Some(raw) = params.get(camel).or_else(|| params.get(snake)) else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    raw.as_u64()
        .map(Some)
        .ok_or_else(|| format!("`{camel}` must be an unsigned integer"))
}

pub(super) fn extract_optional_usize(
    params: &Value,
    camel: &str,
    snake: &str,
) -> Result<Option<usize>, String> {
    match extract_optional_u64(params, camel, snake)? {
        Some(n) => usize::try_from(n)
            .map(Some)
            .map_err(|_| format!("`{camel}` {n} exceeds platform usize range")),
        None => Ok(None),
    }
}

impl HostBridgeDispatcher {
    /// Resolves either a staged `payloadRef` (supporting optional `[offset, offset+length)` range
    /// slices across memory, zero-copy host files, and auto-spilled disk files of unlimited size,
    /// strictly scoped to `app_id`) or falls back to inline `payloadBase64` / `payloadText`.
    pub(super) fn resolve_udp_payload(
        &self,
        app_id: &str,
        params: &Value,
        max_slice_bytes: usize,
    ) -> Result<StagedUdpSlice, (i32, &'static str, String)> {
        if let Some(raw_ref) = params
            .get("payloadRef")
            .or_else(|| params.get("payload_ref"))
            .or_else(|| params.get("payloadId"))
            .or_else(|| params.get("payload_id"))
            .and_then(Value::as_str)
        {
            let clean = raw_ref.trim();
            if !clean.is_empty() {
                let offset = extract_optional_u64(params, "offset", "offset")
                    .map_err(|m| (RPC_ERR_INVALID_PARAMS, "INVALID_PARAMS", m))?
                    .unwrap_or(0);
                let length = extract_optional_usize(params, "length", "length")
                    .map_err(|m| (RPC_ERR_INVALID_PARAMS, "INVALID_PARAMS", m))?;
                return self
                    .udp_payload_store
                    .read_slice(app_id, clean, offset, length, max_slice_bytes)
                    .map_err(|err| match err {
                        UdpStageReadError::NotFound(m) => {
                            (RPC_ERR_INVALID_PARAMS, "PAYLOAD_NOT_FOUND", m)
                        }
                        UdpStageReadError::InvalidRange(m) => {
                            (RPC_ERR_INVALID_PARAMS, "INVALID_PARAMS", m)
                        }
                        UdpStageReadError::Io(m) => (RPC_ERR_INTERNAL_ERROR, "INTERNAL_ERROR", m),
                    });
            }
        }
        extract_inline_udp_bytes(params, max_slice_bytes)
            .map(StagedUdpSlice::from_vec)
            .map_err(|msg| (RPC_ERR_INVALID_PARAMS, "INVALID_PARAMS", msg))
    }

    /// Stages a single-shot immutable payload (`<= 1 MiB`) into the per-app bounded LRU store.
    pub(super) fn handle_net_udp_stage_payload(
        &self,
        req: &HostBridgeRequest,
        params: &Value,
    ) -> HostBridgeResponse {
        let bytes = match extract_inline_udp_bytes(params, MAX_STAGE_CHUNK_BYTES) {
            Ok(b) => b,
            Err(msg) => return bad_params(req, msg),
        };
        let info = self.udp_payload_store.stage(&req.app_id, bytes);
        HostBridgeResponse::ok(
            &req.id,
            json!({
                "ok": true,
                "payloadRef": info.payload_ref,
                "bytes": info.bytes,
                "sha256": info.sha256,
                "storageKind": info.storage_kind,
            }),
        )
    }

    /// Begins a streaming chunked upload session (`net.udp.stageBegin`) of unlimited size.
    pub(super) fn handle_net_udp_stage_begin(
        &self,
        req: &HostBridgeRequest,
        params: &Value,
    ) -> HostBridgeResponse {
        let declared_total = match extract_optional_u64(params, "totalBytes", "total_bytes") {
            Ok(v) => v,
            Err(msg) => return bad_params(req, msg),
        };
        let expected_sha = params
            .get("expectedSha256")
            .or_else(|| params.get("expected_sha256"))
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        match self
            .udp_payload_store
            .begin_session(&req.app_id, declared_total, expected_sha)
        {
            Ok(upload_id) => HostBridgeResponse::ok(
                &req.id,
                json!({
                    "ok": true,
                    "uploadId": upload_id,
                    "maxFileBytes": MAX_STAGED_UDP_FILE_BYTES,
                    "maxChunkBytes": MAX_STAGE_CHUNK_BYTES,
                }),
            ),
            Err(msg) => bad_params(req, msg),
        }
    }

    /// Appends a strictly contiguous chunk (`<= 1 MiB`) to an active staging session.
    pub(super) fn handle_net_udp_stage_chunk(
        &self,
        req: &HostBridgeRequest,
        params: &Value,
    ) -> HostBridgeResponse {
        let Some(upload_id) = extract_upload_id(params) else {
            return bad_params(req, "`uploadId` string is required");
        };
        let offset = match extract_optional_u64(params, "offset", "offset") {
            Ok(Some(v)) => v,
            Ok(None) => return bad_params(req, "`offset` unsigned integer is required"),
            Err(msg) => return bad_params(req, msg),
        };
        let chunk = match extract_inline_udp_bytes(params, MAX_STAGE_CHUNK_BYTES) {
            Ok(b) => b,
            Err(msg) => return bad_params(req, msg),
        };
        match self
            .udp_payload_store
            .append_chunk(&req.app_id, upload_id, offset, &chunk)
        {
            Ok(received_bytes) => HostBridgeResponse::ok(
                &req.id,
                json!({ "ok": true, "uploadId": upload_id, "receivedBytes": received_bytes }),
            ),
            Err(msg) => {
                let (code, kind) = if msg.starts_with("STAGE_SESSION_NOT_FOUND:") {
                    (RPC_ERR_INVALID_PARAMS, "STAGE_SESSION_NOT_FOUND")
                } else if msg.starts_with("failed ") {
                    (RPC_ERR_INTERNAL_ERROR, "INTERNAL_ERROR")
                } else {
                    (RPC_ERR_INVALID_PARAMS, "INVALID_PARAMS")
                };
                HostBridgeResponse::err(&req.id, code, kind, msg, None)
            }
        }
    }

    /// Finalizes and SHA-256 verifies a chunked staging session (`net.udp.stageCommit`).
    pub(super) fn handle_net_udp_stage_commit(
        &self,
        req: &HostBridgeRequest,
        params: &Value,
    ) -> HostBridgeResponse {
        let Some(upload_id) = extract_upload_id(params) else {
            return bad_params(req, "`uploadId` string is required");
        };
        let expected_sha = params
            .get("expectedSha256")
            .or_else(|| params.get("expected_sha256"))
            .and_then(Value::as_str);
        match self
            .udp_payload_store
            .commit_session(&req.app_id, upload_id, expected_sha)
        {
            Ok(info) => HostBridgeResponse::ok(
                &req.id,
                json!({
                    "ok": true,
                    "payloadRef": info.payload_ref,
                    "bytes": info.bytes,
                    "sha256": info.sha256,
                    "storageKind": info.storage_kind,
                }),
            ),
            Err(msg) => {
                let (code, kind) = if msg.starts_with("STAGE_SESSION_NOT_FOUND:") {
                    (RPC_ERR_INVALID_PARAMS, "STAGE_SESSION_NOT_FOUND")
                } else if msg.contains("SHA-256 mismatch") {
                    (RPC_ERR_INTEGRITY_FAILED, "INTEGRITY_FAILED")
                } else if msg.starts_with("failed ") {
                    (RPC_ERR_INTERNAL_ERROR, "INTERNAL_ERROR")
                } else {
                    (RPC_ERR_INVALID_PARAMS, "INVALID_PARAMS")
                };
                HostBridgeResponse::err(&req.id, code, kind, msg, None)
            }
        }
    }

    /// Cancels and deletes an in-progress staging session (`net.udp.stageAbort`).
    pub(super) fn handle_net_udp_stage_abort(
        &self,
        req: &HostBridgeRequest,
        params: &Value,
    ) -> HostBridgeResponse {
        let Some(upload_id) = extract_upload_id(params) else {
            return bad_params(req, "`uploadId` string is required");
        };
        let aborted = self.udp_payload_store.abort_session(&req.app_id, upload_id);
        HostBridgeResponse::ok(&req.id, json!({ "ok": true, "aborted": aborted }))
    }

    /// Reads a bounded byte range (`<= 1 MiB`) from a staged payload scoped to `req.app_id`
    /// (`net.udp.readStagedSlice`), enabling UI previews & streaming over unlimited host files.
    pub(super) fn handle_net_udp_read_staged_slice(
        &self,
        req: &HostBridgeRequest,
        params: &Value,
    ) -> HostBridgeResponse {
        let Some(clean_ref) = params
            .get("payloadRef")
            .or_else(|| params.get("payload_ref"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return bad_params(req, "`payloadRef` string is required");
        };
        let offset = match extract_optional_u64(params, "offset", "offset") {
            Ok(v) => v.unwrap_or(0),
            Err(msg) => return bad_params(req, msg),
        };
        let length = match extract_optional_usize(params, "length", "length") {
            Ok(v) => v,
            Err(msg) => return bad_params(req, msg),
        };
        match self.udp_payload_store.read_slice_with_total(
            &req.app_id,
            clean_ref,
            offset,
            length,
            MAX_STAGE_CHUNK_BYTES,
        ) {
            Ok((slice, total_bytes)) => HostBridgeResponse::ok(
                &req.id,
                json!({
                    "ok": true,
                    "payloadBase64": BASE64_STANDARD.encode(slice.as_slice()),
                    "offset": offset,
                    "length": slice.len(),
                    "totalBytes": total_bytes,
                }),
            ),
            Err(UdpStageReadError::NotFound(m)) => {
                HostBridgeResponse::err(&req.id, RPC_ERR_INVALID_PARAMS, "PAYLOAD_NOT_FOUND", m, None)
            }
            Err(UdpStageReadError::InvalidRange(m)) => bad_params(req, m),
            Err(UdpStageReadError::Io(m)) => {
                HostBridgeResponse::err(&req.id, RPC_ERR_INTERNAL_ERROR, "INTERNAL_ERROR", m, None)
            }
        }
    }
}

fn bad_params(req: &HostBridgeRequest, msg: impl Into<String>) -> HostBridgeResponse {
    HostBridgeResponse::err(&req.id, RPC_ERR_INVALID_PARAMS, "INVALID_PARAMS", msg, None)
}

fn extract_upload_id(params: &Value) -> Option<&str> {
    params
        .get("uploadId")
        .or_else(|| params.get("upload_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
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
    /// socket pair using an interleaved non-blocking `try_send` / `try_recv` pump, and
    /// verifies 100% of every round's packets and bytes are received before incrementing
    /// `rounds_completed`.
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

        let expected_round_packets = payload.len().div_ceil(LOOPBACK_UDP_DATAGRAM_BYTES);
        let expected_round_bytes = payload.len();
        let overall_deadline = Instant::now() + LOOPBACK_TOTAL_TIMEOUT;

        let mut packets_sent = 0usize;
        let mut bytes_sent = 0usize;
        let mut packets_received = 0usize;
        let mut bytes_received = 0usize;
        let mut failed_packets = 0usize;
        let mut rounds_completed = 0usize;
        let mut batch_sent = 0usize;

        for _ in 0..rounds {
            let round_start_packets_recv = packets_received;
            let round_start_bytes_recv = bytes_received;
            let mut round_packets_sent = 0usize;
            let mut round_bytes_sent = 0usize;
            let mut round_failed = 0usize;

            for chunk in payload.chunks(LOOPBACK_UDP_DATAGRAM_BYTES) {
                let mut retries = 24usize;
                let mut backoff = Duration::from_millis(1);
                let mut delivered = false;
                loop {
                    match pair.sender.try_send(chunk) {
                        Ok(n) if n == chunk.len() => {
                            packets_sent = packets_sent.saturating_add(1);
                            bytes_sent = bytes_sent.saturating_add(n);
                            round_packets_sent = round_packets_sent.saturating_add(1);
                            round_bytes_sent = round_bytes_sent.saturating_add(n);
                            batch_sent = batch_sent.saturating_add(1);
                            delivered = true;
                            break;
                        }
                        Ok(_) => {
                            failed_packets = failed_packets.saturating_add(1);
                            round_failed = round_failed.saturating_add(1);
                            lease.healthy = false;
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
                                backoff = (backoff * 2).min(Duration::from_millis(24));
                            }
                        }
                        Err(_) => {
                            failed_packets = failed_packets.saturating_add(1);
                            round_failed = round_failed.saturating_add(1);
                            lease.healthy = false;
                            break;
                        }
                    }
                }
                if !delivered {
                    break;
                }
                if batch_sent % LOOPBACK_SEND_BATCH == 0 {
                    pair.drain_ready(&mut packets_received, &mut bytes_received);
                }
                if round_packets_sent.saturating_sub(packets_received.saturating_sub(round_start_packets_recv)) >= LOOPBACK_MAX_IN_FLIGHT {
                    let _ = tokio::time::timeout(Duration::from_millis(25), pair.receiver.readable()).await;
                    pair.drain_ready(&mut packets_received, &mut bytes_received);
                }
                if batch_sent % LOOPBACK_YIELD_STRIDE == 0 {
                    tokio::task::yield_now().await;
                }
            }

            // Drain any remaining datagrams belonging to this round before certifying completion.
            pair.drain_ready(&mut packets_received, &mut bytes_received);
            if round_failed == 0 && round_bytes_sent == expected_round_bytes {
                while packets_received.saturating_sub(round_start_packets_recv) < round_packets_sent
                {
                    let Some(remaining) = overall_deadline.checked_duration_since(Instant::now())
                    else {
                        break;
                    };
                    let wait = if packets_received == round_start_packets_recv {
                        LOOPBACK_INITIAL_WAIT_TIMEOUT
                    } else {
                        LOOPBACK_TAIL_WAIT_TIMEOUT
                    }
                    .min(remaining);
                    match tokio::time::timeout(wait, pair.receiver.readable()).await {
                        Ok(Ok(())) => {
                            let drained =
                                pair.drain_ready(&mut packets_received, &mut bytes_received);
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

            let round_recv_packets = packets_received.saturating_sub(round_start_packets_recv);
            let round_recv_bytes = bytes_received.saturating_sub(round_start_bytes_recv);
            if round_failed == 0
                && round_packets_sent == expected_round_packets
                && round_bytes_sent == expected_round_bytes
                && round_recv_packets == expected_round_packets
                && round_recv_bytes == expected_round_bytes
            {
                rounds_completed = rounds_completed.saturating_add(1);
            } else {
                lease.healthy = false;
                break;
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
