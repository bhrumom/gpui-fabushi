use crate::net::api_computers::{
    detect_local_host_info, detect_local_hostname, detect_real_lan_ips,
    execute_approved_local_computer_command_once, execute_local_computer_op,
};
use crate::net::http_client::{HttpClient, HttpClientError};
use crate::net::ws_transport::{
    WsConnectError, connect_ws_with_proxy_and_headers, redact_ws_url_for_log,
};
use chacha20poly1305::{
    ChaCha20Poly1305, Nonce,
    aead::{Aead, KeyInit, Payload},
};
use ed25519_dalek::{Signer, SigningKey};
use futures::{SinkExt, StreamExt};
use gpui_telegram_proto::computer_contracts::{
    AuthorizedControllerEntry, AuthorizedControllerKind, ComputerRunPolicy,
    PendingComputerCommandDto, RemoteComputerCommandRequest, RemoteComputerCommandResult,
    RemoteComputerOp,
};
use gpui_telegram_proto::tailnet_contracts::{
    DerpClientFrame, DerpServerFrame, DiscoPayload, PeerApiFrame, TailnetEndpoint,
    TailnetEndpointKind, TailnetNetMap, TailnetNodeStatus, TailnetPeerDescriptor,
    TailnetPeerLiveState, TailnetRegisterRequest, TailnetRelayMode,
};
use hkdf::Hkdf;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::runtime::Handle;
use tokio::sync::{Notify, broadcast, mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};
use uuid::Uuid;
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret};
use zeroize::{Zeroize, Zeroizing};

const IDENTITY_FILE_NAME: &str = "tailnet_identity.json";
const TSWG_MAGIC: &[u8; 4] = b"TSWG";
const TSW2_MAGIC: &[u8; 4] = b"TSW2";
const TSDC_MAGIC: &[u8; 4] = b"TSDC";
const TSD2_MAGIC: &[u8; 4] = b"TSD2";
const TSFR_MAGIC: &[u8; 4] = b"TSFR";
const TSWG_HEADER_LEN: usize = 4 + 32 + 8 + 4;
const TSW2_HEADER_LEN: usize = 4 + 32 + 8 + 8 + 4;
const TSDC_HEADER_LEN: usize = 4 + 32 + 12;
const TSFR_HEADER_LEN: usize = 4 + 8 + 2 + 2;

const TSWG_DOMAIN: &[u8] = b"gpui-tailnet-wg-v1";
const TSW2_SESSION_DOMAIN: &[u8] = b"fabushi-tailnet-wg-v2-session";
const TSDC_DOMAIN: &[u8] = b"gpui-tailnet-disco-v1";
const TSD2_DOMAIN: &[u8] = b"fabushi-tailnet-disco-v2";

pub const UDP_FRAG_CHUNK_SIZE: usize = 1100;
pub const UDP_FRAG_MAX_TOTAL_BYTES: usize = 4 * 1024 * 1024;
pub const UDP_FRAG_TTL: Duration = Duration::from_secs(2);

pub const KEEPALIVE_REGISTER_INTERVAL: Duration = Duration::from_secs(120);
const KEEPALIVE_REGISTER_CONNECTED_REFRESH_INTERVAL: Duration = Duration::from_secs(180);
const DERP_PING_INTERVAL: Duration = Duration::from_secs(60);
const DISCO_PROBE_ESTABLISHED_INTERVAL: Duration = Duration::from_secs(30);
const DISCO_ACTIVE_WINDOW: Duration = Duration::from_secs(120);
const DISCO_MAX_CONSECUTIVE_MISSES: u8 = 6;
const STUN_MISSING_RETRY_MIN_INTERVAL: Duration = Duration::from_secs(600);
const DIRECT_UDP_RPC_FALLBACK_TIMEOUT: Duration = Duration::from_millis(1500);
const PEER_EXEC_WAIT_TIMEOUT: Duration = Duration::from_secs(26);
const LOCAL_APPROVAL_TIMEOUT: Duration = Duration::from_secs(25);
const DIRECT_UDP_FRESH_MS: i64 = 75_000;
const MAX_PENDING_FRAG_ASSEMBLIES: usize = 256;
pub const DERP_OUTBOUND_QUEUE_CAP: usize = 256;
const TSW2_REKEY_PACKET_LIMIT: u64 = 1_000_000;
const MAX_RETIRED_PEER_SESSIONS: usize = 32;
const MAX_CACHED_SESSION_KEYS: usize = 256;

fn disco_miss_backoff_delay(consecutive_misses: u8) -> Option<Duration> {
    match consecutive_misses {
        0 | 1 => Some(Duration::from_secs(2)),
        2 => Some(Duration::from_secs(5)),
        3 => Some(Duration::from_secs(15)),
        4 => Some(Duration::from_secs(30)),
        5 => Some(Duration::from_secs(60)),
        _ => None,
    }
}

fn next_derp_reconnect_backoff_ms(current_ms: u64) -> u64 {
    match current_ms {
        0..=999 => 1_000,
        1_000..=1_999 => 2_000,
        2_000..=3_999 => 4_000,
        4_000..=7_999 => 8_000,
        8_000..=14_999 => 15_000,
        15_000..=29_999 => 30_000,
        30_000..=59_999 => 60_000,
        60_000..=119_999 => 120_000,
        _ => 300_000,
    }
}

fn udp_recv_error_backoff(consecutive_errors: u32) -> Duration {
    match consecutive_errors {
        0 | 1 => Duration::from_millis(50),
        2 => Duration::from_millis(250),
        3 => Duration::from_secs(1),
        _ => Duration::from_secs(5),
    }
}

const STUN_BINDING_REQUEST: u16 = 0x0001;
const STUN_BINDING_SUCCESS: u16 = 0x0101;
const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;
const STUN_MAGIC_COOKIE_BYTES: [u8; 4] = [0x21, 0x12, 0xA4, 0x42];
const STUN_ATTR_MAPPED_ADDRESS: u16 = 0x0001;
const STUN_ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;
const STUN_UDP_PROBE_TIMEOUT: Duration = Duration::from_millis(1500);
const DEFAULT_UDP_STUN_SERVERS: &[&str] = &[
    "stun.l.google.com:19302",
    "stun.cloudflare.com:3478",
    "stun1.l.google.com:19302",
];

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Fail-closed OS CSPRNG helper. Never fabricates predictable fallback entropy.
fn try_random_bytes<const N: usize>() -> Result<[u8; N], String> {
    let mut buf = [0u8; N];
    getrandom::getrandom(&mut buf)
        .map_err(|err| format!("OS CSPRNG (getrandom) failed: {err}"))?;
    Ok(buf)
}

fn try_random_nonzero_u64() -> Result<u64, String> {
    for _ in 0..8 {
        let v = u64::from_le_bytes(try_random_bytes::<8>()?);
        if v != 0 {
            return Ok(v);
        }
    }
    Err("OS CSPRNG produced repeated zero session identifiers".to_string())
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

fn decode_hex(raw: &str) -> Result<Vec<u8>, String> {
    let trimmed = raw.trim();
    if trimmed.len() % 2 != 0 {
        return Err("Invalid hex length".to_string());
    }
    let bytes = trimmed.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for chunk in bytes.chunks_exact(2) {
        let hi = std::str::from_utf8(chunk)
            .ok()
            .and_then(|s| u8::from_str_radix(s, 16).ok())
            .ok_or_else(|| "Invalid hex character".to_string())?;
        out.push(hi);
    }
    Ok(out)
}

fn decode_hex_32(raw: &str) -> Result<[u8; 32], String> {
    let bytes = decode_hex(raw)?;
    if bytes.len() != 32 {
        return Err(format!(
            "Expected 32-byte hex key, got {} bytes",
            bytes.len()
        ));
    }
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&bytes);
    Ok(arr)
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut i = 0;
    while i + 3 <= input.len() {
        let b0 = input[i] as usize;
        let b1 = input[i + 1] as usize;
        let b2 = input[i + 2] as usize;
        out.push(TABLE[b0 >> 2] as char);
        out.push(TABLE[((b0 & 0x03) << 4) | (b1 >> 4)] as char);
        out.push(TABLE[((b1 & 0x0f) << 2) | (b2 >> 6)] as char);
        out.push(TABLE[b2 & 0x3f] as char);
        i += 3;
    }
    match input.len() - i {
        1 => {
            let b0 = input[i] as usize;
            out.push(TABLE[b0 >> 2] as char);
            out.push(TABLE[(b0 & 0x03) << 4] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let b0 = input[i] as usize;
            let b1 = input[i + 1] as usize;
            out.push(TABLE[b0 >> 2] as char);
            out.push(TABLE[((b0 & 0x03) << 4) | (b1 >> 4)] as char);
            out.push(TABLE[(b1 & 0x0f) << 2] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    fn val(b: u8) -> Result<u8, String> {
        match b {
            b'A'..=b'Z' => Ok(b - b'A'),
            b'a'..=b'z' => Ok(b - b'a' + 26),
            b'0'..=b'9' => Ok(b - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err("Invalid base64 byte".to_string()),
        }
    }

    let cleaned: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if cleaned.is_empty() {
        return Ok(Vec::new());
    }
    if cleaned.len() % 4 != 0 {
        return Err("Invalid base64 padding length".to_string());
    }

    let mut out = Vec::with_capacity((cleaned.len() / 4) * 3);
    for (idx, chunk) in cleaned.chunks_exact(4).enumerate() {
        let is_last = (idx + 1) * 4 == cleaned.len();
        let a = val(chunk[0])? as u32;
        let b = val(chunk[1])? as u32;
        if chunk[2] == b'=' {
            if !is_last || chunk[3] != b'=' {
                return Err("Invalid base64 '=' placement".to_string());
            }
            let n = (a << 18) | (b << 12);
            out.push(((n >> 16) & 0xFF) as u8);
        } else if chunk[3] == b'=' {
            if !is_last {
                return Err("Invalid base64 '=' placement".to_string());
            }
            let c = val(chunk[2])? as u32;
            let n = (a << 18) | (b << 12) | (c << 6);
            out.push(((n >> 16) & 0xFF) as u8);
            out.push(((n >> 8) & 0xFF) as u8);
        } else {
            let c = val(chunk[2])? as u32;
            let d = val(chunk[3])? as u32;
            let n = (a << 18) | (b << 12) | (c << 6) | d;
            out.push(((n >> 16) & 0xFF) as u8);
            out.push(((n >> 8) & 0xFF) as u8);
            out.push((n & 0xFF) as u8);
        }
    }
    Ok(out)
}

/// Builds a 20-byte RFC 5389 STUN Binding Request and returns `(packet, transaction_id)`.
pub fn build_stun_binding_request() -> Result<([u8; 20], [u8; 12]), String> {
    let tx_id = try_random_bytes::<12>()?;
    let mut pkt = [0u8; 20];
    pkt[0..2].copy_from_slice(&STUN_BINDING_REQUEST.to_be_bytes());
    pkt[2..4].copy_from_slice(&0u16.to_be_bytes());
    pkt[4..8].copy_from_slice(&STUN_MAGIC_COOKIE_BYTES);
    pkt[8..20].copy_from_slice(&tx_id);
    Ok((pkt, tx_id))
}

/// Parses an RFC 5389 STUN Binding Success Response and returns `(transaction_id, mapped_addr)`.
/// Prefers `XOR-MAPPED-ADDRESS` (0x0020) and falls back to `MAPPED-ADDRESS` (0x0001).
pub fn parse_stun_binding_response(packet: &[u8]) -> Option<([u8; 12], SocketAddr)> {
    if packet.len() < 20 {
        return None;
    }
    let msg_type = u16::from_be_bytes([packet[0], packet[1]]);
    if msg_type != STUN_BINDING_SUCCESS {
        return None;
    }
    if packet[4..8] != STUN_MAGIC_COOKIE_BYTES {
        return None;
    }
    let msg_len = u16::from_be_bytes([packet[2], packet[3]]) as usize;
    if msg_len % 4 != 0 || 20 + msg_len > packet.len() {
        return None;
    }

    let mut tx_id = [0u8; 12];
    tx_id.copy_from_slice(&packet[8..20]);

    let attrs = &packet[20..20 + msg_len];
    let mut offset = 0usize;
    let mut mapped_fallback: Option<SocketAddr> = None;

    while offset + 4 <= attrs.len() {
        let attr_type = u16::from_be_bytes([attrs[offset], attrs[offset + 1]]);
        let attr_len = u16::from_be_bytes([attrs[offset + 2], attrs[offset + 3]]) as usize;
        offset += 4;
        if offset + attr_len > attrs.len() {
            break;
        }
        let val = &attrs[offset..offset + attr_len];
        let padded_len = (attr_len + 3) & !3;
        offset = offset.saturating_add(padded_len);

        if attr_type == STUN_ATTR_XOR_MAPPED_ADDRESS && val.len() >= 8 {
            let family = val[1];
            let xport = u16::from_be_bytes([val[2], val[3]]) ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
            if family == 0x01 && val.len() >= 8 {
                let raw_ip = u32::from_be_bytes([val[4], val[5], val[6], val[7]]);
                let ip = Ipv4Addr::from(raw_ip ^ STUN_MAGIC_COOKIE);
                return Some((tx_id, SocketAddr::new(IpAddr::V4(ip), xport)));
            } else if family == 0x02 && val.len() >= 20 {
                let mut mask = [0u8; 16];
                mask[0..4].copy_from_slice(&STUN_MAGIC_COOKIE_BYTES);
                mask[4..16].copy_from_slice(&tx_id);
                let mut ip_bytes = [0u8; 16];
                for i in 0..16 {
                    ip_bytes[i] = val[4 + i] ^ mask[i];
                }
                let ip = Ipv6Addr::from(ip_bytes);
                return Some((tx_id, SocketAddr::new(IpAddr::V6(ip), xport)));
            }
        } else if attr_type == STUN_ATTR_MAPPED_ADDRESS && val.len() >= 8 && mapped_fallback.is_none()
        {
            let family = val[1];
            let port = u16::from_be_bytes([val[2], val[3]]);
            if family == 0x01 && val.len() >= 8 {
                let ip = Ipv4Addr::new(val[4], val[5], val[6], val[7]);
                mapped_fallback = Some(SocketAddr::new(IpAddr::V4(ip), port));
            } else if family == 0x02 && val.len() >= 20 {
                let mut ip_bytes = [0u8; 16];
                ip_bytes.copy_from_slice(&val[4..20]);
                let ip = Ipv6Addr::from(ip_bytes);
                mapped_fallback = Some(SocketAddr::new(IpAddr::V6(ip), port));
            }
        }
    }

    mapped_fallback.map(|addr| (tx_id, addr))
}

#[derive(Serialize, Deserialize)]
struct PersistedTailnetIdentity {
    version: u32,
    machine_secret_hex: String,
    node_secret_hex: String,
    disco_secret_hex: String,
    #[serde(default)]
    device_id: String,
}

/// Persistent WireGuard-style cryptographic node identity for the Tailnet mesh.
#[derive(Clone)]
pub struct TailnetIdentity {
    machine_key: SigningKey,
    node_key: StaticSecret,
    disco_key: StaticSecret,
    pub machine_public_bytes: [u8; 32],
    pub node_public_bytes: [u8; 32],
    pub disco_public_bytes: [u8; 32],
    pub machine_public_key_hex: String,
    pub node_public_key_hex: String,
    pub disco_public_key_hex: String,
    pub device_id: String,
}

impl std::fmt::Debug for TailnetIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TailnetIdentity")
            .field("device_id", &self.device_id)
            .field("machine_public_key_hex", &self.machine_public_key_hex)
            .field("node_public_key_hex", &self.node_public_key_hex)
            .field("disco_public_key_hex", &self.disco_public_key_hex)
            .finish()
    }
}

impl TailnetIdentity {
    /// Builds an identity from 3 raw 32-byte key seeds.
    pub fn from_seeds(machine_seed: [u8; 32], node_seed: [u8; 32], disco_seed: [u8; 32]) -> Self {
        let machine_key = SigningKey::from_bytes(&machine_seed);
        let node_key = StaticSecret::from(node_seed);
        let disco_key = StaticSecret::from(disco_seed);

        let machine_public_bytes = machine_key.verifying_key().to_bytes();
        let node_public_bytes = X25519PublicKey::from(&node_key).to_bytes();
        let disco_public_bytes = X25519PublicKey::from(&disco_key).to_bytes();

        let machine_public_key_hex = encode_hex(&machine_public_bytes);
        let node_public_key_hex = encode_hex(&node_public_bytes);
        let disco_public_key_hex = encode_hex(&disco_public_bytes);
        let device_id = format!("dev-ts-{}", &machine_public_key_hex[..16]);

        Self {
            machine_key,
            node_key,
            disco_key,
            machine_public_bytes,
            node_public_bytes,
            disco_public_bytes,
            machine_public_key_hex,
            node_public_key_hex,
            disco_public_key_hex,
            device_id,
        }
    }

    /// Generates an ephemeral in-memory identity using the OS CSPRNG (fail-closed on RNG failure).
    pub fn try_ephemeral() -> Result<Self, String> {
        let mut m = Zeroizing::new(try_random_bytes::<32>()?);
        let mut n = Zeroizing::new(try_random_bytes::<32>()?);
        let mut d = Zeroizing::new(try_random_bytes::<32>()?);
        let out = Self::from_seeds(*m, *n, *d);
        m.zeroize();
        n.zeroize();
        d.zeroize();
        Ok(out)
    }

    /// Generates an ephemeral in-memory identity (fail-closed if OS CSPRNG is unavailable).
    pub fn ephemeral() -> Self {
        Self::try_ephemeral().expect("OS CSPRNG unavailable while generating TailnetIdentity")
    }

    /// Loads `tailnet_identity.json` from `dir`, or generates and atomically persists it with `0600` mode.
    pub fn load_or_create(dir: &Path) -> Self {
        let target_path = dir.join(IDENTITY_FILE_NAME);
        if target_path.is_file() {
            if let Ok(raw) = std::fs::read_to_string(&target_path) {
                if let Ok(parsed) = serde_json::from_str::<PersistedTailnetIdentity>(&raw) {
                    if let (Ok(mut m), Ok(mut n), Ok(mut d)) = (
                        decode_hex_32(&parsed.machine_secret_hex),
                        decode_hex_32(&parsed.node_secret_hex),
                        decode_hex_32(&parsed.disco_secret_hex),
                    ) {
                        let mut id = Self::from_seeds(m, n, d);
                        m.zeroize();
                        n.zeroize();
                        d.zeroize();
                        if !parsed.device_id.trim().is_empty() {
                            id.device_id = parsed.device_id.trim().to_string();
                        }
                        return id;
                    }
                }
            }
        }

        let created = Self::ephemeral();
        if let Err(err) = Self::persist_atomic(dir, &target_path, &created) {
            warn!(
                "Failed to persist tailnet identity to '{}': {}",
                target_path.display(),
                err
            );
        }
        created
    }

    fn persist_atomic(dir: &Path, target_path: &Path, identity: &Self) -> std::io::Result<()> {
        use std::io::Write;

        std::fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }

        let mut m_bytes = Zeroizing::new(identity.machine_key.to_bytes());
        let mut n_bytes = Zeroizing::new(identity.node_key.to_bytes());
        let mut d_bytes = Zeroizing::new(identity.disco_key.to_bytes());

        let persisted = PersistedTailnetIdentity {
            version: 1,
            machine_secret_hex: encode_hex(&*m_bytes),
            node_secret_hex: encode_hex(&*n_bytes),
            disco_secret_hex: encode_hex(&*d_bytes),
            device_id: identity.device_id.clone(),
        };
        m_bytes.zeroize();
        n_bytes.zeroize();
        d_bytes.zeroize();

        let json = Zeroizing::new(
            serde_json::to_string_pretty(&persisted)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?,
        );

        let tmp_name = format!(
            ".tailnet_identity.tmp.{}.{}",
            std::process::id(),
            Uuid::new_v4().simple()
        );
        let tmp_path = dir.join(tmp_name);

        let write_res = (|| -> std::io::Result<()> {
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(&tmp_path)?;
            file.write_all(json.as_bytes())?;
            file.sync_all()?;
            drop(file);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600));
            }
            std::fs::rename(&tmp_path, target_path)?;
            Ok(())
        })();

        if let Err(err) = write_res {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err);
        }
        Ok(())
    }

    /// Signs `req.canonical_signing_message(owner_user_id)` with the Ed25519 MachineKey.
    pub fn sign_registration(&self, owner_user_id: u64, req: &TailnetRegisterRequest) -> String {
        let msg = req.canonical_signing_message(owner_user_id);
        let sig = self.machine_key.sign(msg.as_bytes());
        encode_hex(&sig.to_bytes())
    }

    /// Signs a DERP `Challenge` nonce for proof-of-possession authentication.
    pub fn sign_derp_hello(&self, device_id: &str, nonce_hex: &str) -> String {
        let msg = gpui_telegram_proto::tailnet_contracts::canonical_derp_hello_message(
            device_id,
            &self.node_public_key_hex,
            nonce_hex,
        );
        let sig = self.machine_key.sign(msg.as_bytes());
        encode_hex(&sig.to_bytes())
    }
}

#[derive(Clone)]
struct CachedPeerKeys {
    tx_key: Zeroizing<[u8; 32]>,
    rx_key: Zeroizing<[u8; 32]>,
}

/// Derives `(tx_key, rx_key)` via X25519 + HKDF-SHA256 using canonical lexicographical key ordering.
pub fn derive_peer_cipher_keys(
    my_secret: &StaticSecret,
    my_pub: &[u8; 32],
    peer_pub: &[u8; 32],
    domain: &[u8],
) -> ([u8; 32], [u8; 32]) {
    let shared = my_secret.diffie_hellman(&X25519PublicKey::from(*peer_pub));
    let (lo, hi) = if my_pub <= peer_pub {
        (my_pub, peer_pub)
    } else {
        (peer_pub, my_pub)
    };

    let hk = Hkdf::<Sha256>::new(Some(domain), shared.as_bytes());

    let mut info_a_to_b = Vec::with_capacity(4 + 32 + 32);
    info_a_to_b.extend_from_slice(b"a->b");
    info_a_to_b.extend_from_slice(lo);
    info_a_to_b.extend_from_slice(hi);

    let mut info_b_to_a = Vec::with_capacity(4 + 32 + 32);
    info_b_to_a.extend_from_slice(b"b->a");
    info_b_to_a.extend_from_slice(lo);
    info_b_to_a.extend_from_slice(hi);

    let mut key_a_to_b = [0u8; 32];
    let mut key_b_to_a = [0u8; 32];
    let _ = hk.expand(&info_a_to_b, &mut key_a_to_b);
    let _ = hk.expand(&info_b_to_a, &mut key_b_to_a);

    if my_pub == peer_pub {
        (key_a_to_b, key_a_to_b)
    } else if my_pub < peer_pub {
        (key_a_to_b, key_b_to_a)
    } else {
        (key_b_to_a, key_a_to_b)
    }
}

/// Derives a session-scoped 256-bit AEAD subkey from a cached base key and sender `session_id`,
/// ensuring peer restarts never reuse AEAD nonces under the same symmetric key.
pub fn derive_tswg_v2_session_key(base_key: &[u8; 32], session_id: u64) -> [u8; 32] {
    let hk = Hkdf::<Sha256>::new(Some(TSW2_SESSION_DOMAIN), base_key);
    let mut subkey = [0u8; 32];
    let _ = hk.expand(&session_id.to_le_bytes(), &mut subkey);
    subkey
}

fn build_tsw2_aad(header: &[u8], dst_pub: &[u8; 32]) -> [u8; TSW2_HEADER_LEN + 32] {
    let mut aad = [0u8; TSW2_HEADER_LEN + 32];
    aad[..TSW2_HEADER_LEN].copy_from_slice(&header[..TSW2_HEADER_LEN]);
    aad[TSW2_HEADER_LEN..].copy_from_slice(dst_pub);
    aad
}

fn build_tsd2_aad(header: &[u8], dst_disco_pub: &[u8; 32]) -> [u8; TSDC_HEADER_LEN + 32] {
    let mut aad = [0u8; TSDC_HEADER_LEN + 32];
    aad[..TSDC_HEADER_LEN].copy_from_slice(&header[..TSDC_HEADER_LEN]);
    aad[TSDC_HEADER_LEN..].copy_from_slice(dst_disco_pub);
    aad
}

/// WireGuard-style 64-bit sliding anti-replay sequence window.
#[derive(Debug, Clone, Default)]
pub struct ReplayWindow {
    highest_seq: u64,
    bitmap: u64,
    initialized: bool,
}

impl ReplayWindow {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn would_accept(&self, seq: u64) -> bool {
        if !self.initialized {
            return true;
        }
        if seq > self.highest_seq {
            return true;
        }
        let diff = self.highest_seq - seq;
        if diff >= 64 {
            return false;
        }
        (self.bitmap & (1u64 << diff)) == 0
    }

    pub fn check_and_mark(&mut self, seq: u64) -> bool {
        if !self.initialized {
            self.initialized = true;
            self.highest_seq = seq;
            self.bitmap = 1;
            return true;
        }
        if seq > self.highest_seq {
            let shift = seq - self.highest_seq;
            if shift >= 64 {
                self.bitmap = 1;
            } else {
                self.bitmap = (self.bitmap << shift) | 1;
            }
            self.highest_seq = seq;
            return true;
        }
        let diff = self.highest_seq - seq;
        if diff >= 64 {
            return false;
        }
        let mask = 1u64 << diff;
        if (self.bitmap & mask) != 0 {
            return false;
        }
        self.bitmap |= mask;
        true
    }
}

/// Session-scoped anti-replay state per remote peer.
///
/// When a peer restarts or rekeys, it presents a fresh `session_id`. Unauthenticated
/// packets never mutate this state; once a packet with a new, unretired `session_id`
/// passes AEAD authentication, the prior `session_id` is retired (preventing old-session
/// replays) and a fresh `ReplayWindow` is opened cleanly with zero restart deadlock.
#[derive(Debug, Clone, Default)]
pub struct PeerReplayState {
    current_session_id: u64,
    window: ReplayWindow,
    retired_sessions: VecDeque<u64>,
}

impl PeerReplayState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn current_session_id(&self) -> u64 {
        self.current_session_id
    }

    pub fn would_accept(&self, session_id: u64, seq: u64) -> bool {
        if session_id == 0 {
            return false;
        }
        if self.current_session_id == 0 {
            return true;
        }
        if session_id == self.current_session_id {
            return self.window.would_accept(seq);
        }
        !self.retired_sessions.contains(&session_id)
    }

    pub fn commit_authenticated(&mut self, session_id: u64, seq: u64) -> bool {
        if session_id == 0 {
            return false;
        }
        if self.current_session_id == 0 {
            self.current_session_id = session_id;
            self.window = ReplayWindow::new();
            return self.window.check_and_mark(seq);
        }
        if session_id == self.current_session_id {
            return self.window.check_and_mark(seq);
        }
        if self.retired_sessions.contains(&session_id) {
            return false;
        }
        if self.retired_sessions.len() >= MAX_RETIRED_PEER_SESSIONS {
            self.retired_sessions.pop_front();
        }
        self.retired_sessions.push_back(self.current_session_id);
        self.current_session_id = session_id;
        self.window = ReplayWindow::new();
        self.window.check_and_mark(seq)
    }
}

/// Encrypts a `TSW2` (TSWG v2) packet with a pre-derived session key and AEAD AAD binding:
/// `b"TSW2" (4B) || src_node_pub (32B) || session_id_le (8B) || seq_u64_le (8B) || salt (4B) || ChaCha20Poly1305(AAD = header || dst_pub, plaintext)`
pub fn seal_tswg_v2_with_session_key(
    session_tx_key: &[u8; 32],
    my_pub: &[u8; 32],
    peer_pub: &[u8; 32],
    session_id: u64,
    seq: u64,
    plaintext: &[u8],
) -> Result<Vec<u8>, String> {
    if session_id == 0 {
        return Err("TSW2 session_id must be non-zero".to_string());
    }
    let cipher = ChaCha20Poly1305::new_from_slice(session_tx_key)
        .map_err(|e| format!("Invalid ChaCha20Poly1305 key: {e}"))?;

    let salt = try_random_bytes::<4>()?;
    let session_le = session_id.to_le_bytes();
    let seq_le = seq.to_le_bytes();
    let mut nonce_bytes = [0u8; 12];
    nonce_bytes[..8].copy_from_slice(&seq_le);
    nonce_bytes[8..12].copy_from_slice(&salt);

    let mut header = [0u8; TSW2_HEADER_LEN];
    header[0..4].copy_from_slice(TSW2_MAGIC);
    header[4..36].copy_from_slice(my_pub);
    header[36..44].copy_from_slice(&session_le);
    header[44..52].copy_from_slice(&seq_le);
    header[52..56].copy_from_slice(&salt);

    let aad = build_tsw2_aad(&header, peer_pub);
    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .map_err(|e| format!("TSW2 AEAD encrypt failed: {e}"))?;

    let mut out = Vec::with_capacity(TSW2_HEADER_LEN + ciphertext.len());
    out.extend_from_slice(&header);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Encrypts a `TSW2` packet deriving session keys on demand (convenience/standalone helper).
pub fn seal_tswg_v2_packet(
    my_secret: &StaticSecret,
    my_pub: &[u8; 32],
    peer_pub: &[u8; 32],
    session_id: u64,
    seq: u64,
    plaintext: &[u8],
) -> Result<Vec<u8>, String> {
    let (mut tx_base, mut rx_base) =
        derive_peer_cipher_keys(my_secret, my_pub, peer_pub, TSWG_DOMAIN);
    rx_base.zeroize();
    let mut session_key = derive_tswg_v2_session_key(&tx_base, session_id);
    tx_base.zeroize();
    let res = seal_tswg_v2_with_session_key(
        &session_key,
        my_pub,
        peer_pub,
        session_id,
        seq,
        plaintext,
    );
    session_key.zeroize();
    res
}

/// Verifies anti-replay and decrypts a `TSW2` packet using a pre-derived session RX key and AAD.
pub fn open_tswg_v2_with_session_key(
    session_rx_key: &[u8; 32],
    my_pub: &[u8; 32],
    packet: &[u8],
    replay_states: &mut HashMap<String, PeerReplayState>,
) -> Result<(String, Vec<u8>), String> {
    if packet.len() < TSW2_HEADER_LEN + 16 || &packet[..4] != TSW2_MAGIC {
        return Err("Malformed TSW2 packet".to_string());
    }
    let mut src_pub = [0u8; 32];
    src_pub.copy_from_slice(&packet[4..36]);
    let mut session_bytes = [0u8; 8];
    session_bytes.copy_from_slice(&packet[36..44]);
    let session_id = u64::from_le_bytes(session_bytes);
    let mut seq_bytes = [0u8; 8];
    seq_bytes.copy_from_slice(&packet[44..52]);
    let seq = u64::from_le_bytes(seq_bytes);

    let mut nonce_bytes = [0u8; 12];
    nonce_bytes[..8].copy_from_slice(&packet[44..52]);
    nonce_bytes[8..12].copy_from_slice(&packet[52..56]);

    let src_pub_hex = encode_hex(&src_pub);
    if session_id == 0 {
        return Err("TSW2 zero session_id rejected".to_string());
    }
    if !replay_states
        .get(&src_pub_hex)
        .map_or(true, |st| st.would_accept(session_id, seq))
    {
        return Err(format!(
            "TSW2 replay/stale packet rejected (session={session_id}, seq={seq})"
        ));
    }

    let cipher = ChaCha20Poly1305::new_from_slice(session_rx_key)
        .map_err(|e| format!("Invalid ChaCha20Poly1305 key: {e}"))?;
    let aad = build_tsw2_aad(&packet[..TSW2_HEADER_LEN], my_pub);
    let plaintext = cipher
        .decrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: &packet[TSW2_HEADER_LEN..],
                aad: &aad,
            },
        )
        .map_err(|_| "TSW2 AEAD authentication failed".to_string())?;

    if !replay_states
        .entry(src_pub_hex.clone())
        .or_default()
        .commit_authenticated(session_id, seq)
    {
        return Err(format!(
            "TSW2 replay rejected (session={session_id}, seq={seq})"
        ));
    }

    Ok((src_pub_hex, plaintext))
}

/// Verifies anti-replay and decrypts a `TSW2` packet deriving session keys on demand.
pub fn open_tswg_v2_packet(
    my_secret: &StaticSecret,
    my_pub: &[u8; 32],
    packet: &[u8],
    replay_states: &mut HashMap<String, PeerReplayState>,
) -> Result<(String, Vec<u8>), String> {
    if packet.len() < TSW2_HEADER_LEN + 16 || &packet[..4] != TSW2_MAGIC {
        return Err("Malformed TSW2 packet".to_string());
    }
    let mut src_pub = [0u8; 32];
    src_pub.copy_from_slice(&packet[4..36]);
    let mut session_bytes = [0u8; 8];
    session_bytes.copy_from_slice(&packet[36..44]);
    let session_id = u64::from_le_bytes(session_bytes);

    let (mut tx_base, mut rx_base) =
        derive_peer_cipher_keys(my_secret, my_pub, &src_pub, TSWG_DOMAIN);
    tx_base.zeroize();
    let mut session_rx = derive_tswg_v2_session_key(&rx_base, session_id);
    rx_base.zeroize();
    let res = open_tswg_v2_with_session_key(&session_rx, my_pub, packet, replay_states);
    session_rx.zeroize();
    res
}

/// Encrypts a legacy `TSWG` v1 packet:
/// `b"TSWG" (4B) || src_node_pub (32B) || seq_u64_le (8B) || salt (4B) || ChaCha20Poly1305(plaintext)`
pub fn seal_tswg_packet(
    my_secret: &StaticSecret,
    my_pub: &[u8; 32],
    peer_pub: &[u8; 32],
    seq: u64,
    plaintext: &[u8],
) -> Result<Vec<u8>, String> {
    let (mut tx_key, mut rx_key) =
        derive_peer_cipher_keys(my_secret, my_pub, peer_pub, TSWG_DOMAIN);
    rx_key.zeroize();

    let cipher = ChaCha20Poly1305::new_from_slice(&tx_key)
        .map_err(|e| format!("Invalid ChaCha20Poly1305 key: {e}"))?;
    tx_key.zeroize();

    let salt = try_random_bytes::<4>()?;
    let seq_le = seq.to_le_bytes();
    let mut nonce_bytes = [0u8; 12];
    nonce_bytes[..8].copy_from_slice(&seq_le);
    nonce_bytes[8..12].copy_from_slice(&salt);

    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce_bytes), plaintext)
        .map_err(|e| format!("TSWG AEAD encrypt failed: {e}"))?;

    let mut out = Vec::with_capacity(TSWG_HEADER_LEN + ciphertext.len());
    out.extend_from_slice(TSWG_MAGIC);
    out.extend_from_slice(my_pub);
    out.extend_from_slice(&seq_le);
    out.extend_from_slice(&salt);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

fn open_tswg_v1_with_key(
    rx_key: &[u8; 32],
    packet: &[u8],
    replay_windows: &mut HashMap<String, ReplayWindow>,
) -> Result<(String, Vec<u8>), String> {
    if packet.len() < TSWG_HEADER_LEN + 16 || &packet[..4] != TSWG_MAGIC {
        return Err("Malformed TSWG packet".to_string());
    }
    let mut src_pub = [0u8; 32];
    src_pub.copy_from_slice(&packet[4..36]);
    let mut seq_bytes = [0u8; 8];
    seq_bytes.copy_from_slice(&packet[36..44]);
    let seq = u64::from_le_bytes(seq_bytes);

    let mut nonce_bytes = [0u8; 12];
    nonce_bytes[..8].copy_from_slice(&packet[36..44]);
    nonce_bytes[8..12].copy_from_slice(&packet[44..48]);

    let src_pub_hex = encode_hex(&src_pub);
    if !replay_windows
        .get(&src_pub_hex)
        .map_or(true, |w| w.would_accept(seq))
    {
        return Err(format!("TSWG replay/stale packet rejected (seq={seq})"));
    }

    let cipher = ChaCha20Poly1305::new_from_slice(rx_key)
        .map_err(|e| format!("Invalid ChaCha20Poly1305 key: {e}"))?;

    let plaintext = cipher
        .decrypt(Nonce::from_slice(&nonce_bytes), &packet[48..])
        .map_err(|_| "TSWG AEAD authentication failed".to_string())?;

    if !replay_windows
        .entry(src_pub_hex.clone())
        .or_default()
        .check_and_mark(seq)
    {
        return Err(format!("TSWG replay rejected (seq={seq})"));
    }

    Ok((src_pub_hex, plaintext))
}

/// Verifies anti-replay and decrypts a legacy `TSWG` v1 packet, returning `(src_node_pub_hex, plaintext)`.
pub fn open_tswg_packet(
    my_secret: &StaticSecret,
    my_pub: &[u8; 32],
    packet: &[u8],
    replay_windows: &mut HashMap<String, ReplayWindow>,
) -> Result<(String, Vec<u8>), String> {
    if packet.len() < TSWG_HEADER_LEN + 16 || &packet[..4] != TSWG_MAGIC {
        return Err("Malformed TSWG packet".to_string());
    }
    let mut src_pub = [0u8; 32];
    src_pub.copy_from_slice(&packet[4..36]);

    let (mut tx_key, mut rx_key) =
        derive_peer_cipher_keys(my_secret, my_pub, &src_pub, TSWG_DOMAIN);
    tx_key.zeroize();
    let res = open_tswg_v1_with_key(&rx_key, packet, replay_windows);
    rx_key.zeroize();
    res
}

/// Encrypts a `TSD2` Disco envelope with header + `peer_disco_pub` bound as AEAD AAD.
pub fn seal_tsdc_v2_with_key(
    tx_key: &[u8; 32],
    my_disco_pub: &[u8; 32],
    peer_disco_pub: &[u8; 32],
    payload: &DiscoPayload,
) -> Result<Vec<u8>, String> {
    let json = serde_json::to_vec(payload)
        .map_err(|e| format!("Failed to serialize DiscoPayload: {e}"))?;
    let cipher = ChaCha20Poly1305::new_from_slice(tx_key)
        .map_err(|e| format!("Invalid TSD2 ChaCha20Poly1305 key: {e}"))?;

    let nonce_bytes = try_random_bytes::<12>()?;
    let mut header = [0u8; TSDC_HEADER_LEN];
    header[0..4].copy_from_slice(TSD2_MAGIC);
    header[4..36].copy_from_slice(my_disco_pub);
    header[36..48].copy_from_slice(&nonce_bytes);
    let aad = build_tsd2_aad(&header, peer_disco_pub);

    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: json.as_slice(),
                aad: &aad,
            },
        )
        .map_err(|e| format!("TSD2 AEAD encrypt failed: {e}"))?;

    let mut out = Vec::with_capacity(TSDC_HEADER_LEN + ciphertext.len());
    out.extend_from_slice(&header);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

fn open_tsdc_v2_with_key(
    rx_key: &[u8; 32],
    my_disco_pub: &[u8; 32],
    packet: &[u8],
) -> Result<(String, DiscoPayload), String> {
    if packet.len() < TSDC_HEADER_LEN + 16 || &packet[..4] != TSD2_MAGIC {
        return Err("Malformed TSD2 packet".to_string());
    }
    let mut src_disco_pub = [0u8; 32];
    src_disco_pub.copy_from_slice(&packet[4..36]);
    let nonce = Nonce::from_slice(&packet[36..48]);
    let aad = build_tsd2_aad(&packet[..TSDC_HEADER_LEN], my_disco_pub);

    let cipher = ChaCha20Poly1305::new_from_slice(rx_key)
        .map_err(|e| format!("Invalid TSD2 ChaCha20Poly1305 key: {e}"))?;
    let plaintext = cipher
        .decrypt(
            nonce,
            Payload {
                msg: &packet[48..],
                aad: &aad,
            },
        )
        .map_err(|_| "TSD2 AEAD authentication failed".to_string())?;
    let payload: DiscoPayload = serde_json::from_slice(&plaintext)
        .map_err(|e| format!("Invalid DiscoPayload JSON: {e}"))?;
    Ok((encode_hex(&src_disco_pub), payload))
}

fn open_tsdc_v1_with_key(
    rx_key: &[u8; 32],
    packet: &[u8],
) -> Result<(String, DiscoPayload), String> {
    if packet.len() < TSDC_HEADER_LEN + 16 || &packet[..4] != TSDC_MAGIC {
        return Err("Malformed TSDC packet".to_string());
    }
    let mut src_disco_pub = [0u8; 32];
    src_disco_pub.copy_from_slice(&packet[4..36]);
    let nonce = Nonce::from_slice(&packet[36..48]);

    let cipher = ChaCha20Poly1305::new_from_slice(rx_key)
        .map_err(|e| format!("Invalid TSDC ChaCha20Poly1305 key: {e}"))?;
    let plaintext = cipher
        .decrypt(nonce, &packet[48..])
        .map_err(|_| "TSDC AEAD authentication failed".to_string())?;
    let payload: DiscoPayload = serde_json::from_slice(&plaintext)
        .map_err(|e| format!("Invalid DiscoPayload JSON: {e}"))?;
    Ok((encode_hex(&src_disco_pub), payload))
}

/// Encrypts a `TSD2` Disco envelope (header + destination key bound as AEAD AAD):
/// `b"TSD2" (4B) || src_disco_pub (32B) || nonce (12B) || ChaCha20Poly1305(AAD, DiscoPayload JSON)`
pub fn seal_tsdc_packet(
    my_disco_secret: &StaticSecret,
    my_disco_pub: &[u8; 32],
    peer_disco_pub: &[u8; 32],
    payload: &DiscoPayload,
) -> Result<Vec<u8>, String> {
    let (mut tx_key, mut rx_key) =
        derive_peer_cipher_keys(my_disco_secret, my_disco_pub, peer_disco_pub, TSD2_DOMAIN);
    rx_key.zeroize();
    let res = seal_tsdc_v2_with_key(&tx_key, my_disco_pub, peer_disco_pub, payload);
    tx_key.zeroize();
    res
}

/// Decrypts either a `TSD2` (AAD-bound) or legacy `TSDC` Disco envelope,
/// returning `(src_disco_pub_hex, DiscoPayload)`.
pub fn open_tsdc_packet(
    my_disco_secret: &StaticSecret,
    my_disco_pub: &[u8; 32],
    packet: &[u8],
) -> Result<(String, DiscoPayload), String> {
    if packet.len() < TSDC_HEADER_LEN + 16 {
        return Err("Malformed TSDC packet".to_string());
    }
    let mut src_disco_pub = [0u8; 32];
    src_disco_pub.copy_from_slice(&packet[4..36]);

    if &packet[..4] == TSD2_MAGIC {
        let (mut tx_key, mut rx_key) =
            derive_peer_cipher_keys(my_disco_secret, my_disco_pub, &src_disco_pub, TSD2_DOMAIN);
        tx_key.zeroize();
        let res = open_tsdc_v2_with_key(&rx_key, my_disco_pub, packet);
        rx_key.zeroize();
        return res;
    }
    if &packet[..4] == TSDC_MAGIC {
        let (mut tx_key, mut rx_key) =
            derive_peer_cipher_keys(my_disco_secret, my_disco_pub, &src_disco_pub, TSDC_DOMAIN);
        tx_key.zeroize();
        let res = open_tsdc_v1_with_key(&rx_key, packet);
        rx_key.zeroize();
        return res;
    }
    Err("Malformed TSDC packet".to_string())
}

struct DerpQueueInner {
    frames: VecDeque<DerpClientFrame>,
    closed: bool,
    cap: usize,
}

/// Bounded DERP outbound queue that prevents OOM under slow WebSocket drain.
/// When full, drops the oldest droppable `SendPacket` frame while preserving
/// control frames (`Hello`, `KeepAlive`, `CommandResult`).
pub(crate) struct DerpOutboundQueue {
    inner: Mutex<DerpQueueInner>,
    notify: Notify,
    dropped_packets: AtomicU64,
}

impl DerpOutboundQueue {
    pub(crate) fn new(cap: usize) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(DerpQueueInner {
                frames: VecDeque::with_capacity(cap.min(256)),
                closed: false,
                cap: cap.max(1),
            }),
            notify: Notify::new(),
            dropped_packets: AtomicU64::new(0),
        })
    }

    pub(crate) fn send(&self, frame: DerpClientFrame) -> Result<(), String> {
        let mut guard = self.inner.lock();
        if guard.closed {
            return Err("DERP outbound channel closed".to_string());
        }
        if guard.frames.len() >= guard.cap {
            if let Some(pos) = guard
                .frames
                .iter()
                .position(|f| matches!(f, DerpClientFrame::SendPacket { .. }))
            {
                guard.frames.remove(pos);
                self.dropped_packets.fetch_add(1, Ordering::Relaxed);
            } else {
                if matches!(frame, DerpClientFrame::SendPacket { .. }) {
                    self.dropped_packets.fetch_add(1, Ordering::Relaxed);
                }
                return Err("DERP outbound queue saturated".to_string());
            }
        }
        guard.frames.push_back(frame);
        drop(guard);
        self.notify.notify_one();
        Ok(())
    }

    pub(crate) async fn recv(&self) -> Option<DerpClientFrame> {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut guard = self.inner.lock();
                if let Some(frame) = guard.frames.pop_front() {
                    return Some(frame);
                }
                if guard.closed {
                    return None;
                }
            }
            notified.await;
        }
    }

    pub(crate) fn close(&self) {
        let mut guard = self.inner.lock();
        guard.closed = true;
        drop(guard);
        self.notify.notify_waiters();
    }

    pub(crate) fn dropped_count(&self) -> u64 {
        self.dropped_packets.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.inner.lock().frames.len()
    }
}

/// Splits packets larger than `1100` bytes into `TSFR` UDP chunks (`<= 4MB` total).
pub fn fragment_udp_packet(msg_id: u64, packet: &[u8]) -> Result<Vec<Vec<u8>>, String> {
    if packet.len() <= UDP_FRAG_CHUNK_SIZE {
        return Ok(vec![packet.to_vec()]);
    }
    if packet.len() > UDP_FRAG_MAX_TOTAL_BYTES {
        return Err(format!(
            "UDP packet size {} exceeds 4MB limit",
            packet.len()
        ));
    }
    let total = packet.chunks(UDP_FRAG_CHUNK_SIZE).len();
    if total > u16::MAX as usize {
        return Err("Too many UDP fragments".to_string());
    }
    let total_u16 = total as u16;
    let mut frags = Vec::with_capacity(total);
    for (idx, chunk) in packet.chunks(UDP_FRAG_CHUNK_SIZE).enumerate() {
        let mut frame = Vec::with_capacity(TSFR_HEADER_LEN + chunk.len());
        frame.extend_from_slice(TSFR_MAGIC);
        frame.extend_from_slice(&msg_id.to_be_bytes());
        frame.extend_from_slice(&(idx as u16).to_be_bytes());
        frame.extend_from_slice(&total_u16.to_be_bytes());
        frame.extend_from_slice(chunk);
        frags.push(frame);
    }
    Ok(frags)
}

#[derive(Debug)]
struct FragAssembly {
    created_at: Instant,
    frag_total: u16,
    slots: Vec<Option<Vec<u8>>>,
    received_count: usize,
    total_bytes: usize,
}

/// Reassembles `TSFR` UDP chunks with 2s TTL cleanup and 4MB memory ceiling.
#[derive(Debug, Default)]
pub struct UdpFragmentAssembler {
    pending: HashMap<(SocketAddr, u64), FragAssembly>,
}

impl UdpFragmentAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn prune_expired(&mut self) {
        let now = Instant::now();
        self.pending
            .retain(|_, entry| now.duration_since(entry.created_at) <= UDP_FRAG_TTL);
    }

    pub fn ingest(&mut self, from: SocketAddr, datagram: &[u8]) -> Option<Vec<u8>> {
        self.prune_expired();

        if datagram.len() < TSFR_HEADER_LEN || &datagram[..4] != TSFR_MAGIC {
            return None;
        }
        let mut msg_id_bytes = [0u8; 8];
        msg_id_bytes.copy_from_slice(&datagram[4..12]);
        let msg_id = u64::from_be_bytes(msg_id_bytes);
        let frag_idx = u16::from_be_bytes([datagram[12], datagram[13]]);
        let frag_total = u16::from_be_bytes([datagram[14], datagram[15]]);
        let payload = &datagram[TSFR_HEADER_LEN..];

        if frag_total == 0
            || frag_idx >= frag_total
            || payload.len() > UDP_FRAG_CHUNK_SIZE
            || (frag_total > 1 && payload.is_empty())
            || (frag_total as usize).saturating_mul(UDP_FRAG_CHUNK_SIZE)
                > UDP_FRAG_MAX_TOTAL_BYTES + UDP_FRAG_CHUNK_SIZE
        {
            return None;
        }

        let key = (from, msg_id);
        if !self.pending.contains_key(&key) {
            if self.pending.len() >= MAX_PENDING_FRAG_ASSEMBLIES {
                if let Some(oldest_key) = self
                    .pending
                    .iter()
                    .min_by_key(|(_, v)| v.created_at)
                    .map(|(k, _)| *k)
                {
                    self.pending.remove(&oldest_key);
                }
            }
            self.pending.insert(
                key,
                FragAssembly {
                    created_at: Instant::now(),
                    frag_total,
                    slots: vec![None; frag_total as usize],
                    received_count: 0,
                    total_bytes: 0,
                },
            );
        }

        let entry = self.pending.get_mut(&key)?;
        if entry.frag_total != frag_total {
            self.pending.remove(&key);
            return None;
        }

        let idx = frag_idx as usize;
        if entry.slots[idx].is_none() {
            let next_total = entry.total_bytes.saturating_add(payload.len());
            if next_total > UDP_FRAG_MAX_TOTAL_BYTES {
                self.pending.remove(&key);
                return None;
            }
            entry.slots[idx] = Some(payload.to_vec());
            entry.received_count += 1;
            entry.total_bytes = next_total;
        }

        if entry.received_count == entry.frag_total as usize {
            let completed = self.pending.remove(&key)?;
            let mut assembled = Vec::with_capacity(completed.total_bytes);
            for slot in completed.slots {
                assembled.extend_from_slice(&slot?);
            }
            return Some(assembled);
        }

        None
    }
}

#[derive(Debug, Clone)]
pub struct PeerLinkState {
    pub node_id: String,
    pub device_id: String,
    pub tailnet_ip: String,
    pub lan_ip: String,
    pub relay_mode: TailnetRelayMode,
    pub active_endpoint: Option<String>,
    pub active_socket_addr: Option<SocketAddr>,
    pub rtt_ms: Option<u32>,
    pub last_direct_pong_ms: Option<i64>,
    pub online: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerTransportTelemetry {
    pub node_id: String,
    pub relay_mode: TailnetRelayMode,
    pub transport_label: &'static str,
    pub rtt_ms: Option<u32>,
    pub active_endpoint: Option<String>,
    pub online: bool,
}

fn relay_mode_label(mode: TailnetRelayMode) -> &'static str {
    match mode {
        TailnetRelayMode::DirectUdp => "P2P Direct",
        TailnetRelayMode::DerpRelay => "DERP Relay",
        TailnetRelayMode::HttpFallback => "HTTP Fallback",
        TailnetRelayMode::Offline => "Offline",
    }
}

struct LocalPendingApproval {
    dto: PendingComputerCommandDto,
    decision_tx: oneshot::Sender<bool>,
}

#[derive(Clone)]
struct RuntimeConfigSnapshot {
    base_url: String,
    token: String,
    http_client: HttpClient,
    runtime_handle: Handle,
}

#[derive(Debug, Clone)]
struct PeerDiscoBackoff {
    consecutive_misses: u8,
    next_probe_at: Instant,
    endpoints_fingerprint: Vec<String>,
}

/// Shared pure-Rust Tailscale-like userspace mesh engine embedded inside `TelegramClient`.
pub struct TailnetEngine {
    identity: RwLock<TailnetIdentity>,
    device_id_override: RwLock<Option<String>>,
    force_derp_only: AtomicBool,
    allow_empty_authorized_account_devices: AtomicBool,
    running: AtomicBool,
    run_generation: AtomicU64,
    owner_user_id: AtomicU64,
    netmap: RwLock<Option<TailnetNetMap>>,
    peer_states: RwLock<HashMap<String, PeerLinkState>>,
    derp_connected: AtomicBool,
    derp_rtt_ms: Mutex<Option<u32>>,
    local_udp_port: AtomicU16,
    cached_stun_endpoint: RwLock<Option<TailnetEndpoint>>,
    last_stun_probe_at: Mutex<Option<Instant>>,
    last_registered_lan_ips: RwLock<Vec<String>>,
    last_http_register_at: Mutex<Option<Instant>>,
    stun_refresh_requested: AtomicBool,
    keepalive_notify: Arc<Notify>,
    custom_stun_servers: RwLock<Vec<String>>,
    local_session_id: AtomicU64,
    tx_seq: AtomicU64,
    frag_msg_seq: AtomicU64,
    derp_tx: RwLock<Option<Arc<DerpOutboundQueue>>>,
    udp_socket: RwLock<Option<Arc<UdpSocket>>>,
    pending_stun: Mutex<HashMap<[u8; 12], oneshot::Sender<SocketAddr>>>,
    pending_approvals: Mutex<HashMap<String, LocalPendingApproval>>,
    server_command_push_tx: broadcast::Sender<PendingComputerCommandDto>,
    inflight_rpc: Mutex<HashMap<String, mpsc::UnboundedSender<PeerApiFrame>>>,
    recent_exec_requests: Mutex<HashMap<String, Instant>>,
    replay_windows: Mutex<HashMap<String, ReplayWindow>>,
    replay_states_v2: Mutex<HashMap<String, PeerReplayState>>,
    tswg_base_keys: RwLock<HashMap<[u8; 32], CachedPeerKeys>>,
    tswg_session_tx_keys: RwLock<HashMap<([u8; 32], u64), Zeroizing<[u8; 32]>>>,
    tswg_session_rx_keys: RwLock<HashMap<([u8; 32], u64), Zeroizing<[u8; 32]>>>,
    tsdc_v2_keys: RwLock<HashMap<[u8; 32], CachedPeerKeys>>,
    tsdc_v1_keys: RwLock<HashMap<[u8; 32], CachedPeerKeys>>,
    frag_assembler: Mutex<UdpFragmentAssembler>,
    disco_pings: Mutex<HashMap<String, (Instant, String)>>,
    disco_demand_active: AtomicBool,
    last_remote_activity_at: Mutex<Option<Instant>>,
    peer_disco_backoff: Mutex<HashMap<String, PeerDiscoBackoff>>,
    disco_notify: Arc<Notify>,
    stop_notify: Arc<Notify>,
    lifecycle_lock: Mutex<()>,
    runtime_cfg: RwLock<Option<RuntimeConfigSnapshot>>,
}

impl TailnetEngine {
    pub fn new(identity: TailnetIdentity) -> Arc<Self> {
        crate::ensure_rustls_crypto_provider();
        let frag_seed = try_random_nonzero_u64()
            .expect("OS CSPRNG unavailable while initializing TailnetEngine");
        let session_id = try_random_nonzero_u64()
            .expect("OS CSPRNG unavailable while initializing TailnetEngine session_id");
        let (server_command_push_tx, _) = broadcast::channel(64);
        Arc::new(Self {
            identity: RwLock::new(identity),
            device_id_override: RwLock::new(None),
            force_derp_only: AtomicBool::new(false),
            allow_empty_authorized_account_devices: AtomicBool::new(false),
            running: AtomicBool::new(false),
            run_generation: AtomicU64::new(0),
            owner_user_id: AtomicU64::new(0),
            netmap: RwLock::new(None),
            peer_states: RwLock::new(HashMap::new()),
            derp_connected: AtomicBool::new(false),
            derp_rtt_ms: Mutex::new(None),
            local_udp_port: AtomicU16::new(0),
            cached_stun_endpoint: RwLock::new(None),
            last_stun_probe_at: Mutex::new(None),
            last_registered_lan_ips: RwLock::new(Vec::new()),
            last_http_register_at: Mutex::new(None),
            stun_refresh_requested: AtomicBool::new(false),
            keepalive_notify: Arc::new(Notify::new()),
            custom_stun_servers: RwLock::new(Vec::new()),
            local_session_id: AtomicU64::new(session_id),
            tx_seq: AtomicU64::new(1),
            frag_msg_seq: AtomicU64::new(frag_seed),
            derp_tx: RwLock::new(None),
            udp_socket: RwLock::new(None),
            pending_stun: Mutex::new(HashMap::new()),
            pending_approvals: Mutex::new(HashMap::new()),
            server_command_push_tx,
            inflight_rpc: Mutex::new(HashMap::new()),
            recent_exec_requests: Mutex::new(HashMap::new()),
            replay_windows: Mutex::new(HashMap::new()),
            replay_states_v2: Mutex::new(HashMap::new()),
            tswg_base_keys: RwLock::new(HashMap::new()),
            tswg_session_tx_keys: RwLock::new(HashMap::new()),
            tswg_session_rx_keys: RwLock::new(HashMap::new()),
            tsdc_v2_keys: RwLock::new(HashMap::new()),
            tsdc_v1_keys: RwLock::new(HashMap::new()),
            frag_assembler: Mutex::new(UdpFragmentAssembler::new()),
            disco_pings: Mutex::new(HashMap::new()),
            disco_demand_active: AtomicBool::new(false),
            last_remote_activity_at: Mutex::new(None),
            peer_disco_backoff: Mutex::new(HashMap::new()),
            disco_notify: Arc::new(Notify::new()),
            stop_notify: Arc::new(Notify::new()),
            lifecycle_lock: Mutex::new(()),
            runtime_cfg: RwLock::new(None),
        })
    }

    /// Subscribes to real-time incoming computer commands pushed over DERP or Tailnet P2P
    /// (including unapproved commands awaiting immediate host user confirmation).
    pub fn subscribe_computer_command_pushes(&self) -> broadcast::Receiver<PendingComputerCommandDto> {
        self.server_command_push_tx.subscribe()
    }

    fn clear_crypto_caches(&self) {
        self.tswg_base_keys.write().clear();
        self.tswg_session_tx_keys.write().clear();
        self.tswg_session_rx_keys.write().clear();
        self.tsdc_v2_keys.write().clear();
        self.tsdc_v1_keys.write().clear();
    }

    fn rotate_local_session_id(&self) -> Result<u64, String> {
        let next_sid = try_random_nonzero_u64()?;
        self.local_session_id.store(next_sid, Ordering::Release);
        self.tx_seq.store(1, Ordering::Release);
        self.tswg_session_tx_keys.write().clear();
        Ok(next_sid)
    }

    fn next_tsw2_session_and_seq(&self) -> Result<(u64, u64), String> {
        let seq = self.tx_seq.fetch_add(1, Ordering::AcqRel);
        if seq >= TSW2_REKEY_PACKET_LIMIT {
            let sid = self.rotate_local_session_id()?;
            let fresh_seq = self.tx_seq.fetch_add(1, Ordering::AcqRel);
            return Ok((sid, fresh_seq));
        }
        let mut sid = self.local_session_id.load(Ordering::Acquire);
        if sid == 0 {
            sid = self.rotate_local_session_id()?;
        }
        Ok((sid, seq))
    }

    fn get_or_derive_tswg_base_keys(&self, peer_pub: &[u8; 32]) -> CachedPeerKeys {
        if let Some(cached) = self.tswg_base_keys.read().get(peer_pub) {
            return cached.clone();
        }
        let id = self.identity.read().clone();
        let (tx, rx) = derive_peer_cipher_keys(
            &id.node_key,
            &id.node_public_bytes,
            peer_pub,
            TSWG_DOMAIN,
        );
        let entry = CachedPeerKeys {
            tx_key: Zeroizing::new(tx),
            rx_key: Zeroizing::new(rx),
        };
        let mut cache = self.tswg_base_keys.write();
        if cache.len() >= MAX_CACHED_SESSION_KEYS {
            cache.clear();
        }
        cache.insert(*peer_pub, entry.clone());
        entry
    }

    fn get_or_derive_tswg_session_tx_key(
        &self,
        peer_pub: &[u8; 32],
        session_id: u64,
    ) -> Zeroizing<[u8; 32]> {
        let cache_key = (*peer_pub, session_id);
        if let Some(cached) = self.tswg_session_tx_keys.read().get(&cache_key) {
            return cached.clone();
        }
        let base = self.get_or_derive_tswg_base_keys(peer_pub);
        let derived = Zeroizing::new(derive_tswg_v2_session_key(&base.tx_key, session_id));
        let mut cache = self.tswg_session_tx_keys.write();
        if cache.len() >= MAX_CACHED_SESSION_KEYS {
            cache.clear();
        }
        cache.insert(cache_key, derived.clone());
        derived
    }

    fn get_or_derive_tswg_session_rx_key(
        &self,
        peer_pub: &[u8; 32],
        session_id: u64,
    ) -> Zeroizing<[u8; 32]> {
        let cache_key = (*peer_pub, session_id);
        if let Some(cached) = self.tswg_session_rx_keys.read().get(&cache_key) {
            return cached.clone();
        }
        let base = self.get_or_derive_tswg_base_keys(peer_pub);
        let derived = Zeroizing::new(derive_tswg_v2_session_key(&base.rx_key, session_id));
        let mut cache = self.tswg_session_rx_keys.write();
        if cache.len() >= MAX_CACHED_SESSION_KEYS {
            cache.clear();
        }
        cache.insert(cache_key, derived.clone());
        derived
    }

    fn get_or_derive_tsdc_v2_keys(&self, peer_disco_pub: &[u8; 32]) -> CachedPeerKeys {
        if let Some(cached) = self.tsdc_v2_keys.read().get(peer_disco_pub) {
            return cached.clone();
        }
        let id = self.identity.read().clone();
        let (tx, rx) = derive_peer_cipher_keys(
            &id.disco_key,
            &id.disco_public_bytes,
            peer_disco_pub,
            TSD2_DOMAIN,
        );
        let entry = CachedPeerKeys {
            tx_key: Zeroizing::new(tx),
            rx_key: Zeroizing::new(rx),
        };
        let mut cache = self.tsdc_v2_keys.write();
        if cache.len() >= MAX_CACHED_SESSION_KEYS {
            cache.clear();
        }
        cache.insert(*peer_disco_pub, entry.clone());
        entry
    }

    fn get_or_derive_tsdc_v1_keys(&self, peer_disco_pub: &[u8; 32]) -> CachedPeerKeys {
        if let Some(cached) = self.tsdc_v1_keys.read().get(peer_disco_pub) {
            return cached.clone();
        }
        let id = self.identity.read().clone();
        let (tx, rx) = derive_peer_cipher_keys(
            &id.disco_key,
            &id.disco_public_bytes,
            peer_disco_pub,
            TSDC_DOMAIN,
        );
        let entry = CachedPeerKeys {
            tx_key: Zeroizing::new(tx),
            rx_key: Zeroizing::new(rx),
        };
        let mut cache = self.tsdc_v1_keys.write();
        if cache.len() >= MAX_CACHED_SESSION_KEYS {
            cache.clear();
        }
        cache.insert(*peer_disco_pub, entry.clone());
        entry
    }

    pub fn bind_identity(&self, identity: TailnetIdentity) {
        *self.identity.write() = identity;
        *self.device_id_override.write() = None;
        self.clear_crypto_caches();
        let _ = self.rotate_local_session_id();
    }

    pub fn set_stun_servers(&self, servers: Vec<String>) {
        let cleaned: Vec<String> = servers
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        *self.custom_stun_servers.write() = cleaned;
    }

    /// Explicitly opts in/out of permitting verified same-account devices when `run_policy`
    /// is `AlwaysAllowAuthorized` and `authorized_controllers` is empty (fail-closed by default).
    pub fn set_allow_empty_authorized_account_devices(&self, allow: bool) {
        self.allow_empty_authorized_account_devices
            .store(allow, Ordering::Release);
    }

    pub fn derp_dropped_packets(&self) -> u64 {
        self.derp_tx
            .read()
            .as_ref()
            .map(|q| q.dropped_count())
            .unwrap_or(0)
    }

    pub fn device_id(&self) -> String {
        if let Some(ref ov) = *self.device_id_override.read() {
            if !ov.trim().is_empty() {
                return ov.clone();
            }
        }
        self.identity.read().device_id.clone()
    }

    pub fn set_device_id_override(&self, id: Option<String>) {
        let clean = id.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        *self.device_id_override.write() = clean;
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    pub fn is_derp_connected(&self) -> bool {
        self.derp_connected.load(Ordering::Acquire)
    }

    /// Returns `true` when on-demand Disco NAT hole-punching should run (an active remote session /
    /// Remote Hub / workbench demand is open, a PeerAPI RPC is in flight, or recent remote activity
    /// occurred within `DISCO_ACTIVE_WINDOW`). When idle on Chats, returns `false` so Disco pauses
    /// completely at 0.00 Hz and relies passively on DERP WebSocket.
    pub fn is_disco_active(&self) -> bool {
        if self.force_derp_only.load(Ordering::Acquire) {
            return false;
        }
        if self.disco_demand_active.load(Ordering::Acquire) {
            return true;
        }
        if self
            .last_remote_activity_at
            .lock()
            .is_some_and(|t| t.elapsed() < DISCO_ACTIVE_WINDOW)
        {
            return true;
        }
        !self.inflight_rpc.lock().is_empty()
    }

    /// Drives on-demand Disco hole-punching from UI/session state (e.g. `true` while viewing
    /// Remote Hub / Settings -> Computers / ComputerWorkbench or while active sessions exist;
    /// `false` when idle on Chats).
    pub fn set_disco_demand_active(&self, active: bool) {
        let prev = self.disco_demand_active.swap(active, Ordering::AcqRel);
        if active && !prev {
            self.peer_disco_backoff.lock().clear();
            let stun_missing_or_stale = self.cached_stun_endpoint.read().is_none()
                || self
                    .last_stun_probe_at
                    .lock()
                    .is_none_or(|t| t.elapsed() >= STUN_MISSING_RETRY_MIN_INTERVAL);
            if stun_missing_or_stale {
                self.stun_refresh_requested.store(true, Ordering::Release);
                self.keepalive_notify.notify_one();
            }
            if self.running.load(Ordering::Acquire) {
                self.disco_notify.notify_one();
            }
        }
    }

    /// Marks recent peer/remote activity so on-demand Disco can punch direct UDP for the active
    /// session and automatically go silent again once `DISCO_ACTIVE_WINDOW` elapses.
    pub fn note_remote_activity(&self) {
        let was_idle = {
            let mut last = self.last_remote_activity_at.lock();
            let idle = last.is_none_or(|t| t.elapsed() >= DISCO_ACTIVE_WINDOW);
            *last = Some(Instant::now());
            idle
        };
        if was_idle {
            self.peer_disco_backoff.lock().clear();
            if self.cached_stun_endpoint.read().is_none() {
                self.stun_refresh_requested.store(true, Ordering::Release);
                self.keepalive_notify.notify_one();
            }
            if self.running.load(Ordering::Acquire) {
                self.disco_notify.notify_one();
            }
        }
    }

    pub fn peer_link_state(&self, node_id: &str) -> Option<PeerLinkState> {
        let target = node_id.trim();
        let now = now_ms();
        let derp_rtt = *self.derp_rtt_ms.lock();
        let derp_up = self.derp_connected.load(Ordering::Acquire);
        self.peer_states
            .read()
            .values()
            .find(|st| st.node_id == target)
            .cloned()
            .map(|mut st| {
                if st.relay_mode == TailnetRelayMode::DirectUdp
                    && st
                        .last_direct_pong_ms
                        .is_none_or(|ts| now.saturating_sub(ts) > DIRECT_UDP_FRESH_MS)
                {
                    st.relay_mode = if !st.online {
                        TailnetRelayMode::Offline
                    } else if derp_up {
                        TailnetRelayMode::DerpRelay
                    } else {
                        TailnetRelayMode::HttpFallback
                    };
                }
                if st.relay_mode == TailnetRelayMode::DerpRelay && st.rtt_ms.is_none() {
                    st.rtt_ms = derp_rtt;
                }
                st
            })
    }

    /// Returns real transport mode (`P2P Direct` vs `DERP Relay`) and measured RTT for a peer node.
    pub fn peer_transport_telemetry(&self, node_id: &str) -> Option<PeerTransportTelemetry> {
        let st = self.peer_link_state(node_id)?;
        Some(PeerTransportTelemetry {
            node_id: st.node_id,
            relay_mode: st.relay_mode,
            transport_label: relay_mode_label(st.relay_mode),
            rtt_ms: st.rtt_ms,
            active_endpoint: st.active_endpoint,
            online: st.online,
        })
    }

    pub fn build_local_endpoints(&self) -> Vec<TailnetEndpoint> {
        let udp_port = self.local_udp_port.load(Ordering::Acquire);
        let mut endpoints = Vec::new();
        let mut seen = HashSet::new();

        if udp_port > 0 {
            for ip in detect_real_lan_ips() {
                let addr = format!("{ip}:{udp_port}");
                if seen.insert(addr.clone()) {
                    endpoints.push(TailnetEndpoint {
                        addr,
                        kind: TailnetEndpointKind::Lan,
                    });
                }
            }
            let loopback = format!("127.0.0.1:{udp_port}");
            if seen.insert(loopback.clone()) {
                endpoints.push(TailnetEndpoint {
                    addr: loopback,
                    kind: TailnetEndpointKind::Loopback,
                });
            }
        }

        if let Some(stun_ep) = self.cached_stun_endpoint.read().clone() {
            if seen.insert(stun_ep.addr.clone()) {
                endpoints.push(stun_ep);
            }
        }

        endpoints
    }

    pub fn build_register_request(&self, owner_user_id: u64) -> TailnetRegisterRequest {
        let id = self.identity.read().clone();
        let effective_device_id = self.device_id();
        let (lan_ip, os_name, resolution) = detect_local_host_info();
        let display_name = detect_local_hostname();
        let endpoints = self.build_local_endpoints();

        let mut req = TailnetRegisterRequest {
            device_id: effective_device_id,
            display_name,
            lan_ip,
            os_name,
            resolution,
            machine_public_key: id.machine_public_key_hex.clone(),
            node_public_key: id.node_public_key_hex.clone(),
            disco_public_key: id.disco_public_key_hex.clone(),
            endpoints,
            timestamp_ms: now_ms(),
            signature_hex: None,
        };
        let sig = id.sign_registration(owner_user_id, &req);
        req.signature_hex = Some(sig);
        req
    }

    pub fn apply_netmap(&self, netmap: TailnetNetMap) {
        if netmap.owner_user_id > 0 {
            self.owner_user_id
                .store(netmap.owner_user_id, Ordering::Release);
        }

        let my_node_pub = self.identity.read().node_public_key_hex.clone();
        let my_device_id = self.device_id();
        let force_derp = self.force_derp_only.load(Ordering::Acquire);
        let now = now_ms();
        let mut should_probe_disco = false;

        {
            let mut states = self.peer_states.write();
            let mut backoff_map = self.peer_disco_backoff.lock();
            let valid_keys: HashSet<String> = netmap
                .peers
                .iter()
                .filter(|p| {
                    !p.node_public_key.is_empty()
                        && p.node_public_key != my_node_pub
                        && p.device_id != my_device_id
                })
                .map(|p| p.node_public_key.clone())
                .collect();
            states.retain(|k, _| valid_keys.contains(k));
            backoff_map.retain(|k, _| valid_keys.contains(k));

            for peer in &netmap.peers {
                if peer.node_public_key.is_empty()
                    || peer.node_public_key == my_node_pub
                    || peer.device_id == my_device_id
                {
                    continue;
                }

                let mut ep_fp: Vec<String> =
                    peer.endpoints.iter().map(|e| e.addr.clone()).collect();
                ep_fp.sort();
                ep_fp.dedup();

                let prev = states.get(&peer.node_public_key).cloned();
                let came_online = peer.online && prev.as_ref().is_none_or(|st| !st.online);
                let endpoints_changed = backoff_map
                    .get(&peer.node_public_key)
                    .is_some_and(|b| b.endpoints_fingerprint != ep_fp);
                if came_online || endpoints_changed || !peer.online {
                    backoff_map.remove(&peer.node_public_key);
                }

                let keep_direct = !force_derp
                    && peer.online
                    && prev.as_ref().is_some_and(|st| {
                        st.relay_mode == TailnetRelayMode::DirectUdp
                            && st.active_socket_addr.is_some()
                            && st
                                .last_direct_pong_ms
                                .is_some_and(|ts| now.saturating_sub(ts) <= DIRECT_UDP_FRESH_MS)
                    });

                let next_state = if keep_direct {
                    let mut st = prev.expect("checked");
                    st.node_id = peer.node_id.clone();
                    st.device_id = peer.device_id.clone();
                    st.tailnet_ip = peer.tailnet_ip.clone();
                    st.lan_ip = peer.lan_ip.clone();
                    st.online = peer.online;
                    st
                } else {
                    if peer.online
                        && !force_derp
                        && (came_online || endpoints_changed || !backoff_map.contains_key(&peer.node_public_key))
                    {
                        should_probe_disco = true;
                    }
                    let relay_mode = if !peer.online {
                        TailnetRelayMode::Offline
                    } else if peer.derp_connected {
                        TailnetRelayMode::DerpRelay
                    } else {
                        TailnetRelayMode::HttpFallback
                    };
                    PeerLinkState {
                        node_id: peer.node_id.clone(),
                        device_id: peer.device_id.clone(),
                        tailnet_ip: peer.tailnet_ip.clone(),
                        lan_ip: peer.lan_ip.clone(),
                        relay_mode,
                        active_endpoint: None,
                        active_socket_addr: None,
                        rtt_ms: peer.latency_ms,
                        last_direct_pong_ms: None,
                        online: peer.online,
                    }
                };
                states.insert(peer.node_public_key.clone(), next_state);
            }
        }

        *self.netmap.write() = Some(netmap);

        if should_probe_disco && self.running.load(Ordering::Acquire) && self.is_disco_active() {
            self.disco_notify.notify_one();
        }
    }

    /// Synchronizes policy/controller updates returned by `PATCH /api/v1/computers/{node_id}/policy`
    /// into the local `netmap` cache immediately to avoid any WebSocket race window.
    pub fn sync_node_policy_from_dto(
        &self,
        dto: &gpui_telegram_proto::computer_contracts::ComputerNodeDto,
    ) {
        let mut guard = self.netmap.write();
        if let Some(ref mut nm) = *guard {
            if let Some(ref mut sp) = nm.self_peer {
                if sp.node_id == dto.node_id {
                    sp.run_policy = dto.run_policy;
                    sp.authorized_controllers = dto.authorized_controllers.clone();
                    sp.display_name = dto.display_name.clone();
                }
            }
            for peer in &mut nm.peers {
                if peer.node_id == dto.node_id {
                    peer.run_policy = dto.run_policy;
                    peer.authorized_controllers = dto.authorized_controllers.clone();
                    peer.display_name = dto.display_name.clone();
                }
            }
        }
    }

    pub fn status(&self) -> TailnetNodeStatus {
        let running = self.running.load(Ordering::Acquire);
        let id = self.identity.read().clone();
        let device_id = self.device_id();
        let netmap = self.netmap.read().clone();
        let force_derp = self.force_derp_only.load(Ordering::Acquire);
        let derp_connected = self.derp_connected.load(Ordering::Acquire);
        let local_udp_port = self.local_udp_port.load(Ordering::Acquire);
        let derp_rtt_ms = *self.derp_rtt_ms.lock();
        let now = now_ms();

        let tailnet_ip = netmap
            .as_ref()
            .and_then(|nm| nm.self_peer.as_ref())
            .map(|p| p.tailnet_ip.clone())
            .unwrap_or_default();

        let lan_ip = netmap
            .as_ref()
            .and_then(|nm| nm.self_peer.as_ref())
            .map(|p| p.lan_ip.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| detect_local_host_info().0);

        let netmap_seq = netmap.as_ref().map(|nm| nm.seq).unwrap_or(0);

        let mut peers: Vec<TailnetPeerLiveState> = self
            .peer_states
            .read()
            .values()
            .map(|st| {
                let is_direct_fresh = !force_derp
                    && st.online
                    && st.relay_mode == TailnetRelayMode::DirectUdp
                    && st
                        .last_direct_pong_ms
                        .is_some_and(|ts| now.saturating_sub(ts) <= DIRECT_UDP_FRESH_MS);
                let effective_mode = if !st.online {
                    TailnetRelayMode::Offline
                } else if is_direct_fresh {
                    TailnetRelayMode::DirectUdp
                } else if derp_connected || st.relay_mode == TailnetRelayMode::DerpRelay {
                    TailnetRelayMode::DerpRelay
                } else {
                    TailnetRelayMode::HttpFallback
                };
                let effective_rtt = if effective_mode == TailnetRelayMode::DirectUdp {
                    st.rtt_ms
                } else if effective_mode == TailnetRelayMode::DerpRelay {
                    st.rtt_ms.or(derp_rtt_ms)
                } else {
                    st.rtt_ms
                };
                TailnetPeerLiveState {
                    node_id: st.node_id.clone(),
                    device_id: st.device_id.clone(),
                    tailnet_ip: st.tailnet_ip.clone(),
                    lan_ip: st.lan_ip.clone(),
                    relay_mode: effective_mode,
                    active_endpoint: st.active_endpoint.clone(),
                    rtt_ms: effective_rtt,
                    online: st.online,
                }
            })
            .collect();
        peers.sort_by(|a, b| a.node_id.cmp(&b.node_id));

        let any_direct = !force_derp
            && peers
                .iter()
                .any(|p| p.online && p.relay_mode == TailnetRelayMode::DirectUdp);

        let relay_mode = if !running {
            TailnetRelayMode::Offline
        } else if any_direct {
            TailnetRelayMode::DirectUdp
        } else if derp_connected {
            TailnetRelayMode::DerpRelay
        } else {
            TailnetRelayMode::HttpFallback
        };

        TailnetNodeStatus {
            running,
            device_id,
            tailnet_ip,
            lan_ip,
            machine_public_key: id.machine_public_key_hex,
            node_public_key: id.node_public_key_hex,
            local_udp_port,
            derp_connected,
            relay_mode,
            derp_rtt_ms,
            netmap_seq,
            peers,
        }
    }

    pub fn pending_approvals(&self) -> Vec<PendingComputerCommandDto> {
        let mut items: Vec<PendingComputerCommandDto> = self
            .pending_approvals
            .lock()
            .values()
            .map(|entry| entry.dto.clone())
            .collect();
        items.sort_by_key(|d| d.created_at_ms);
        items
    }

    pub fn decide_approval(
        &self,
        command_id: &str,
        approved: bool,
    ) -> Option<std::result::Result<(), String>> {
        let entry = self.pending_approvals.lock().remove(command_id)?;
        if entry.decision_tx.send(approved).is_err() {
            return Some(Err("Pending approval waiter already expired".to_string()));
        }
        Some(Ok(()))
    }

    pub fn stop(&self) {
        let _gate = self.lifecycle_lock.lock();
        self.running.store(false, Ordering::Release);
        self.run_generation.fetch_add(1, Ordering::AcqRel);
        self.stop_notify.notify_waiters();
        self.reset_transient_state_locked();
        *self.runtime_cfg.write() = None;
    }

    /// Starts the embedded Tailnet engine (UDP Magicsock, RFC 5389 UDP STUN, signed registration,
    /// 20s keepalive, DERP WebSocket relay with Bearer/proxy support, and Disco NAT hole punching).
    pub fn start(
        self: &Arc<Self>,
        base_url: String,
        token: String,
        user_id: Option<u64>,
        http_client: HttpClient,
        runtime_handle: Handle,
    ) {
        let _ = self.start_if(
            base_url,
            token,
            user_id,
            http_client,
            runtime_handle,
            || true,
        );
    }

    /// Starts the embedded Tailnet engine atomically only if `predicate()` holds under
    /// `lifecycle_lock`, preserving `start()`'s `same_cfg` and `reset_transient_state_locked()` semantics.
    pub fn start_if(
        self: &Arc<Self>,
        base_url: String,
        token: String,
        user_id: Option<u64>,
        http_client: HttpClient,
        runtime_handle: Handle,
        predicate: impl FnOnce() -> bool,
    ) -> bool {
        let clean_base = base_url.trim().trim_end_matches('/').to_string();
        let clean_token = token.trim().to_string();
        if clean_base.is_empty() || clean_token.is_empty() {
            return false;
        }

        let (my_gen, spawn_base, spawn_token, spawn_http, spawn_rt) = {
            let _gate = self.lifecycle_lock.lock();
            if !predicate() {
                return false;
            }
            if self.running.load(Ordering::Acquire) {
                let same_cfg = self
                    .runtime_cfg
                    .read()
                    .as_ref()
                    .is_some_and(|cfg| cfg.base_url == clean_base && cfg.token == clean_token);
                if same_cfg {
                    return true;
                }
            }

            let my_gen = self.run_generation.fetch_add(1, Ordering::AcqRel) + 1;
            self.stop_notify.notify_waiters();
            self.reset_transient_state_locked();
            if let Err(err) = self.rotate_local_session_id() {
                warn!("Tailnet session_id RNG rotation failed: {err}");
                return false;
            }
            self.running.store(true, Ordering::Release);
            if let Some(uid) = user_id.filter(|&u| u > 0) {
                self.owner_user_id.store(uid, Ordering::Release);
            }

            *self.runtime_cfg.write() = Some(RuntimeConfigSnapshot {
                base_url: clean_base.clone(),
                token: clean_token.clone(),
                http_client: http_client.clone(),
                runtime_handle: runtime_handle.clone(),
            });
            (my_gen, clean_base, clean_token, http_client, runtime_handle)
        };

        let engine = Arc::clone(self);
        spawn_rt.clone().spawn(async move {
            engine
                .run_supervisor(
                    my_gen,
                    spawn_base,
                    spawn_token,
                    user_id,
                    spawn_http,
                    spawn_rt,
                )
                .await;
        });
        true
    }

    fn is_gen_active(&self, my_gen: u64) -> bool {
        self.running.load(Ordering::Acquire)
            && self.run_generation.load(Ordering::Acquire) == my_gen
    }

    async fn wait_gen_inactive(&self, my_gen: u64) {
        loop {
            let notified = self.stop_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !self.is_gen_active(my_gen) {
                return;
            }
            notified.await;
        }
    }

    fn reset_transient_state_locked(&self) {
        self.derp_connected.store(false, Ordering::Release);
        *self.derp_rtt_ms.lock() = None;
        if let Some(old_q) = self.derp_tx.write().take() {
            old_q.close();
        }
        self.local_udp_port.store(0, Ordering::Release);
        self.owner_user_id.store(0, Ordering::Release);
        *self.udp_socket.write() = None;
        *self.netmap.write() = None;
        *self.cached_stun_endpoint.write() = None;
        *self.last_stun_probe_at.lock() = None;
        self.last_registered_lan_ips.write().clear();
        *self.last_http_register_at.lock() = None;
        self.stun_refresh_requested.store(false, Ordering::Release);
        self.peer_states.write().clear();
        self.pending_stun.lock().clear();
        self.pending_approvals.lock().clear();
        self.inflight_rpc.lock().clear();
        self.recent_exec_requests.lock().clear();
        self.replay_windows.lock().clear();
        self.replay_states_v2.lock().clear();
        self.clear_crypto_caches();
        self.frag_assembler.lock().pending.clear();
        self.disco_pings.lock().clear();
        *self.last_remote_activity_at.lock() = None;
        self.peer_disco_backoff.lock().clear();
    }

    fn set_derp_connected_for_gen(&self, my_gen: u64, tx: Arc<DerpOutboundQueue>) -> bool {
        let _gate = self.lifecycle_lock.lock();
        if !self.is_gen_active(my_gen) {
            tx.close();
            return false;
        }
        self.derp_connected.store(true, Ordering::Release);
        if let Some(prev) = self.derp_tx.write().replace(tx) {
            prev.close();
        }
        true
    }

    fn clear_derp_state_for_gen(&self, my_gen: u64) {
        let _gate = self.lifecycle_lock.lock();
        if !self.is_gen_active(my_gen) {
            return;
        }
        self.derp_connected.store(false, Ordering::Release);
        if let Some(prev) = self.derp_tx.write().take() {
            prev.close();
        }
    }

    fn apply_netmap_for_gen(&self, my_gen: u64, netmap: TailnetNetMap) -> bool {
        let _gate = self.lifecycle_lock.lock();
        if !self.is_gen_active(my_gen) {
            return false;
        }
        self.apply_netmap(netmap);
        true
    }

    async fn run_supervisor(
        self: Arc<Self>,
        my_gen: u64,
        base_url: String,
        token: String,
        initial_user_id: Option<u64>,
        http_client: HttpClient,
        runtime_handle: Handle,
    ) {
        // 1. Bind Magicsock UDP socket on ephemeral port.
        let bind_res = tokio::select! {
            _ = self.wait_gen_inactive(my_gen) => return,
            res = UdpSocket::bind("0.0.0.0:0") => res,
        };
        match bind_res {
            Ok(sock) => {
                let port = sock.local_addr().map(|a| a.port()).unwrap_or(0);
                let arc_sock = Arc::new(sock);
                {
                    let _gate = self.lifecycle_lock.lock();
                    if !self.is_gen_active(my_gen) {
                        return;
                    }
                    self.local_udp_port.store(port, Ordering::Release);
                    *self.udp_socket.write() = Some(Arc::clone(&arc_sock));
                }
                info!("Tailnet Magicsock UDP bound on 0.0.0.0:{}", port);

                let engine_udp = Arc::clone(&self);
                let sock_rx = Arc::clone(&arc_sock);
                runtime_handle.spawn(async move {
                    engine_udp.run_udp_recv_loop(my_gen, sock_rx).await;
                });
            }
            Err(err) => {
                warn!(
                    "Tailnet UDP bind failed (continuing with DERP/HTTP): {}",
                    err
                );
                let _gate = self.lifecycle_lock.lock();
                if !self.is_gen_active(my_gen) {
                    return;
                }
                self.local_udp_port.store(0, Ordering::Release);
                *self.udp_socket.write() = None;
            }
        }

        if !self.is_gen_active(my_gen) {
            return;
        }

        // 2. Refresh STUN reflexive endpoint via RFC 5389 UDP STUN from the Magicsock socket.
        self.refresh_stun_endpoint(my_gen, &http_client, &token)
            .await;

        if !self.is_gen_active(my_gen) {
            return;
        }

        // 3. Resolve owner_user_id if needed for Ed25519 registration signature.
        let mut resolved_user_id = initial_user_id
            .filter(|&u| u > 0)
            .unwrap_or_else(|| self.owner_user_id.load(Ordering::Acquire));
        if resolved_user_id == 0 {
            let me_res = tokio::select! {
                _ = self.wait_gen_inactive(my_gen) => return,
                res = http_client.get_me(&token) => res,
            };
            if let Ok(me) = me_res {
                if me.user_id > 0 {
                    let _gate = self.lifecycle_lock.lock();
                    if !self.is_gen_active(my_gen) {
                        return;
                    }
                    resolved_user_id = me.user_id;
                    self.owner_user_id.store(me.user_id, Ordering::Release);
                }
            }
        }

        // 4. Initial signed registration (falling back to /api/v1/computers/local/register on 404/405).
        self.perform_registration(&http_client, &token, resolved_user_id, my_gen)
            .await;

        if !self.is_gen_active(my_gen) {
            return;
        }

        // 5. Spawn DERP WebSocket loop (with Authorization Bearer header + proxy config).
        {
            let engine_derp = Arc::clone(&self);
            let base = base_url.clone();
            let tok = token.clone();
            let http = http_client.clone();
            runtime_handle.spawn(async move {
                engine_derp.run_derp_ws_loop(my_gen, base, tok, http).await;
            });
        }

        // 6. Spawn 20s keepalive & endpoint refresh loop.
        {
            let engine_keepalive = Arc::clone(&self);
            let http = http_client.clone();
            let tok = token.clone();
            runtime_handle.spawn(async move {
                engine_keepalive
                    .run_keepalive_register_loop(my_gen, http, tok)
                    .await;
            });
        }

        // 7. Spawn Disco NAT hole-punching loop.
        {
            let engine_disco = Arc::clone(&self);
            runtime_handle.spawn(async move {
                engine_disco.run_disco_loop(my_gen).await;
            });
        }
    }

    fn resolve_configured_udp_stun_servers(&self) -> Vec<String> {
        let custom = self.custom_stun_servers.read().clone();
        if !custom.is_empty() {
            return custom;
        }
        if let Ok(env_list) = std::env::var("FABUSHI_STUN_SERVERS") {
            let parsed: Vec<String> = env_list
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if !parsed.is_empty() {
                return parsed;
            }
        }
        if cfg!(test) || std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
            return Vec::new();
        }
        DEFAULT_UDP_STUN_SERVERS
            .iter()
            .map(|s| (*s).to_string())
            .collect()
    }

    async fn probe_udp_stun_endpoint(&self, my_gen: u64) -> Option<SocketAddr> {
        if self.force_derp_only.load(Ordering::Acquire) || !self.is_gen_active(my_gen) {
            return None;
        }
        let sock = self.udp_socket.read().clone()?;
        let servers = self.resolve_configured_udp_stun_servers();
        if servers.is_empty() {
            return None;
        }

        let mut tx_ids = Vec::new();
        let mut receivers: Vec<(bool, oneshot::Receiver<SocketAddr>)> = Vec::new();

        for server in servers {
            if !self.is_gen_active(my_gen) {
                break;
            }
            let target_opt = if let Ok(addr) = server.parse::<SocketAddr>() {
                Some(addr)
            } else {
                let lookup = tokio::select! {
                    _ = self.wait_gen_inactive(my_gen) => break,
                    res = tokio::time::timeout(Duration::from_millis(600), tokio::net::lookup_host(server.as_str())) => res,
                };
                lookup
                    .ok()
                    .and_then(|r| r.ok())
                    .and_then(|mut iter| iter.find(|a| a.is_ipv4()))
            };

            let Some(target_addr) = target_opt else {
                continue;
            };
            let Ok((pkt, tx_id)) = build_stun_binding_request() else {
                continue;
            };
            let (tx, rx) = oneshot::channel();
            self.pending_stun.lock().insert(tx_id, tx);
            tx_ids.push(tx_id);
            receivers.push((target_addr.ip().is_loopback(), rx));
            let _ = sock.send_to(&pkt, target_addr).await;
        }

        if receivers.is_empty() {
            return None;
        }

        struct StunPendingCleanup<'a> {
            map: &'a Mutex<HashMap<[u8; 12], oneshot::Sender<SocketAddr>>>,
            ids: Vec<[u8; 12]>,
        }
        impl Drop for StunPendingCleanup<'_> {
            fn drop(&mut self) {
                let mut guard = self.map.lock();
                for id in &self.ids {
                    guard.remove(id);
                }
            }
        }
        let _cleanup = StunPendingCleanup {
            map: &self.pending_stun,
            ids: tx_ids,
        };

        let deadline = tokio::time::Instant::now() + STUN_UDP_PROBE_TIMEOUT;
        for (allow_loopback, rx) in receivers {
            let now_inst = tokio::time::Instant::now();
            if now_inst >= deadline || !self.is_gen_active(my_gen) {
                break;
            }
            let remaining = deadline - now_inst;
            let wait_res = tokio::select! {
                _ = self.wait_gen_inactive(my_gen) => return None,
                res = tokio::time::timeout(remaining, rx) => res,
            };
            if let Ok(Ok(mapped)) = wait_res {
                let ip = mapped.ip();
                if mapped.port() > 0 && !ip.is_unspecified() && (allow_loopback || !ip.is_loopback())
                {
                    return Some(mapped);
                }
            }
        }
        None
    }

    async fn refresh_stun_endpoint(&self, my_gen: u64, http_client: &HttpClient, token: &str) {
        *self.last_stun_probe_at.lock() = Some(Instant::now());
        // 1. Prefer real RFC 5389 UDP STUN from the Magicsock UdpSocket to discover the true UDP NAT port.
        if let Some(udp_mapped) = self.probe_udp_stun_endpoint(my_gen).await {
            let _gate = self.lifecycle_lock.lock();
            if self.is_gen_active(my_gen) {
                *self.cached_stun_endpoint.write() = Some(TailnetEndpoint {
                    addr: udp_mapped.to_string(),
                    kind: TailnetEndpointKind::StunReflexive,
                });
            }
            return;
        }

        // 2. Fallback to HTTP STUN IP-only combined with our actual bound UDP port (never the HTTP TCP port).
        let local_udp_port = self.local_udp_port.load(Ordering::Acquire);
        if local_udp_port == 0 {
            return;
        }
        let stun_res = tokio::select! {
            _ = self.wait_gen_inactive(my_gen) => return,
            res = tokio::time::timeout(Duration::from_secs(2), http_client.get_tailnet_stun(token)) => res,
        };
        if let Ok(Ok(stun)) = stun_res {
            let trimmed = stun.observed_ip.trim();
            if !trimmed.is_empty() {
                if let Ok(ip) = trimmed.parse::<IpAddr>() {
                    if !ip.is_loopback() && !ip.is_unspecified() {
                        let _gate = self.lifecycle_lock.lock();
                        if self.is_gen_active(my_gen) {
                            *self.cached_stun_endpoint.write() = Some(TailnetEndpoint {
                                addr: SocketAddr::new(ip, local_udp_port).to_string(),
                                kind: TailnetEndpointKind::StunReflexive,
                            });
                        }
                    }
                }
            }
        }
    }

    async fn perform_registration(
        &self,
        http_client: &HttpClient,
        token: &str,
        user_id: u64,
        my_gen: u64,
    ) {
        if !self.is_gen_active(my_gen) {
            return;
        }
        let lan_ips = detect_real_lan_ips();
        let req = self.build_register_request(user_id);
        let reg_res = tokio::select! {
            _ = self.wait_gen_inactive(my_gen) => return,
            res = http_client.register_tailnet(token, &req) => res,
        };
        *self.last_registered_lan_ips.write() = lan_ips;
        *self.last_http_register_at.lock() = Some(Instant::now());
        match reg_res {
            Ok(netmap) => {
                self.apply_netmap_for_gen(my_gen, netmap);
            }
            Err(HttpClientError::Api {
                status: 404 | 405, ..
            }) => {
                if self.is_gen_active(my_gen) {
                    debug!("Tailnet register endpoint unavailable (404/405); using HTTP fallback");
                    tokio::select! {
                        _ = self.wait_gen_inactive(my_gen) => return,
                        _ = http_client.register_current_host_computer(token) => {}
                    }
                }
            }
            Err(err) => {
                debug!("Tailnet registration attempt failed: {}", err);
            }
        }
    }

    async fn run_keepalive_register_loop(
        self: Arc<Self>,
        my_gen: u64,
        http_client: HttpClient,
        token: String,
    ) {
        let mut interval = tokio::time::interval(KEEPALIVE_REGISTER_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        interval.tick().await; // initial registration already ran

        while self.is_gen_active(my_gen) {
            tokio::select! {
                _ = interval.tick() => {}
                _ = self.keepalive_notify.notified() => {}
                _ = self.wait_gen_inactive(my_gen) => break,
            }
            if !self.is_gen_active(my_gen) {
                break;
            }

            let current_lan_ips = detect_real_lan_ips();
            let lan_changed = *self.last_registered_lan_ips.read() != current_lan_ips;
            let explicit_stun = self.stun_refresh_requested.swap(false, Ordering::AcqRel);
            if lan_changed {
                *self.last_registered_lan_ips.write() = current_lan_ips;
                self.peer_disco_backoff.lock().clear();
                if self.is_disco_active() {
                    self.disco_notify.notify_one();
                }
            }

            // Re-probe STUN ONLY on LAN IP change, DERP reconnect / session start (`explicit_stun`),
            // or if STUN is still uncached after a 10-minute cooldown — NEVER every 20s while idle!
            let should_refresh_stun = lan_changed
                || explicit_stun
                || (self.cached_stun_endpoint.read().is_none()
                    && self
                        .last_stun_probe_at
                        .lock()
                        .is_none_or(|t| t.elapsed() >= STUN_MISSING_RETRY_MIN_INTERVAL));
            if should_refresh_stun {
                self.refresh_stun_endpoint(my_gen, &http_client, &token)
                    .await;
                if !self.is_gen_active(my_gen) {
                    break;
                }
            }

            let derp_up = self.derp_connected.load(Ordering::Acquire);
            let need_http_register = !derp_up
                || lan_changed
                || explicit_stun
                || self.last_http_register_at.lock().is_none_or(|t| {
                    t.elapsed() >= KEEPALIVE_REGISTER_CONNECTED_REFRESH_INTERVAL
                });
            if !need_http_register {
                continue;
            }

            let mut uid = self.owner_user_id.load(Ordering::Acquire);
            if uid == 0 {
                let me_res = tokio::select! {
                    _ = self.wait_gen_inactive(my_gen) => break,
                    res = http_client.get_me(&token) => res,
                };
                if let Ok(me) = me_res {
                    if me.user_id > 0 {
                        let _gate = self.lifecycle_lock.lock();
                        if !self.is_gen_active(my_gen) {
                            break;
                        }
                        uid = me.user_id;
                        self.owner_user_id.store(uid, Ordering::Release);
                    }
                }
            }
            self.perform_registration(&http_client, &token, uid, my_gen)
                .await;
        }
    }

    /// Formats the DERP WebSocket URL without any `?token=` query parameter
    /// (authentication is sent via the `Authorization: Bearer` HTTP upgrade header).
    pub(crate) fn format_derp_ws_url(&self, base_url: &str) -> String {
        let derp_path = self
            .netmap
            .read()
            .as_ref()
            .map(|nm| nm.derp_ws_path.trim().to_string())
            .filter(|p| !p.is_empty() && p.starts_with('/'))
            .unwrap_or_else(|| "/api/v1/tailnet/derp".to_string());

        let clean_path = derp_path
            .split(['?', '#'])
            .next()
            .unwrap_or("/api/v1/tailnet/derp");
        let clean = base_url.trim().trim_end_matches('/');
        let ws_base = if clean.starts_with("https://") {
            clean.replacen("https://", "wss://", 1)
        } else if clean.starts_with("http://") {
            clean.replacen("http://", "ws://", 1)
        } else {
            format!("ws://{}", clean)
        };
        format!("{}{}", ws_base, clean_path)
    }

    async fn run_derp_ws_loop(
        self: Arc<Self>,
        my_gen: u64,
        base_url: String,
        token: String,
        http_client: HttpClient,
    ) {
        let mut backoff_ms = 250u64;
        let mut has_connected_once = false;

        while self.is_gen_active(my_gen) {
            let ws_url = self.format_derp_ws_url(&base_url);
            let redacted_url = redact_ws_url_for_log(&ws_url);
            let active_proxy = http_client.proxy();
            let active_device_id = self.device_id();

            let conn_res = tokio::select! {
                _ = self.wait_gen_inactive(my_gen) => break,
                res = connect_ws_with_proxy_and_headers(
                    &ws_url,
                    active_proxy.as_ref(),
                    Some(&token),
                    Some(&active_device_id),
                ) => res,
            };
            match conn_res {
                Ok(ws_stream) => {
                    let (mut ws_write, mut ws_read) = ws_stream.split();
                    let out_queue = DerpOutboundQueue::new(DERP_OUTBOUND_QUEUE_CAP);
                    if !self.set_derp_connected_for_gen(my_gen, Arc::clone(&out_queue)) {
                        drop(ws_write);
                        drop(ws_read);
                        break;
                    }
                    info!("Tailnet DERP WebSocket connected: {}", redacted_url);
                    backoff_ms = 250;
                    if has_connected_once {
                        // Refresh STUN & endpoints once after recovering from a disconnect.
                        self.stun_refresh_requested.store(true, Ordering::Release);
                        self.keepalive_notify.notify_one();
                    }
                    has_connected_once = true;

                    let id = self.identity.read().clone();
                    let endpoints = self.build_local_endpoints();
                    let hello = DerpClientFrame::Hello {
                        device_id: active_device_id,
                        node_public_key: id.node_public_key_hex,
                        disco_public_key: id.disco_public_key_hex,
                        endpoints: endpoints.clone(),
                        signature_hex: None,
                        challenge_nonce_hex: None,
                        auth_token: None,
                    };
                    if let Ok(json) = serde_json::to_string(&hello) {
                        let send_res = tokio::select! {
                            _ = self.wait_gen_inactive(my_gen) => { self.clear_derp_state_for_gen(my_gen); break; }
                            res = ws_write.send(Message::Text(json.into())) => res,
                        };
                        if send_res.is_err() {
                            self.clear_derp_state_for_gen(my_gen);
                            if !self.is_gen_active(my_gen) {
                                break;
                            }
                            tokio::select! {
                                _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {}
                                _ = self.wait_gen_inactive(my_gen) => break,
                            }
                            backoff_ms = next_derp_reconnect_backoff_ms(backoff_ms);
                            continue;
                        }
                    }

                    // Send an immediate KeepAlive ping so `derp_rtt_ms` is measured immediately.
                    let init_ka = DerpClientFrame::KeepAlive {
                        client_time_ms: now_ms(),
                        endpoints,
                    };
                    if let Ok(json) = serde_json::to_string(&init_ka) {
                        let ka_res = tokio::select! {
                            _ = self.wait_gen_inactive(my_gen) => { self.clear_derp_state_for_gen(my_gen); break; }
                            res = ws_write.send(Message::Text(json.into())) => res,
                        };
                        if ka_res.is_err() {
                            self.clear_derp_state_for_gen(my_gen);
                            if !self.is_gen_active(my_gen) {
                                break;
                            }
                            tokio::select! {
                                _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {}
                                _ = self.wait_gen_inactive(my_gen) => break,
                            }
                            backoff_ms = next_derp_reconnect_backoff_ms(backoff_ms);
                            continue;
                        }
                    }

                    let mut ping_interval = tokio::time::interval(DERP_PING_INTERVAL);
                    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    ping_interval.tick().await;

                    while self.is_gen_active(my_gen) {
                        tokio::select! {
                            _ = self.wait_gen_inactive(my_gen) => break,
                            _ = ping_interval.tick() => {
                                let ka = DerpClientFrame::KeepAlive {
                                    client_time_ms: now_ms(),
                                    endpoints: self.build_local_endpoints(),
                                };
                                if let Ok(json) = serde_json::to_string(&ka) {
                                    let res = tokio::select! {
                                        _ = self.wait_gen_inactive(my_gen) => break,
                                        r = ws_write.send(Message::Text(json.into())) => r,
                                    };
                                    if res.is_err() { break; }
                                }
                            }
                            maybe_out = out_queue.recv() => {
                                match maybe_out {
                                    Some(frame) => {
                                        if let Ok(json) = serde_json::to_string(&frame) {
                                            let res = tokio::select! {
                                                _ = self.wait_gen_inactive(my_gen) => break,
                                                r = ws_write.send(Message::Text(json.into())) => r,
                                            };
                                            if res.is_err() { break; }
                                        }
                                    }
                                    None => break,
                                }
                            }
                            maybe_in = ws_read.next() => {
                                match maybe_in {
                                    Some(Ok(Message::Text(text))) => {
                                        match serde_json::from_str::<DerpServerFrame>(&text) {
                                            Ok(frame) => { self.handle_derp_server_frame(my_gen, frame, &out_queue); }
                                            Err(err) => { debug!("Failed to parse DerpServerFrame: {}", err); }
                                        }
                                    }
                                    Some(Ok(Message::Ping(data))) => {
                                        let _ = tokio::select! {
                                            _ = self.wait_gen_inactive(my_gen) => break,
                                            r = ws_write.send(Message::Pong(data)) => r,
                                        };
                                    }
                                    Some(Ok(Message::Close(_))) | None => break,
                                    Some(Err(err)) => { debug!("Tailnet DERP WebSocket read error: {}", err); break; }
                                    _ => {}
                                }
                            }
                        }
                    }

                    out_queue.close();
                    self.clear_derp_state_for_gen(my_gen);
                }
                Err(WsConnectError::Unauthorized) => {
                    warn!("Tailnet DERP handshake rejected (401 Unauthorized); stopping loop");
                    self.clear_derp_state_for_gen(my_gen);
                    break;
                }
                Err(err) => {
                    debug!(
                        "Tailnet DERP WebSocket connect error for {}: {}",
                        redacted_url, err
                    );
                    self.clear_derp_state_for_gen(my_gen);
                }
            }

            if !self.is_gen_active(my_gen) {
                break;
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {}
                _ = self.wait_gen_inactive(my_gen) => break,
            }
            backoff_ms = next_derp_reconnect_backoff_ms(backoff_ms);
        }
    }

    fn handle_derp_server_frame(
        self: &Arc<Self>,
        my_gen: u64,
        frame: DerpServerFrame,
        out_tx: &Arc<DerpOutboundQueue>,
    ) {
        if !self.is_gen_active(my_gen) {
            return;
        }
        match frame {
            DerpServerFrame::Challenge { nonce_hex } => {
                let id = self.identity.read().clone();
                let device_id = self.device_id();
                let sig = id.sign_derp_hello(&device_id, &nonce_hex);
                let signed_hello = DerpClientFrame::Hello {
                    device_id,
                    node_public_key: id.node_public_key_hex,
                    disco_public_key: id.disco_public_key_hex,
                    endpoints: self.build_local_endpoints(),
                    signature_hex: Some(sig),
                    challenge_nonce_hex: Some(nonce_hex),
                    auth_token: None,
                };
                let _ = out_tx.send(signed_hello);
            }
            DerpServerFrame::Welcome { netmap, .. } => {
                self.apply_netmap_for_gen(my_gen, netmap);
            }
            DerpServerFrame::NetMapUpdate { netmap } => {
                self.apply_netmap_for_gen(my_gen, netmap);
            }
            DerpServerFrame::KeepAliveAck { client_time_ms, .. } => {
                let _gate = self.lifecycle_lock.lock();
                if self.is_gen_active(my_gen) {
                    let rtt = now_ms().saturating_sub(client_time_ms).max(1) as u32;
                    *self.derp_rtt_ms.lock() = Some(rtt);
                }
            }
            DerpServerFrame::RecvPacket {
                src_node_key: _,
                packet_b64,
            } => {
                if let Ok(bytes) = decode_base64(&packet_b64) {
                    self.handle_wire_packet(my_gen, &bytes, None);
                }
            }
            DerpServerFrame::ServerCommandDispatch { command } => {
                if command.requires_user_approval && !command.approved {
                    // Immediately push unapproved commands to desktop UI subscribers instead of
                    // dropping them and waiting for periodic HTTP list_computers polls.
                    let _ = self.server_command_push_tx.send(command);
                    return;
                }
                let engine = Arc::clone(self);
                let derp_sender = Arc::clone(out_tx);
                let handle = {
                    let _gate = self.lifecycle_lock.lock();
                    if !self.is_gen_active(my_gen) {
                        return;
                    }
                    self.runtime_cfg
                        .read()
                        .as_ref()
                        .map(|c| c.runtime_handle.clone())
                        .or_else(|| Handle::try_current().ok())
                };
                if let Some(rt) = handle {
                    rt.spawn(async move {
                        if !engine.is_gen_active(my_gen) { return; }
                        let maybe_res = tokio::select! {
                            _ = engine.wait_gen_inactive(my_gen) => return,
                            r = execute_approved_local_computer_command_once(&command) => r,
                        };
                        let Some(res) = maybe_res else {
                            return;
                        };
                        if !engine.is_gen_active(my_gen) { return; }
                        let frame = DerpClientFrame::CommandResult {
                            command_id: command.command_id.clone(),
                            result: res.clone(),
                        };
                        if derp_sender.send(frame).is_err() {
                            let cfg = {
                                let _gate = engine.lifecycle_lock.lock();
                                if !engine.is_gen_active(my_gen) { return; }
                                engine.runtime_cfg.read().clone()
                            };
                            if let Some(c) = cfg {
                                tokio::select! {
                                    _ = engine.wait_gen_inactive(my_gen) => {}
                                    _ = c.http_client.complete_computer_command(&c.token, &command.command_id, &res) => {}
                                }
                            }
                        }
                    });
                }
            }
            DerpServerFrame::Error { code, message } => {
                debug!("DERP server error ({}): {}", code, message);
            }
        }
    }

    async fn run_udp_recv_loop(self: Arc<Self>, my_gen: u64, sock: Arc<UdpSocket>) {
        let mut buf = vec![0u8; 65_535];
        let mut consecutive_errors: u32 = 0;
        while self.is_gen_active(my_gen) {
            tokio::select! {
                _ = self.wait_gen_inactive(my_gen) => break,
                recv_res = sock.recv_from(&mut buf) => {
                    match recv_res {
                        Ok((n, from_addr)) => {
                            consecutive_errors = 0;
                            if n == 0 { continue; }
                            let datagram = &buf[..n];
                            if datagram.len() >= 20 && datagram[4..8] == STUN_MAGIC_COOKIE_BYTES {
                                if let Some((tx_id, mapped)) = parse_stun_binding_response(datagram) {
                                    if let Some(tx) = self.pending_stun.lock().remove(&tx_id) {
                                        let _ = tx.send(mapped);
                                    }
                                    continue;
                                }
                            }
                            if self.force_derp_only.load(Ordering::Acquire) { continue; }
                            if datagram.len() >= 4 && &datagram[..4] == TSFR_MAGIC {
                                let assembled_opt = {
                                    let _gate = self.lifecycle_lock.lock();
                                    if !self.is_gen_active(my_gen) { break; }
                                    self.frag_assembler.lock().ingest(from_addr, datagram)
                                };
                                if let Some(assembled) = assembled_opt {
                                    self.handle_wire_packet(my_gen, &assembled, Some(from_addr));
                                }
                            } else {
                                if !self.is_gen_active(my_gen) { break; }
                                self.handle_wire_packet(my_gen, datagram, Some(from_addr));
                            }
                        }
                        Err(err) => {
                            consecutive_errors = consecutive_errors.saturating_add(1);
                            let delay = udp_recv_error_backoff(consecutive_errors);
                            debug!("Tailnet UDP recv_from error (consecutive={}): {}", consecutive_errors, err);
                            tokio::select! {
                                _ = tokio::time::sleep(delay) => {}
                                _ = self.wait_gen_inactive(my_gen) => break,
                            }
                        }
                    }
                }
            }
        }
    }

    fn handle_wire_packet(
        self: &Arc<Self>,
        my_gen: u64,
        bytes: &[u8],
        from_addr: Option<SocketAddr>,
    ) {
        if !self.is_gen_active(my_gen) || bytes.len() < 4 {
            return;
        }
        if (&bytes[..4] == TSD2_MAGIC || &bytes[..4] == TSDC_MAGIC)
            && bytes.len() >= TSDC_HEADER_LEN + 16
        {
            let mut src_disco_pub = [0u8; 32];
            src_disco_pub.copy_from_slice(&bytes[4..36]);
            let my_disco_pub = self.identity.read().disco_public_bytes;
            let opened = if &bytes[..4] == TSD2_MAGIC {
                let keys = self.get_or_derive_tsdc_v2_keys(&src_disco_pub);
                open_tsdc_v2_with_key(&keys.rx_key, &my_disco_pub, bytes)
            } else {
                let keys = self.get_or_derive_tsdc_v1_keys(&src_disco_pub);
                open_tsdc_v1_with_key(&keys.rx_key, bytes)
            };
            if let Ok((src_disco_pub_hex, disco)) = opened {
                self.handle_disco_payload(my_gen, &src_disco_pub_hex, disco, from_addr);
            }
            return;
        }
        if &bytes[..4] == TSW2_MAGIC && bytes.len() >= TSW2_HEADER_LEN + 16 {
            let mut src_pub = [0u8; 32];
            src_pub.copy_from_slice(&bytes[4..36]);
            let mut sid_bytes = [0u8; 8];
            sid_bytes.copy_from_slice(&bytes[36..44]);
            let session_id = u64::from_le_bytes(sid_bytes);
            let my_node_pub = self.identity.read().node_public_bytes;
            let session_rx = self.get_or_derive_tswg_session_rx_key(&src_pub, session_id);
            let decrypted = {
                let _gate = self.lifecycle_lock.lock();
                if !self.is_gen_active(my_gen) {
                    return;
                }
                let mut states = self.replay_states_v2.lock();
                open_tswg_v2_with_session_key(&session_rx, &my_node_pub, bytes, &mut states)
            };
            if let Ok((src_node_pub_hex, plaintext)) = decrypted {
                if let Ok(frame) = serde_json::from_slice::<PeerApiFrame>(&plaintext) {
                    self.handle_peer_api_frame(my_gen, &src_node_pub_hex, frame, from_addr);
                }
            }
            return;
        }
        if &bytes[..4] == TSWG_MAGIC && bytes.len() >= TSWG_HEADER_LEN + 16 {
            let mut src_pub = [0u8; 32];
            src_pub.copy_from_slice(&bytes[4..36]);
            let base = self.get_or_derive_tswg_base_keys(&src_pub);
            let decrypted = {
                let _gate = self.lifecycle_lock.lock();
                if !self.is_gen_active(my_gen) {
                    return;
                }
                let mut windows = self.replay_windows.lock();
                open_tswg_v1_with_key(&base.rx_key, bytes, &mut windows)
            };
            if let Ok((src_node_pub_hex, plaintext)) = decrypted {
                if let Ok(frame) = serde_json::from_slice::<PeerApiFrame>(&plaintext) {
                    self.handle_peer_api_frame(my_gen, &src_node_pub_hex, frame, from_addr);
                }
            }
        }
    }

    fn seal_disco_cached(
        &self,
        peer_disco_pub: &[u8; 32],
        payload: &DiscoPayload,
    ) -> Result<Vec<u8>, String> {
        let my_disco_pub = self.identity.read().disco_public_bytes;
        let keys = self.get_or_derive_tsdc_v2_keys(peer_disco_pub);
        seal_tsdc_v2_with_key(&keys.tx_key, &my_disco_pub, peer_disco_pub, payload)
    }

    fn handle_disco_payload(
        self: &Arc<Self>,
        my_gen: u64,
        src_disco_pub_hex: &str,
        disco: DiscoPayload,
        from_addr: Option<SocketAddr>,
    ) {
        if !self.is_gen_active(my_gen) {
            return;
        }
        let peer_opt = self.find_peer_by_disco_key(src_disco_pub_hex);
        let Some(peer) = peer_opt else {
            return;
        };

        match disco {
            DiscoPayload::Ping {
                tx_id,
                sent_at_ms,
                src_node_key: _,
            } => {
                if self.force_derp_only.load(Ordering::Acquire) {
                    return;
                }
                let Some(addr) = from_addr else {
                    return;
                };
                let my_node_pub_hex = self.identity.read().node_public_key_hex.clone();
                let Ok(peer_disco_pub) = decode_hex_32(&peer.disco_public_key) else {
                    return;
                };
                let pong = DiscoPayload::Pong {
                    tx_id,
                    sent_at_ms,
                    observed_addr: addr.to_string(),
                    src_node_key: my_node_pub_hex,
                };
                if let Ok(pkt) = self.seal_disco_cached(&peer_disco_pub, &pong) {
                    self.spawn_udp_send(my_gen, addr, pkt);
                }
            }
            DiscoPayload::Pong {
                tx_id,
                sent_at_ms,
                observed_addr: _,
                src_node_key: _,
            } => {
                if self.force_derp_only.load(Ordering::Acquire) {
                    return;
                }
                let Some(addr) = from_addr else {
                    return;
                };
                let _gate = self.lifecycle_lock.lock();
                if !self.is_gen_active(my_gen) {
                    return;
                }
                let rtt_ms = {
                    let mut pings = self.disco_pings.lock();
                    pings.retain(|_, (ts, _)| ts.elapsed() < Duration::from_secs(10));
                    if let Some((sent_inst, expected_node_key)) = pings.remove(&tx_id) {
                        if expected_node_key == peer.node_public_key {
                            sent_inst.elapsed().as_millis().max(1) as u32
                        } else {
                            now_ms().saturating_sub(sent_at_ms).max(1) as u32
                        }
                    } else {
                        now_ms().saturating_sub(sent_at_ms).max(1) as u32
                    }
                };

                let mut states = self.peer_states.write();
                let entry = states
                    .entry(peer.node_public_key.clone())
                    .or_insert_with(|| PeerLinkState {
                        node_id: peer.node_id.clone(),
                        device_id: peer.device_id.clone(),
                        tailnet_ip: peer.tailnet_ip.clone(),
                        lan_ip: peer.lan_ip.clone(),
                        relay_mode: TailnetRelayMode::DirectUdp,
                        active_endpoint: None,
                        active_socket_addr: None,
                        rtt_ms: None,
                        last_direct_pong_ms: None,
                        online: true,
                    });
                entry.relay_mode = TailnetRelayMode::DirectUdp;
                entry.active_endpoint = Some(addr.to_string());
                entry.active_socket_addr = Some(addr);
                entry.rtt_ms = Some(rtt_ms);
                entry.last_direct_pong_ms = Some(now_ms());
                entry.online = true;

                let mut ep_fp: Vec<String> =
                    peer.endpoints.iter().map(|e| e.addr.clone()).collect();
                ep_fp.sort();
                ep_fp.dedup();
                self.peer_disco_backoff.lock().insert(
                    peer.node_public_key.clone(),
                    PeerDiscoBackoff {
                        consecutive_misses: 0,
                        next_probe_at: Instant::now() + DISCO_PROBE_ESTABLISHED_INTERVAL,
                        endpoints_fingerprint: ep_fp,
                    },
                );
            }
            DiscoPayload::CallMeMaybe {
                src_node_key: _,
                my_endpoints,
            } => {
                if self.force_derp_only.load(Ordering::Acquire) {
                    return;
                }
                self.note_remote_activity();
                self.probe_peer_udp_endpoints(my_gen, &peer, &my_endpoints);
            }
        }
    }

    fn find_peer_by_disco_key(&self, disco_pub_hex: &str) -> Option<TailnetPeerDescriptor> {
        self.netmap.read().as_ref().and_then(|nm| {
            nm.peers
                .iter()
                .find(|p| p.disco_public_key == disco_pub_hex)
                .cloned()
        })
    }

    fn find_peer_by_node_key(&self, node_pub_hex: &str) -> Option<TailnetPeerDescriptor> {
        self.netmap.read().as_ref().and_then(|nm| {
            nm.peers
                .iter()
                .find(|p| p.node_public_key == node_pub_hex)
                .cloned()
        })
    }

    fn find_peer_by_node_id(&self, node_id: &str) -> Option<TailnetPeerDescriptor> {
        let my_node_pub = self.identity.read().node_public_key_hex.clone();
        let my_device_id = self.device_id();
        self.netmap.read().as_ref().and_then(|nm| {
            nm.peers
                .iter()
                .find(|p| {
                    p.node_id == node_id
                        && !p.node_public_key.is_empty()
                        && p.node_public_key != my_node_pub
                        && p.device_id != my_device_id
                })
                .cloned()
        })
    }

    fn next_disco_wait_duration(&self) -> Option<Duration> {
        if !self.is_disco_active() {
            return None;
        }
        let my_node_pub = self.identity.read().node_public_key_hex.clone();
        let my_device_id = self.device_id();
        let online_peer_keys: Vec<String> = self
            .netmap
            .read()
            .as_ref()
            .map(|nm| {
                nm.peers
                    .iter()
                    .filter(|p| {
                        p.online
                            && !p.node_public_key.is_empty()
                            && !p.disco_public_key.is_empty()
                            && p.node_public_key != my_node_pub
                            && p.device_id != my_device_id
                    })
                    .map(|p| p.node_public_key.clone())
                    .collect()
            })
            .unwrap_or_default();

        if online_peer_keys.is_empty() {
            return None;
        }

        let now = Instant::now();
        let now_epoch_ms = now_ms();
        let states = self.peer_states.read();
        let backoff_map = self.peer_disco_backoff.lock();
        let mut min_wait: Option<Duration> = None;

        for pk in &online_peer_keys {
            let is_direct_fresh = states.get(pk).is_some_and(|st| {
                st.relay_mode == TailnetRelayMode::DirectUdp
                    && st.active_socket_addr.is_some()
                    && st
                        .last_direct_pong_ms
                        .is_some_and(|ts| now_epoch_ms.saturating_sub(ts) <= DIRECT_UDP_FRESH_MS)
            });

            let wait_for_peer = match backoff_map.get(pk) {
                Some(entry) => {
                    if !is_direct_fresh && entry.consecutive_misses >= DISCO_MAX_CONSECUTIVE_MISSES {
                        // Exhausted 6 consecutive misses: stop probing this peer until its
                        // endpoints/netmap/LAN IP change or a new remote session starts.
                        continue;
                    }
                    entry.next_probe_at.saturating_duration_since(now)
                }
                None => {
                    if is_direct_fresh {
                        DISCO_PROBE_ESTABLISHED_INTERVAL
                    } else {
                        Duration::from_millis(250)
                    }
                }
            };

            min_wait = Some(match min_wait {
                Some(cur) => cur.min(wait_for_peer),
                None => wait_for_peer,
            });
        }

        min_wait.map(|d| d.max(Duration::from_millis(250)))
    }

    async fn run_disco_loop(self: Arc<Self>, my_gen: u64) {
        while self.is_gen_active(my_gen) {
            let wait_dur = self.next_disco_wait_duration();
            tokio::select! {
                _ = async {
                    if let Some(d) = wait_dur {
                        tokio::time::sleep(d).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {}
                _ = self.disco_notify.notified() => {}
                _ = self.wait_gen_inactive(my_gen) => break,
            }
            if !self.is_gen_active(my_gen) {
                break;
            }
            if !self.is_disco_active() {
                continue;
            }
            self.send_disco_probes_to_online_peers(my_gen);
        }
    }

    fn send_disco_probes_to_online_peers(self: &Arc<Self>, my_gen: u64) {
        if !self.is_gen_active(my_gen) || !self.is_disco_active() {
            return;
        }
        let peers: Vec<TailnetPeerDescriptor> = {
            let my_node_pub = self.identity.read().node_public_key_hex.clone();
            let my_device_id = self.device_id();
            self.netmap
                .read()
                .as_ref()
                .map(|nm| {
                    nm.peers
                        .iter()
                        .filter(|p| {
                            p.online
                                && !p.node_public_key.is_empty()
                                && !p.disco_public_key.is_empty()
                                && p.node_public_key != my_node_pub
                                && p.device_id != my_device_id
                        })
                        .cloned()
                        .collect()
                })
                .unwrap_or_default()
        };

        if peers.is_empty() {
            return;
        }

        let now = Instant::now();
        let now_epoch_ms = now_ms();
        let due_peers: Vec<TailnetPeerDescriptor> = {
            let states = self.peer_states.read();
            let mut backoff_map = self.peer_disco_backoff.lock();
            let mut due = Vec::new();
            for peer in peers {
                let is_direct_fresh = states.get(&peer.node_public_key).is_some_and(|st| {
                    st.relay_mode == TailnetRelayMode::DirectUdp
                        && st.active_socket_addr.is_some()
                        && st
                            .last_direct_pong_ms
                            .is_some_and(|ts| now_epoch_ms.saturating_sub(ts) <= DIRECT_UDP_FRESH_MS)
                });
                let mut ep_fp: Vec<String> =
                    peer.endpoints.iter().map(|e| e.addr.clone()).collect();
                ep_fp.sort();
                ep_fp.dedup();

                let entry = backoff_map
                    .entry(peer.node_public_key.clone())
                    .or_insert_with(|| PeerDiscoBackoff {
                        consecutive_misses: 0,
                        next_probe_at: now,
                        endpoints_fingerprint: ep_fp.clone(),
                    });
                entry.endpoints_fingerprint = ep_fp;

                if !is_direct_fresh && entry.consecutive_misses >= DISCO_MAX_CONSECUTIVE_MISSES {
                    continue;
                }
                if now < entry.next_probe_at {
                    continue;
                }

                if is_direct_fresh {
                    entry.consecutive_misses = 0;
                    entry.next_probe_at = now + DISCO_PROBE_ESTABLISHED_INTERVAL;
                } else {
                    entry.consecutive_misses = entry.consecutive_misses.saturating_add(1);
                    if let Some(delay) = disco_miss_backoff_delay(entry.consecutive_misses) {
                        entry.next_probe_at = now + delay;
                    } else {
                        entry.next_probe_at = now + Duration::from_secs(3_600);
                    }
                }
                due.push(peer);
            }
            due
        };

        if due_peers.is_empty() {
            return;
        }

        let my_endpoints = self.build_local_endpoints();
        let my_node_pub_hex = self.identity.read().node_public_key_hex.clone();
        for peer in due_peers {
            if !self.is_gen_active(my_gen) {
                return;
            }
            let Ok(peer_disco_pub) = decode_hex_32(&peer.disco_public_key) else {
                continue;
            };
            // 1. Send CallMeMaybe over DERP so peer probes back.
            if !my_endpoints.is_empty() {
                let cmm = DiscoPayload::CallMeMaybe {
                    src_node_key: my_node_pub_hex.clone(),
                    my_endpoints: my_endpoints.clone(),
                };
                if let Ok(pkt) = self.seal_disco_cached(&peer_disco_pub, &cmm) {
                    let _ = self.send_derp_packet_for_gen(my_gen, &peer.node_public_key, &pkt);
                }
            }

            // 2. Send UDP Ping probes to all peer endpoints.
            self.probe_peer_udp_endpoints(my_gen, &peer, &[]);
        }
    }

    fn probe_peer_udp_endpoints(
        self: &Arc<Self>,
        my_gen: u64,
        peer: &TailnetPeerDescriptor,
        extra_endpoints: &[TailnetEndpoint],
    ) {
        if self.force_derp_only.load(Ordering::Acquire) || !self.is_gen_active(my_gen) {
            return;
        }
        let Ok(peer_disco_pub) = decode_hex_32(&peer.disco_public_key) else {
            return;
        };
        let my_node_pub_hex = self.identity.read().node_public_key_hex.clone();

        let (sock, rt, probes) = {
            let _gate = self.lifecycle_lock.lock();
            if !self.is_gen_active(my_gen) || self.force_derp_only.load(Ordering::Acquire) {
                return;
            }
            let Some(sock) = self.udp_socket.read().clone() else {
                return;
            };
            let handle = self
                .runtime_cfg
                .read()
                .as_ref()
                .map(|c| c.runtime_handle.clone())
                .or_else(|| Handle::try_current().ok());
            let Some(rt) = handle else {
                return;
            };

            let mut addrs: Vec<SocketAddr> = Vec::new();
            let mut seen = HashSet::new();
            for ep in extra_endpoints.iter().chain(peer.endpoints.iter()) {
                if let Ok(addr) = ep.addr.trim().parse::<SocketAddr>() {
                    if addr.is_ipv4() && addr.port() > 0 && seen.insert(addr) {
                        addrs.push(addr);
                    }
                }
            }
            if let Some(active) = self
                .peer_states
                .read()
                .get(&peer.node_public_key)
                .and_then(|st| st.active_socket_addr)
            {
                if active.is_ipv4() && seen.insert(active) {
                    addrs.push(active);
                }
            }
            if addrs.is_empty() {
                return;
            }

            let mut probes = Vec::with_capacity(addrs.len());
            {
                let mut pings = self.disco_pings.lock();
                pings.retain(|_, (ts, _)| ts.elapsed() < Duration::from_secs(10));
                for addr in addrs {
                    let tx_id = Uuid::new_v4().to_string();
                    let ping = DiscoPayload::Ping {
                        tx_id: tx_id.clone(),
                        sent_at_ms: now_ms(),
                        src_node_key: my_node_pub_hex.clone(),
                    };
                    if let Ok(pkt) = self.seal_disco_cached(&peer_disco_pub, &ping) {
                        pings.insert(tx_id, (Instant::now(), peer.node_public_key.clone()));
                        probes.push((addr, pkt));
                    }
                }
            }
            (sock, rt, probes)
        };

        if !probes.is_empty() {
            let engine = Arc::clone(self);
            rt.spawn(async move {
                for (addr, pkt) in probes {
                    if !engine.is_gen_active(my_gen) {
                        return;
                    }
                    let _ = sock.send_to(&pkt, addr).await;
                }
            });
        }
    }

    fn spawn_udp_send(self: &Arc<Self>, my_gen: u64, addr: SocketAddr, packet: Vec<u8>) {
        let (sock, rt) = {
            let _gate = self.lifecycle_lock.lock();
            if !self.is_gen_active(my_gen) {
                return;
            }
            let Some(sock) = self.udp_socket.read().clone() else {
                return;
            };
            let handle = self
                .runtime_cfg
                .read()
                .as_ref()
                .map(|c| c.runtime_handle.clone())
                .or_else(|| Handle::try_current().ok());
            let Some(rt) = handle else {
                return;
            };
            (sock, rt)
        };
        let msg_id = self.frag_msg_seq.fetch_add(1, Ordering::Relaxed);
        let engine = Arc::clone(self);
        rt.spawn(async move {
            if !engine.is_gen_active(my_gen) {
                return;
            }
            let _ = send_udp_datagrams(&sock, addr, msg_id, &packet).await;
        });
    }

    fn send_derp_packet_for_gen(
        &self,
        my_gen: u64,
        dst_node_key: &str,
        packet: &[u8],
    ) -> Result<(), String> {
        let tx = {
            let _gate = self.lifecycle_lock.lock();
            if !self.is_gen_active(my_gen) {
                return Err("Tailnet generation is no longer active".to_string());
            }
            self.derp_tx
                .read()
                .clone()
                .ok_or_else(|| "DERP relay is not connected".to_string())?
        };
        let frame = DerpClientFrame::SendPacket {
            dst_node_key: dst_node_key.to_string(),
            packet_b64: encode_base64(packet),
        };
        tx.send(frame)
    }

    fn seal_peer_api_frame(
        &self,
        peer_node_pub_hex: &str,
        frame: &PeerApiFrame,
    ) -> Result<Vec<u8>, String> {
        let peer_pub = decode_hex_32(peer_node_pub_hex)?;
        let plaintext = serde_json::to_vec(frame)
            .map_err(|e| format!("Failed to serialize PeerApiFrame: {e}"))?;
        let my_pub = self.identity.read().node_public_bytes;
        let (session_id, seq) = self.next_tsw2_session_and_seq()?;
        let session_tx_key = self.get_or_derive_tswg_session_tx_key(&peer_pub, session_id);
        seal_tswg_v2_with_session_key(
            &session_tx_key,
            &my_pub,
            &peer_pub,
            session_id,
            seq,
            &plaintext,
        )
    }

    fn handle_peer_api_frame(
        self: &Arc<Self>,
        my_gen: u64,
        src_node_pub_hex: &str,
        frame: PeerApiFrame,
        from_addr: Option<SocketAddr>,
    ) {
        if !self.is_gen_active(my_gen) {
            return;
        }
        match frame {
            PeerApiFrame::ExecResponse { ref request_id, .. }
            | PeerApiFrame::ApprovalPending { ref request_id, .. } => {
                let sender = {
                    let _gate = self.lifecycle_lock.lock();
                    if !self.is_gen_active(my_gen) {
                        return;
                    }
                    self.inflight_rpc.lock().get(request_id).cloned()
                };
                if let Some(tx) = sender {
                    let _ = tx.send(frame);
                }
            }
            PeerApiFrame::ExecRequest {
                request_id,
                caller_device_id,
                caller_node_key,
                caller_label,
                operation,
            } => {
                // Verify claimed caller_node_key matches authenticated TSWG sender key.
                if caller_node_key != src_node_pub_hex {
                    return;
                }
                self.note_remote_activity();
                let handle = {
                    let _gate = self.lifecycle_lock.lock();
                    if !self.is_gen_active(my_gen) {
                        return;
                    }
                    {
                        let mut recent = self.recent_exec_requests.lock();
                        recent.retain(|_, ts| ts.elapsed() < Duration::from_secs(60));
                        if recent.contains_key(&request_id) {
                            return;
                        }
                        recent.insert(request_id.clone(), Instant::now());
                    }
                    self.runtime_cfg
                        .read()
                        .as_ref()
                        .map(|c| c.runtime_handle.clone())
                        .or_else(|| Handle::try_current().ok())
                };

                let engine = Arc::clone(self);
                if let Some(rt) = handle {
                    rt.spawn(async move {
                        engine
                            .process_incoming_exec_request(
                                my_gen,
                                request_id,
                                caller_device_id,
                                caller_node_key,
                                caller_label,
                                operation,
                                from_addr,
                            )
                            .await;
                    });
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn process_incoming_exec_request(
        self: Arc<Self>,
        my_gen: u64,
        request_id: String,
        caller_device_id: String,
        caller_node_key: String,
        caller_label: String,
        operation: RemoteComputerOp,
        from_addr: Option<SocketAddr>,
    ) {
        if !self.is_gen_active(my_gen) {
            return;
        }

        // Refresh netmap once if caller is missing/offline or self_peer missing.
        let mut caller_opt = self.find_peer_by_node_key(&caller_node_key);
        let mut self_peer_opt = self
            .netmap
            .read()
            .as_ref()
            .and_then(|nm| nm.self_peer.clone());

        let mut refreshed_netmap = false;
        if caller_opt.as_ref().map_or(true, |p| !p.online) || self_peer_opt.is_none() {
            let cfg = {
                let _gate = self.lifecycle_lock.lock();
                if !self.is_gen_active(my_gen) {
                    return;
                }
                self.runtime_cfg.read().clone()
            };
            if let Some(c) = cfg {
                let map_res = tokio::select! {
                    _ = self.wait_gen_inactive(my_gen) => return,
                    res = c.http_client.get_tailnet_netmap(&c.token) => res,
                };
                if let Ok(fresh_map) = map_res {
                    if !self.apply_netmap_for_gen(my_gen, fresh_map) {
                        return;
                    }
                    refreshed_netmap = true;
                    caller_opt = self.find_peer_by_node_key(&caller_node_key);
                    self_peer_opt = self
                        .netmap
                        .read()
                        .as_ref()
                        .and_then(|nm| nm.self_peer.clone());
                }
            }
        }

        let Some(caller_peer) = caller_opt else {
            return;
        };
        if caller_peer.device_id != caller_device_id {
            return;
        }

        let Some(mut self_peer) = self_peer_opt else {
            return;
        };

        let target_node_id = self_peer.node_id.clone();
        let target_device_id = self.device_id();

        if !caller_peer.online {
            let reply = PeerApiFrame::ExecResponse {
                request_id,
                result: RemoteComputerCommandResult {
                    command_id: format!("p2p:{}", Uuid::new_v4()),
                    node_id: target_node_id,
                    ok: false,
                    exit_code: 403,
                    stdout: String::new(),
                    stderr: "Caller peer is marked offline in netmap".to_string(),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by: target_device_id,
                    duration_ms: 0,
                },
            };
            self.send_peer_reply(my_gen, &caller_node_key, &reply, from_addr)
                .await;
            return;
        }

        let allow_empty_account_devices = self
            .allow_empty_authorized_account_devices
            .load(Ordering::Acquire);
        let mut auth_eval = evaluate_local_p2p_authorization(
            &self_peer,
            &caller_device_id,
            &operation,
            allow_empty_account_devices,
        );
        if !refreshed_netmap && !matches!(auth_eval, Ok(false)) {
            let cfg = {
                let _gate = self.lifecycle_lock.lock();
                if !self.is_gen_active(my_gen) {
                    return;
                }
                self.runtime_cfg.read().clone()
            };
            if let Some(c) = cfg {
                let map_res = tokio::select! {
                    _ = self.wait_gen_inactive(my_gen) => return,
                    res = c.http_client.get_tailnet_netmap(&c.token) => res,
                };
                if let Ok(fresh_map) = map_res {
                    if !self.apply_netmap_for_gen(my_gen, fresh_map) {
                        return;
                    }
                    if let Some(sp) = self
                        .netmap
                        .read()
                        .as_ref()
                        .and_then(|nm| nm.self_peer.clone())
                    {
                        self_peer = sp;
                        auth_eval = evaluate_local_p2p_authorization(
                            &self_peer,
                            &caller_device_id,
                            &operation,
                            allow_empty_account_devices,
                        );
                    }
                }
            }
        }

        let requires_approval = match auth_eval {
            Ok(req_app) => req_app,
            Err(reason) => {
                let reply = PeerApiFrame::ExecResponse {
                    request_id,
                    result: RemoteComputerCommandResult {
                        command_id: format!("p2p:{}", Uuid::new_v4()),
                        node_id: target_node_id,
                        ok: false,
                        exit_code: 403,
                        stdout: String::new(),
                        stderr: reason,
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by: target_device_id,
                        duration_ms: 0,
                    },
                };
                self.send_peer_reply(my_gen, &caller_node_key, &reply, from_addr)
                    .await;
                return;
            }
        };

        let remote_engine = crate::net::api_computers::shared_remote_engine();
        remote_engine.poll_kill_switch_events();
        if !remote_engine.is_remote_control_enabled() || remote_engine.is_kill_switch_engaged() {
            let reply = PeerApiFrame::ExecResponse {
                request_id,
                result: RemoteComputerCommandResult {
                    command_id: format!("p2p:{}", Uuid::new_v4()),
                    node_id: target_node_id,
                    ok: false,
                    exit_code: 499,
                    stdout: String::new(),
                    stderr: if !remote_engine.is_remote_control_enabled() {
                        "preempted: remote control is disabled on this computer".to_string()
                    } else {
                        format!(
                            "preempted: remote control halted by local user kill switch (override_epoch={})",
                            remote_engine.hub.override_epoch()
                        )
                    },
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by: target_device_id,
                    duration_ms: 0,
                },
            };
            self.send_peer_reply(my_gen, &caller_node_key, &reply, from_addr)
                .await;
            return;
        }

        let command_id = format!("p2p:{}", Uuid::new_v4());
        if requires_approval {
            let (decision_tx, decision_rx) = oneshot::channel();
            let dto = PendingComputerCommandDto {
                command_id: command_id.clone(),
                node_id: target_node_id.clone(),
                target_device_id: target_device_id.clone(),
                caller_device_id: Some(caller_device_id),
                caller_bot_id: None,
                caller_label: if caller_label.trim().is_empty() {
                    caller_peer.display_name.clone()
                } else {
                    caller_label
                },
                requires_user_approval: true,
                approved: false,
                operation: operation.clone(),
                created_at_ms: now_ms(),
            };
            let dto_push = dto.clone();
            {
                let _gate = self.lifecycle_lock.lock();
                if !self.is_gen_active(my_gen) {
                    return;
                }
                self.pending_approvals.lock().insert(
                    command_id.clone(),
                    LocalPendingApproval { dto, decision_tx },
                );
            }
            let _ = self.server_command_push_tx.send(dto_push);

            // Inform the caller immediately so it suppresses the 1.5s DERP retry and awaits user approval.
            let pending_notice = PeerApiFrame::ApprovalPending {
                request_id: request_id.clone(),
                command_id: command_id.clone(),
                message: "Waiting for user approval on local device".to_string(),
            };
            self.send_peer_reply(my_gen, &caller_node_key, &pending_notice, from_addr)
                .await;

            let approved_res = tokio::select! {
                _ = self.wait_gen_inactive(my_gen) => Err(()),
                res = tokio::time::timeout(LOCAL_APPROVAL_TIMEOUT, decision_rx) => {
                    match res { Ok(Ok(val)) => Ok(val), _ => Err(()), }
                }
            };

            self.pending_approvals.lock().remove(&command_id);

            if !self.is_gen_active(my_gen) {
                return;
            }

            match approved_res {
                Ok(true) => {}
                Ok(false) => {
                    let reply = PeerApiFrame::ExecResponse {
                        request_id,
                        result: RemoteComputerCommandResult {
                            command_id,
                            node_id: target_node_id,
                            ok: false,
                            exit_code: 403,
                            stdout: String::new(),
                            stderr: "Denied by device user".to_string(),
                            entries: Vec::new(),
                            frame_data_url: None,
                            executed_by: target_device_id,
                            duration_ms: 0,
                        },
                    };
                    self.send_peer_reply(my_gen, &caller_node_key, &reply, from_addr)
                        .await;
                    return;
                }
                Err(()) => {
                    let reply = PeerApiFrame::ExecResponse {
                        request_id,
                        result: RemoteComputerCommandResult {
                            command_id,
                            node_id: target_node_id,
                            ok: false,
                            exit_code: 124,
                            stdout: String::new(),
                            stderr: "Timed out waiting for local device user approval".to_string(),
                            entries: Vec::new(),
                            frame_data_url: None,
                            executed_by: target_device_id,
                            duration_ms: LOCAL_APPROVAL_TIMEOUT.as_millis() as u64,
                        },
                    };
                    self.send_peer_reply(my_gen, &caller_node_key, &reply, from_addr)
                        .await;
                    return;
                }
            }
        }

        if !self.is_gen_active(my_gen) {
            return;
        }
        let exec_res = tokio::select! {
            _ = self.wait_gen_inactive(my_gen) => return,
            r = execute_local_computer_op(&target_node_id, &command_id, &operation) => r,
        };
        if !self.is_gen_active(my_gen) {
            return;
        }
        let reply = PeerApiFrame::ExecResponse {
            request_id,
            result: exec_res,
        };
        self.send_peer_reply(my_gen, &caller_node_key, &reply, from_addr)
            .await;
    }

    async fn send_peer_reply(
        &self,
        my_gen: u64,
        dst_node_key: &str,
        frame: &PeerApiFrame,
        preferred_udp: Option<SocketAddr>,
    ) {
        if !self.is_gen_active(my_gen) {
            return;
        }
        let Ok(tswg_bytes) = self.seal_peer_api_frame(dst_node_key, frame) else {
            return;
        };

        let force_derp = self.force_derp_only.load(Ordering::Acquire);
        if !force_derp {
            let udp_target = preferred_udp.or_else(|| {
                self.peer_states.read().get(dst_node_key).and_then(|st| {
                    if st.relay_mode == TailnetRelayMode::DirectUdp {
                        st.active_socket_addr
                    } else {
                        None
                    }
                })
            });
            if let Some(addr) = udp_target {
                let sock_opt = {
                    let _gate = self.lifecycle_lock.lock();
                    if !self.is_gen_active(my_gen) {
                        return;
                    }
                    self.udp_socket.read().clone()
                };
                if let Some(sock) = sock_opt {
                    let msg_id = self.frag_msg_seq.fetch_add(1, Ordering::Relaxed);
                    if send_udp_datagrams(&sock, addr, msg_id, &tswg_bytes)
                        .await
                        .is_ok()
                    {
                        return;
                    }
                }
            }
        }

        let _ = self.send_derp_packet_for_gen(my_gen, dst_node_key, &tswg_bytes);
    }

    /// Executes an operation over E2E-encrypted Tailnet Direct UDP (with automatic 1.5s DERP fallback)
    /// when `req.caller_bot_id.is_none()` and `req.node_id` matches an online peer in the netmap.
    ///
    /// Returns `None` if P2P does not apply or transport failed before reaching the peer
    /// (allowing `TelegramClient` to fall back cleanly to HTTP `/api/v1/computers/exec`).
    pub async fn execute_peer_op(
        &self,
        req: &RemoteComputerCommandRequest,
    ) -> Option<RemoteComputerCommandResult> {
        let start_gen = {
            let _gate = self.lifecycle_lock.lock();
            let g = self.run_generation.load(Ordering::Acquire);
            if req.caller_bot_id.is_some() || !self.is_gen_active(g) {
                return None;
            }
            g
        };
        let target_id = req.node_id.trim();
        if target_id.is_empty()
            || target_id.starts_with("cloud:")
            || target_id.starts_with("sandbox:")
        {
            return None;
        }

        let mut peer_opt = self.find_peer_by_node_id(target_id);
        if peer_opt.as_ref().map_or(true, |p| !p.online) {
            let cfg = {
                let _gate = self.lifecycle_lock.lock();
                if !self.is_gen_active(start_gen) {
                    return None;
                }
                self.runtime_cfg.read().clone()
            };
            if let Some(c) = cfg {
                let netmap_res = tokio::select! {
                    _ = self.wait_gen_inactive(start_gen) => return None,
                    res = c.http_client.get_tailnet_netmap(&c.token) => res,
                };
                if let Ok(fresh_map) = netmap_res {
                    if !self.apply_netmap_for_gen(start_gen, fresh_map) {
                        return None;
                    }
                    peer_opt = self.find_peer_by_node_id(target_id);
                }
            }
        }

        let peer = peer_opt?;
        if !peer.online || peer.node_public_key.is_empty() {
            return None;
        }
        self.note_remote_activity();

        let id = self.identity.read().clone();
        let request_id = format!("p2preq-{}", Uuid::new_v4());
        let caller_device_id = req
            .caller_device_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| self.device_id());

        let rpc = PeerApiFrame::ExecRequest {
            request_id: request_id.clone(),
            caller_device_id,
            caller_node_key: id.node_public_key_hex.clone(),
            caller_label: req.caller_label.clone(),
            operation: req.operation.clone(),
        };

        let tswg_bytes = self.seal_peer_api_frame(&peer.node_public_key, &rpc).ok()?;

        let (tx, mut rx) = mpsc::unbounded_channel::<PeerApiFrame>();
        {
            let _gate = self.lifecycle_lock.lock();
            if !self.is_gen_active(start_gen) {
                return None;
            }
            self.inflight_rpc.lock().insert(request_id.clone(), tx);
        }

        struct InflightCleanup<'a> {
            map: &'a Mutex<HashMap<String, mpsc::UnboundedSender<PeerApiFrame>>>,
            key: String,
        }
        impl Drop for InflightCleanup<'_> {
            fn drop(&mut self) {
                self.map.lock().remove(&self.key);
            }
        }
        let _cleanup = InflightCleanup {
            map: &self.inflight_rpc,
            key: request_id.clone(),
        };

        let force_derp = self.force_derp_only.load(Ordering::Acquire);
        let direct_addr = if !force_derp {
            self.peer_states
                .read()
                .get(&peer.node_public_key)
                .and_then(|st| {
                    if st.relay_mode == TailnetRelayMode::DirectUdp {
                        st.active_socket_addr
                    } else {
                        None
                    }
                })
        } else {
            None
        };

        let mut peer_acknowledged = false;
        let mut sent_via_derp = false;

        if let Some(addr) = direct_addr {
            let sock_opt = {
                let _gate = self.lifecycle_lock.lock();
                if !self.is_gen_active(start_gen) {
                    return None;
                }
                self.udp_socket.read().clone()
            };
            if let Some(sock) = sock_opt {
                let msg_id = self.frag_msg_seq.fetch_add(1, Ordering::Relaxed);
                let udp_sent = send_udp_datagrams(&sock, addr, msg_id, &tswg_bytes)
                    .await
                    .is_ok();
                if !self.is_gen_active(start_gen) {
                    return None;
                }
                if udp_sent {
                    let udp_rx_res = tokio::select! {
                        _ = self.wait_gen_inactive(start_gen) => return None,
                        res = tokio::time::timeout(DIRECT_UDP_RPC_FALLBACK_TIMEOUT, rx.recv()) => res,
                    };
                    if !self.is_gen_active(start_gen) {
                        return None;
                    }
                    match udp_rx_res {
                        Ok(Some(PeerApiFrame::ExecResponse { result, .. })) => {
                            return Some(result);
                        }
                        Ok(Some(PeerApiFrame::ApprovalPending { .. })) => {
                            peer_acknowledged = true;
                        }
                        Ok(None) => {
                            return None;
                        }
                        Ok(Some(PeerApiFrame::ExecRequest { .. })) | Err(_) => {
                            // Direct UDP did not reply in 1.5s; fall back to DERP SendPacket.
                            if self
                                .send_derp_packet_for_gen(
                                    start_gen,
                                    &peer.node_public_key,
                                    &tswg_bytes,
                                )
                                .is_ok()
                            {
                                sent_via_derp = true;
                            } else {
                                return None;
                            }
                        }
                    }
                } else {
                    if self
                        .send_derp_packet_for_gen(start_gen, &peer.node_public_key, &tswg_bytes)
                        .is_ok()
                    {
                        sent_via_derp = true;
                    } else {
                        return None;
                    }
                }
            } else {
                if self
                    .send_derp_packet_for_gen(start_gen, &peer.node_public_key, &tswg_bytes)
                    .is_ok()
                {
                    sent_via_derp = true;
                } else {
                    return None;
                }
            }
        } else {
            if self
                .send_derp_packet_for_gen(start_gen, &peer.node_public_key, &tswg_bytes)
                .is_ok()
            {
                sent_via_derp = true;
            } else {
                return None;
            }
        }

        let _ = sent_via_derp;
        let deadline = tokio::time::Instant::now() + PEER_EXEC_WAIT_TIMEOUT;
        loop {
            if !self.is_gen_active(start_gen) {
                return None;
            }
            let now_inst = tokio::time::Instant::now();
            if now_inst >= deadline {
                break;
            }
            let remaining = deadline - now_inst;
            let rx_res = tokio::select! {
                _ = self.wait_gen_inactive(start_gen) => return None,
                res = tokio::time::timeout(remaining, rx.recv()) => res,
            };
            if !self.is_gen_active(start_gen) {
                return None;
            }
            match rx_res {
                Ok(Some(PeerApiFrame::ExecResponse { result, .. })) => {
                    return Some(result);
                }
                Ok(Some(PeerApiFrame::ApprovalPending { .. })) => {
                    peer_acknowledged = true;
                    continue;
                }
                Ok(None) => return None,
                Err(_) => break,
                Ok(Some(PeerApiFrame::ExecRequest { .. })) => continue,
            }
        }

        if !self.is_gen_active(start_gen) {
            return None;
        }

        if peer_acknowledged {
            return Some(RemoteComputerCommandResult {
                command_id: request_id,
                node_id: peer.node_id,
                ok: false,
                exit_code: 124,
                stdout: String::new(),
                stderr: "Timed out waiting for local device user approval".to_string(),
                entries: Vec::new(),
                frame_data_url: None,
                executed_by: peer.device_id,
                duration_ms: PEER_EXEC_WAIT_TIMEOUT.as_millis() as u64,
            });
        }

        None
    }
}

async fn send_udp_datagrams(
    sock: &UdpSocket,
    addr: SocketAddr,
    msg_id: u64,
    packet: &[u8],
) -> Result<(), String> {
    let chunks = fragment_udp_packet(msg_id, packet)?;
    let total = chunks.len();
    for (idx, chunk) in chunks.into_iter().enumerate() {
        sock.send_to(&chunk, addr)
            .await
            .map_err(|e| format!("UDP send_to failed: {e}"))?;
        if total > 16 && idx % 16 == 15 {
            tokio::task::yield_now().await;
        }
    }
    Ok(())
}

fn is_device_controller_authorized(
    entries: &[AuthorizedControllerEntry],
    caller_device_id: &str,
) -> bool {
    if entries.is_empty() {
        return false;
    }
    entries.iter().any(|entry| {
        entry.kind == AuthorizedControllerKind::Device
            && (entry.controller_id == "account_all_devices"
                || entry.controller_id == "*"
                || entry.controller_id == caller_device_id
                || entry.controller_id == format!("device:{caller_device_id}"))
    })
}

fn evaluate_local_p2p_authorization(
    self_peer: &TailnetPeerDescriptor,
    caller_device_id: &str,
    op: &RemoteComputerOp,
    allow_empty_account_devices: bool,
) -> Result<bool, String> {
    let is_same_device_owner = caller_device_id == self_peer.device_id;
    match self_peer.run_policy {
        ComputerRunPolicy::Disabled => {
            Err("Computer execution is disabled by node run policy".to_string())
        }
        ComputerRunPolicy::AskEveryTime => Ok(!is_same_device_owner),
        ComputerRunPolicy::AllowReadOnly => Ok(!is_same_device_owner && !op.is_read_only()),
        ComputerRunPolicy::AlwaysAllowAuthorized => {
            if is_same_device_owner
                || is_device_controller_authorized(
                    &self_peer.authorized_controllers,
                    caller_device_id,
                )
                || (allow_empty_account_devices && self_peer.authorized_controllers.is_empty())
            {
                Ok(false)
            } else {
                Err("Caller is not authorized on this computer node".to_string())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_peer_desc(
        device_id: &str,
        run_policy: ComputerRunPolicy,
        entries: Vec<AuthorizedControllerEntry>,
    ) -> TailnetPeerDescriptor {
        TailnetPeerDescriptor {
            node_id: format!("local:1:{device_id}"),
            device_id: device_id.to_string(),
            display_name: "Host".to_string(),
            tailnet_ip: "100.64.0.2".to_string(),
            lan_ip: "192.168.1.2".to_string(),
            os_name: "Linux".to_string(),
            resolution: "1920x1080".to_string(),
            machine_public_key: String::new(),
            node_public_key: String::new(),
            disco_public_key: String::new(),
            endpoints: Vec::new(),
            online: true,
            derp_connected: true,
            derp_region: "default".to_string(),
            relay_mode: TailnetRelayMode::DerpRelay,
            latency_ms: Some(12),
            run_policy,
            authorized_controllers: entries,
            last_seen_ms: now_ms(),
        }
    }

    #[test]
    fn tswg_v2_restart_replay_window_recovers_cleanly_and_blocks_old_session_replay() {
        let alice = TailnetIdentity::ephemeral();
        let bob = TailnetIdentity::ephemeral();
        let mut bob_states: HashMap<String, PeerReplayState> = HashMap::new();

        // Session 1: Alice sends seq 1..100.
        let session1 = 0x1111_2222_3333_4444u64;
        let mut old_pkt_10 = Vec::new();
        for seq in 1..=100u64 {
            let pkt = seal_tswg_v2_packet(
                &alice.node_key,
                &alice.node_public_bytes,
                &bob.node_public_bytes,
                session1,
                seq,
                format!("msg-{seq}").as_bytes(),
            )
            .expect("seal v2");
            if seq == 10 {
                old_pkt_10 = pkt.clone();
            }
            let (src, pt) = open_tswg_v2_packet(
                &bob.node_key,
                &bob.node_public_bytes,
                &pkt,
                &mut bob_states,
            )
            .expect("open v2");
            assert_eq!(src, alice.node_public_key_hex);
            assert_eq!(pt, format!("msg-{seq}").as_bytes());
        }

        // Duplicate seq within session 1 must be rejected.
        let dup = open_tswg_v2_packet(
            &bob.node_key,
            &bob.node_public_bytes,
            &old_pkt_10,
            &mut bob_states,
        );
        assert!(dup.is_err());

        // Alice restarts with a fresh session_id and seq=1 -> MUST succeed immediately (no deadlock!).
        let session2 = 0x9999_8888_7777_6666u64;
        let restart_pkt = seal_tswg_v2_packet(
            &alice.node_key,
            &alice.node_public_bytes,
            &bob.node_public_bytes,
            session2,
            1,
            b"after-restart",
        )
        .expect("seal restart");
        let (src, pt) = open_tswg_v2_packet(
            &bob.node_key,
            &bob.node_public_bytes,
            &restart_pkt,
            &mut bob_states,
        )
        .expect("restarted peer packet seq=1 must succeed");
        assert_eq!(src, alice.node_public_key_hex);
        assert_eq!(pt, b"after-restart");

        // Replaying an unseen packet from retired session1 (even seq=101) MUST be rejected!
        let retired_pkt = seal_tswg_v2_packet(
            &alice.node_key,
            &alice.node_public_bytes,
            &bob.node_public_bytes,
            session1,
            101,
            b"stale-session1",
        )
        .expect("seal stale");
        let retired_res = open_tswg_v2_packet(
            &bob.node_key,
            &bob.node_public_bytes,
            &retired_pkt,
            &mut bob_states,
        );
        assert!(
            retired_res.is_err(),
            "packets from retired session must be rejected"
        );
    }

    #[test]
    fn tswg_v2_and_tsdc_v2_reject_aad_tampering_and_unauthenticated_session_poisoning() {
        let alice = TailnetIdentity::ephemeral();
        let bob = TailnetIdentity::ephemeral();
        let mut bob_states: HashMap<String, PeerReplayState> = HashMap::new();

        let session1 = 42u64;
        let pkt = seal_tswg_v2_packet(
            &alice.node_key,
            &alice.node_public_bytes,
            &bob.node_public_bytes,
            session1,
            1,
            b"hello",
        )
        .expect("seal");
        assert!(open_tswg_v2_packet(
            &bob.node_key,
            &bob.node_public_bytes,
            &pkt,
            &mut bob_states,
        )
        .is_ok());

        // Forged packet with a new session_id must fail AEAD and NOT mutate Bob's replay state!
        let mut forged = pkt.clone();
        forged[36..44].copy_from_slice(&9999u64.to_le_bytes());
        assert!(open_tswg_v2_packet(
            &bob.node_key,
            &bob.node_public_bytes,
            &forged,
            &mut bob_states,
        )
        .is_err());
        assert_eq!(
            bob_states
                .get(&alice.node_public_key_hex)
                .map(|s| s.current_session_id()),
            Some(session1)
        );

        // TSD2 Disco AAD check: flipping header bytes or opening for wrong recipient must fail.
        let disco = DiscoPayload::Ping {
            tx_id: "tx-1".into(),
            sent_at_ms: 100,
            src_node_key: alice.node_public_key_hex.clone(),
        };
        let mut tsdc = seal_tsdc_packet(
            &alice.disco_key,
            &alice.disco_public_bytes,
            &bob.disco_public_bytes,
            &disco,
        )
        .expect("seal tsd2");
        assert_eq!(&tsdc[..4], TSD2_MAGIC);
        assert!(open_tsdc_packet(&bob.disco_key, &bob.disco_public_bytes, &tsdc).is_ok());
        tsdc[40] ^= 0xFF;
        assert!(open_tsdc_packet(&bob.disco_key, &bob.disco_public_bytes, &tsdc).is_err());
    }

    #[test]
    fn derp_ws_url_never_contains_token_and_bounded_queue_preserves_control_frames() {
        let engine = TailnetEngine::new(TailnetIdentity::ephemeral());
        let url = engine.format_derp_ws_url("https://relay.fabushi.example/");
        assert_eq!(url, "wss://relay.fabushi.example/api/v1/tailnet/derp");
        assert!(!url.contains("?token="));

        // Bounded queue cap test (cap = 4): control frames preserved, oldest SendPacket dropped.
        let q = DerpOutboundQueue::new(4);
        q.send(DerpClientFrame::KeepAlive {
            client_time_ms: 1,
            endpoints: Vec::new(),
        })
        .expect("ka");
        for i in 0..6 {
            q.send(DerpClientFrame::SendPacket {
                dst_node_key: format!("peer-{i}"),
                packet_b64: "AAAA".into(),
            })
            .expect("send packet drops oldest");
        }
        assert_eq!(q.len(), 4);
        assert_eq!(q.dropped_count(), 3);
    }

    #[test]
    fn p2p_authorization_fails_closed_when_entries_empty() {
        assert!(!is_device_controller_authorized(&[], "dev-other"));

        let peer = sample_peer_desc("dev-host", ComputerRunPolicy::AlwaysAllowAuthorized, vec![]);
        // Default fail-closed: unauthorized when authorized_controllers is empty!
        let denied = evaluate_local_p2p_authorization(
            &peer,
            "dev-other",
            &RemoteComputerOp::TestConnection,
            false,
        );
        assert!(denied.is_err());

        // Same device owner is allowed.
        let same_owner = evaluate_local_p2p_authorization(
            &peer,
            "dev-host",
            &RemoteComputerOp::TestConnection,
            false,
        );
        assert_eq!(same_owner, Ok(false));

        // Explicit flag allows verified same-account devices when policy is AlwaysAllowAuthorized.
        let explicit_allow = evaluate_local_p2p_authorization(
            &peer,
            "dev-other",
            &RemoteComputerOp::TestConnection,
            true,
        );
        assert_eq!(explicit_allow, Ok(false));

        // Explicit entry authorizes matching caller.
        let peer_with_entry = sample_peer_desc(
            "dev-host",
            ComputerRunPolicy::AlwaysAllowAuthorized,
            vec![AuthorizedControllerEntry {
                kind: AuthorizedControllerKind::Device,
                controller_id: "dev-trusted".into(),
                display_name: "Trusted Mac".into(),
                added_at_ms: 0,
            }],
        );
        assert_eq!(
            evaluate_local_p2p_authorization(
                &peer_with_entry,
                "dev-trusted",
                &RemoteComputerOp::TestConnection,
                false,
            ),
            Ok(false)
        );
        assert!(evaluate_local_p2p_authorization(
            &peer_with_entry,
            "dev-untrusted",
            &RemoteComputerOp::TestConnection,
            false,
        )
        .is_err());
    }

    #[tokio::test]
    async fn rfc5389_udp_stun_discovers_mapped_port_from_magicsock_socket() {
        // Start a real local mock RFC 5389 UDP STUN responder that returns XOR-MAPPED-ADDRESS.
        let stun_sock = UdpSocket::bind("127.0.0.1:0").await.expect("bind stun");
        let stun_addr = stun_sock.local_addr().expect("stun local addr");
        let responder = tokio::spawn(async move {
            let mut buf = [0u8; 256];
            let (n, peer) = stun_sock.recv_from(&mut buf).await.expect("recv stun req");
            assert!(n >= 20);
            assert_eq!(&buf[0..2], &STUN_BINDING_REQUEST.to_be_bytes());
            assert_eq!(&buf[4..8], &STUN_MAGIC_COOKIE_BYTES);
            let tx_id = &buf[8..20];

            // Build XOR-MAPPED-ADDRESS response reflecting the actual UDP source port of Magicsock!
            let mapped_ip = Ipv4Addr::new(203, 0, 113, 42);
            let mapped_port = peer.port();
            let mut resp = Vec::with_capacity(32);
            resp.extend_from_slice(&STUN_BINDING_SUCCESS.to_be_bytes());
            resp.extend_from_slice(&12u16.to_be_bytes());
            resp.extend_from_slice(&STUN_MAGIC_COOKIE_BYTES);
            resp.extend_from_slice(tx_id);
            // Attribute: XOR-MAPPED-ADDRESS (0x0020), len 8
            resp.extend_from_slice(&STUN_ATTR_XOR_MAPPED_ADDRESS.to_be_bytes());
            resp.extend_from_slice(&8u16.to_be_bytes());
            resp.push(0); // reserved
            resp.push(0x01); // IPv4
            let xport = mapped_port ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
            resp.extend_from_slice(&xport.to_be_bytes());
            let xip = u32::from(mapped_ip) ^ STUN_MAGIC_COOKIE;
            resp.extend_from_slice(&xip.to_be_bytes());
            stun_sock.send_to(&resp, peer).await.expect("send stun resp");
        });

        let engine = TailnetEngine::new(TailnetIdentity::ephemeral());
        engine.set_stun_servers(vec![stun_addr.to_string()]);
        let sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.expect("bind magicsock"));
        let magicsock_port = sock.local_addr().expect("local port").port();

        engine.running.store(true, Ordering::Release);
        let my_gen = 1u64;
        engine.run_generation.store(my_gen, Ordering::Release);
        engine.local_udp_port.store(magicsock_port, Ordering::Release);
        *engine.udp_socket.write() = Some(Arc::clone(&sock));

        let rx_engine = Arc::clone(&engine);
        let rx_sock = Arc::clone(&sock);
        let rx_task = tokio::spawn(async move {
            rx_engine.run_udp_recv_loop(my_gen, rx_sock).await;
        });

        let mapped = engine
            .probe_udp_stun_endpoint(my_gen)
            .await
            .expect("UDP STUN must discover reflexive address");
        assert_eq!(mapped.ip(), IpAddr::V4(Ipv4Addr::new(203, 0, 113, 42)));
        assert_eq!(mapped.port(), magicsock_port);

        engine.stop();
        let _ = responder.await;
        let _ = rx_task.await;
    }

    #[test]
    fn keepalive_is_120s_and_telemetry_exposes_transport_and_rtt() {
        assert_eq!(KEEPALIVE_REGISTER_INTERVAL, Duration::from_secs(120));
        assert_eq!(DERP_PING_INTERVAL, Duration::from_secs(60));
        assert_eq!(DISCO_PROBE_ESTABLISHED_INTERVAL, Duration::from_secs(30));

        let engine = TailnetEngine::new(TailnetIdentity::ephemeral());
        *engine.derp_rtt_ms.lock() = Some(27);
        engine.derp_connected.store(true, Ordering::Release);
        engine.peer_states.write().insert(
            "peer-pub-1".into(),
            PeerLinkState {
                node_id: "local:1:dev-a".into(),
                device_id: "dev-a".into(),
                tailnet_ip: "100.64.0.9".into(),
                lan_ip: "192.168.1.9".into(),
                relay_mode: TailnetRelayMode::DerpRelay,
                active_endpoint: None,
                active_socket_addr: None,
                rtt_ms: None,
                last_direct_pong_ms: None,
                online: true,
            },
        );
        let tel = engine
            .peer_transport_telemetry("local:1:dev-a")
            .expect("telemetry");
        assert_eq!(tel.relay_mode, TailnetRelayMode::DerpRelay);
        assert_eq!(tel.transport_label, "DERP Relay");
        assert_eq!(tel.rtt_ms, Some(27));
    }

    #[test]
    fn disco_idle_pauses_and_exponential_backoff_stops_after_six_misses() {
        assert_eq!(disco_miss_backoff_delay(1), Some(Duration::from_secs(2)));
        assert_eq!(disco_miss_backoff_delay(2), Some(Duration::from_secs(5)));
        assert_eq!(disco_miss_backoff_delay(3), Some(Duration::from_secs(15)));
        assert_eq!(disco_miss_backoff_delay(4), Some(Duration::from_secs(30)));
        assert_eq!(disco_miss_backoff_delay(5), Some(Duration::from_secs(60)));
        assert_eq!(disco_miss_backoff_delay(6), None);

        assert_eq!(next_derp_reconnect_backoff_ms(15_000), 30_000);
        assert_eq!(next_derp_reconnect_backoff_ms(30_000), 60_000);
        assert_eq!(next_derp_reconnect_backoff_ms(60_000), 120_000);
        assert_eq!(next_derp_reconnect_backoff_ms(120_000), 300_000);
        assert_eq!(next_derp_reconnect_backoff_ms(300_000), 300_000);

        assert_eq!(udp_recv_error_backoff(1), Duration::from_millis(50));
        assert_eq!(udp_recv_error_backoff(2), Duration::from_millis(250));
        assert_eq!(udp_recv_error_backoff(3), Duration::from_secs(1));
        assert_eq!(udp_recv_error_backoff(4), Duration::from_secs(5));
        assert_eq!(udp_recv_error_backoff(99), Duration::from_secs(5));

        let engine = TailnetEngine::new(TailnetIdentity::ephemeral());
        let peer_id = TailnetIdentity::ephemeral();
        let mut peer = sample_peer_desc("dev-phone", ComputerRunPolicy::AskEveryTime, vec![]);
        peer.node_public_key = peer_id.node_public_key_hex.clone();
        peer.disco_public_key = peer_id.disco_public_key_hex.clone();
        peer.endpoints = vec![TailnetEndpoint {
            addr: "198.51.100.5:51820".into(),
            kind: TailnetEndpointKind::StunReflexive,
        }];

        let mut netmap = TailnetNetMap::default();
        netmap.owner_user_id = 1;
        netmap.seq = 1;
        netmap.peers = vec![peer.clone()];
        engine.apply_netmap(netmap.clone());

        // When idle (0 remote demand & no recent activity), Disco MUST pause completely (`None`).
        assert!(!engine.is_disco_active());
        assert_eq!(engine.next_disco_wait_duration(), None);

        // Activating Remote Hub / session demand enables on-demand probing.
        engine.set_disco_demand_active(true);
        assert!(engine.is_disco_active());
        assert!(engine.next_disco_wait_duration().is_some());

        // Exhausting 6 consecutive misses stops probing this peer (`None`).
        engine.peer_disco_backoff.lock().insert(
            peer.node_public_key.clone(),
            PeerDiscoBackoff {
                consecutive_misses: DISCO_MAX_CONSECUTIVE_MISSES,
                next_probe_at: Instant::now() + Duration::from_secs(3600),
                endpoints_fingerprint: vec!["198.51.100.5:51820".into()],
            },
        );
        assert_eq!(engine.next_disco_wait_duration(), None);

        // Receiving a netmap with an updated peer endpoint resets backoff so probing resumes.
        let mut updated_peer = peer;
        updated_peer.endpoints = vec![TailnetEndpoint {
            addr: "198.51.100.99:51820".into(),
            kind: TailnetEndpointKind::StunReflexive,
        }];
        netmap.seq = 2;
        netmap.peers = vec![updated_peer];
        engine.apply_netmap(netmap);
        assert!(engine.next_disco_wait_duration().is_some());

        // Returning to idle immediately pauses Disco back to `None`.
        engine.set_disco_demand_active(false);
        assert_eq!(engine.next_disco_wait_duration(), None);
    }
}
