//! Number-matching PKCE S256 extension sign-in routes (`/api/v1/fabushi/extension-sign-in/*`).
//!
//! Anti-enumeration: `/start` always returns `{ poll_token, number, expires_at, poll_interval_ms }`
//! whether the email resolves to a user, no user, a snoozed user, or an account past 10 shown/hr
//! (persisting a hidden `user_id = NULL` row that stays `pending` until expiry). Plaintext
//! `poll_token` and one-time exchange `code` are NEVER stored in SQLite (SHA-256 hex only).

use crate::routes::{err_resp, map_telegram_err};
use crate::server::{AppState, AuthBearer, ClientIp, sync_mem_user_to_db};
use axum::{
    Extension, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Json, Response},
    routing::{delete, get, post},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use gpui_telegram_core::error::TelegramError;
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::contracts::AuthResponse;
use parking_lot::Mutex;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::sync::Arc;
use subtle::ConstantTimeEq;
use uuid::Uuid;

pub const REQUEST_TTL_MS: i64 = 5 * 60 * 1000;
pub const APPROVED_CODE_TTL_MS: i64 = 2 * 60 * 1000;
pub const POLL_INTERVAL_MS: u64 = 2_000;

const RATE_WINDOW_15M_MS: i64 = 15 * 60 * 1000;
const ACCOUNT_HOURLY_WINDOW_MS: i64 = 60 * 60 * 1000;
const MAX_STARTS_PER_IP_15M: usize = 10;
const MAX_STARTS_PER_EMAIL_15M: usize = 5;
const MAX_SHOWN_PER_ACCOUNT_1H: i64 = 10;
const MAX_ANSWERS_PER_USER_15M: usize = 30;
const MAX_RATE_LIMIT_KEYS: usize = 10_000;
const STALE_PRUNE_AGE_MS: i64 = 24 * 60 * 60 * 1000;
const SESSION_TTL_SECS: u64 = 30 * 24 * 3600;

type ApiResult<T> = Result<T, Response>;

/// Memory-bounded sliding-window rate limiter dedicated to extension sign-in flows.
#[derive(Debug, Default)]
pub struct ExtensionSignInLimiter {
    inner: Mutex<LimiterBuckets>,
}

#[derive(Debug, Default)]
struct LimiterBuckets {
    ip_starts: HashMap<String, VecDeque<i64>>,
    email_starts: HashMap<String, VecDeque<i64>>,
    user_answers: HashMap<u64, VecDeque<i64>>,
}

impl ExtensionSignInLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn check_and_record_start(&self, ip: &str, email_hash: &str, now_ms: i64) -> Result<(), u64> {
        let mut g = self.inner.lock();
        let cutoff = now_ms.saturating_sub(RATE_WINDOW_15M_MS);
        check_bucket(&mut g.ip_starts, ip, MAX_STARTS_PER_IP_15M, cutoff, now_ms)?;
        check_bucket(&mut g.email_starts, email_hash, MAX_STARTS_PER_EMAIL_15M, cutoff, now_ms)?;
        g.ip_starts.entry(ip.to_string()).or_default().push_back(now_ms);
        g.email_starts.entry(email_hash.to_string()).or_default().push_back(now_ms);
        Ok(())
    }

    pub fn check_and_record_answer(&self, user_id: u64, now_ms: i64) -> Result<(), u64> {
        let mut g = self.inner.lock();
        let cutoff = now_ms.saturating_sub(RATE_WINDOW_15M_MS);
        check_bucket(&mut g.user_answers, &user_id, MAX_ANSWERS_PER_USER_15M, cutoff, now_ms)?;
        g.user_answers.entry(user_id).or_default().push_back(now_ms);
        Ok(())
    }
}

fn check_bucket<K: Eq + std::hash::Hash + std::borrow::Borrow<Q>, Q: Eq + std::hash::Hash + ?Sized>(
    map: &mut HashMap<K, VecDeque<i64>>,
    key: &Q,
    limit: usize,
    cutoff: i64,
    now_ms: i64,
) -> Result<(), u64> {
    if map.len() >= MAX_RATE_LIMIT_KEYS {
        map.retain(|_, q| {
            while q.front().is_some_and(|&f| f <= cutoff) {
                q.pop_front();
            }
            !q.is_empty()
        });
    }
    if let Some(q) = map.get_mut(key) {
        while q.front().is_some_and(|&f| f <= cutoff) {
            q.pop_front();
        }
        if q.len() >= limit {
            let rem = q
                .front()
                .map(|&ts| ts.saturating_add(RATE_WINDOW_15M_MS).saturating_sub(now_ms))
                .unwrap_or(RATE_WINDOW_15M_MS)
                .max(1_000);
            return Err(((rem + 999) / 1_000) as u64);
        }
    } else if map.len() >= MAX_RATE_LIMIT_KEYS {
        return Err(60);
    }
    Ok(())
}

fn rate_limited_response(retry_after: u64, message: &str) -> Response {
    let secs = retry_after.max(1);
    let mut resp = (
        StatusCode::TOO_MANY_REQUESTS,
        Json(json!({ "error": "rate_limited", "message": message, "retry_after_seconds": secs })),
    )
        .into_response();
    if let Ok(hv) = HeaderValue::from_str(&secs.to_string()) {
        resp.headers_mut().insert(header::RETRY_AFTER, hv);
    }
    resp
}

// ---------------------------------------------------------------------------
// DTOs & Router
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct StartExtensionSignInRequest {
    pub email: String,
    pub extension_id: String,
    pub client_challenge: String,
    #[serde(default)]
    pub platform: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartExtensionSignInResponse {
    pub poll_token: String,
    pub number: u8,
    pub expires_at: String,
    pub poll_interval_ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PollExtensionSignInRequest { pub poll_token: String }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PollExtensionSignInResponse {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

impl PollExtensionSignInResponse {
    fn status_only(status: &str) -> Self { Self { status: status.to_string(), code: None } }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ExchangeExtensionSignInRequest {
    pub code: String,
    pub code_verifier: String,
    pub extension_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingExtensionSignInItem {
    pub id: String,
    pub choices: [u8; 3],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    pub created_at: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListExtensionSignInRequestsResponse {
    pub requests: Vec<PendingExtensionSignInItem>,
    pub snoozed_until: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AnswerExtensionSignInRequest { pub number: u8 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnswerExtensionSignInResponse { pub ok: bool, pub status: String }

#[derive(Debug, Clone, Default, Deserialize)]
pub struct DenyExtensionSignInRequest { #[serde(default)] pub snooze: Option<String> }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DenyExtensionSignInResponse { pub ok: bool, pub status: String, pub snoozed_until: Option<String> }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClearSnoozeResponse { pub ok: bool, pub snoozed_until: Option<String> }

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/fabushi/extension-sign-in/start", post(sign_in_start))
        .route("/api/v1/fabushi/extension-sign-in/poll", post(sign_in_poll))
        .route("/api/v1/fabushi/extension-sign-in/exchange", post(sign_in_exchange))
        .route("/api/v1/fabushi/extension-sign-in/requests", get(sign_in_list_requests))
        .route("/api/v1/fabushi/extension-sign-in/requests/{id}/answer", post(sign_in_answer_request))
        .route("/api/v1/fabushi/extension-sign-in/requests/{id}/deny", post(sign_in_deny_request))
        .route("/api/v1/fabushi/extension-sign-in/snooze", delete(sign_in_clear_snooze))
}

// Crypto & validation helpers
fn db_err(e: rusqlite::Error) -> TelegramError { TelegramError::Database(e.to_string()) }
fn bad_req(code: &str, msg: &str) -> Response { err_resp(StatusCode::BAD_REQUEST, code, msg) }
fn pkce_s256_challenge(verifier: &str) -> String { URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) }

fn sha256_hex(input: &str) -> String {
    let mut out = String::with_capacity(64);
    for b in Sha256::digest(input.as_bytes()) {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn random_token_b64url() -> ApiResult<String> {
    let mut buf = [0u8; 32];
    getrandom::getrandom(&mut buf)
        .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "entropy_error", "CSPRNG error"))?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

fn random_u8_uniform(min: u8, max_inclusive: u8) -> ApiResult<u8> {
    let span = u16::from(max_inclusive - min) + 1;
    let limit = (256u16 / span) * span;
    let mut byte = [0u8; 1];
    loop {
        getrandom::getrandom(&mut byte)
            .map_err(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "entropy_error", "CSPRNG error"))?;
        let val = u16::from(byte[0]);
        if val < limit {
            return Ok(min + (val % span) as u8);
        }
    }
}

fn generate_number_and_choices() -> ApiResult<(u8, [u8; 3])> {
    let correct = random_u8_uniform(10, 99)?;
    let mut d1 = random_u8_uniform(10, 99)?;
    while d1 == correct { d1 = random_u8_uniform(10, 99)?; }
    let mut d2 = random_u8_uniform(10, 99)?;
    while d2 == correct || d2 == d1 { d2 = random_u8_uniform(10, 99)?; }
    let mut choices = [correct, d1, d2];
    for idx in (1..choices.len()).rev() {
        choices.swap(idx, random_u8_uniform(0, idx as u8)? as usize);
    }
    Ok((correct, choices))
}

fn format_rfc3339_ms(ts_ms: i64) -> String {
    DateTime::from_timestamp_millis(ts_ms).unwrap_or_else(Utc::now).to_rfc3339()
}

fn normalize_and_validate_email(raw: &str) -> ApiResult<String> {
    let norm = raw.trim().to_ascii_lowercase();
    let ok_chars = !norm.chars().any(|c| c.is_whitespace() || c.is_control());
    let Some((local, domain)) = norm.split_once('@') else {
        return Err(bad_req("invalid_email", "A valid email address is required"));
    };
    if !(3..=254).contains(&norm.len()) || !ok_chars || local.is_empty() || domain.is_empty()
        || domain.contains('@') || !domain.contains('.') || domain.starts_with('.') || domain.ends_with('.')
    {
        return Err(bad_req("invalid_email", "A valid email address is required"));
    }
    Ok(norm)
}

fn validate_extension_id(raw: &str) -> ApiResult<String> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 128
        || !s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(bad_req("invalid_extension_id", "extension_id must be 1..=128 ASCII chars"));
    }
    Ok(s.to_string())
}

fn validate_pkce_challenge(raw: &str) -> ApiResult<String> {
    let s = raw.trim();
    if !(43..=128).contains(&s.len())
        || !s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(bad_req("invalid_client_challenge", "client_challenge must be 43..=128 base64url chars"));
    }
    Ok(s.to_string())
}

fn validate_pkce_verifier(raw: &str) -> ApiResult<String> {
    let s = raw.trim();
    if !(43..=128).contains(&s.len())
        || !s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
    {
        return Err(bad_req("invalid_code_verifier", "code_verifier must be 43..=128 RFC 7636 chars"));
    }
    Ok(s.to_string())
}

fn validate_platform(raw: Option<&str>) -> ApiResult<Option<String>> {
    let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if val.chars().count() > 64 || val.chars().any(char::is_control) {
        return Err(bad_req("invalid_platform", "platform must be at most 64 printable characters"));
    }
    Ok(Some(val.to_string()))
}

fn parse_snooze_duration_ms(raw: Option<&str>) -> ApiResult<Option<Option<i64>>> {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None => Ok(None),
        Some("off") => Ok(Some(None)),
        Some("1h") => Ok(Some(Some(60 * 60 * 1000))),
        Some("8h") => Ok(Some(Some(8 * 60 * 60 * 1000))),
        Some("24h") => Ok(Some(Some(24 * 60 * 60 * 1000))),
        Some(_) => Err(bad_req("invalid_snooze", "snooze must be one of: 1h, 8h, 24h, off")),
    }
}

fn resolve_human_user_by_email(state: &AppState, email: &str) -> Option<UserId> {
    if let Ok(Some(u)) = state.db.get_user_by_email(email) {
        return (!u.is_bot).then_some(u.user_id);
    }
    let mem_u = state.session_manager.get_user_by_email(email)?;
    if sync_mem_user_to_db(state, mem_u.user_id).is_some() {
        let _ = state.db.set_user_email_verified(mem_u.user_id, email);
        return Some(mem_u.user_id);
    }
    None
}

// ---------------------------------------------------------------------------
// Route Handlers
// ---------------------------------------------------------------------------

/// `POST /api/v1/fabushi/extension-sign-in/start` (unauthenticated)
pub async fn sign_in_start(
    State(state): State<Arc<AppState>>,
    client_ip_ext: Option<Extension<ClientIp>>,
    Json(req): Json<StartExtensionSignInRequest>,
) -> Response {
    match sign_in_start_inner(&state, client_ip_ext, req) {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(resp) => resp,
    }
}

fn sign_in_start_inner(
    state: &AppState,
    client_ip_ext: Option<Extension<ClientIp>>,
    req: StartExtensionSignInRequest,
) -> ApiResult<StartExtensionSignInResponse> {
    let email = normalize_and_validate_email(&req.email)?;
    let extension_id = validate_extension_id(&req.extension_id)?;
    let client_challenge = validate_pkce_challenge(&req.client_challenge)?;
    let platform = validate_platform(req.platform.as_deref())?;

    let now_ms = Utc::now().timestamp_millis();
    let client_ip = client_ip_ext.map(|Extension(ip)| ip.0).unwrap_or_else(|| "local".to_string());
    let email_hash = sha256_hex(&email);
    if let Err(retry_after) =
        state.extension_sign_in_limiter.check_and_record_start(&client_ip, &email_hash, now_ms)
    {
        return Err(rate_limited_response(retry_after, "Too many extension sign-in attempts"));
    }

    let poll_token = random_token_b64url()?;
    let poll_token_hash = sha256_hex(&poll_token);
    let (number, choices) = generate_number_and_choices()?;
    let choices_json = serde_json::to_string(&choices).unwrap_or_else(|_| "[10,20,30]".to_string());
    let request_id = format!("esi_{}", Uuid::new_v4().simple());
    let expires_at_ms = now_ms.saturating_add(REQUEST_TTL_MS);
    let candidate_user = resolve_human_user_by_email(state, &email);

    state.db.pool().with_transaction(|tx| {
        let _ = tx.execute(
            "DELETE FROM extension_sign_in_requests WHERE expires_at_ms < ?1",
            params![now_ms.saturating_sub(STALE_PRUNE_AGE_MS)],
        );
        let mut visible_user_id: Option<i64> = None;
        if let Some(uid) = candidate_user {
            let uid_i64 = uid.raw() as i64;
            let snoozed: Option<i64> = tx.query_row(
                "SELECT snoozed_until_ms FROM extension_sign_in_snoozes WHERE user_id = ?1",
                params![uid_i64],
                |r| r.get(0),
            ).optional().map_err(db_err)?;
            if !snoozed.is_some_and(|until| until > now_ms) {
                let shown_1h: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM extension_sign_in_requests WHERE user_id = ?1 AND created_at_ms >= ?2",
                    params![uid_i64, now_ms.saturating_sub(ACCOUNT_HOURLY_WINDOW_MS)],
                    |r| r.get(0),
                ).map_err(db_err)?;
                if shown_1h < MAX_SHOWN_PER_ACCOUNT_1H {
                    tx.execute(
                        "UPDATE extension_sign_in_requests SET status = 'expired', decided_at_ms = ?1
                         WHERE user_id = ?2 AND status = 'pending'",
                        params![now_ms, uid_i64],
                    ).map_err(db_err)?;
                    visible_user_id = Some(uid_i64);
                }
            }
        }
        tx.execute(
            "INSERT INTO extension_sign_in_requests (
                id, user_id, email_hash, extension_id, client_challenge, platform,
                poll_token_hash, verification_number, choices_json, status, created_at_ms, expires_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'pending', ?10, ?11)",
            params![
                request_id, visible_user_id, email_hash, extension_id, client_challenge, platform,
                poll_token_hash, i64::from(number), choices_json, now_ms, expires_at_ms,
            ],
        ).map_err(db_err)?;
        Ok(())
    }).map_err(map_telegram_err)?;

    Ok(StartExtensionSignInResponse {
        poll_token,
        number,
        expires_at: format_rfc3339_ms(expires_at_ms),
        poll_interval_ms: POLL_INTERVAL_MS,
    })
}

/// `POST /api/v1/fabushi/extension-sign-in/poll` (unauthenticated)
pub async fn sign_in_poll(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PollExtensionSignInRequest>,
) -> Response {
    let poll_token = req.poll_token.trim();
    if poll_token.is_empty() || poll_token.len() > 256 {
        return bad_req("invalid_poll_token", "poll_token is required");
    }
    let token_hash = sha256_hex(poll_token);
    let now_ms = Utc::now().timestamp_millis();
    let fresh_code = match random_token_b64url() {
        Ok(c) => c,
        Err(r) => return r,
    };
    let fresh_code_hash = sha256_hex(&fresh_code);

    let outcome = state.db.pool().with_transaction(|tx| {
        let row: Option<(String, String, i64, Option<i64>, i64, i64)> = tx.query_row(
            "SELECT id, status, expires_at_ms, code_expires_at_ms, code_collected, code_consumed
             FROM extension_sign_in_requests WHERE poll_token_hash = ?1 LIMIT 1",
            params![token_hash],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        ).optional().map_err(db_err)?;

        let Some((id, status, expires_at_ms, code_exp, collected, consumed)) = row else {
            return Ok(PollExtensionSignInResponse::status_only("expired"));
        };
        match status.as_str() {
            "pending" if now_ms > expires_at_ms => {
                tx.execute(
                    "UPDATE extension_sign_in_requests SET status = 'expired' WHERE id = ?1 AND status = 'pending'",
                    params![id],
                ).map_err(db_err)?;
                Ok(PollExtensionSignInResponse::status_only("expired"))
            }
            "pending" => Ok(PollExtensionSignInResponse::status_only("pending")),
            "approved" => {
                let deadline = code_exp.unwrap_or(expires_at_ms);
                if collected == 0 {
                    if now_ms > deadline {
                        tx.execute(
                            "UPDATE extension_sign_in_requests SET status = 'expired'
                             WHERE id = ?1 AND status = 'approved' AND code_collected = 0",
                            params![id],
                        ).map_err(db_err)?;
                        return Ok(PollExtensionSignInResponse::status_only("expired"));
                    }
                    let updated = tx.execute(
                        "UPDATE extension_sign_in_requests SET code_collected = 1, exchange_code_hash = ?1
                         WHERE id = ?2 AND status = 'approved' AND code_collected = 0
                           AND COALESCE(code_expires_at_ms, expires_at_ms) >= ?3",
                        params![fresh_code_hash, id, now_ms],
                    ).map_err(db_err)?;
                    Ok(PollExtensionSignInResponse {
                        status: "approved".into(),
                        code: (updated == 1).then(|| fresh_code.clone()),
                    })
                } else if consumed == 0 && now_ms > deadline {
                    Ok(PollExtensionSignInResponse::status_only("expired"))
                } else {
                    Ok(PollExtensionSignInResponse::status_only("approved"))
                }
            }
            "denied" => Ok(PollExtensionSignInResponse::status_only("denied")),
            "blocked" => Ok(PollExtensionSignInResponse::status_only("blocked")),
            _ => Ok(PollExtensionSignInResponse::status_only("expired")),
        }
    });
    match outcome {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => map_telegram_err(err),
    }
}

/// `POST /api/v1/fabushi/extension-sign-in/exchange` (unauthenticated)
pub async fn sign_in_exchange(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ExchangeExtensionSignInRequest>,
) -> Response {
    match sign_in_exchange_inner(&state, req) {
        Ok(auth) => (StatusCode::OK, Json(auth)).into_response(),
        Err(resp) => resp,
    }
}

fn sign_in_exchange_inner(state: &AppState, req: ExchangeExtensionSignInRequest) -> ApiResult<AuthResponse> {
    let code = req.code.trim();
    if code.is_empty() || code.len() > 256 {
        return Err(bad_req("invalid_code", "code is required"));
    }
    let code_verifier = validate_pkce_verifier(&req.code_verifier)?;
    let extension_id = validate_extension_id(&req.extension_id)?;
    let code_hash = sha256_hex(code);
    let computed_challenge = pkce_s256_challenge(&code_verifier);
    let now_ms = Utc::now().timestamp_millis();

    let user_id = state.db.pool().with_transaction(|tx| {
        let row: Option<(String, Option<i64>, String, String, String, i64, i64, Option<i64>)> = tx.query_row(
            "SELECT id, user_id, extension_id, client_challenge, status,
                    code_collected, code_consumed, code_expires_at_ms
             FROM extension_sign_in_requests WHERE exchange_code_hash = ?1 LIMIT 1",
            params![code_hash],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)),
        ).optional().map_err(db_err)?;

        let Some((id, Some(uid), stored_ext, stored_chal, status, collected, consumed, code_exp)) = row else {
            return Ok(None);
        };
        let ext_ok = bool::from(stored_ext.as_bytes().ct_eq(extension_id.as_bytes()));
        let pkce_ok = bool::from(stored_chal.as_bytes().ct_eq(computed_challenge.as_bytes()));
        if status != "approved" || collected != 1 || consumed != 0 || now_ms > code_exp.unwrap_or(0) || !ext_ok || !pkce_ok {
            return Ok(None);
        }
        let updated = tx.execute(
            "UPDATE extension_sign_in_requests SET code_consumed = 1
             WHERE id = ?1 AND status = 'approved' AND code_collected = 1
               AND code_consumed = 0 AND code_expires_at_ms >= ?2",
            params![id, now_ms],
        ).map_err(db_err)?;
        Ok((updated == 1).then_some(UserId(uid as u64)))
    }).map_err(map_telegram_err)?
    .ok_or_else(|| err_resp(StatusCode::UNAUTHORIZED, "invalid_grant", "Invalid, expired, or consumed code"))?;

    let user = state.db.get_user(user_id).map_err(map_telegram_err)?
        .ok_or_else(|| err_resp(StatusCode::UNAUTHORIZED, "invalid_grant", "User account not found"))?;
    Ok(issue_extension_session(state, &user, &format!("chrome-extension:{extension_id}")))
}

fn issue_extension_session(
    state: &AppState,
    user: &crate::db::schema::UserRecord,
    device_name: &str,
) -> AuthResponse {
    let created_at = DateTime::from_timestamp_millis(user.created_at_ms).unwrap_or_else(Utc::now);
    let username = user.username.clone().unwrap_or_else(|| format!("user_{}", user.user_id.0));
    let account_gen = user.account_generation.max(1);
    let auth_version = state.db.get_user_split_key_auth_by_id(user.user_id).ok().flatten().map(|r| r.auth_version).unwrap_or(1);

    if let Ok((sess, token)) = state.session_store.issue_session(
        user.user_id.raw(), device_name, "chrome_extension", env!("CARGO_PKG_VERSION"), account_gen, SESSION_TTL_SECS,
    ) {
        let expires_at = DateTime::from_timestamp_millis(sess.expires_at_ms).unwrap_or_else(Utc::now);
        return AuthResponse {
            user_id: user.user_id.raw(),
            username,
            session_id: sess.session_id,
            token,
            first_name: Some(user.first_name.clone()),
            last_name: user.last_name.clone(),
            account_generation: Some(sess.account_generation),
            created_at: Some(created_at.to_rfc3339()),
            expires_at: Some(expires_at.to_rfc3339()),
            auth_version,
        };
    }
    crate::routes::issue_persistent_session(state, user, device_name)
}

/// `GET /api/v1/fabushi/extension-sign-in/requests` (`AuthBearer`)
pub async fn sign_in_list_requests(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let (now_ms, uid) = (Utc::now().timestamp_millis(), auth.user_id.raw() as i64);
    let res = state.db.pool().with_reader(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, choices_json, platform, created_at_ms, expires_at_ms
             FROM extension_sign_in_requests
             WHERE user_id = ?1 AND status = 'pending' AND expires_at_ms > ?2
             ORDER BY created_at_ms DESC",
        ).map_err(db_err)?;
        let rows = stmt.query_map(params![uid, now_ms], |r| {
            let choices_json: String = r.get(1)?;
            Ok(PendingExtensionSignInItem {
                id: r.get(0)?,
                choices: serde_json::from_str(&choices_json).unwrap_or([10, 20, 30]),
                platform: r.get(2)?,
                created_at: format_rfc3339_ms(r.get(3)?),
                expires_at: format_rfc3339_ms(r.get(4)?),
            })
        }).map_err(db_err)?;
        let requests: Vec<PendingExtensionSignInItem> = rows.collect::<Result<_, _>>().map_err(db_err)?;
        let snoozed_until_ms: Option<i64> = conn.query_row(
            "SELECT snoozed_until_ms FROM extension_sign_in_snoozes WHERE user_id = ?1 AND snoozed_until_ms > ?2",
            params![uid, now_ms],
            |r| r.get(0),
        ).optional().map_err(db_err)?;
        Ok(ListExtensionSignInRequestsResponse { requests, snoozed_until: snoozed_until_ms.map(format_rfc3339_ms) })
    });
    match res {
        Ok(body) => (StatusCode::OK, Json(body)).into_response(),
        Err(err) => map_telegram_err(err),
    }
}

/// `POST /api/v1/fabushi/extension-sign-in/requests/{id}/answer` (`AuthBearer`)
pub async fn sign_in_answer_request(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(request_id): Path<String>,
    Json(req): Json<AnswerExtensionSignInRequest>,
) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    if let Err(retry_after) =
        state.extension_sign_in_limiter.check_and_record_answer(auth.user_id.raw(), now_ms)
    {
        return rate_limited_response(retry_after, "Too many extension sign-in answer attempts");
    }
    if !(10..=99).contains(&req.number) {
        return bad_req("invalid_number", "Verification number must be between 10 and 99");
    }

    let id_clean = request_id.trim().to_string();
    let uid = auth.user_id.raw() as i64;
    let code_expires_at_ms = now_ms.saturating_add(APPROVED_CODE_TTL_MS);

    enum Outcome { NotFound, NotPending(String), Expired, Approved, Blocked }

    let outcome = state.db.pool().with_transaction(|tx| {
        let row: Option<(String, i64, i64)> = tx.query_row(
            "SELECT status, verification_number, expires_at_ms
             FROM extension_sign_in_requests WHERE id = ?1 AND user_id = ?2 LIMIT 1",
            params![id_clean, uid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).optional().map_err(db_err)?;

        let Some((status, verification_number, expires_at_ms)) = row else {
            return Ok(Outcome::NotFound);
        };
        if status != "pending" {
            return Ok(Outcome::NotPending(status));
        }
        if now_ms > expires_at_ms {
            tx.execute(
                "UPDATE extension_sign_in_requests SET status = 'expired', decided_at_ms = ?1
                 WHERE id = ?2 AND user_id = ?3 AND status = 'pending'",
                params![now_ms, id_clean, uid],
            ).map_err(db_err)?;
            return Ok(Outcome::Expired);
        }
        if i64::from(req.number) == verification_number {
            tx.execute(
                "UPDATE extension_sign_in_requests
                 SET status = 'approved', approved_at_ms = ?1, code_expires_at_ms = ?2, decided_at_ms = ?1
                 WHERE id = ?3 AND user_id = ?4 AND status = 'pending'",
                params![now_ms, code_expires_at_ms, id_clean, uid],
            ).map_err(db_err)?;
            Ok(Outcome::Approved)
        } else {
            tx.execute(
                "UPDATE extension_sign_in_requests SET status = 'blocked', decided_at_ms = ?1
                 WHERE id = ?2 AND user_id = ?3 AND status = 'pending'",
                params![now_ms, id_clean, uid],
            ).map_err(db_err)?;
            Ok(Outcome::Blocked)
        }
    });
    match outcome {
        Ok(Outcome::Approved) => (StatusCode::OK, Json(AnswerExtensionSignInResponse { ok: true, status: "approved".into() })).into_response(),
        Ok(Outcome::Blocked) => (StatusCode::OK, Json(AnswerExtensionSignInResponse { ok: false, status: "blocked".into() })).into_response(),
        Ok(Outcome::NotFound) => err_resp(StatusCode::NOT_FOUND, "not_found", "Extension sign-in request not found"),
        Ok(Outcome::Expired) => err_resp(StatusCode::GONE, "request_expired", "Extension sign-in request has expired"),
        Ok(Outcome::NotPending(st)) => err_resp(StatusCode::CONFLICT, "request_not_pending", &format!("Request is already `{st}`")),
        Err(err) => map_telegram_err(err),
    }
}

/// `POST /api/v1/fabushi/extension-sign-in/requests/{id}/deny` (`AuthBearer`)
pub async fn sign_in_deny_request(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(request_id): Path<String>,
    body: Bytes,
) -> Response {
    let req: DenyExtensionSignInRequest = if body.is_empty() {
        DenyExtensionSignInRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => return bad_req("invalid_json", &format!("Malformed JSON request body: {e}")),
        }
    };
    let snooze_action = match parse_snooze_duration_ms(req.snooze.as_deref()) {
        Ok(v) => v,
        Err(r) => return r,
    };

    let id_clean = request_id.trim().to_string();
    let uid = auth.user_id.raw() as i64;
    let now_ms = Utc::now().timestamp_millis();

    enum Outcome { NotFound, NotPending(String), Denied(Option<i64>) }

    let outcome = state.db.pool().with_transaction(|tx| {
        let row: Option<String> = tx.query_row(
            "SELECT status FROM extension_sign_in_requests WHERE id = ?1 AND user_id = ?2 LIMIT 1",
            params![id_clean, uid],
            |r| r.get(0),
        ).optional().map_err(db_err)?;

        let Some(status) = row else { return Ok(Outcome::NotFound); };
        if status != "pending" { return Ok(Outcome::NotPending(status)); }

        tx.execute(
            "UPDATE extension_sign_in_requests SET status = 'denied', decided_at_ms = ?1
             WHERE id = ?2 AND user_id = ?3 AND status = 'pending'",
            params![now_ms, id_clean, uid],
        ).map_err(db_err)?;

        let resulting_snooze = match snooze_action {
            Some(Some(duration_ms)) => {
                let until_ms = now_ms.saturating_add(duration_ms);
                tx.execute(
                    "INSERT INTO extension_sign_in_snoozes (user_id, snoozed_until_ms, updated_at_ms)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(user_id) DO UPDATE SET
                         snoozed_until_ms = excluded.snoozed_until_ms,
                         updated_at_ms = excluded.updated_at_ms",
                    params![uid, until_ms, now_ms],
                ).map_err(db_err)?;
                Some(until_ms)
            }
            Some(None) => {
                tx.execute("DELETE FROM extension_sign_in_snoozes WHERE user_id = ?1", params![uid])
                    .map_err(db_err)?;
                None
            }
            None => tx.query_row(
                "SELECT snoozed_until_ms FROM extension_sign_in_snoozes
                 WHERE user_id = ?1 AND snoozed_until_ms > ?2",
                params![uid, now_ms],
                |r| r.get(0),
            ).optional().map_err(db_err)?,
        };
        Ok(Outcome::Denied(resulting_snooze))
    });
    match outcome {
        Ok(Outcome::Denied(until_ms)) => (
            StatusCode::OK,
            Json(DenyExtensionSignInResponse {
                ok: true,
                status: "denied".into(),
                snoozed_until: until_ms.map(format_rfc3339_ms),
            }),
        ).into_response(),
        Ok(Outcome::NotFound) => err_resp(StatusCode::NOT_FOUND, "not_found", "Extension sign-in request not found"),
        Ok(Outcome::NotPending(st)) => err_resp(StatusCode::CONFLICT, "request_not_pending", &format!("Request is already `{st}`")),
        Err(err) => map_telegram_err(err),
    }
}

/// `DELETE /api/v1/fabushi/extension-sign-in/snooze` (`AuthBearer`)
pub async fn sign_in_clear_snooze(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let uid = auth.user_id.raw() as i64;
    let res = state.db.pool().with_writer(|conn| {
        conn.execute("DELETE FROM extension_sign_in_snoozes WHERE user_id = ?1", params![uid])
            .map_err(db_err)?;
        Ok(())
    });
    match res {
        Ok(()) => (StatusCode::OK, Json(ClearSnoozeResponse { ok: true, snoozed_until: None })).into_response(),
        Err(err) => map_telegram_err(err),
    }
}
