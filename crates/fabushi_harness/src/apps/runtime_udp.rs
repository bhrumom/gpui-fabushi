//! Controlled native OS UDP transmission bridge for offline/packaged `.fapp` MiniApps
//! (`net.udp.send`, `net.udp.sendBatch`, `net.udp.loopback`, `net.udp.fieldBroadcast`).
//!
//! Security & honesty guarantees:
//! - Enforces `net.udp` capability via attenuated `CapabilityToken` (caller in `runtime.rs`).
//! - `net.udp.send` / `sendBatch` accept ONLY globally routable IP literals validated by
//!   `browser_policy::is_public_ip` (rejects loopback, RFC1918, CGNAT, IMDS, multicast, DNS).
//! - `net.udp.loopback` (Local Prayer Wheel) binds its own ephemeral `127.0.0.1:0` sender/receiver
//!   pair inside the host (caller cannot specify any IP/port -> zero local-service SSRF).
//! - `net.udp.fieldBroadcast` (Local Field Energy) emits only to fixed non-privileged port `9999`
//!   on `255.255.255.255` or link-local multicast `239.255.108.108` (`TTL=1`), zero arbitrary IP/port.
//! - Rejects privileged ports (`< 1024`) and well-known UDP amplification ports (`1900`, `5353`, `11211`).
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

pub(super) const DEFAULT_UDP_PORT: u16 = 9999;
pub(super) const MAX_UDP_DATAGRAM_BYTES: usize = 1400;
pub(super) const MAX_UDP_PAYLOAD_BYTES: usize = 1024 * 1024;
pub(super) const MAX_UDP_BATCH_TARGETS: usize = 32;
const MIN_ALLOWED_UDP_PORT: u16 = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
struct UdpDeliveryStats {
    packets_sent: usize,
    bytes_sent: usize,
    failed_packets: usize,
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
    let total_chunks = payload.len().div_ceil(MAX_UDP_DATAGRAM_BYTES);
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
        if delivered && idx + 1 < total_chunks {
            tokio::time::sleep(Duration::from_micros(200)).await;
        }
    }

    Ok(UdpDeliveryStats {
        packets_sent,
        bytes_sent,
        failed_packets,
    })
}

async fn bind_socket_for_ip(ip: IpAddr) -> Result<UdpSocket, String> {
    let bind_addr = match ip {
        IpAddr::V4(_) => "0.0.0.0:0",
        IpAddr::V6(_) => "[::]:0",
    };
    UdpSocket::bind(bind_addr)
        .await
        .map_err(|e| format!("failed to bind local UDP socket ({bind_addr}): {e}"))
}

impl HostBridgeDispatcher {
    pub(super) async fn handle_net_udp_send(
        &self,
        req: &HostBridgeRequest,
        params: &Value,
    ) -> HostBridgeResponse {
        if self.is_offline_mode() {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_OFFLINE_UNAVAILABLE,
                "OFFLINE_UNAVAILABLE",
                "host is currently offline; net.udp.send unavailable",
                None,
            );
        }
        let Some(raw_ip) = params.get("ip").and_then(Value::as_str) else {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_INVALID_PARAMS,
                "INVALID_PARAMS",
                "`ip` string is required",
                None,
            );
        };
        let port = match extract_udp_port(params) {
            Ok(p) => p,
            Err(msg) => {
                return HostBridgeResponse::err(
                    &req.id,
                    RPC_ERR_INVALID_PARAMS,
                    "INVALID_PARAMS",
                    msg,
                    None,
                );
            }
        };
        let target = match parse_validated_public_udp_target(raw_ip, port) {
            Ok(addr) => addr,
            Err(msg) => {
                return HostBridgeResponse::err(
                    &req.id,
                    RPC_ERR_NETWORK_BLOCKED,
                    "NETWORK_BLOCKED",
                    msg,
                    None,
                );
            }
        };
        let payload = match extract_udp_payload(params) {
            Ok(b) => b,
            Err(msg) => {
                return HostBridgeResponse::err(
                    &req.id,
                    RPC_ERR_INVALID_PARAMS,
                    "INVALID_PARAMS",
                    msg,
                    None,
                );
            }
        };
        let socket = match bind_socket_for_ip(target.ip()).await {
            Ok(s) => s,
            Err(msg) => {
                return HostBridgeResponse::err(
                    &req.id,
                    RPC_ERR_INTERNAL_ERROR,
                    "INTERNAL_ERROR",
                    msg,
                    None,
                );
            }
        };
        match send_datagrams_with_socket(&socket, target, &payload).await {
            Ok(stats) => HostBridgeResponse::ok(
                &req.id,
                json!({
                    "ok": stats.bytes_sent > 0,
                    "ip": target.ip().to_string(),
                    "port": target.port(),
                    "packetsSent": stats.packets_sent,
                    "bytesSent": stats.bytes_sent,
                    "failedPackets": stats.failed_packets,
                }),
            ),
            Err(msg) => HostBridgeResponse::err(
                &req.id,
                RPC_ERR_NETWORK_BLOCKED,
                "NETWORK_BLOCKED",
                msg,
                None,
            ),
        }
    }

    pub(super) async fn handle_net_udp_send_batch(
        &self,
        req: &HostBridgeRequest,
        params: &Value,
    ) -> HostBridgeResponse {
        if self.is_offline_mode() {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_OFFLINE_UNAVAILABLE,
                "OFFLINE_UNAVAILABLE",
                "host is currently offline; net.udp.sendBatch unavailable",
                None,
            );
        }
        let Some(raw_targets) = params.get("targets").and_then(Value::as_array) else {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_INVALID_PARAMS,
                "INVALID_PARAMS",
                "`targets` array is required",
                None,
            );
        };
        if raw_targets.is_empty() || raw_targets.len() > MAX_UDP_BATCH_TARGETS {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_INVALID_PARAMS,
                "INVALID_PARAMS",
                format!("`targets` must contain 1..={MAX_UDP_BATCH_TARGETS} items"),
                None,
            );
        }
        let payload = match extract_udp_payload(params) {
            Ok(b) => b,
            Err(msg) => {
                return HostBridgeResponse::err(
                    &req.id,
                    RPC_ERR_INVALID_PARAMS,
                    "INVALID_PARAMS",
                    msg,
                    None,
                );
            }
        };

        let mut validated_targets: Vec<(SocketAddr, Option<String>)> =
            Vec::with_capacity(raw_targets.len());
        for entry in raw_targets {
            let Some(raw_ip) = entry.get("ip").and_then(Value::as_str) else {
                return HostBridgeResponse::err(
                    &req.id,
                    RPC_ERR_INVALID_PARAMS,
                    "INVALID_PARAMS",
                    "each batch target requires an `ip` string",
                    None,
                );
            };
            let port = match extract_udp_port(entry) {
                Ok(p) => p,
                Err(msg) => {
                    return HostBridgeResponse::err(
                        &req.id,
                        RPC_ERR_INVALID_PARAMS,
                        "INVALID_PARAMS",
                        msg,
                        None,
                    );
                }
            };
            let addr = match parse_validated_public_udp_target(raw_ip, port) {
                Ok(a) => a,
                Err(msg) => {
                    return HostBridgeResponse::err(
                        &req.id,
                        RPC_ERR_NETWORK_BLOCKED,
                        "NETWORK_BLOCKED",
                        msg,
                        None,
                    );
                }
            };
            let cc = entry
                .get("countryCode")
                .or_else(|| entry.get("country_code"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_uppercase())
                .filter(|s| !s.is_empty());
            validated_targets.push((addr, cc));
        }

        let mut sock_v4: Option<UdpSocket> = None;
        let mut sock_v6: Option<UdpSocket> = None;
        let mut results = Vec::with_capacity(validated_targets.len());
        let mut delivered_count = 0usize;
        let mut total_bytes_sent = 0usize;
        let mut total_packets_sent = 0usize;

        for (idx, (addr, cc)) in validated_targets.iter().enumerate() {
            let socket_res = match addr.ip() {
                IpAddr::V4(_) => {
                    if sock_v4.is_none() {
                        sock_v4 = bind_socket_for_ip(addr.ip()).await.ok();
                    }
                    sock_v4.as_ref().ok_or_else(|| "failed to bind IPv4 UDP socket".to_string())
                }
                IpAddr::V6(_) => {
                    if sock_v6.is_none() {
                        sock_v6 = bind_socket_for_ip(addr.ip()).await.ok();
                    }
                    sock_v6.as_ref().ok_or_else(|| "failed to bind IPv6 UDP socket".to_string())
                }
            };
            match socket_res {
                Ok(sock) => match send_datagrams_with_socket(sock, *addr, &payload).await {
                    Ok(stats) => {
                        let delivered = stats.bytes_sent > 0;
                        if delivered {
                            delivered_count += 1;
                        }
                        total_bytes_sent = total_bytes_sent.saturating_add(stats.bytes_sent);
                        total_packets_sent = total_packets_sent.saturating_add(stats.packets_sent);
                        results.push(json!({
                            "ip": addr.ip().to_string(),
                            "port": addr.port(),
                            "countryCode": cc,
                            "delivered": delivered,
                            "packetsSent": stats.packets_sent,
                            "bytesSent": stats.bytes_sent,
                            "failedPackets": stats.failed_packets,
                        }));
                    }
                    Err(err) => {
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
                },
                Err(err) => {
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
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }

        HostBridgeResponse::ok(
            &req.id,
            json!({
                "ok": delivered_count > 0,
                "deliveredCount": delivered_count,
                "totalBytesSent": total_bytes_sent,
                "totalPacketsSent": total_packets_sent,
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
            Err(msg) => {
                return HostBridgeResponse::err(
                    &req.id,
                    RPC_ERR_INVALID_PARAMS,
                    "INVALID_PARAMS",
                    msg,
                    None,
                );
            }
        };
        let rounds = params
            .get("rounds")
            .and_then(Value::as_u64)
            .map(|v| v as usize)
            .unwrap_or(1);
        if rounds == 0 || rounds > MAX_LOOPBACK_ROUNDS {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_INVALID_PARAMS,
                "INVALID_PARAMS",
                format!("`rounds` must be between 1 and {MAX_LOOPBACK_ROUNDS}"),
                None,
            );
        }
        if payload.len().saturating_mul(rounds) > MAX_LOOPBACK_TOTAL_BYTES {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_INVALID_PARAMS,
                "INVALID_PARAMS",
                format!(
                    "loopback total bytes ({}) exceeds max {} bytes per RPC",
                    payload.len().saturating_mul(rounds),
                    MAX_LOOPBACK_TOTAL_BYTES
                ),
                None,
            );
        }

        let receiver = match UdpSocket::bind("127.0.0.1:0").await {
            Ok(s) => s,
            Err(e) => {
                return HostBridgeResponse::err(
                    &req.id,
                    RPC_ERR_INTERNAL_ERROR,
                    "INTERNAL_ERROR",
                    format!("failed to bind loopback receiver: {e}"),
                    None,
                );
            }
        };
        let recv_addr = match receiver.local_addr() {
            Ok(a) => a,
            Err(e) => {
                return HostBridgeResponse::err(
                    &req.id,
                    RPC_ERR_INTERNAL_ERROR,
                    "INTERNAL_ERROR",
                    format!("failed reading loopback receiver addr: {e}"),
                    None,
                );
            }
        };
        let sender = match UdpSocket::bind("127.0.0.1:0").await {
            Ok(s) => s,
            Err(e) => {
                return HostBridgeResponse::err(
                    &req.id,
                    RPC_ERR_INTERNAL_ERROR,
                    "INTERNAL_ERROR",
                    format!("failed to bind loopback sender: {e}"),
                    None,
                );
            }
        };
        let sender_addr = match sender.local_addr() {
            Ok(a) => a,
            Err(e) => {
                return HostBridgeResponse::err(
                    &req.id,
                    RPC_ERR_INTERNAL_ERROR,
                    "INTERNAL_ERROR",
                    format!("failed reading loopback sender addr: {e}"),
                    None,
                );
            }
        };

        let expected_packets = payload.len().div_ceil(MAX_UDP_DATAGRAM_BYTES) * rounds;
        let recv_task = tokio::spawn(async move {
            let mut packets_received = 0usize;
            let mut bytes_received = 0usize;
            let mut buf = [0u8; MAX_UDP_DATAGRAM_BYTES + 64];
            while packets_received < expected_packets {
                match tokio::time::timeout(
                    Duration::from_millis(450),
                    receiver.recv_from(&mut buf),
                )
                .await
                {
                    Ok(Ok((n, from))) if from == sender_addr => {
                        packets_received = packets_received.saturating_add(1);
                        bytes_received = bytes_received.saturating_add(n);
                    }
                    Ok(Ok(_)) => continue,
                    _ => break,
                }
            }
            (packets_received, bytes_received)
        });

        let mut packets_sent = 0usize;
        let mut bytes_sent = 0usize;
        let mut failed_packets = 0usize;
        let mut rounds_completed = 0usize;
        for _ in 0..rounds {
            match send_datagrams_with_socket(&sender, recv_addr, &payload).await {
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
            Err(msg) => {
                return HostBridgeResponse::err(
                    &req.id,
                    RPC_ERR_INVALID_PARAMS,
                    "INVALID_PARAMS",
                    msg,
                    None,
                );
            }
        };
        if payload.len() > MAX_FIELD_PAYLOAD_BYTES {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_INVALID_PARAMS,
                "INVALID_PARAMS",
                format!(
                    "field broadcast payload ({}) exceeds max {} bytes per pulse",
                    payload.len(),
                    MAX_FIELD_PAYLOAD_BYTES
                ),
                None,
            );
        }

        let socket = match UdpSocket::bind("0.0.0.0:0").await {
            Ok(s) => s,
            Err(e) => {
                return HostBridgeResponse::err(
                    &req.id,
                    RPC_ERR_INTERNAL_ERROR,
                    "INTERNAL_ERROR",
                    format!("failed to bind field broadcast UDP socket: {e}"),
                    None,
                );
            }
        };
        let _ = socket.set_broadcast(true);
        let bcast_target = SocketAddr::new(IpAddr::V4(Ipv4Addr::BROADCAST), DEFAULT_UDP_PORT);
        if let Ok(stats) = send_datagrams_with_socket(&socket, bcast_target, &payload).await {
            if stats.bytes_sent > 0 {
                return HostBridgeResponse::ok(
                    &req.id,
                    json!({
                        "ok": true,
                        "transport": "udp_lan_broadcast",
                        "target": bcast_target.to_string(),
                        "packetsSent": stats.packets_sent,
                        "bytesSent": stats.bytes_sent,
                        "failedPackets": stats.failed_packets,
                    }),
                );
            }
        }

        let _ = socket.set_multicast_ttl_v4(1);
        let _ = socket.set_multicast_loop_v4(true);
        let mcast_target = SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(239, 255, 108, 108)),
            DEFAULT_UDP_PORT,
        );
        match send_datagrams_with_socket(&socket, mcast_target, &payload).await {
            Ok(stats) if stats.bytes_sent > 0 => HostBridgeResponse::ok(
                &req.id,
                json!({
                    "ok": true,
                    "transport": "udp_multicast",
                    "target": mcast_target.to_string(),
                    "packetsSent": stats.packets_sent,
                    "bytesSent": stats.bytes_sent,
                    "failedPackets": stats.failed_packets,
                }),
            ),
            Ok(_) => HostBridgeResponse::err(
                &req.id,
                RPC_ERR_NETWORK_BLOCKED,
                "NETWORK_BLOCKED",
                "local LAN broadcast and link-local multicast both sent 0 bytes",
                None,
            ),
            Err(msg) => HostBridgeResponse::err(
                &req.id,
                RPC_ERR_NETWORK_BLOCKED,
                "NETWORK_BLOCKED",
                format!("local LAN/multicast field broadcast unavailable: {msg}"),
                None,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn udp_target_validator_enforces_public_ip_and_safe_ports() {
        assert!(parse_validated_public_udp_target("1.0.1.0", 9999).is_ok());
        assert!(parse_validated_public_udp_target("8.8.8.8", 9999).is_ok());
        assert!(parse_validated_public_udp_target("127.0.0.1", 9999).is_err());
        assert!(parse_validated_public_udp_target("10.0.0.1", 9999).is_err());
        assert!(parse_validated_public_udp_target("192.168.1.1", 9999).is_err());
        assert!(parse_validated_public_udp_target("169.254.169.254", 9999).is_err());
        assert!(parse_validated_public_udp_target("example.com", 9999).is_err());
        assert!(parse_validated_public_udp_target("8.8.8.8", 53).is_err());
        assert!(parse_validated_public_udp_target("8.8.8.8", 123).is_err());
        assert!(parse_validated_public_udp_target("8.8.8.8", 1900).is_err());
        assert!(parse_validated_public_udp_target("8.8.8.8", 5353).is_err());
        assert!(parse_validated_public_udp_target("8.8.8.8", 11211).is_err());
    }

    #[tokio::test]
    async fn udp_datagram_fragmentation_delivers_exact_bytes_over_real_os_socket() {
        let receiver = UdpSocket::bind("127.0.0.1:0").await.expect("bind receiver");
        let recv_addr = receiver.local_addr().expect("receiver addr");
        let sender = UdpSocket::bind("127.0.0.1:0").await.expect("bind sender");

        let payload: Vec<u8> = (0..5_000u32).map(|i| (i % 251) as u8).collect();
        let recv_task = tokio::spawn(async move {
            let mut got = Vec::new();
            let mut pkt_sizes = Vec::new();
            let mut buf = [0u8; 2048];
            for _ in 0..4 {
                let (n, _) = tokio::time::timeout(Duration::from_secs(2), receiver.recv_from(&mut buf))
                    .await
                    .expect("recv timeout")
                    .expect("recv_from");
                pkt_sizes.push(n);
                got.extend_from_slice(&buf[..n]);
            }
            (got, pkt_sizes)
        });

        let stats = send_datagrams_with_socket(&sender, recv_addr, &payload)
            .await
            .expect("send datagrams");
        assert_eq!(stats.packets_sent, 4);
        assert_eq!(stats.bytes_sent, 5_000);
        assert_eq!(stats.failed_packets, 0);

        let (received, pkt_sizes) = recv_task.await.expect("join receiver");
        assert_eq!(pkt_sizes, vec![1400, 1400, 1400, 800]);
        assert_eq!(received, payload);
    }
}
