//! Controlled native OS UDP transmission bridge for offline/packaged `.fapp` MiniApps
//! (`net.udp.send`, `net.udp.sendBatch`, `net.udp.loopback`, `net.udp.fieldBroadcast`).
//!
//! Security, efficiency & honesty guarantees:
//! - Enforces `net.udp` capability via attenuated `CapabilityToken` (caller in `runtime.rs`).
//! - `net.udp.send` / `sendBatch` accept ONLY globally routable IP literals validated by
//!   `browser_policy::is_public_ip` (rejects loopback, RFC1918, CGNAT, IMDS, multicast, DNS).
//! - `net.udp.loopback` (Local Prayer Wheel) binds its own ephemeral `127.0.0.1:0` sender/receiver
//!   pair inside the host (caller cannot specify any IP/port -> zero local-service SSRF).
//! - `net.udp.fieldBroadcast` (Local Field Energy) emits only to fixed non-privileged port `9999`
//!   on `255.255.255.255` or link-local multicast `239.255.108.108` (`TTL=1`), zero arbitrary IP/port.
//! - Rejects privileged ports (`< 1024`) and well-known UDP amplification ports (`1900`, `5353`, `11211`).
//! - Reuses a pooled OS `UdpSocket` pinned to the active physical egress interface
//!   (`IP_BOUND_IF` on macOS, `IP_UNICAST_IF` on Windows, best-effort `SO_BINDTODEVICE` on Linux)
//!   so direct broadcasts bypass system TUN VPNs (e.g. v2rayN / sing-box / Clash `utun*`)
//!   without burning proxy bandwidth or userspace TUN CPU/battery, while automatically falling
//!   back to unbound OS routing if the physical interface is unreachable.
//! - Reports strictly real byte counts returned by OS `UdpSocket` calls (zero byte fabrication).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde_json::{Value, json};
use tokio::net::UdpSocket;

use super::runtime::HostBridgeDispatcher;
use super::runtime_types::{
    HostBridgeRequest, HostBridgeResponse, RPC_ERR_INTERNAL_ERROR, RPC_ERR_INVALID_PARAMS,
    RPC_ERR_NETWORK_BLOCKED, RPC_ERR_OFFLINE_UNAVAILABLE,
};
use crate::security::udp_egress::{UdpEgressSocketPool, tune_udp_socket_buffers};

pub(super) const DEFAULT_UDP_PORT: u16 = 9999;
pub(super) const MAX_UDP_DATAGRAM_BYTES: usize = 1400;
pub(super) const MAX_UDP_PAYLOAD_BYTES: usize = 1024 * 1024;
pub(super) const MAX_UDP_BATCH_TARGETS: usize = 32;
const MIN_ALLOWED_UDP_PORT: u16 = 1024;

const PUBLIC_UDP_YIELD_EVERY_CHUNKS: usize = 8;
const LOOPBACK_UDP_YIELD_EVERY_CHUNKS: usize = 16;
const LOOPBACK_SOCKET_BUF_BYTES: usize = 1024 * 1024;
const LOOPBACK_TOTAL_TIMEOUT: Duration = Duration::from_millis(2_000);
const LOOPBACK_INITIAL_IDLE_TIMEOUT: Duration = Duration::from_millis(450);
const LOOPBACK_MID_IDLE_TIMEOUT: Duration = Duration::from_millis(120);
const LOOPBACK_TAIL_IDLE_TIMEOUT: Duration = Duration::from_millis(25);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UdpSendPacing {
    /// Public/LAN egress: cooperatively yield every 8 chunks with zero timer sleeps;
    /// only back off exponentially on transient `ENOBUFS` / `EWOULDBLOCK`.
    Public,
    /// Local `127.0.0.1` loopback: cooperatively yield every 16 chunks so the co-scheduled
    /// receiver drains kernel buffers promptly without per-chunk timer overhead.
    Loopback,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UdpDeliveryStats {
    packets_sent: usize,
    bytes_sent: usize,
    failed_packets: usize,
}

fn udp_rpc_err(
    req: &HostBridgeRequest,
    code: i32,
    kind: &str,
    msg: impl Into<String>,
) -> HostBridgeResponse {
    HostBridgeResponse::err(&req.id, code, kind, msg, None)
}

fn is_disallowed_udp_port(port: u16) -> bool {
    port < MIN_ALLOWED_UDP_PORT || matches!(port, 1900 | 5353 | 11211)
}

pub(super) fn parse_validated_public_udp_target(
    raw_ip: &str,
    port: u16,
) -> Result<SocketAddr, String> {
    let trimmed = raw_ip.trim();
    if trimmed.is_empty() {
        return Err("UDP target `ip` must not be empty".to_string());
    }
    let ip: IpAddr = trimmed
        .parse()
        .map_err(|_| format!("UDP target `{trimmed}` must be a valid IPv4/IPv6 literal"))?;
    if !browser_policy::is_public_ip(ip) {
        return Err(format!(
            "UDP target IP `{ip}` blocked by browser_policy public network guard"
        ));
    }
    if is_disallowed_udp_port(port) {
        return Err(format!(
            "UDP target port `{port}` is disallowed (must be >= {MIN_ALLOWED_UDP_PORT} and non-amplification)"
        ));
    }
    Ok(SocketAddr::new(ip, port))
}

fn extract_udp_payload(params: &Value) -> Result<Vec<u8>, String> {
    let bytes = if let Some(b64) = params
        .get("payloadBase64")
        .or_else(|| params.get("payload_base64"))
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
        return Err("`payloadBase64` or `payloadText` string is required".to_string());
    };
    if bytes.is_empty() {
        return Err("UDP payload must not be empty".to_string());
    }
    if bytes.len() > MAX_UDP_PAYLOAD_BYTES {
        return Err(format!(
            "UDP payload size {} exceeds maximum {} bytes per call",
            bytes.len(),
            MAX_UDP_PAYLOAD_BYTES
        ));
    }
    Ok(bytes)
}

fn extract_udp_port(obj: &Value) -> Result<u16, String> {
    let Some(raw) = obj.get("port") else {
        return Ok(DEFAULT_UDP_PORT);
    };
    if raw.is_null() {
        return Ok(DEFAULT_UDP_PORT);
    }
    let Some(n) = raw.as_u64() else {
        return Err("`port` must be an unsigned integer".to_string());
    };
    u16::try_from(n).map_err(|_| format!("`port` {n} out of u16 range"))
}

fn is_transient_udp_buffer_err(err: &std::io::Error) -> bool {
    matches!(err.raw_os_error(), Some(11 | 55 | 105 | 10055))
        || err.kind() == std::io::ErrorKind::WouldBlock
}

async fn send_datagrams_with_socket(
    socket: &UdpSocket,
    target: SocketAddr,
    payload: &[u8],
) -> Result<UdpDeliveryStats, String> {
    send_datagrams_with_pacing(socket, target, payload, UdpSendPacing::Public).await
}

async fn send_datagrams_with_pacing(
    socket: &UdpSocket,
    target: SocketAddr,
    payload: &[u8],
    pacing: UdpSendPacing,
) -> Result<UdpDeliveryStats, String> {
    let total_chunks = payload.len().div_ceil(MAX_UDP_DATAGRAM_BYTES);
    let yield_stride = match pacing {
        UdpSendPacing::Public => PUBLIC_UDP_YIELD_EVERY_CHUNKS,
        UdpSendPacing::Loopback => LOOPBACK_UDP_YIELD_EVERY_CHUNKS,
    };
    let mut packets_sent = 0usize;
    let mut bytes_sent = 0usize;
    let mut failed_packets = 0usize;

    for (idx, chunk) in payload.chunks(MAX_UDP_DATAGRAM_BYTES).enumerate() {
        let mut retries = 12u8;
        let mut backoff = Duration::from_millis(2);
        let mut delivered = false;
        loop {
            match socket.send_to(chunk, target).await {
                Ok(n) => {
                    bytes_sent = bytes_sent.saturating_add(n);
                    packets_sent = packets_sent.saturating_add(1);
                    delivered = true;
                    break;
                }
                Err(err) if is_transient_udp_buffer_err(&err) && retries > 0 => {
                    retries -= 1;
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(Duration::from_millis(20));
                }
                Err(err) => {
                    if packets_sent == 0 && total_chunks == 1 {
                        return Err(format!("UDP send_to {target} failed: {err}"));
                    }
                    failed_packets = failed_packets.saturating_add(1);
                    break;
                }
            }
        }
        if delivered && idx + 1 < total_chunks && (idx + 1) % yield_stride == 0 {
            tokio::task::yield_now().await;
        }
    }

    Ok(UdpDeliveryStats {
        packets_sent,
        bytes_sent,
        failed_packets,
    })
}

struct PooledSendOutcome {
    stats: UdpDeliveryStats,
    egress_interface: Option<String>,
}

async fn send_public_udp_with_pool(
    pool: &UdpEgressSocketPool,
    target: SocketAddr,
    payload: &[u8],
) -> Result<PooledSendOutcome, (i32, &'static str, String)> {
    let pooled = pool
        .acquire_for_public_ip(target.ip())
        .await
        .map_err(|msg| (RPC_ERR_INTERNAL_ERROR, "INTERNAL_ERROR", msg))?;

    let initial = send_datagrams_with_socket(pooled.socket(), target, payload).await;
    match initial {
        Ok(stats) if stats.bytes_sent > 0 => {
            return Ok(PooledSendOutcome {
                stats,
                egress_interface: pooled.egress_interface().map(|i| i.name.clone()),
            });
        }
        Ok(stats) if !pooled.bypassed_tunnel() => {
            return Ok(PooledSendOutcome {
                stats,
                egress_interface: None,
            });
        }
        Err(msg) if !pooled.bypassed_tunnel() => {
            return Err((RPC_ERR_NETWORK_BLOCKED, "NETWORK_BLOCKED", msg));
        }
        _ => {}
    }

    // Physical-interface-bound socket failed to deliver even a single byte (for example,
    // Wi-Fi <-> Ethernet transition or VPN-only corporate network where direct physical
    // routing is blocked). Invalidate, re-probe once, and fall back to unbound OS routing
    // so broadcast delivery never regresses.
    let failed_iface = pooled.egress_interface().cloned();
    pool.invalidate(target.ip());

    if let Ok(refreshed) = pool.acquire_for_public_ip(target.ip()).await
        && refreshed.egress_interface().cloned() != failed_iface
        && let Ok(stats) = send_datagrams_with_socket(refreshed.socket(), target, payload).await
        && stats.bytes_sent > 0
    {
        return Ok(PooledSendOutcome {
            stats,
            egress_interface: refreshed.egress_interface().map(|i| i.name.clone()),
        });
    }

    let fallback = UdpEgressSocketPool::bind_unbound_fallback(target.ip())
        .await
        .map_err(|msg| (RPC_ERR_INTERNAL_ERROR, "INTERNAL_ERROR", msg))?;
    match send_datagrams_with_socket(fallback.socket(), target, payload).await {
        Ok(stats) => {
            if stats.bytes_sent > 0 {
                pool.install_unbound_fallback(target.ip(), fallback);
            }
            Ok(PooledSendOutcome {
                stats,
                egress_interface: None,
            })
        }
        Err(msg) => Err((RPC_ERR_NETWORK_BLOCKED, "NETWORK_BLOCKED", msg)),
    }
}

impl HostBridgeDispatcher {
    pub(super) async fn handle_net_udp_send(
        &self,
        req: &HostBridgeRequest,
        params: &Value,
    ) -> HostBridgeResponse {
        if self.is_offline_mode() {
            return udp_rpc_err(
                req,
                RPC_ERR_OFFLINE_UNAVAILABLE,
                "OFFLINE_UNAVAILABLE",
                "host is currently offline; net.udp.send unavailable",
            );
        }
        let Some(raw_ip) = params.get("ip").and_then(Value::as_str) else {
            return udp_rpc_err(req, RPC_ERR_INVALID_PARAMS, "INVALID_PARAMS", "`ip` string is required");
        };
        let port = match extract_udp_port(params) {
            Ok(p) => p,
            Err(msg) => return udp_rpc_err(req, RPC_ERR_INVALID_PARAMS, "INVALID_PARAMS", msg),
        };
        let target = match parse_validated_public_udp_target(raw_ip, port) {
            Ok(addr) => addr,
            Err(msg) => return udp_rpc_err(req, RPC_ERR_NETWORK_BLOCKED, "NETWORK_BLOCKED", msg),
        };
        let payload = match extract_udp_payload(params) {
            Ok(b) => b,
            Err(msg) => return udp_rpc_err(req, RPC_ERR_INVALID_PARAMS, "INVALID_PARAMS", msg),
        };
        match send_public_udp_with_pool(&self.udp_egress_pool, target, &payload).await {
            Ok(outcome) => {
                let bypassed_tunnel = outcome.egress_interface.is_some();
                HostBridgeResponse::ok(
                    &req.id,
                    json!({
                        "ok": outcome.stats.bytes_sent > 0,
                        "ip": target.ip().to_string(),
                        "port": target.port(),
                        "packetsSent": outcome.stats.packets_sent,
                        "bytesSent": outcome.stats.bytes_sent,
                        "failedPackets": outcome.stats.failed_packets,
                        "egressInterface": outcome.egress_interface,
                        "bypassedTunnel": bypassed_tunnel,
                    }),
                )
            }
            Err((code, kind, msg)) => udp_rpc_err(req, code, kind, msg),
        }
    }

    pub(super) async fn handle_net_udp_send_batch(
        &self,
        req: &HostBridgeRequest,
        params: &Value,
    ) -> HostBridgeResponse {
        if self.is_offline_mode() {
            return udp_rpc_err(
                req,
                RPC_ERR_OFFLINE_UNAVAILABLE,
                "OFFLINE_UNAVAILABLE",
                "host is currently offline; net.udp.sendBatch unavailable",
            );
        }
        let Some(raw_targets) = params.get("targets").and_then(Value::as_array) else {
            return udp_rpc_err(req, RPC_ERR_INVALID_PARAMS, "INVALID_PARAMS", "`targets` array is required");
        };
        if raw_targets.is_empty() || raw_targets.len() > MAX_UDP_BATCH_TARGETS {
            return udp_rpc_err(
                req,
                RPC_ERR_INVALID_PARAMS,
                "INVALID_PARAMS",
                format!("`targets` must contain 1..={MAX_UDP_BATCH_TARGETS} items"),
            );
        }
        let payload = match extract_udp_payload(params) {
            Ok(b) => b,
            Err(msg) => return udp_rpc_err(req, RPC_ERR_INVALID_PARAMS, "INVALID_PARAMS", msg),
        };

        let mut validated_targets: Vec<(SocketAddr, Option<String>)> =
            Vec::with_capacity(raw_targets.len());
        for entry in raw_targets {
            let Some(raw_ip) = entry.get("ip").and_then(Value::as_str) else {
                return udp_rpc_err(
                    req,
                    RPC_ERR_INVALID_PARAMS,
                    "INVALID_PARAMS",
                    "each batch target requires an `ip` string",
                );
            };
            let port = match extract_udp_port(entry) {
                Ok(p) => p,
                Err(msg) => return udp_rpc_err(req, RPC_ERR_INVALID_PARAMS, "INVALID_PARAMS", msg),
            };
            let addr = match parse_validated_public_udp_target(raw_ip, port) {
                Ok(a) => a,
                Err(msg) => return udp_rpc_err(req, RPC_ERR_NETWORK_BLOCKED, "NETWORK_BLOCKED", msg),
            };
            let cc = entry
                .get("countryCode")
                .or_else(|| entry.get("country_code"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_uppercase())
                .filter(|s| !s.is_empty());
            validated_targets.push((addr, cc));
        }

        let mut results = Vec::with_capacity(validated_targets.len());
        let mut delivered_count = 0usize;
        let mut total_bytes_sent = 0usize;
        let mut total_packets_sent = 0usize;
        let mut egress_interface: Option<String> = None;

        for (idx, (addr, cc)) in validated_targets.iter().enumerate() {
            match send_public_udp_with_pool(&self.udp_egress_pool, *addr, &payload).await {
                Ok(outcome) => {
                    let delivered = outcome.stats.bytes_sent > 0;
                    if delivered {
                        delivered_count += 1;
                    }
                    if egress_interface.is_none() && outcome.egress_interface.is_some() {
                        egress_interface = outcome.egress_interface.clone();
                    }
                    total_bytes_sent = total_bytes_sent.saturating_add(outcome.stats.bytes_sent);
                    total_packets_sent =
                        total_packets_sent.saturating_add(outcome.stats.packets_sent);
                    let bypassed_tunnel = outcome.egress_interface.is_some();
                    results.push(json!({
                        "ip": addr.ip().to_string(),
                        "port": addr.port(),
                        "countryCode": cc,
                        "delivered": delivered,
                        "packetsSent": outcome.stats.packets_sent,
                        "bytesSent": outcome.stats.bytes_sent,
                        "failedPackets": outcome.stats.failed_packets,
                        "egressInterface": outcome.egress_interface,
                        "bypassedTunnel": bypassed_tunnel,
                    }));
                }
                Err((_, _, err)) => {
                    results.push(json!({
                        "ip": addr.ip().to_string(),
                        "port": addr.port(),
                        "countryCode": cc,
                        "delivered": false,
                        "packetsSent": 0,
                        "bytesSent": 0,
                        "error": err,
                    }));
                }
            }
            if idx + 1 < validated_targets.len() {
                tokio::task::yield_now().await;
            }
        }

        let bypassed_tunnel = egress_interface.is_some();
        HostBridgeResponse::ok(
            &req.id,
            json!({
                "ok": delivered_count > 0,
                "deliveredCount": delivered_count,
                "totalBytesSent": total_bytes_sent,
                "totalPacketsSent": total_packets_sent,
                "egressInterface": egress_interface,
                "bypassedTunnel": bypassed_tunnel,
                "results": results,
            }),
        )
    }

    /// Offline `.fapp` Local Prayer Wheel (`net.udp.loopback`): binds an ephemeral host-owned
    /// `127.0.0.1:0` UDP receiver + sender pair (zero caller-supplied IP/port -> zero SSRF) and
    /// verifies real kernel loopback datagrams received across `1..=32` revolutions.
    pub(super) async fn handle_net_udp_loopback(
        &self,
        req: &HostBridgeRequest,
        params: &Value,
    ) -> HostBridgeResponse {
        const MAX_LOOPBACK_ROUNDS: usize = 32;
        const MAX_LOOPBACK_TOTAL_BYTES: usize = 2 * 1024 * 1024;

        let payload = match extract_udp_payload(params) {
            Ok(b) => b,
            Err(msg) => return udp_rpc_err(req, RPC_ERR_INVALID_PARAMS, "INVALID_PARAMS", msg),
        };
        let rounds = params
            .get("rounds")
            .and_then(Value::as_u64)
            .map(|v| v as usize)
            .unwrap_or(1);
        if rounds == 0 || rounds > MAX_LOOPBACK_ROUNDS {
            return udp_rpc_err(
                req,
                RPC_ERR_INVALID_PARAMS,
                "INVALID_PARAMS",
                format!("`rounds` must be between 1 and {MAX_LOOPBACK_ROUNDS}"),
            );
        }
        if payload.len().saturating_mul(rounds) > MAX_LOOPBACK_TOTAL_BYTES {
            return udp_rpc_err(
                req,
                RPC_ERR_INVALID_PARAMS,
                "INVALID_PARAMS",
                format!(
                    "loopback total bytes ({}) exceeds max {} bytes per RPC",
                    payload.len().saturating_mul(rounds),
                    MAX_LOOPBACK_TOTAL_BYTES
                ),
            );
        }

        let receiver = match UdpSocket::bind("127.0.0.1:0").await {
            Ok(s) => s,
            Err(e) => {
                return udp_rpc_err(
                    req,
                    RPC_ERR_INTERNAL_ERROR,
                    "INTERNAL_ERROR",
                    format!("failed to bind loopback receiver: {e}"),
                );
            }
        };
        let recv_addr = match receiver.local_addr() {
            Ok(a) => a,
            Err(e) => {
                return udp_rpc_err(
                    req,
                    RPC_ERR_INTERNAL_ERROR,
                    "INTERNAL_ERROR",
                    format!("failed reading loopback receiver addr: {e}"),
                );
            }
        };
        let sender = match UdpSocket::bind("127.0.0.1:0").await {
            Ok(s) => s,
            Err(e) => {
                return udp_rpc_err(
                    req,
                    RPC_ERR_INTERNAL_ERROR,
                    "INTERNAL_ERROR",
                    format!("failed to bind loopback sender: {e}"),
                );
            }
        };
        let sender_addr = match sender.local_addr() {
            Ok(a) => a,
            Err(e) => {
                return udp_rpc_err(
                    req,
                    RPC_ERR_INTERNAL_ERROR,
                    "INTERNAL_ERROR",
                    format!("failed reading loopback sender addr: {e}"),
                );
            }
        };

        tune_udp_socket_buffers(&receiver, LOOPBACK_SOCKET_BUF_BYTES);
        tune_udp_socket_buffers(&sender, LOOPBACK_SOCKET_BUF_BYTES);

        let expected_packets = payload.len().div_ceil(MAX_UDP_DATAGRAM_BYTES) * rounds;
        let (done_tx, mut done_rx) = tokio::sync::oneshot::channel::<usize>();
        let recv_task = tokio::spawn(async move {
            let mut packets_received = 0usize;
            let mut bytes_received = 0usize;
            let mut buf = [0u8; MAX_UDP_DATAGRAM_BYTES + 64];
            let deadline = tokio::time::Instant::now() + LOOPBACK_TOTAL_TIMEOUT;
            let mut target_packets = expected_packets;
            let mut sender_finished = false;

            while packets_received < target_packets {
                let Some(remaining) = deadline.checked_duration_since(tokio::time::Instant::now())
                else {
                    break;
                };
                let wait = if sender_finished {
                    LOOPBACK_TAIL_IDLE_TIMEOUT.min(remaining)
                } else if packets_received > 0 {
                    LOOPBACK_MID_IDLE_TIMEOUT.min(remaining)
                } else {
                    LOOPBACK_INITIAL_IDLE_TIMEOUT.min(remaining)
                };
                if !sender_finished {
                    tokio::select! {
                        biased;
                        res = tokio::time::timeout(wait, receiver.recv_from(&mut buf)) => {
                            match res {
                                Ok(Ok((n, from))) if from == sender_addr => {
                                    packets_received = packets_received.saturating_add(1);
                                    bytes_received = bytes_received.saturating_add(n);
                                }
                                Ok(Ok(_)) => continue,
                                _ => break,
                            }
                        }
                        done = &mut done_rx => {
                            sender_finished = true;
                            if let Ok(actual_sent) = done {
                                target_packets = target_packets.min(actual_sent);
                            }
                        }
                    }
                } else {
                    match tokio::time::timeout(wait, receiver.recv_from(&mut buf)).await {
                        Ok(Ok((n, from))) if from == sender_addr => {
                            packets_received = packets_received.saturating_add(1);
                            bytes_received = bytes_received.saturating_add(n);
                        }
                        Ok(Ok(_)) => continue,
                        _ => break,
                    }
                }
            }
            (packets_received, bytes_received)
        });

        let mut packets_sent = 0usize;
        let mut bytes_sent = 0usize;
        let mut failed_packets = 0usize;
        let mut rounds_completed = 0usize;
        for _ in 0..rounds {
            match send_datagrams_with_pacing(&sender, recv_addr, &payload, UdpSendPacing::Loopback)
                .await
            {
                Ok(stats) => {
                    packets_sent = packets_sent.saturating_add(stats.packets_sent);
                    bytes_sent = bytes_sent.saturating_add(stats.bytes_sent);
                    failed_packets = failed_packets.saturating_add(stats.failed_packets);
                    if stats.bytes_sent > 0 {
                        rounds_completed += 1;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = done_tx.send(packets_sent);
        let (packets_received, bytes_received) = recv_task.await.unwrap_or((0, 0));

        HostBridgeResponse::ok(
            &req.id,
            json!({
                "ok": bytes_received > 0 && rounds_completed > 0,
                "transport": "udp_loopback",
                "endpoint": recv_addr.to_string(),
                "roundsCompleted": rounds_completed,
                "packetsSent": packets_sent,
                "packetsReceived": packets_received,
                "bytesSent": bytes_sent,
                "bytesReceived": bytes_received,
                "failedPackets": failed_packets,
            }),
        )
    }

    /// Offline `.fapp` Local Field Energy (`net.udp.fieldBroadcast`): transmits real UDP frames
    /// over local Wi-Fi/LAN broadcast (`255.255.255.255:9999`) or link-local multicast
    /// (`239.255.108.108:9999`, `TTL=1`) with fixed non-privileged port and zero arbitrary targets.
    pub(super) async fn handle_net_udp_field_broadcast(
        &self,
        req: &HostBridgeRequest,
        params: &Value,
    ) -> HostBridgeResponse {
        const MAX_FIELD_PAYLOAD_BYTES: usize = 64 * 1024;
        let payload = match extract_udp_payload(params) {
            Ok(b) => b,
            Err(msg) => return udp_rpc_err(req, RPC_ERR_INVALID_PARAMS, "INVALID_PARAMS", msg),
        };
        if payload.len() > MAX_FIELD_PAYLOAD_BYTES {
            return udp_rpc_err(
                req,
                RPC_ERR_INVALID_PARAMS,
                "INVALID_PARAMS",
                format!(
                    "field broadcast payload ({}) exceeds max {} bytes per pulse",
                    payload.len(),
                    MAX_FIELD_PAYLOAD_BYTES
                ),
            );
        }

        let bound_bcast = match self.udp_egress_pool.bind_ipv4_broadcast_socket().await {
            Ok(b) => b,
            Err(e) => {
                return udp_rpc_err(
                    req,
                    RPC_ERR_INTERNAL_ERROR,
                    "INTERNAL_ERROR",
                    format!("failed to bind field broadcast UDP socket: {e}"),
                );
            }
        };
        let initial_iface = bound_bcast.egress_interface().map(|i| i.name.clone());
        let first_attempt =
            send_field_broadcast_with_socket(bound_bcast.socket(), &payload, initial_iface).await;
        let final_outcome = match first_attempt {
            Ok(ok) => Ok(ok),
            Err(_) if bound_bcast.bypassed_tunnel() => {
                self.udp_egress_pool
                    .invalidate(IpAddr::V4(Ipv4Addr::BROADCAST));
                match UdpSocket::bind("0.0.0.0:0").await {
                    Ok(fallback_sock) => {
                        send_field_broadcast_with_socket(&fallback_sock, &payload, None).await
                    }
                    Err(e) => Err(format!("failed to bind fallback field broadcast socket: {e}")),
                }
            }
            Err(err) => Err(err),
        };

        match final_outcome {
            Ok((transport, target, stats, egress_iface)) => {
                let bypassed_tunnel = egress_iface.is_some();
                HostBridgeResponse::ok(
                    &req.id,
                    json!({
                        "ok": true,
                        "transport": transport,
                        "target": target.to_string(),
                        "packetsSent": stats.packets_sent,
                        "bytesSent": stats.bytes_sent,
                        "failedPackets": stats.failed_packets,
                        "egressInterface": egress_iface,
                        "bypassedTunnel": bypassed_tunnel,
                    }),
                )
            }
            Err(msg) => udp_rpc_err(req, RPC_ERR_NETWORK_BLOCKED, "NETWORK_BLOCKED", msg),
        }
    }
}

async fn send_field_broadcast_with_socket(
    socket: &UdpSocket,
    payload: &[u8],
    egress_iface: Option<String>,
) -> Result<(&'static str, SocketAddr, UdpDeliveryStats, Option<String>), String> {
    let bcast_target = SocketAddr::new(IpAddr::V4(Ipv4Addr::BROADCAST), DEFAULT_UDP_PORT);
    let _ = socket.set_broadcast(true);
    if let Ok(stats) = send_datagrams_with_socket(socket, bcast_target, payload).await
        && stats.bytes_sent > 0
    {
        return Ok(("udp_lan_broadcast", bcast_target, stats, egress_iface));
    }

    let mcast_target = SocketAddr::new(
        IpAddr::V4(Ipv4Addr::new(239, 255, 108, 108)),
        DEFAULT_UDP_PORT,
    );
    let _ = socket.set_multicast_ttl_v4(1);
    let _ = socket.set_multicast_loop_v4(true);
    match send_datagrams_with_socket(socket, mcast_target, payload).await {
        Ok(stats) if stats.bytes_sent > 0 => {
            Ok(("udp_multicast", mcast_target, stats, egress_iface))
        }
        Ok(_) => Err("local LAN broadcast and link-local multicast both sent 0 bytes".to_string()),
        Err(msg) => Err(format!(
            "local LAN/multicast field broadcast unavailable: {msg}"
        )),
    }
}

#[cfg(test)]
#[path = "runtime_udp_tests.rs"]
mod tests;
