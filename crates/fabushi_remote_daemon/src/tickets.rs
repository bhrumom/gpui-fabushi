//! Short-lived opaque random/HMAC media ticket manager for `fabushi-guestd`.
//!
//! Security guarantees:
//! - Every minted ticket carries 192 bits of OS CSPRNG randomness (>= 128-bit requirement)
//!   plus a 128-bit HMAC-SHA256 binding tag over `(session_id, target, token_generation, expiry)`.
//! - Strict TTL bounds: `60..=600` seconds (default `300s`); out-of-range TTLs fail closed.
//! - Each ticket is strictly bound to ONE [`StreamTargetKind`] (whole desktop or single window).
//! - Constant-time verification via HMAC-blinded lookup + `subtle::ConstantTimeEq`.
//! - Distinct HTTP failure semantics: invalid/expired/revoked -> `401 Unauthorized`;
//!   explicitly closed session -> `410 Gone`; viewer limit reached -> `409 Conflict`.
//! - Token rotation immediately revokes all earlier tickets and notifies active WS sessions.

use crate::auth::{constant_time_eq_secret, random_bytes};
use base64::Engine as _;
use gpui_telegram_proto::remote_control_contracts::{
    OpenWindowStreamRequest, StreamTargetKind, WindowStreamPolicyDto, WindowStreamTicketDto,
};
use hmac::{Hmac, Mac};
use parking_lot::RwLock;
use sha2::Sha256;
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::broadcast;
use zeroize::Zeroizing;

type HmacSha256 = Hmac<Sha256>;

/// Minimum permitted media ticket lifetime in seconds.
pub const MIN_TICKET_TTL_SECS: u32 = 60;
/// Maximum permitted media ticket lifetime in seconds.
pub const MAX_TICKET_TTL_SECS: u32 = 600;
/// Default media ticket lifetime in seconds when caller omits `ttl_seconds`.
pub const DEFAULT_TICKET_TTL_SECS: u32 = 300;
/// Maximum concurrent active tickets retained in memory.
pub const MAX_ACTIVE_TICKETS: usize = 256;
/// Maximum closed-session tombstones retained for HTTP 410 Gone reporting.
pub const MAX_CLOSED_TOMBSTONES: usize = 512;
/// Hard cap on per-frame wire payload bytes (4 MiB).
pub const MAX_MEDIA_FRAME_BYTES: u32 = 4 * 1024 * 1024;
/// WebSocket subprotocol prefix carrying a media ticket.
pub const WS_TICKET_SUBPROTOCOL_PREFIX: &str = "fabushi.ticket.";
/// Preferred non-secret WebSocket subprotocol negotiated alongside ticket auth.
pub const WS_MEDIA_SUBPROTOCOL_V1: &str = "fabushi.media.v1";

const SUPPORTED_CODECS: &[&str] = &["png", "jpeg", "bgra8", "h264"];

/// Control notifications sent to live `/media` WebSocket tasks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaSessionSignal {
    SessionClosed { session_id: String },
    TokenRotated { new_generation: u64 },
}

/// Ticket lookup & validation failure reasons mapped to exact HTTP status codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TicketError {
    /// Invalid, unknown, malformed, expired, or revoked due to token rotation -> HTTP 401.
    Unauthorized(String),
    /// Session was explicitly closed -> HTTP 410 Gone.
    Closed(String),
    /// Viewer concurrency limit reached for this session -> HTTP 409 Conflict.
    TooManyViewers(String),
    /// Bad mint request parameters -> HTTP 400 Bad Request.
    InvalidRequest(String),
    /// Internal CSPRNG/capacity error -> HTTP 500.
    Internal(String),
}

impl TicketError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unauthorized(_) => "unauthorized_ticket",
            Self::Closed(_) => "session_closed",
            Self::TooManyViewers(_) => "too_many_viewers",
            Self::InvalidRequest(_) => "invalid_media_request",
            Self::Internal(_) => "ticket_internal_error",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Unauthorized(m)
            | Self::Closed(m)
            | Self::TooManyViewers(m)
            | Self::InvalidRequest(m)
            | Self::Internal(m) => m,
        }
    }
}

/// Validated session metadata bound to a single media ticket.
#[derive(Debug, Clone)]
pub struct ValidatedMediaTicket {
    pub session_id: String,
    pub target: StreamTargetKind,
    pub codecs: Vec<String>,
    pub max_fps: u32,
    pub max_dimension: u32,
    pub interactive: bool,
    pub policy: WindowStreamPolicyDto,
    pub token_generation: u64,
    pub expires_at_ms: i64,
    pub bound_chat_id: Option<u64>,
}

/// RAII viewer-slot guard decrementing active viewer count when a WebSocket disconnects.
#[derive(Debug)]
pub struct MediaViewerGuard {
    active_viewers: Arc<AtomicUsize>,
    released: bool,
}

impl MediaViewerGuard {
    /// Explicitly releases this viewer slot and returns the remaining active viewer count.
    pub fn release(mut self) -> usize {
        if !self.released {
            self.released = true;
            let prev = self.active_viewers.fetch_sub(1, Ordering::SeqCst);
            return prev.saturating_sub(1);
        }
        self.active_viewers.load(Ordering::SeqCst)
    }
}

impl Drop for MediaViewerGuard {
    fn drop(&mut self) {
        if !self.released {
            self.released = true;
            self.active_viewers.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

struct TicketEntry {
    ticket_raw: Zeroizing<String>,
    validated: ValidatedMediaTicket,
    active_viewers: Arc<AtomicUsize>,
}

struct ClosedTombstone {
    blinded_key: [u8; 32],
    ticket_raw: Zeroizing<String>,
    session_id: String,
    expires_at_ms: i64,
}

#[derive(Default)]
struct TicketStore {
    /// Keyed by `HMAC-SHA256(signing_key, "lookup:" || ticket_raw)` for O(1) blinded lookup.
    active: HashMap<[u8; 32], TicketEntry>,
    session_to_key: HashMap<String, [u8; 32]>,
    closed_tombstones: VecDeque<ClosedTombstone>,
}

/// Clock source allowing deterministic wall-clock testing without sleeping.
pub type ClockFn = Arc<dyn Fn() -> i64 + Send + Sync>;

/// Thread-safe manager issuing, verifying, closing, and revoking short-lived media stream tickets.
pub struct MediaTicketManager {
    signing_key: Zeroizing<[u8; 32]>,
    store: RwLock<TicketStore>,
    signal_tx: broadcast::Sender<MediaSessionSignal>,
    clock: ClockFn,
}

impl MediaTicketManager {
    /// Creates a new manager initialized with a fresh 256-bit CSPRNG HMAC key.
    pub fn new() -> Result<Self, String> {
        Self::with_clock(Arc::new(|| chrono::Utc::now().timestamp_millis()))
    }

    /// Creates a new manager with a custom clock function (useful for deterministic TTL tests).
    pub fn with_clock(clock: ClockFn) -> Result<Self, String> {
        let key_vec = random_bytes(32)?;
        let mut key = [0u8; 32];
        key.copy_from_slice(&key_vec);
        let (signal_tx, _) = broadcast::channel(128);
        Ok(Self {
            signing_key: Zeroizing::new(key),
            store: RwLock::new(TicketStore::default()),
            signal_tx,
            clock,
        })
    }

    pub fn now_ms(&self) -> i64 {
        (self.clock)()
    }

    pub fn subscribe_signals(&self) -> broadcast::Receiver<MediaSessionSignal> {
        self.signal_tx.subscribe()
    }

    fn compute_lookup_key(&self, ticket: &str) -> [u8; 32] {
        let mut mac = HmacSha256::new_from_slice(&self.signing_key[..])
            .expect("HMAC-SHA256 accepts 32-byte key");
        mac.update(b"fabushi-media-lookup-v1:");
        mac.update(ticket.as_bytes());
        let bytes = mac.finalize().into_bytes();
        let mut out = [0u8; 32];
        out.copy_from_slice(&bytes);
        out
    }

    fn compute_binding_tag(
        &self,
        random_part: &[u8],
        session_id: &str,
        target: &StreamTargetKind,
        token_generation: u64,
        expires_at_ms: i64,
    ) -> [u8; 16] {
        let mut mac = HmacSha256::new_from_slice(&self.signing_key[..])
            .expect("HMAC-SHA256 accepts 32-byte key");
        mac.update(b"fabushi-media-ticket-v1:");
        mac.update(random_part);
        mac.update(b"|");
        mac.update(session_id.as_bytes());
        mac.update(b"|");
        let target_json = serde_json::to_vec(target).unwrap_or_default();
        mac.update(&target_json);
        mac.update(b"|");
        mac.update(&token_generation.to_be_bytes());
        mac.update(&expires_at_ms.to_be_bytes());
        let full = mac.finalize().into_bytes();
        let mut tag = [0u8; 16];
        tag.copy_from_slice(&full[..16]);
        tag
    }

    /// Mints a short-lived opaque random + HMAC media ticket bound to ONE `StreamTargetKind`.
    pub fn mint_ticket(
        &self,
        req: &OpenWindowStreamRequest,
        listen_addr: SocketAddr,
        token_generation: u64,
    ) -> Result<WindowStreamTicketDto, TicketError> {
        if let StreamTargetKind::Window { pid, window_id, .. } = &req.target {
            if *pid == 0 || *window_id == 0 {
                return Err(TicketError::InvalidRequest(
                    "window stream target requires non-zero pid and window_id".to_string(),
                ));
            }
        }

        let ttl_secs = req.ttl_seconds.unwrap_or(DEFAULT_TICKET_TTL_SECS);
        if !(MIN_TICKET_TTL_SECS..=MAX_TICKET_TTL_SECS).contains(&ttl_secs) {
            return Err(TicketError::InvalidRequest(format!(
                "ttl_seconds ({ttl_secs}) must be within {MIN_TICKET_TTL_SECS}..={MAX_TICKET_TTL_SECS}"
            )));
        }

        let max_fps = req.max_fps.unwrap_or(20).clamp(1, 60);
        let max_dimension = req.max_dimension.unwrap_or(1280).clamp(160, 3840);
        let codecs = negotiate_codecs(req.preferred_codecs.as_deref());

        let now_ms = self.now_ms();
        let expires_at_ms = now_ms.saturating_add(i64::from(ttl_secs) * 1_000);
        let session_id = format!("gms-{}", uuid::Uuid::new_v4().simple());

        // 24 bytes (192 bits >= 128-bit requirement) CSPRNG + 16-byte HMAC binding tag.
        let rand_bytes = random_bytes(24).map_err(TicketError::Internal)?;
        let binding_tag = self.compute_binding_tag(
            &rand_bytes,
            &session_id,
            &req.target,
            token_generation,
            expires_at_ms,
        );
        let mut combined = Vec::with_capacity(40);
        combined.extend_from_slice(&rand_bytes);
        combined.extend_from_slice(&binding_tag);
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&combined);
        let ticket_token = format!("ft_{encoded}");

        let policy = WindowStreamPolicyDto {
            allow_input: req.interactive,
            allow_clipboard: false,
            loopback_only: listen_addr.ip().is_loopback(),
            max_frame_bytes: MAX_MEDIA_FRAME_BYTES,
            max_viewers: 2,
            revoke_on_token_rotation: true,
        };

        let validated = ValidatedMediaTicket {
            session_id: session_id.clone(),
            target: req.target.clone(),
            codecs: codecs.clone(),
            max_fps,
            max_dimension,
            interactive: req.interactive,
            policy: policy.clone(),
            token_generation,
            expires_at_ms,
            bound_chat_id: req.bound_chat_id,
        };

        let lookup_key = self.compute_lookup_key(&ticket_token);
        {
            let mut store = self.store.write();
            Self::prune_expired_locked(&mut store, now_ms);
            if store.active.len() >= MAX_ACTIVE_TICKETS {
                return Err(TicketError::Internal(format!(
                    "maximum active media ticket capacity ({MAX_ACTIVE_TICKETS}) reached"
                )));
            }
            store.session_to_key.insert(session_id.clone(), lookup_key);
            store.active.insert(
                lookup_key,
                TicketEntry {
                    ticket_raw: Zeroizing::new(ticket_token.clone()),
                    validated,
                    active_viewers: Arc::new(AtomicUsize::new(0)),
                },
            );
        }

        let media_ws_url = format!("ws://{listen_addr}/media?ticket={ticket_token}");

        Ok(WindowStreamTicketDto {
            session_id,
            target: req.target.clone(),
            media_ws_url,
            ticket_token: Some(ticket_token),
            ticket_expires_at_ms: expires_at_ms,
            codecs,
            max_fps,
            max_dimension,
            interactive: req.interactive,
            policy,
        })
    }

    /// Validates an incoming media ticket in constant time and acquires a bounded viewer slot.
    pub fn validate_and_acquire_viewer(
        &self,
        ticket: &str,
        current_token_generation: u64,
    ) -> Result<(ValidatedMediaTicket, MediaViewerGuard), TicketError> {
        let trimmed = ticket.trim();
        if trimmed.is_empty() || trimmed.len() > 256 || !trimmed.starts_with("ft_") {
            return Err(TicketError::Unauthorized(
                "missing or malformed media ticket".to_string(),
            ));
        }

        let now_ms = self.now_ms();
        let lookup_key = self.compute_lookup_key(trimmed);

        let mut store = self.store.write();
        Self::prune_expired_locked(&mut store, now_ms);

        // 1. Check explicitly closed session tombstones FIRST -> HTTP 410 Gone.
        if let Some(tomb) = store
            .closed_tombstones
            .iter()
            .find(|t| t.blinded_key == lookup_key)
        {
            if constant_time_eq_secret(tomb.ticket_raw.as_bytes(), trimmed.as_bytes()) {
                return Err(TicketError::Closed(format!(
                    "media session '{}' has been closed",
                    tomb.session_id
                )));
            }
        }

        // 2. Look up active ticket entry and verify raw token bytes in constant time.
        let Some(entry) = store.active.get(&lookup_key) else {
            return Err(TicketError::Unauthorized(
                "invalid, expired, or revoked media ticket".to_string(),
            ));
        };

        if !constant_time_eq_secret(entry.ticket_raw.as_bytes(), trimmed.as_bytes()) {
            return Err(TicketError::Unauthorized(
                "media ticket verification failed".to_string(),
            ));
        }

        if entry.validated.expires_at_ms <= now_ms {
            let sid = entry.validated.session_id.clone();
            store.active.remove(&lookup_key);
            store.session_to_key.remove(&sid);
            return Err(TicketError::Unauthorized(
                "media ticket has expired".to_string(),
            ));
        }

        if entry.validated.policy.revoke_on_token_rotation
            && entry.validated.token_generation < current_token_generation
        {
            let sid = entry.validated.session_id.clone();
            store.active.remove(&lookup_key);
            store.session_to_key.remove(&sid);
            return Err(TicketError::Unauthorized(
                "media ticket revoked due to auth token rotation".to_string(),
            ));
        }

        let max_viewers = usize::from(entry.validated.policy.max_viewers.max(1));
        let prev = entry.active_viewers.fetch_add(1, Ordering::SeqCst);
        if prev >= max_viewers {
            entry.active_viewers.fetch_sub(1, Ordering::SeqCst);
            return Err(TicketError::TooManyViewers(format!(
                "media session '{}' reached max_viewers limit ({max_viewers})",
                entry.validated.session_id
            )));
        }

        let guard = MediaViewerGuard {
            active_viewers: Arc::clone(&entry.active_viewers),
            released: false,
        };
        Ok((entry.validated.clone(), guard))
    }

    /// Explicitly closes a media session: moves its ticket to a bounded `Closed` tombstone
    /// (causing subsequent `/media` connects to return HTTP 410 Gone) and signals live sockets
    /// to disconnect immediately.
    pub fn close_session(&self, session_id: &str) -> bool {
        let trimmed = session_id.trim();
        if trimmed.is_empty() {
            return false;
        }
        let closed = {
            let mut store = self.store.write();
            let Some(key) = store.session_to_key.remove(trimmed) else {
                return false;
            };
            if let Some(entry) = store.active.remove(&key) {
                while store.closed_tombstones.len() >= MAX_CLOSED_TOMBSTONES {
                    store.closed_tombstones.pop_front();
                }
                store.closed_tombstones.push_back(ClosedTombstone {
                    blinded_key: key,
                    ticket_raw: entry.ticket_raw,
                    session_id: entry.validated.session_id,
                    expires_at_ms: entry.validated.expires_at_ms,
                });
                true
            } else {
                false
            }
        };
        if closed {
            let _ = self.signal_tx.send(MediaSessionSignal::SessionClosed {
                session_id: trimmed.to_string(),
            });
        }
        closed
    }

    /// Revokes every active media ticket minted under a token generation `< new_generation`
    /// and notifies all live `/media` WebSockets to disconnect immediately.
    pub fn revoke_on_token_rotation(&self, new_generation: u64) -> usize {
        let removed_count = {
            let mut store = self.store.write();
            let to_remove: Vec<([u8; 32], String)> = store
                .active
                .iter()
                .filter(|(_, entry)| {
                    entry.validated.policy.revoke_on_token_rotation
                        && entry.validated.token_generation < new_generation
                })
                .map(|(k, entry)| (*k, entry.validated.session_id.clone()))
                .collect();
            let count = to_remove.len();
            for (k, sid) in to_remove {
                store.active.remove(&k);
                store.session_to_key.remove(&sid);
            }
            count
        };
        let _ = self
            .signal_tx
            .send(MediaSessionSignal::TokenRotated { new_generation });
        removed_count
    }

    pub fn active_ticket_count(&self) -> usize {
        let now_ms = self.now_ms();
        let mut store = self.store.write();
        Self::prune_expired_locked(&mut store, now_ms);
        store.active.len()
    }

    fn prune_expired_locked(store: &mut TicketStore, now_ms: i64) {
        let expired: Vec<([u8; 32], String)> = store
            .active
            .iter()
            .filter(|(_, entry)| entry.validated.expires_at_ms <= now_ms)
            .map(|(k, entry)| (*k, entry.validated.session_id.clone()))
            .collect();
        for (k, sid) in expired {
            store.active.remove(&k);
            store.session_to_key.remove(&sid);
        }
        store
            .closed_tombstones
            .retain(|t| t.expires_at_ms > now_ms);
    }
}

fn negotiate_codecs(requested: Option<&[String]>) -> Vec<String> {
    let Some(list) = requested else {
        return vec!["png".to_string(), "jpeg".to_string(), "bgra8".to_string()];
    };
    let mut out = Vec::new();
    for item in list {
        let norm = item.trim().to_ascii_lowercase();
        let canonical = match norm.as_str() {
            "jpg" | "mjpeg" => "jpeg",
            "bgra" => "bgra8",
            other => other,
        };
        if SUPPORTED_CODECS.contains(&canonical) && !out.iter().any(|c| c == canonical) {
            out.push(canonical.to_string());
        }
    }
    if out.is_empty() {
        vec!["png".to_string(), "jpeg".to_string()]
    } else {
        out
    }
}

/// Extracts media ticket & negotiated WebSocket subprotocol from query (`?ticket=`) and/or
/// `Sec-WebSocket-Protocol: fabushi.ticket.<ticket>` headers.
///
/// Fail-closed: if BOTH query and subprotocol tickets are supplied and disagree, returns `Err`.
pub fn extract_ws_ticket_and_subprotocol(
    query_ticket: Option<&str>,
    sec_ws_protocol_headers: &[&str],
) -> Result<(String, Option<String>), TicketError> {
    let mut subproto_ticket: Option<String> = None;
    let mut matched_ticket_proto: Option<String> = None;
    let mut offered_v1 = false;

    for raw_header in sec_ws_protocol_headers {
        for part in raw_header.split(',') {
            let trimmed = part.trim();
            if trimmed == WS_MEDIA_SUBPROTOCOL_V1 {
                offered_v1 = true;
            } else if let Some(tok) = trimmed.strip_prefix(WS_TICKET_SUBPROTOCOL_PREFIX) {
                let tok = tok.trim();
                if !tok.is_empty() {
                    if subproto_ticket.is_some() {
                        return Err(TicketError::Unauthorized(
                            "multiple ticket subprotocols offered".to_string(),
                        ));
                    }
                    subproto_ticket = Some(tok.to_string());
                    matched_ticket_proto = Some(trimmed.to_string());
                }
            }
        }
    }

    let query_tok = query_ticket
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let ticket = match (query_tok, subproto_ticket) {
        (Some(q), Some(s)) => {
            if !constant_time_eq_secret(q.as_bytes(), s.as_bytes()) {
                return Err(TicketError::Unauthorized(
                    "conflicting query and subprotocol media tickets".to_string(),
                ));
            }
            s
        }
        (Some(q), None) => q,
        (None, Some(s)) => s,
        (None, None) => {
            return Err(TicketError::Unauthorized(
                "missing media ticket (provide ?ticket=<token> or Sec-WebSocket-Protocol: fabushi.ticket.<token>)"
                    .to_string(),
            ));
        }
    };

    // Prefer echoing non-secret `fabushi.media.v1` when offered; otherwise echo the matched
    // `fabushi.ticket.<token>` subprotocol for RFC 6455 compliance.
    let selected_subproto = if offered_v1 {
        Some(WS_MEDIA_SUBPROTOCOL_V1.to_string())
    } else {
        matched_ticket_proto
    };

    Ok((ticket, selected_subproto))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicI64;

    #[test]
    fn mint_enforces_ttl_bounds_entropy_and_target_binding() {
        let now = Arc::new(AtomicI64::new(1_700_000_000_000));
        let now_clone = Arc::clone(&now);
        let mgr = MediaTicketManager::with_clock(Arc::new(move || now_clone.load(Ordering::SeqCst)))
            .expect("manager");
        let addr: SocketAddr = "127.0.0.1:3211".parse().unwrap();

        // TTL < 60s and TTL > 600s MUST be rejected fail-closed.
        for bad_ttl in [0, 1, 59, 601, 3600] {
            let req = OpenWindowStreamRequest {
                ttl_seconds: Some(bad_ttl),
                ..Default::default()
            };
            assert!(
                mgr.mint_ticket(&req, addr, 1).is_err(),
                "ttl={bad_ttl} must be rejected"
            );
        }

        // Window target with zero pid/window_id rejected.
        let bad_win = OpenWindowStreamRequest {
            target: StreamTargetKind::Window {
                pid: 0,
                window_id: 42,
                app_name: "Bad".into(),
                title: "Bad".into(),
            },
            ttl_seconds: Some(60),
            ..Default::default()
        };
        assert!(mgr.mint_ticket(&bad_win, addr, 1).is_err());

        // Valid single-window ticket has >=128-bit entropy (40 raw bytes base64url = 54 chars + "ft_").
        let req = OpenWindowStreamRequest {
            target: StreamTargetKind::Window {
                pid: 4242,
                window_id: 9001,
                app_name: "Code".into(),
                title: "main.rs".into(),
            },
            ttl_seconds: Some(120),
            interactive: true,
            max_fps: Some(25),
            ..Default::default()
        };
        let ticket = mgr.mint_ticket(&req, addr, 1).expect("mint ok");
        let raw_tok = ticket.ticket_token.as_deref().expect("token present");
        assert!(raw_tok.starts_with("ft_"));
        assert!(
            raw_tok.len() >= 50,
            "ticket token must carry >=128-bit entropy + HMAC tag"
        );
        assert_eq!(ticket.ticket_expires_at_ms, 1_700_000_120_000);
        assert!(ticket.media_ws_url.contains("/media?ticket="));

        let (validated, _guard) = mgr
            .validate_and_acquire_viewer(raw_tok, 1)
            .expect("valid ticket");
        assert_eq!(validated.target, req.target);
        assert!(validated.interactive);
        assert_eq!(validated.max_fps, 25);
    }

    #[test]
    fn ticket_expiry_close_410_and_token_rotation_revocation() {
        let now = Arc::new(AtomicI64::new(1_700_000_000_000));
        let now_clone = Arc::clone(&now);
        let mgr = MediaTicketManager::with_clock(Arc::new(move || now_clone.load(Ordering::SeqCst)))
            .expect("manager");
        let addr: SocketAddr = "127.0.0.1:3211".parse().unwrap();

        // 1. Expiry -> Unauthorized (401).
        let t1 = mgr
            .mint_ticket(
                &OpenWindowStreamRequest {
                    ttl_seconds: Some(60),
                    ..Default::default()
                },
                addr,
                1,
            )
            .expect("t1");
        let tok1 = t1.ticket_token.as_deref().unwrap();
        now.store(1_700_000_060_000, Ordering::SeqCst);
        let err_exp = mgr.validate_and_acquire_viewer(tok1, 1).unwrap_err();
        assert!(matches!(err_exp, TicketError::Unauthorized(_)));

        // 2. Explicit close -> Closed (410 Gone).
        let t2 = mgr
            .mint_ticket(
                &OpenWindowStreamRequest {
                    ttl_seconds: Some(300),
                    ..Default::default()
                },
                addr,
                1,
            )
            .expect("t2");
        let tok2 = t2.ticket_token.as_deref().unwrap();
        assert!(mgr.close_session(&t2.session_id));
        let err_closed = mgr.validate_and_acquire_viewer(tok2, 1).unwrap_err();
        assert!(matches!(err_closed, TicketError::Closed(_)));

        // 3. Token rotation revokes active tickets -> Unauthorized (401).
        let t3 = mgr
            .mint_ticket(
                &OpenWindowStreamRequest {
                    ttl_seconds: Some(300),
                    ..Default::default()
                },
                addr,
                1,
            )
            .expect("t3");
        let tok3 = t3.ticket_token.as_deref().unwrap();
        let revoked = mgr.revoke_on_token_rotation(2);
        assert_eq!(revoked, 1);
        let err_rev = mgr.validate_and_acquire_viewer(tok3, 2).unwrap_err();
        assert!(matches!(err_rev, TicketError::Unauthorized(_)));
    }

    #[test]
    fn extract_ws_ticket_supports_query_subprotocol_and_rejects_mismatch() {
        let (t, sp) = extract_ws_ticket_and_subprotocol(Some("ft_abc"), &[]).unwrap();
        assert_eq!(t, "ft_abc");
        assert_eq!(sp, None);

        let (t2, sp2) = extract_ws_ticket_and_subprotocol(
            None,
            &["fabushi.media.v1, fabushi.ticket.ft_xyz"],
        )
        .unwrap();
        assert_eq!(t2, "ft_xyz");
        assert_eq!(sp2.as_deref(), Some("fabushi.media.v1"));

        let (t3, sp3) =
            extract_ws_ticket_and_subprotocol(None, &["fabushi.ticket.ft_only"]).unwrap();
        assert_eq!(t3, "ft_only");
        assert_eq!(sp3.as_deref(), Some("fabushi.ticket.ft_only"));

        // Mismatch between query and subprotocol must fail closed.
        assert!(
            extract_ws_ticket_and_subprotocol(Some("ft_one"), &["fabushi.ticket.ft_two"]).is_err()
        );
    }
}
