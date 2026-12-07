use crate::db::ServerDatabase;
use crate::db::mcp_oauth_store::random_hex;
use crate::db::remote_assist_store::RemoteSessionRecord;
use crate::routes::{err_resp, map_telegram_err};
use crate::server::{AppState, AuthBearer, ClientIp};
use axum::{
    extract::{
        ConnectInfo, Extension, Query, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Json, Response},
};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use futures::{SinkExt, StreamExt};
use gpui_telegram_core::error::Result as CoreResult;
use gpui_telegram_proto::computer_contracts::PendingComputerCommandDto;
use gpui_telegram_proto::tailnet_contracts::{
    DerpClientFrame, DerpServerFrame, TailnetNetMap, TailnetPeerDescriptor, TailnetRegisterRequest,
    TailnetStunResponse, canonical_derp_hello_message,
};
use parking_lot::RwLock;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const DERP_OUTBOUND_QUEUE_CAP: usize = 256;
const DERP_MAX_WS_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
const DERP_MAX_PACKET_B64_LEN: usize = 4 * 1024 * 1024;
const DERP_MAX_FRAMES_PER_SEC: f64 = 200.0;
const DERP_FRAME_BURST_CAP: f64 = 400.0;
const DERP_MAX_BYTES_PER_SEC: f64 = 16.0 * 1024.0 * 1024.0;
const DERP_BYTE_BURST_CAP: f64 = 24.0 * 1024.0 * 1024.0;
const TAILNET_REG_MAX_CLOCK_SKEW_MS: i64 = 5 * 60_000;

#[derive(Clone)]
struct DerpSessionEntry {
    session_gen: u64,
    owner_user_id: u64,
    device_id: String,
    node_public_key: String,
    tx: mpsc::Sender<DerpServerFrame>,
}

#[derive(Clone)]
struct AssistGuestDerpEntry {
    session_gen: u64,
    session_id: String,
    target_device_id: String,
    guest_node_key: String,
    tx: mpsc::Sender<DerpServerFrame>,
}

#[derive(Default)]
struct DerpRegistry {
    by_device: HashMap<(u64, String), DerpSessionEntry>,
    by_node_key: HashMap<(u64, String), DerpSessionEntry>,
    assist_guests: HashMap<(u64, String), AssistGuestDerpEntry>,
}

struct DerpRateLimiter {
    frame_tokens: f64,
    byte_tokens: f64,
    last_refill: Instant,
}

impl DerpRateLimiter {
    fn new() -> Self {
        Self {
            frame_tokens: DERP_FRAME_BURST_CAP,
            byte_tokens: DERP_BYTE_BURST_CAP,
            last_refill: Instant::now(),
        }
    }

    fn allow(&mut self, bytes: usize) -> bool {
        let now = Instant::now();
        let elapsed = now.saturating_duration_since(self.last_refill).as_secs_f64();
        self.last_refill = now;
        self.frame_tokens =
            (self.frame_tokens + elapsed * DERP_MAX_FRAMES_PER_SEC).min(DERP_FRAME_BURST_CAP);
        self.byte_tokens =
            (self.byte_tokens + elapsed * DERP_MAX_BYTES_PER_SEC).min(DERP_BYTE_BURST_CAP);
        let cost_bytes = bytes as f64;
        if self.frame_tokens >= 1.0 && self.byte_tokens >= cost_bytes {
            self.frame_tokens -= 1.0;
            self.byte_tokens -= cost_bytes;
            true
        } else {
            false
        }
    }
}

/// Built-in Tailscale-style coordination + DERP relay state stored in `AppState`.
pub struct TailnetCoordService {
    db: Arc<ServerDatabase>,
    seq: AtomicU64,
    next_session_gen: AtomicU64,
    dropped_packets_total: AtomicU64,
    registry: RwLock<DerpRegistry>,
}

impl TailnetCoordService {
    pub fn new(db: Arc<ServerDatabase>) -> Self {
        Self {
            db,
            seq: AtomicU64::new(1),
            next_session_gen: AtomicU64::new(1),
            dropped_packets_total: AtomicU64::new(0),
            registry: RwLock::new(DerpRegistry::default()),
        }
    }

    pub fn next_conn_generation(&self) -> u64 {
        self.next_session_gen.fetch_add(1, Ordering::SeqCst)
    }

    /// Returns the total number of outbound DERP frames dropped due to full peer queues
    /// (without disconnecting the peer session).
    pub fn dropped_packets_total(&self) -> u64 {
        self.dropped_packets_total.load(Ordering::Relaxed)
    }

    pub fn is_device_derp_connected(&self, owner_user_id: u64, device_id: &str) -> bool {
        let trimmed = device_id.trim();
        if trimmed.is_empty() {
            return false;
        }
        self.registry
            .read()
            .by_device
            .contains_key(&(owner_user_id, trimmed.to_string()))
    }

    pub fn connected_device_ids_for_user(&self, owner_user_id: u64) -> HashSet<String> {
        self.registry
            .read()
            .by_device
            .iter()
            .filter_map(|((uid, dev_id), _)| {
                if *uid == owner_user_id {
                    Some(dev_id.clone())
                } else {
                    None
                }
            })
            .collect()
    }

    pub fn register_session(
        &self,
        session_gen: u64,
        owner_user_id: u64,
        device_id: String,
        node_public_key: String,
        tx: mpsc::Sender<DerpServerFrame>,
    ) {
        let mut reg = self.registry.write();
        if let Some(prev) = reg.by_device.get(&(owner_user_id, device_id.clone())) {
            if prev.session_gen > session_gen {
                return;
            }
            if !prev.node_public_key.is_empty() && prev.node_public_key != node_public_key {
                let old_key = (owner_user_id, prev.node_public_key.clone());
                if reg
                    .by_node_key
                    .get(&old_key)
                    .is_some_and(|e| e.session_gen <= session_gen)
                {
                    reg.by_node_key.remove(&old_key);
                }
            }
        }
        if !node_public_key.is_empty() {
            if let Some(prev_nk) = reg
                .by_node_key
                .get(&(owner_user_id, node_public_key.clone()))
            {
                if prev_nk.session_gen > session_gen {
                    return;
                }
                if prev_nk.device_id != device_id {
                    let old_dev = (owner_user_id, prev_nk.device_id.clone());
                    if reg
                        .by_device
                        .get(&old_dev)
                        .is_some_and(|e| e.session_gen <= session_gen)
                    {
                        reg.by_device.remove(&old_dev);
                    }
                }
            }
        }

        let entry = DerpSessionEntry {
            session_gen,
            owner_user_id,
            device_id: device_id.clone(),
            node_public_key: node_public_key.clone(),
            tx,
        };
        reg.by_device
            .insert((owner_user_id, device_id), entry.clone());
        if !node_public_key.is_empty() {
            reg.by_node_key
                .insert((owner_user_id, node_public_key), entry);
        }
    }

    pub fn unregister_session(
        &self,
        session_gen: u64,
        owner_user_id: u64,
        device_id: &str,
        node_public_key: &str,
    ) -> bool {
        let mut reg = self.registry.write();
        let mut removed_device = false;
        let dev_key = (owner_user_id, device_id.to_string());
        if reg
            .by_device
            .get(&dev_key)
            .is_some_and(|e| e.session_gen == session_gen)
        {
            reg.by_device.remove(&dev_key);
            removed_device = true;
        }
        if !node_public_key.is_empty() {
            let nk_key = (owner_user_id, node_public_key.to_string());
            if reg
                .by_node_key
                .get(&nk_key)
                .is_some_and(|e| e.session_gen == session_gen)
            {
                reg.by_node_key.remove(&nk_key);
            }
        }
        removed_device
    }

    /// Force-unregisters any active DERP session for `(owner_user_id, device_id)` when the device
    /// notifies graceful offline transition.
    pub fn disconnect_device_sessions(&self, owner_user_id: u64, device_id: &str) -> bool {
        let dev = device_id.trim();
        if dev.is_empty() {
            return false;
        }
        let mut reg = self.registry.write();
        if let Some(entry) = reg.by_device.remove(&(owner_user_id, dev.to_string())) {
            if !entry.node_public_key.is_empty() {
                let nk = (owner_user_id, entry.node_public_key.clone());
                if reg
                    .by_node_key
                    .get(&nk)
                    .is_some_and(|e| e.session_gen == entry.session_gen)
                {
                    reg.by_node_key.remove(&nk);
                }
            }
            true
        } else {
            false
        }
    }

    fn register_assist_guest(
        &self,
        session_gen: u64,
        session_id: String,
        owner_user_id: u64,
        target_device_id: String,
        guest_node_key: String,
        tx: mpsc::Sender<DerpServerFrame>,
    ) {
        if guest_node_key.is_empty() {
            return;
        }
        self.registry.write().assist_guests.insert(
            (owner_user_id, guest_node_key.clone()),
            AssistGuestDerpEntry {
                session_gen,
                session_id,
                target_device_id,
                guest_node_key,
                tx,
            },
        );
    }

    fn unregister_assist_guest(&self, session_gen: u64, owner_user_id: u64, guest_node_key: &str) {
        if guest_node_key.is_empty() {
            return;
        }
        let key = (owner_user_id, guest_node_key.to_string());
        let mut reg = self.registry.write();
        if reg
            .assist_guests
            .get(&key)
            .is_some_and(|e| e.session_gen == session_gen)
        {
            reg.assist_guests.remove(&key);
        }
    }

    pub fn unregister_assist_guests_by_session(&self, session_id: &str) {
        let mut reg = self.registry.write();
        reg.assist_guests
            .retain(|_, entry| entry.session_id != session_id);
    }

    fn build_netmap_from_peers(
        &self,
        owner_user_id: u64,
        all_peers: &[TailnetPeerDescriptor],
        self_device_id: Option<&str>,
        now_ms: i64,
    ) -> TailnetNetMap {
        let self_did = self_device_id.map(str::trim).filter(|s| !s.is_empty());
        let mut self_peer: Option<TailnetPeerDescriptor> = None;
        let mut peers = Vec::with_capacity(all_peers.len());

        for p in all_peers {
            if self_did.is_some_and(|did| p.device_id == did) && self_peer.is_none() {
                self_peer = Some(p.clone());
            } else {
                peers.push(p.clone());
            }
        }

        let seq = self.seq.fetch_add(1, Ordering::SeqCst);
        TailnetNetMap {
            owner_user_id,
            seq,
            generated_at_ms: now_ms,
            derp_region: "primary".to_string(),
            derp_ws_path: "/api/v1/tailnet/derp".to_string(),
            stun_http_path: "/api/v1/tailnet/stun".to_string(),
            self_peer,
            peers,
        }
    }

    pub fn build_netmap_for_user(
        &self,
        owner_user_id: u64,
        self_device_id: Option<&str>,
        now_ms: i64,
    ) -> CoreResult<TailnetNetMap> {
        let connected = self.connected_device_ids_for_user(owner_user_id);
        let all_peers = self
            .db
            .list_tailnet_peers(owner_user_id, now_ms, &connected)?;
        Ok(self.build_netmap_from_peers(owner_user_id, &all_peers, self_device_id, now_ms))
    }

    pub fn build_scoped_netmap_for_guest(
        &self,
        owner_user_id: u64,
        target_device_id: &str,
        now_ms: i64,
    ) -> CoreResult<TailnetNetMap> {
        let connected = self.connected_device_ids_for_user(owner_user_id);
        let target_peers: Vec<TailnetPeerDescriptor> = self
            .db
            .list_tailnet_peers(owner_user_id, now_ms, &connected)?
            .into_iter()
            .filter(|p| p.device_id == target_device_id)
            .collect();
        let seq = self.seq.fetch_add(1, Ordering::SeqCst);
        Ok(TailnetNetMap {
            owner_user_id,
            seq,
            generated_at_ms: now_ms,
            derp_region: "primary".to_string(),
            derp_ws_path: "/api/v1/fabushi/remote/tailnet/derp".to_string(),
            stun_http_path: "/api/v1/fabushi/remote/tailnet/stun".to_string(),
            self_peer: None,
            peers: target_peers,
        })
    }

    pub fn broadcast_netmap_for_user(&self, owner_user_id: u64) {
        self.broadcast_netmap_for_user_except(owner_user_id, None);
    }

    fn broadcast_netmap_for_user_except(&self, owner_user_id: u64, except_gen: Option<u64>) {
        let (targets, connected): (
            Vec<(u64, String, String, mpsc::Sender<DerpServerFrame>)>,
            HashSet<String>,
        ) = {
            let reg = self.registry.read();
            let mut targets = Vec::new();
            let mut connected = HashSet::new();
            for e in reg.by_device.values() {
                if e.owner_user_id == owner_user_id {
                    connected.insert(e.device_id.clone());
                    if Some(e.session_gen) != except_gen {
                        targets.push((
                            e.session_gen,
                            e.device_id.clone(),
                            e.node_public_key.clone(),
                            e.tx.clone(),
                        ));
                    }
                }
            }
            (targets, connected)
        };
        if targets.is_empty() {
            return;
        }
        // Single cached DB query per user broadcast (eliminates N+1 SQLite queries).
        let now_ms = chrono::Utc::now().timestamp_millis();
        let Ok(all_peers) = self.db.list_tailnet_peers(owner_user_id, now_ms, &connected) else {
            return;
        };
        for (session_gen, dev_id, nk, tx) in targets {
            let netmap =
                self.build_netmap_from_peers(owner_user_id, &all_peers, Some(&dev_id), now_ms);
            match tx.try_send(DerpServerFrame::NetMapUpdate { netmap }) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    self.dropped_packets_total.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(
                        owner_user_id,
                        device_id = %dev_id,
                        "DERP outbound queue full while broadcasting NetMapUpdate; dropping frame without disconnecting peer"
                    );
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    self.unregister_session(session_gen, owner_user_id, &dev_id, &nk);
                }
            }
        }
    }

    pub fn dispatch_command_to_device(
        &self,
        owner_user_id: u64,
        device_id: &str,
        cmd: PendingComputerCommandDto,
    ) -> bool {
        let trimmed = device_id.trim();
        if trimmed.is_empty() {
            return false;
        }
        let entry_opt = {
            let reg = self.registry.read();
            reg.by_device
                .get(&(owner_user_id, trimmed.to_string()))
                .cloned()
        };
        let Some(entry) = entry_opt else {
            return false;
        };
        match entry
            .tx
            .try_send(DerpServerFrame::ServerCommandDispatch { command: cmd })
        {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.dropped_packets_total.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(
                    owner_user_id,
                    device_id = %entry.device_id,
                    "DERP outbound queue full during command dispatch; falling back without unregistering peer"
                );
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                self.unregister_session(
                    entry.session_gen,
                    owner_user_id,
                    &entry.device_id,
                    &entry.node_public_key,
                );
                false
            }
        }
    }

    pub fn forward_packet_to_peer(
        &self,
        owner_user_id: u64,
        src_device_id: &str,
        src_node_key: &str,
        dst_node_key: &str,
        packet_b64: String,
    ) -> bool {
        let dst = dst_node_key.trim();
        if dst.is_empty() {
            return false;
        }
        let (peer_opt, guest_opt) = {
            let reg = self.registry.read();
            let peer = reg
                .by_node_key
                .get(&(owner_user_id, dst.to_string()))
                .cloned();
            let guest = if peer.is_none() {
                reg.assist_guests
                    .get(&(owner_user_id, dst.to_string()))
                    .filter(|g| g.target_device_id == src_device_id)
                    .cloned()
            } else {
                None
            };
            (peer, guest)
        };

        if let Some(entry) = peer_opt {
            return match entry.tx.try_send(DerpServerFrame::RecvPacket {
                src_node_key: src_node_key.to_string(),
                packet_b64,
            }) {
                Ok(()) => true,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    self.dropped_packets_total.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(
                        owner_user_id,
                        device_id = %entry.device_id,
                        "DERP outbound queue full on RecvPacket; dropping packet without disconnecting peer"
                    );
                    false
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    self.unregister_session(
                        entry.session_gen,
                        owner_user_id,
                        &entry.device_id,
                        &entry.node_public_key,
                    );
                    false
                }
            };
        }

        if let Some(guest) = guest_opt {
            return match guest.tx.try_send(DerpServerFrame::RecvPacket {
                src_node_key: src_node_key.to_string(),
                packet_b64,
            }) {
                Ok(()) => true,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    self.dropped_packets_total.fetch_add(1, Ordering::Relaxed);
                    false
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    self.unregister_assist_guest(
                        guest.session_gen,
                        owner_user_id,
                        &guest.guest_node_key,
                    );
                    false
                }
            };
        }

        false
    }

    /// Forwards a packet from an approved assist guest STRICTLY to its authorized `target_device_id`.
    fn forward_packet_from_assist_guest(
        &self,
        owner_user_id: u64,
        target_device_id: &str,
        guest_node_key: &str,
        dst_node_key: &str,
        packet_b64: String,
    ) -> bool {
        let dst = dst_node_key.trim();
        if dst.is_empty() {
            return false;
        }
        let target_entry = {
            let reg = self.registry.read();
            reg.by_device
                .get(&(owner_user_id, target_device_id.to_string()))
                .filter(|e| e.node_public_key == dst)
                .cloned()
        };
        let Some(entry) = target_entry else {
            return false;
        };
        match entry.tx.try_send(DerpServerFrame::RecvPacket {
            src_node_key: guest_node_key.to_string(),
            packet_b64,
        }) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.dropped_packets_total.fetch_add(1, Ordering::Relaxed);
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                self.unregister_session(
                    entry.session_gen,
                    owner_user_id,
                    &entry.device_id,
                    &entry.node_public_key,
                );
                false
            }
        }
    }
}

fn header_device_id(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-device-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn decode_hex(raw: &str) -> Result<Vec<u8>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty hex string".to_string());
    }
    if trimmed.len() % 2 != 0 {
        return Err("odd number of hex characters".to_string());
    }
    let bytes = trimmed.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = hex_nibble(pair[0]).ok_or_else(|| "invalid hex character".to_string())?;
        let lo = hex_nibble(pair[1]).ok_or_else(|| "invalid hex character".to_string())?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn verify_ed25519_hex(
    public_key_hex: &str,
    message: &[u8],
    sig_hex: &str,
) -> Result<(), (StatusCode, &'static str, String)> {
    let pk_bytes = decode_hex(public_key_hex).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            "invalid_machine_public_key",
            format!("Invalid machine_public_key hex: {e}"),
        )
    })?;
    let pk_arr: [u8; 32] = pk_bytes.try_into().map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "invalid_machine_public_key",
            "machine_public_key must be 32 bytes (64 hex chars)".to_string(),
        )
    })?;
    let verifying_key = VerifyingKey::from_bytes(&pk_arr).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            "invalid_machine_public_key",
            format!("Invalid Ed25519 machine_public_key: {e}"),
        )
    })?;
    let sig_bytes = decode_hex(sig_hex).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            "invalid_signature",
            format!("Invalid signature_hex: {e}"),
        )
    })?;
    let signature = Signature::from_slice(&sig_bytes).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            "invalid_signature",
            format!("Malformed Ed25519 signature: {e}"),
        )
    })?;
    verifying_key.verify(message, &signature).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            "signature_verification_failed",
            format!("Ed25519 signature invalid: {e}"),
        )
    })
}

fn verify_tailnet_register_signature(
    owner_user_id: u64,
    req: &TailnetRegisterRequest,
    sig_hex: &str,
    now_ms: i64,
) -> Result<(), Response> {
    if req.timestamp_ms <= 0 || (now_ms - req.timestamp_ms).abs() > TAILNET_REG_MAX_CLOCK_SKEW_MS {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "stale_timestamp",
            "Tailnet registration timestamp is expired or skewed beyond 5 minutes",
        ));
    }
    let canonical = req.canonical_signing_message(owner_user_id);
    verify_ed25519_hex(&req.machine_public_key, canonical.as_bytes(), sig_hex)
        .map_err(|(st, code, msg)| err_resp(st, code, &msg))
}

fn is_trusted_proxy_peer_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
                || v6
                    .to_ipv4_mapped()
                    .is_some_and(|v4| v4.is_loopback() || v4.is_private() || v4.is_link_local())
        }
    }
}

fn extract_stun_observed_addr(
    headers: &HeaderMap,
    client_ip_ext: Option<&ClientIp>,
    connect_info: Option<&ConnectInfo<SocketAddr>>,
) -> (String, u16) {
    let peer_addr = connect_info.map(|c| c.0);
    let trust_proxy_env = std::env::var("FABUSHI_TRUST_PROXY_HEADERS")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    let trust_forwarded = match peer_addr {
        Some(sa) => trust_proxy_env || is_trusted_proxy_peer_ip(sa.ip()),
        None => trust_proxy_env,
    };

    let forwarded_port = if trust_forwarded {
        headers
            .get("x-forwarded-port")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u16>().ok())
    } else {
        None
    };

    if let Some(ClientIp(ip)) = client_ip_ext {
        let trimmed = ip.trim();
        if !trimmed.is_empty() && trimmed != "local" {
            if let Ok(sa) = trimmed.parse::<SocketAddr>() {
                return (sa.ip().to_string(), sa.port());
            }
            let cleaned = trimmed.trim_start_matches('[').trim_end_matches(']');
            if let Ok(parsed_ip) = cleaned.parse::<IpAddr>() {
                let port = forwarded_port
                    .or_else(|| peer_addr.map(|s| s.port()))
                    .unwrap_or(0);
                return (parsed_ip.to_string(), port);
            }
        }
    }

    if let Some(sa) = peer_addr {
        return (sa.ip().to_string(), sa.port());
    }

    ("127.0.0.1".to_string(), forwarded_port.unwrap_or(0))
}

#[derive(Debug, Default, Deserialize)]
pub struct DerpWsQuery {
    pub token: Option<String>,
    pub session_id: Option<String>,
}

enum DerpWsAuth {
    User { owner_user_id: u64 },
    AssistGuest { session: RemoteSessionRecord },
}

fn extract_ws_bearer_token(headers: &HeaderMap, query: &DerpWsQuery) -> Option<String> {
    if let Some(raw) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(raw.to_string());
    }
    query
        .token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn authenticate_derp_ws(
    headers: &HeaderMap,
    query: &DerpWsQuery,
    state: &AppState,
) -> Result<DerpWsAuth, Response> {
    let Some(token) = extract_ws_bearer_token(headers, query) else {
        return Err(err_resp(
            StatusCode::UNAUTHORIZED,
            "missing_token",
            "Authorization Bearer token is required for DERP relay",
        ));
    };

    if token.starts_with("fbrelay_") {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let verified = if let Some(ref sid) = query
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            state.db.verify_assist_relay_token_at(&token, sid, now_ms)
        } else {
            state.db.verify_assist_relay_token_only(&token, now_ms)
        };
        return match verified {
            Ok(Some(rec)) => {
                if rec.consent_status != "approved" {
                    return Err(err_resp(
                        StatusCode::FORBIDDEN,
                        "host_consent_pending",
                        "Host has not yet approved this remote assist session",
                    ));
                }
                Ok(DerpWsAuth::AssistGuest { session: rec })
            }
            _ => Err(err_resp(
                StatusCode::UNAUTHORIZED,
                "invalid_relay_token",
                "Invalid, expired, or ended assist relay session",
            )),
        };
    }

    match state.session_store.verify_token_with_status(&token) {
        Ok(crate::auth::session_store::TokenVerifyOutcome::Valid(rec)) => Ok(DerpWsAuth::User {
            owner_user_id: rec.user_id,
        }),
        Ok(crate::auth::session_store::TokenVerifyOutcome::Rejected) => Err(err_resp(
            StatusCode::UNAUTHORIZED,
            "invalid_token",
            "Session token is invalid, expired, or revoked",
        )),
        Ok(crate::auth::session_store::TokenVerifyOutcome::NotFound) => {
            if let Some(sess) = state.session_manager.verify_token(&token) {
                Ok(DerpWsAuth::User {
                    owner_user_id: sess.user_id.0,
                })
            } else {
                Err(err_resp(
                    StatusCode::UNAUTHORIZED,
                    "invalid_token",
                    "Session token is invalid, expired, or revoked",
                ))
            }
        }
        Err(_) => Err(err_resp(
            StatusCode::SERVICE_UNAVAILABLE,
            "auth_store_unavailable",
            "Authentication store temporarily unavailable",
        )),
    }
}

// ============================================================================
// HTTP & WebSocket Route Handlers
// ============================================================================

pub async fn tailnet_register(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<TailnetRegisterRequest>,
) -> Response {
    let device_id = req.device_id.trim();
    if device_id.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_device_id",
            "device_id must not be empty",
        );
    }

    let now_ms = chrono::Utc::now().timestamp_millis();

    let sig_opt = req
        .signature_hex
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    // Enforce key pinning: once a device has registered a `machine_public_key`, reject any
    // unsigned overwrite or conflicting `machine_public_key`.
    match state
        .db
        .get_pinned_machine_public_key(auth.user_id.0, device_id)
    {
        Ok(Some(pinned_key)) => {
            if sig_opt.is_none() {
                return err_resp(
                    StatusCode::FORBIDDEN,
                    "key_pinning_violation",
                    "Signed registration is required for an already-pinned Tailnet device",
                );
            }
            if req.machine_public_key.trim() != pinned_key {
                return err_resp(
                    StatusCode::FORBIDDEN,
                    "key_pinning_mismatch",
                    "machine_public_key does not match the pinned key for this device_id",
                );
            }
        }
        Ok(None) => {}
        Err(e) => return map_telegram_err(e),
    }

    if let Some(sig_hex) = sig_opt {
        if let Err(resp) = verify_tailnet_register_signature(auth.user_id.0, &req, sig_hex, now_ms)
        {
            return resp;
        }
    } else if !req.machine_public_key.trim().is_empty() {
        return err_resp(
            StatusCode::FORBIDDEN,
            "missing_registration_signature",
            "Ed25519 signature_hex is required whenever machine_public_key is provided",
        );
    }

    if let Err(e) = state
        .db
        .upsert_tailnet_computer_node(auth.user_id.0, &req, now_ms)
    {
        return map_telegram_err(e);
    }

    state.tailnet.broadcast_netmap_for_user(auth.user_id.0);

    match state
        .tailnet
        .build_netmap_for_user(auth.user_id.0, Some(device_id), now_ms)
    {
        Ok(netmap) => (StatusCode::OK, Json(netmap)).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn tailnet_netmap(
    auth: AuthBearer,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
) -> Response {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let req_dev = header_device_id(&headers);
    if let Some(ref dev_id) = req_dev {
        let _ = state
            .db
            .touch_local_device_heartbeat_by_device_id(auth.user_id.0, dev_id, now_ms);
    }
    match state
        .tailnet
        .build_netmap_for_user(auth.user_id.0, req_dev.as_deref(), now_ms)
    {
        Ok(netmap) => (StatusCode::OK, Json(netmap)).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn tailnet_stun(
    _auth: AuthBearer,
    headers: HeaderMap,
    client_ip: Option<Extension<ClientIp>>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
) -> Response {
    let (observed_ip, observed_port) = extract_stun_observed_addr(
        &headers,
        client_ip.as_ref().map(|e| &e.0),
        connect_info.as_ref().map(|e| &e.0),
    );
    let server_time_ms = chrono::Utc::now().timestamp_millis();
    (
        StatusCode::OK,
        Json(TailnetStunResponse {
            observed_ip,
            observed_port,
            server_time_ms,
        }),
    )
        .into_response()
}

pub async fn tailnet_derp_ws(
    headers: HeaderMap,
    Query(query): Query<DerpWsQuery>,
    State(state): State<Arc<AppState>>,
    ws: WebSocketUpgrade,
) -> Response {
    let ws_auth = match authenticate_derp_ws(&headers, &query, &state) {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    let ws = ws
        .max_message_size(DERP_MAX_WS_MESSAGE_BYTES)
        .max_frame_size(DERP_MAX_WS_MESSAGE_BYTES);
    match ws_auth {
        DerpWsAuth::User { owner_user_id } => {
            ws.on_upgrade(move |socket| handle_derp_socket(socket, owner_user_id, state))
        }
        DerpWsAuth::AssistGuest { session } => {
            ws.on_upgrade(move |socket| handle_derp_guest_socket(socket, session, state))
        }
    }
}

async fn handle_derp_socket(socket: WebSocket, owner_user_id: u64, state: Arc<AppState>) {
    let (mut ws_sender, mut ws_receiver) = socket.split();
    let (tx, mut rx) = mpsc::channel::<DerpServerFrame>(DERP_OUTBOUND_QUEUE_CAP);

    let forward_task = tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            if let Ok(json) = serde_json::to_string(&frame) {
                if ws_sender.send(Message::Text(json.into())).await.is_err() {
                    break;
                }
            }
        }
    });

    let conn_gen = state.tailnet.next_conn_generation();
    let challenge_nonce_hex = random_hex(16);
    let _ = tx.try_send(DerpServerFrame::Challenge {
        nonce_hex: challenge_nonce_hex.clone(),
    });

    let mut registered: Option<(String, String)> = None;
    let mut last_activity = tokio::time::Instant::now();
    let inactivity_limit = Duration::from_secs(state.config.ws_inactivity_timeout_secs.max(120));
    let mut heartbeat_timer = tokio::time::interval(Duration::from_secs(30));
    let mut rate_limiter = DerpRateLimiter::new();

    loop {
        tokio::select! {
            _ = heartbeat_timer.tick() => { if last_activity.elapsed() >= inactivity_limit { break; } }
            msg = ws_receiver.next() => {
                let (frame_len, parsed_frame) = match msg {
                    Some(Ok(Message::Text(text))) => {
                        last_activity = tokio::time::Instant::now();
                        (text.len(), serde_json::from_str::<DerpClientFrame>(&text))
                    }
                    Some(Ok(Message::Binary(bytes))) => {
                        last_activity = tokio::time::Instant::now();
                        (bytes.len(), serde_json::from_slice::<DerpClientFrame>(&bytes))
                    }
                    Some(Ok(Message::Ping(_))) | Some(Ok(Message::Pong(_))) => {
                        last_activity = tokio::time::Instant::now();
                        continue;
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                };

                if !rate_limiter.allow(frame_len) {
                    let _ = tx.try_send(DerpServerFrame::Error {
                        code: "rate_limited".to_string(),
                        message: "DERP per-connection rate limit exceeded".to_string(),
                    });
                    continue;
                }

                let frame = match parsed_frame {
                    Ok(f) => f,
                    Err(e) => {
                        let _ = tx.try_send(DerpServerFrame::Error {
                            code: "invalid_frame".to_string(),
                            message: format!("Malformed DerpClientFrame: {e}"),
                        });
                        continue;
                    }
                };

                match frame {
                    DerpClientFrame::Hello {
                        device_id,
                        node_public_key,
                        disco_public_key,
                        endpoints,
                        signature_hex,
                        challenge_nonce_hex: client_nonce,
                        auth_token: _,
                    } => {
                        let dev_id = device_id.trim().to_string();
                        let node_key = node_public_key.trim().to_string();
                        let disco_key = disco_public_key.trim().to_string();
                        if dev_id.is_empty() {
                            let _ = tx.try_send(DerpServerFrame::Error {
                                code: "invalid_hello".to_string(),
                                message: "device_id must not be empty".to_string(),
                            });
                            continue;
                        }

                        let sig_opt = signature_hex
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty());

                        let pinned_pk = match state
                            .db
                            .get_pinned_machine_public_key(owner_user_id, &dev_id)
                        {
                            Ok(pk) => pk,
                            Err(e) => {
                                let _ = tx.try_send(DerpServerFrame::Error {
                                    code: "database_error".to_string(),
                                    message: e.to_string(),
                                });
                                continue;
                            }
                        };

                        if let Some(pk_hex) = pinned_pk {
                            let Some(sig_hex) = sig_opt else {
                                let _ = tx.try_send(DerpServerFrame::Error {
                                    code: "missing_hello_signature".to_string(),
                                    message: "Signed DERP Hello challenge response is required for a pinned Tailnet device".to_string(),
                                });
                                continue;
                            };
                            let nonce_ok = client_nonce
                                .as_deref()
                                .map(str::trim)
                                == Some(challenge_nonce_hex.as_str());
                            if !nonce_ok {
                                let _ = tx.try_send(DerpServerFrame::Error {
                                    code: "invalid_hello_nonce".to_string(),
                                    message: "DERP Hello challenge_nonce_hex mismatch".to_string(),
                                });
                                continue;
                            }
                            let msg = canonical_derp_hello_message(
                                &dev_id,
                                &node_key,
                                &challenge_nonce_hex,
                            );
                            if let Err((_, code, err_msg)) =
                                verify_ed25519_hex(&pk_hex, msg.as_bytes(), sig_hex)
                            {
                                let _ = tx.try_send(DerpServerFrame::Error {
                                    code: code.to_string(),
                                    message: err_msg,
                                });
                                continue;
                            }
                        } else if sig_opt.is_some() {
                            let _ = tx.try_send(DerpServerFrame::Error {
                                code: "unregistered_machine_key".to_string(),
                                message: "Device must register machine_public_key before signed DERP Hello".to_string(),
                            });
                            continue;
                        }

                        let now_ms = chrono::Utc::now().timestamp_millis();
                        let _ = state.db.touch_tailnet_hello_or_keepalive(
                            owner_user_id,
                            &dev_id,
                            if node_key.is_empty() { None } else { Some(&node_key) },
                            if disco_key.is_empty() { None } else { Some(&disco_key) },
                            &endpoints,
                            now_ms,
                        );

                        if let Some((old_dev, old_nk)) = registered.take() {
                            if old_dev != dev_id || old_nk != node_key {
                                state.tailnet.unregister_session(
                                    conn_gen,
                                    owner_user_id,
                                    &old_dev,
                                    &old_nk,
                                );
                            }
                        }

                        state.tailnet.register_session(
                            conn_gen,
                            owner_user_id,
                            dev_id.clone(),
                            node_key.clone(),
                            tx.clone(),
                        );
                        registered = Some((dev_id.clone(), node_key));

                        match state.tailnet.build_netmap_for_user(
                            owner_user_id,
                            Some(&dev_id),
                            now_ms,
                        ) {
                            Ok(netmap) => {
                                let _ = tx.try_send(DerpServerFrame::Welcome {
                                    derp_region: "primary".to_string(),
                                    server_time_ms: now_ms,
                                    netmap,
                                });
                            }
                            Err(e) => {
                                let _ = tx.try_send(DerpServerFrame::Error {
                                    code: "netmap_error".to_string(),
                                    message: e.to_string(),
                                });
                            }
                        }

                        state
                            .tailnet
                            .broadcast_netmap_for_user_except(owner_user_id, Some(conn_gen));
                    }
                    DerpClientFrame::SendPacket {
                        dst_node_key,
                        packet_b64,
                    } => {
                        let Some((ref src_dev_id, ref src_node_key)) = registered else {
                            let _ = tx.try_send(DerpServerFrame::Error {
                                code: "not_registered".to_string(),
                                message: "Must send Hello before SendPacket".to_string(),
                            });
                            continue;
                        };
                        if packet_b64.len() > DERP_MAX_PACKET_B64_LEN {
                            let _ = tx.try_send(DerpServerFrame::Error {
                                code: "packet_too_large".to_string(),
                                message: "DERP packet exceeds 4 MiB maximum size".to_string(),
                            });
                            continue;
                        }
                        if !state.tailnet.forward_packet_to_peer(
                            owner_user_id,
                            src_dev_id,
                            src_node_key,
                            &dst_node_key,
                            packet_b64,
                        ) {
                            let _ = tx.try_send(DerpServerFrame::Error {
                                code: "peer_unavailable".to_string(),
                                message: "Target peer is not connected in your tailnet".to_string(),
                            });
                        }
                    }
                    DerpClientFrame::KeepAlive {
                        client_time_ms,
                        endpoints,
                    } => {
                        let now_ms = chrono::Utc::now().timestamp_millis();
                        if let Some((ref dev_id, _)) = registered {
                            let _ = state.db.touch_tailnet_hello_or_keepalive(
                                owner_user_id,
                                dev_id,
                                None,
                                None,
                                &endpoints,
                                now_ms,
                            );
                        }
                        let _ = tx.try_send(DerpServerFrame::KeepAliveAck {
                            client_time_ms,
                            server_time_ms: now_ms,
                        });
                    }
                    DerpClientFrame::CommandResult { command_id, result } => {
                        let Some((ref dev_id, _)) = registered else {
                            let _ = tx.try_send(DerpServerFrame::Error {
                                code: "not_registered".to_string(),
                                message: "Must send Hello before CommandResult".to_string(),
                            });
                            continue;
                        };
                        if let Err(e) = state.computers.complete_pending_command_from_device(
                            owner_user_id,
                            Some(dev_id),
                            &command_id,
                            result,
                        ) {
                            let _ = tx.try_send(DerpServerFrame::Error {
                                code: "command_result_error".to_string(),
                                message: e.to_string(),
                            });
                        }
                    }
                }
            }
        }
    }

    forward_task.abort();
    if let Some((dev_id, node_key)) = registered {
        if state
            .tailnet
            .unregister_session(conn_gen, owner_user_id, &dev_id, &node_key)
        {
            state.tailnet.broadcast_netmap_for_user(owner_user_id);
        }
    }
}

/// Strictly session-scoped DERP WebSocket handler for an approved cross-account Remote Assist
/// guest (`fbrelay_*`). Can ONLY communicate with `session.target_device_id`, never sees other
/// devices in `owner_user_id`'s tailnet, and terminates immediately on host disconnect.
async fn handle_derp_guest_socket(
    socket: WebSocket,
    session: RemoteSessionRecord,
    state: Arc<AppState>,
) {
    let (mut ws_sender, mut ws_receiver) = socket.split();
    let (tx, mut rx) = mpsc::channel::<DerpServerFrame>(DERP_OUTBOUND_QUEUE_CAP);

    let forward_task = tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            if let Ok(json) = serde_json::to_string(&frame) {
                if ws_sender.send(Message::Text(json.into())).await.is_err() {
                    break;
                }
            }
        }
    });

    let conn_gen = state.tailnet.next_conn_generation();
    let owner_user_id = session.owner_user_id;
    let target_device_id = session.target_device_id.clone();
    let session_id = session.session_id.clone();
    let mut cancel_rx = state.remote_sessions.subscribe_cancel(&session_id);
    let mut guest_node_key: Option<String> = None;
    let mut last_activity = tokio::time::Instant::now();
    let inactivity_limit = Duration::from_secs(state.config.ws_inactivity_timeout_secs.max(120));
    let mut heartbeat_timer = tokio::time::interval(Duration::from_secs(30));
    let mut rate_limiter = DerpRateLimiter::new();

    loop {
        if cancel_rx.as_ref().is_some_and(|r| *r.borrow()) {
            break;
        }
        tokio::select! {
            _ = async {
                if let Some(ref mut rx_c) = cancel_rx {
                    let _ = rx_c.changed().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                if cancel_rx.as_ref().is_some_and(|r| *r.borrow()) {
                    break;
                }
            }
            _ = heartbeat_timer.tick() => {
                if last_activity.elapsed() >= inactivity_limit {
                    break;
                }
                let still_active = state
                    .db
                    .get_remote_session(&session_id)
                    .ok()
                    .flatten()
                    .is_some_and(|s| s.ended_at_ms.is_none() && s.consent_status == "approved");
                if !still_active {
                    break;
                }
            }
            msg = ws_receiver.next() => {
                let (frame_len, parsed_frame) = match msg {
                    Some(Ok(Message::Text(text))) => {
                        last_activity = tokio::time::Instant::now();
                        (text.len(), serde_json::from_str::<DerpClientFrame>(&text))
                    }
                    Some(Ok(Message::Binary(bytes))) => {
                        last_activity = tokio::time::Instant::now();
                        (bytes.len(), serde_json::from_slice::<DerpClientFrame>(&bytes))
                    }
                    Some(Ok(Message::Ping(_))) | Some(Ok(Message::Pong(_))) => {
                        last_activity = tokio::time::Instant::now();
                        continue;
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                };

                if !rate_limiter.allow(frame_len) {
                    let _ = tx.try_send(DerpServerFrame::Error {
                        code: "rate_limited".to_string(),
                        message: "DERP guest rate limit exceeded".to_string(),
                    });
                    continue;
                }

                let frame = match parsed_frame {
                    Ok(f) => f,
                    Err(e) => {
                        let _ = tx.try_send(DerpServerFrame::Error {
                            code: "invalid_frame".to_string(),
                            message: format!("Malformed DerpClientFrame: {e}"),
                        });
                        continue;
                    }
                };

                match frame {
                    DerpClientFrame::Hello { node_public_key, .. } => {
                        let nk = node_public_key.trim().to_string();
                        if nk.is_empty() {
                            let _ = tx.try_send(DerpServerFrame::Error {
                                code: "invalid_hello".to_string(),
                                message: "node_public_key is required for guest DERP relay".to_string(),
                            });
                            continue;
                        }
                        if let Some(old_nk) = guest_node_key.take() {
                            state.tailnet.unregister_assist_guest(conn_gen, owner_user_id, &old_nk);
                        }
                        state.tailnet.register_assist_guest(
                            conn_gen,
                            session_id.clone(),
                            owner_user_id,
                            target_device_id.clone(),
                            nk.clone(),
                            tx.clone(),
                        );
                        guest_node_key = Some(nk);
                        let now_ms = chrono::Utc::now().timestamp_millis();
                        match state.tailnet.build_scoped_netmap_for_guest(
                            owner_user_id,
                            &target_device_id,
                            now_ms,
                        ) {
                            Ok(netmap) => {
                                let _ = tx.try_send(DerpServerFrame::Welcome {
                                    derp_region: "primary".to_string(),
                                    server_time_ms: now_ms,
                                    netmap,
                                });
                            }
                            Err(e) => {
                                let _ = tx.try_send(DerpServerFrame::Error {
                                    code: "netmap_error".to_string(),
                                    message: e.to_string(),
                                });
                            }
                        }
                    }
                    DerpClientFrame::SendPacket {
                        dst_node_key,
                        packet_b64,
                    } => {
                        let Some(ref src_nk) = guest_node_key else {
                            let _ = tx.try_send(DerpServerFrame::Error {
                                code: "not_registered".to_string(),
                                message: "Must send Hello before SendPacket".to_string(),
                            });
                            continue;
                        };
                        if packet_b64.len() > DERP_MAX_PACKET_B64_LEN {
                            let _ = tx.try_send(DerpServerFrame::Error {
                                code: "packet_too_large".to_string(),
                                message: "DERP packet exceeds 4 MiB maximum size".to_string(),
                            });
                            continue;
                        }
                        let still_active = state
                            .db
                            .get_remote_session(&session_id)
                            .ok()
                            .flatten()
                            .is_some_and(|s| s.ended_at_ms.is_none() && s.consent_status == "approved");
                        if !still_active {
                            break;
                        }
                        if !state.tailnet.forward_packet_from_assist_guest(
                            owner_user_id,
                            &target_device_id,
                            src_nk,
                            &dst_node_key,
                            packet_b64,
                        ) {
                            let _ = tx.try_send(DerpServerFrame::Error {
                                code: "peer_unavailable".to_string(),
                                message: "Target assist host device is not connected or key mismatch".to_string(),
                            });
                        }
                    }
                    DerpClientFrame::KeepAlive { client_time_ms, .. } => {
                        let now_ms = chrono::Utc::now().timestamp_millis();
                        let _ = state.db.update_remote_session_activity(&session_id, None, now_ms);
                        let _ = tx.try_send(DerpServerFrame::KeepAliveAck {
                            client_time_ms,
                            server_time_ms: now_ms,
                        });
                    }
                    DerpClientFrame::CommandResult { .. } => {
                        let _ = tx.try_send(DerpServerFrame::Error {
                            code: "forbidden".to_string(),
                            message: "Assist guest sessions cannot submit host CommandResult frames".to_string(),
                        });
                    }
                }
            }
        }
    }

    forward_task.abort();
    if let Some(nk) = guest_node_key {
        state
            .tailnet
            .unregister_assist_guest(conn_gen, owner_user_id, &nk);
    }
}
