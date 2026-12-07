//! Standalone HTTP service for the 全球法布施 (`@fabushi_bot/fabushi`) Mini App.
//!
//! Operates as an independent third-party Mini App service per Telegram Mini Apps architecture:
//! - Owns its own SQLite database (`fabushi_profiles`, `fabushi_transfer_logs`, etc.)
//! - Verifies `X-Telegram-Init-Data` using standard Telegram `WebAppData` HMAC-SHA256 with `bot_token`
//! - Sends bot DM receipts strictly via standard `POST {im_server_url}/bot{bot_token}/sendMessage`

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::{DefaultBodyLimit, FromRequestParts, Path as AxumPath, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};

const AGENT_ACTION_MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::countries::all_countries;
use crate::manifest::{
    fabushi_miniapp_capability_manifest, find_dharma_package_fuzzy, find_sutra_fuzzy,
    normalize_scripture_query, resolve_country_targets,
};
use crate::state::{
    dharma_ai_fallback_reply, AiChatMessage, HttpResponsePayload, LockedPractice, UserProfileDto,
};
use crate::storage;
use crate::sutras::{all_dharma_packages, all_sutras, format_leaderboard_bytes, sutra_by_title};

const DEFAULT_AI_SYSTEM_PROMPT: &str = "\
你现在是「全球法布施 (@fabushi_bot)」小程序内的慈悲修行助手。\
请以温和、恭敬、简明、正念的语言回答用户的佛法修行、诵经、禅修与全球法布施问题，\
适当引用经典原文或日常修行建议。切勿编造虚假的实时数据。";

#[derive(Debug, Clone)]
pub struct FabushiServerConfig {
    pub im_server_url: String,
    pub bot_token: String,
    pub bot_username: String,
    pub short_name: String,
    pub db_path: PathBuf,
    pub ai_base_url: Option<String>,
    pub ai_api_key: Option<String>,
    pub ai_model: Option<String>,
}

impl Default for FabushiServerConfig {
    fn default() -> Self {
        Self {
            im_server_url: "http://127.0.0.1:8080".to_string(),
            bot_token: String::new(),
            bot_username: "fabushi_bot".to_string(),
            short_name: "fabushi".to_string(),
            db_path: PathBuf::from("fabushi_miniapp.db"),
            ai_base_url: None,
            ai_api_key: None,
            ai_model: None,
        }
    }
}

pub struct FabushiServerState {
    pub db: Mutex<Connection>,
    pub http: reqwest::Client,
    pub sdk_js_cache: RwLock<Option<String>>,
    pub config: FabushiServerConfig,
    loop_notify: Arc<tokio::sync::Notify>,
    loop_shutdown: Arc<AtomicBool>,
    loop_worker_started: AtomicBool,
}

impl Drop for FabushiServerState {
    fn drop(&mut self) {
        self.loop_shutdown.store(true, Ordering::Release);
        self.loop_notify.notify_one();
    }
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

impl FabushiServerState {
    pub fn open(mut config: FabushiServerConfig) -> Result<Self, String> {
        config.im_server_url = config.im_server_url.trim().trim_end_matches('/').to_string();
        config.bot_token = config.bot_token.trim().to_string();
        config.bot_username = config.bot_username.trim().trim_start_matches('@').to_string();
        config.short_name = config.short_name.trim().to_string();

        let conn = if config.db_path == Path::new(":memory:") {
            Connection::open_in_memory().map_err(|e| format!("open in-memory db: {e}"))?
        } else {
            if let Some(parent) = config.db_path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("create db parent dir {}: {e}", parent.display()))?;
            }
            let c = Connection::open(&config.db_path)
                .map_err(|e| format!("open db {}: {e}", config.db_path.display()))?;
            let _ = c.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;");
            c
        };
        storage::init_fabushi_tables(&conn).map_err(|e| format!("initialize fabushi tables: {e}"))?;

        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| format!("build reqwest client: {e}"))?;

        Ok(Self {
            db: Mutex::new(conn),
            http,
            sdk_js_cache: RwLock::new(None),
            config,
            loop_notify: Arc::new(tokio::sync::Notify::new()),
            loop_shutdown: Arc::new(AtomicBool::new(false)),
            loop_worker_started: AtomicBool::new(false),
        })
    }

    fn db_lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Processes all currently due persistent background Dharma loop jobs once and sends final
/// cumulative Bot API DM receipts for any jobs that reached `max_rounds`.
pub async fn process_due_loop_jobs_once(state: &FabushiServerState) -> usize {
    let now_ms = now_epoch_ms();
    let due_jobs = {
        let conn = state.db_lock();
        storage::list_due_dharma_loop_jobs(&conn, now_ms, 50).unwrap_or_default()
    };
    let mut processed = 0usize;
    for due in due_jobs {
        let advanced = {
            let conn = state.db_lock();
            storage::advance_dharma_loop_job_round(&conn, due.id)
        };
        match advanced {
            Ok(Some((job, tr, just_completed))) => {
                processed = processed.saturating_add(1);
                if just_completed {
                    let targets_label = format_targets_label(&job.target_countries);
                    let receipt = format!(
                        "🌍 **全球法布施后台循环功德圆满**\n• 布施内容：《{}》\n• 送达节点：{}\n• 完成轮次：共 {} 轮（{} 束法光，本次累计 {}）\n• 账户总法布施：{}（共 {} 次）\n愿法音遍传十方，一切有情同沾法喜 🙏",
                        job.content_title,
                        targets_label,
                        job.completed_rounds,
                        job.total_session_beams,
                        format_leaderboard_bytes(job.total_session_bytes),
                        format_leaderboard_bytes(tr.total_transfer_bytes),
                        tr.total_transfer_count,
                    );
                    send_bot_api_dm_receipt(state, job.user_id, &receipt).await;
                }
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(job_id = due.id, error = %err, "Failed advancing background Dharma loop job");
            }
        }
    }
    processed
}

/// Idempotently spawns the lightweight background Tokio loop worker for `fabushi_loop_jobs`.
/// Uses a `Weak<FabushiServerState>` so dropping the server state cleanly terminates the worker.
pub fn spawn_background_loop_worker(state: &Arc<FabushiServerState>) {
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    if state
        .loop_worker_started
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    let weak: Weak<FabushiServerState> = Arc::downgrade(state);
    let notify = Arc::clone(&state.loop_notify);
    let shutdown = Arc::clone(&state.loop_shutdown);
    tokio::spawn(async move {
        let mut stall_backoff_ms: u64 = 0;
        while !shutdown.load(Ordering::Acquire) {
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let Some(st) = weak.upgrade() else {
                break;
            };
            let processed = process_due_loop_jobs_once(&st).await;
            let next_due_opt = {
                let conn = st.db_lock();
                storage::next_active_loop_due_ms(&conn).ok().flatten()
            };
            drop(st);
            if shutdown.load(Ordering::Acquire) {
                break;
            }
            match next_due_opt {
                None => {
                    stall_backoff_ms = 0;
                    notified.await;
                }
                Some(due_ms) => {
                    let now_ms = now_epoch_ms();
                    let raw_delta_ms = due_ms.saturating_sub(now_ms);
                    let wait_ms = if raw_delta_ms <= 0 && processed == 0 {
                        stall_backoff_ms = if stall_backoff_ms == 0 {
                            250
                        } else {
                            (stall_backoff_ms.saturating_mul(2)).min(30_000)
                        };
                        stall_backoff_ms
                    } else {
                        stall_backoff_ms = 0;
                        raw_delta_ms.clamp(50, 86_400_000) as u64
                    };
                    tokio::select! {
                        _ = notified => {},
                        _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {},
                    }
                }
            }
        }
    });
}

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn sha256_slices(chunks: &[&[u8]]) -> [u8; 32] {
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let (mut block, mut len, mut total_bits) = ([0u8; 64], 0usize, 0u64);
    let compress = |st: &mut [u32; 8], blk: &[u8; 64]| {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([blk[i * 4], blk[i * 4 + 1], blk[i * 4 + 2], blk[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *st;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let t1 = h.wrapping_add(s1).wrapping_add((e & f) ^ ((!e) & g)).wrapping_add(SHA256_K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let t2 = s0.wrapping_add((a & b) ^ (a & c) ^ (b & c));
            h = g; g = f; f = e; e = d.wrapping_add(t1); d = c; c = b; b = a; a = t1.wrapping_add(t2);
        }
        for (s, v) in st.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *s = s.wrapping_add(v);
        }
    };
    for &chunk in chunks {
        total_bits = total_bits.wrapping_add((chunk.len() as u64) * 8);
        let mut rest = chunk;
        while !rest.is_empty() {
            let take = (64 - len).min(rest.len());
            block[len..len + take].copy_from_slice(&rest[..take]);
            len += take;
            rest = &rest[take..];
            if len == 64 {
                compress(&mut state, &block);
                len = 0;
            }
        }
    }
    block[len] = 0x80;
    len += 1;
    if len > 56 {
        block[len..64].fill(0);
        compress(&mut state, &block);
        len = 0;
    }
    block[len..56].fill(0);
    block[56..64].copy_from_slice(&total_bits.to_be_bytes());
    compress(&mut state, &block);
    let mut out = [0u8; 32];
    for (i, word) in state.iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        k_block[..32].copy_from_slice(&sha256_slices(&[key]));
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }
    let inner = sha256_slices(&[&ipad, data]);
    sha256_slices(&[&opad, &inner])
}

fn ct_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= std::hint::black_box(x ^ y);
    }
    std::hint::black_box(diff) == 0
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_component(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn bytes_to_lower_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Verifies standard Telegram WebApp `initData` HMAC-SHA256 using `bot_token`.
pub fn verify_telegram_init_data(
    bot_token: &str,
    init_data_raw: &str,
) -> Result<BTreeMap<String, String>, String> {
    if bot_token.trim().is_empty() {
        return Err("Server bot_token is not configured".to_string());
    }
    let mut params = BTreeMap::new();
    let mut provided_hash: Option<String> = None;

    for pair in init_data_raw.trim().trim_start_matches('?').split('&').filter(|p| !p.is_empty()) {
        let (raw_k, raw_v) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_decode_component(raw_k);
        let val = percent_decode_component(raw_v);
        if key == "hash" {
            provided_hash = Some(val);
        } else {
            params.insert(key, val);
        }
    }

    let provided_lower = provided_hash
        .ok_or_else(|| "initData missing hash".to_string())?
        .to_ascii_lowercase();
    if provided_lower.len() != 64 {
        return Err("initData hash length is invalid".to_string());
    }

    let data_check_string = params.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("\n");
    let secret_key = hmac_sha256(b"WebAppData", bot_token.as_bytes());
    let expected = bytes_to_lower_hex(&hmac_sha256(&secret_key, data_check_string.as_bytes()));

    if !ct_eq_bytes(provided_lower.as_bytes(), expected.as_bytes()) {
        return Err("initData HMAC-SHA256 verification failed".to_string());
    }
    params.insert("hash".to_string(), provided_lower);
    Ok(params)
}

#[derive(Clone, Debug)]
pub struct FabushiInitDataAuth {
    pub user_id: i64,
    pub username: String,
    pub display_name: String,
}

fn err_json(status: StatusCode, code: &str, msg: &str) -> (StatusCode, Json<Value>) {
    (status, Json(json!({ "type": "error", "error": code, "message": msg })))
}

fn err_response(status: StatusCode, code: &str, msg: &str) -> Response {
    err_json(status, code, msg).into_response()
}

fn ok_payload(payload: HttpResponsePayload) -> Response {
    (StatusCode::OK, Json(payload)).into_response()
}

fn extract_init_data_from_headers(headers: &HeaderMap) -> Option<String> {
    if let Some(raw) = headers
        .get("x-telegram-init-data")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(raw.to_string());
    }
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .and_then(|a| a.strip_prefix("tma ").or_else(|| a.strip_prefix("TMA ")))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn extract_init_data_header(parts: &Parts) -> Option<String> {
    extract_init_data_from_headers(&parts.headers)
}

fn parse_init_data_user(params: &BTreeMap<String, String>) -> Option<(i64, String, String)> {
    let user_val: Value = serde_json::from_str(params.get("user")?).ok()?;
    let id = user_val.get("id").and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_u64().and_then(|u| i64::try_from(u).ok()))
            .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
    })?;
    if id <= 0 {
        return None;
    }
    let field = |k: &str| user_val.get(k).and_then(Value::as_str).map(str::trim).unwrap_or("");
    let username = match field("username") {
        "" => format!("user_{id}"),
        s => s.to_string(),
    };
    let (first, last) = (field("first_name"), field("last_name"));
    let display = match (first.is_empty(), last.is_empty()) {
        (false, false) => format!("{first} {last}"),
        (false, true) => first.to_string(),
        (true, false) => last.to_string(),
        (true, true) => username.clone(),
    };
    Some((id, username, display))
}

impl FromRequestParts<Arc<FabushiServerState>> for FabushiInitDataAuth {
    type Rejection = (StatusCode, Json<Value>);

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<FabushiServerState>,
    ) -> Result<Self, Self::Rejection> {
        let Some(raw) = extract_init_data_header(parts) else {
            return Err(err_json(StatusCode::UNAUTHORIZED, "missing_init_data", "Missing X-Telegram-Init-Data header"));
        };
        let Ok(parsed) = verify_telegram_init_data(&state.config.bot_token, &raw) else {
            return Err(err_json(StatusCode::UNAUTHORIZED, "invalid_init_data", "Invalid or expired X-Telegram-Init-Data HMAC signature"));
        };
        let Some((user_id, username, display_name)) = parse_init_data_user(&parsed) else {
            return Err(err_json(StatusCode::UNAUTHORIZED, "missing_init_data_user", "Signed X-Telegram-Init-Data does not contain a valid user payload"));
        };
        Ok(FabushiInitDataAuth { user_id, username, display_name })
    }
}

fn ensure_fabushi_user(state: &FabushiServerState, auth: &FabushiInitDataAuth) -> Result<UserProfileDto, String> {
    let is_admin = matches!(auth.username.as_str(), "fabushi_official_publisher" | "admin") || auth.user_id == 1;
    let conn = state.db_lock();
    storage::ensure_profile(&conn, auth.user_id, &auth.username, &auth.display_name, "", is_admin)
        .map_err(|e| e.to_string())
}

/// Sends a receipt DM back to the user exclusively via standard Telegram Bot HTTP API `/bot{token}/sendMessage`.
async fn send_bot_api_dm_receipt(state: &FabushiServerState, user_id: i64, text: &str) {
    let (token, base, trimmed) = (
        state.config.bot_token.trim(),
        state.config.im_server_url.trim().trim_end_matches('/'),
        text.trim(),
    );
    if token.is_empty() || base.is_empty() || trimmed.is_empty() {
        return;
    }
    let body = json!({
        "chat_id": user_id,
        "text": trimmed,
        "reply_markup": {
            "inline_keyboard": [[{
                "text": "🪷 打开 全球法布施",
                "web_app": {
                    "url": format!("gpui-miniapp://{}/{}", state.config.bot_username, state.config.short_name)
                }
            }]]
        }
    });
    match state.http.post(format!("{base}/bot{token}/sendMessage")).json(&body).send().await {
        Ok(resp) if !resp.status().is_success() => {
            let status = resp.status();
            let err_body = resp.text().await.unwrap_or_default();
            tracing::debug!(user_id, %status, err_body, "Bot API sendMessage receipt not delivered");
        }
        Err(err) => tracing::warn!(user_id, error = %err, "Failed to send Bot API DM receipt"),
        Ok(_) => {}
    }
}

fn format_targets_label(targets: &[String]) -> String {
    if targets.is_empty() || targets.iter().any(|c| c.eq_ignore_ascii_case("ALL")) {
        "全球所有节点".to_string()
    } else if targets.len() <= 4 {
        targets.join(", ")
    } else {
        format!("{} 等 {} 个国家/地区", targets[..3].join(", "), targets.len())
    }
}

async fn health_handler() -> Response {
    (StatusCode::OK, Json(json!({ "ok": true, "service": "fabushi_miniapp_server" }))).into_response()
}

async fn serve_index() -> Response {
    Html(crate::hosted_bundle_html()).into_response()
}

async fn serve_telegram_sdk_proxy(State(state): State<Arc<FabushiServerState>>) -> Response {
    if let Some(cached) = state.sdk_js_cache.read().unwrap_or_else(|e| e.into_inner()).clone() {
        return (StatusCode::OK, [(header::CONTENT_TYPE, "application/javascript; charset=utf-8")], cached).into_response();
    }
    let base = state.config.im_server_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return err_response(StatusCode::BAD_GATEWAY, "im_server_url_missing", "IM server URL is not configured");
    }
    match state.http.get(format!("{base}/js/telegram-web-app.js")).send().await {
        Ok(resp) if resp.status().is_success() => match resp.text().await {
            Ok(js) if !js.trim().is_empty() => {
                *state.sdk_js_cache.write().unwrap_or_else(|e| e.into_inner()) = Some(js.clone());
                (StatusCode::OK, [(header::CONTENT_TYPE, "application/javascript; charset=utf-8")], js).into_response()
            }
            _ => err_response(StatusCode::BAD_GATEWAY, "empty_sdk", "Empty telegram-web-app.js from IM server"),
        },
        Ok(resp) => err_response(StatusCode::BAD_GATEWAY, "sdk_fetch_failed", &format!("IM server returned {} for /js/telegram-web-app.js", resp.status())),
        Err(err) => err_response(StatusCode::BAD_GATEWAY, "sdk_fetch_failed", &format!("Failed to fetch /js/telegram-web-app.js from IM server: {err}")),
    }
}

async fn serve_app_wasm() -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/wasm"), (header::CACHE_CONTROL, "no-cache")],
        crate::app_wasm_bytes(),
    )
        .into_response()
}

async fn serve_asset(AxumPath(name): AxumPath<String>) -> Response {
    match crate::asset_bytes(name.trim().trim_start_matches('/')) {
        Some((bytes, ct)) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, ct), (header::CACHE_CONTROL, "public, max-age=300")],
            bytes,
        )
            .into_response(),
        None => err_response(StatusCode::NOT_FOUND, "asset_not_found", "Mini App asset not found"),
    }
}

async fn bootstrap_handler(auth: FabushiInitDataAuth, State(state): State<Arc<FabushiServerState>>) -> Response {
    let profile = match ensure_fabushi_user(&state, &auth) {
        Ok(p) => p,
        Err(e) => return err_response(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &e),
    };
    let bundle = {
        let conn = state.db_lock();
        storage::get_bootstrap_bundle(&conn, auth.user_id, &profile.username, &profile.display_name, &profile.avatar_url, profile.is_admin)
    };
    match bundle {
        Ok(b) => ok_payload(HttpResponsePayload::Bootstrap {
            profile: b.profile,
            locked_practice: b.locked_practice,
            leaderboard: b.leaderboard,
            practice_leaderboard: b.practice_leaderboard,
            practice_records: b.practice_records,
            practice_stats: b.practice_stats,
            unlocked_achievement_ids: b.unlocked_achievement_ids,
            online_global_sending_count: b.online_global_sending_count,
            online_zen_room_count: b.online_zen_room_count,
        }),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
pub struct TransferRequest {
    pub content_title: String,
    #[serde(default = "default_content_kind")]
    pub content_kind: String,
    #[serde(default = "default_target_countries")]
    pub target_countries: Vec<String>,
    #[serde(default)]
    pub bytes_sent: u64,
    #[serde(default)]
    pub beam_count: u32,
    #[serde(default = "default_true")]
    pub notify_receipt: bool,
    #[serde(default)]
    pub receipt_only: bool,
    #[serde(default)]
    pub session_bytes: Option<u64>,
    #[serde(default)]
    pub session_beams: Option<u32>,
}

fn default_content_kind() -> String { "sutra".to_string() }
fn default_target_countries() -> Vec<String> { vec!["ALL".to_string()] }
fn default_true() -> bool { true }
fn default_records_limit() -> usize { 100 }
fn default_vip_plan() -> String { "yearly".to_string() }
fn default_leaderboard_kind() -> String { "global".to_string() }
fn default_leaderboard_limit() -> usize { 50 }
fn default_activity_type() -> String { "global_sending".to_string() }

async fn record_transfer_handler(
    auth: FabushiInitDataAuth,
    State(state): State<Arc<FabushiServerState>>,
    Json(req): Json<TransferRequest>,
) -> Response {
    let title = req.content_title.trim();
    if title.is_empty() {
        return err_response(StatusCode::BAD_REQUEST, "bad_request", "content_title must not be empty");
    }
    if let Err(e) = ensure_fabushi_user(&state, &auth) {
        return err_response(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &e);
    }
    let targets = if req.target_countries.is_empty() { default_target_countries() } else { req.target_countries };
    let beams = if req.beam_count > 0 { req.beam_count } else { targets.len().max(1) as u32 };
    let bytes = if req.bytes_sent > 0 {
        req.bytes_sent
    } else {
        sutra_by_title(title).map(|s| s.content.len() as u64).unwrap_or(1024).saturating_mul(beams as u64).max(1024)
    };
    let kind = match req.content_kind.trim() { "" => "sutra", k => k };

    let (res, display_bytes, display_beams) = if req.receipt_only {
        let query_res = {
            let conn = state.db_lock();
            storage::get_profile(&conn, auth.user_id).and_then(|profile| {
                Ok(storage::TransferRecordResult {
                    total_transfer_bytes: profile.total_transfer_bytes,
                    total_transfer_count: profile.total_transfer_count,
                    leaderboard: storage::get_global_leaderboard(&conn, auth.user_id, 50)?,
                })
            })
        };
        (query_res, req.session_bytes.unwrap_or(req.bytes_sent).max(1024), req.session_beams.unwrap_or(req.beam_count).max(1))
    } else {
        let rec_res = {
            let conn = state.db_lock();
            storage::record_transfer(&conn, auth.user_id, title, kind, &targets, bytes, beams)
        };
        (rec_res, req.session_bytes.filter(|&v| v > 0).unwrap_or(bytes), req.session_beams.filter(|&v| v > 0).unwrap_or(beams))
    };

    match res {
        Ok(tr) => {
            if req.notify_receipt {
                let receipt = format!(
                    "🌍 **全球法布施功德回执**\n• 布施内容：《{}》\n• 送达节点：{}（{} 束法光，本次 {}）\n• 累计法布施：{}（共 {} 次）\n愿法音遍传十方，一切有情同沾法喜 🙏",
                    title, format_targets_label(&targets), display_beams,
                    format_leaderboard_bytes(display_bytes), format_leaderboard_bytes(tr.total_transfer_bytes), tr.total_transfer_count
                );
                send_bot_api_dm_receipt(&state, auth.user_id, &receipt).await;
            }
            ok_payload(HttpResponsePayload::TransferRecorded {
                total_transfer_bytes: tr.total_transfer_bytes,
                total_transfer_count: tr.total_transfer_count,
                leaderboard: Some(tr.leaderboard),
            })
        }
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
pub struct PracticeSessionRequest {
    #[serde(alias = "sutra_name")]
    pub sutra: String,
    #[serde(default)]
    pub duration_minutes: u32,
    #[serde(default)]
    pub chant_count: u32,
    #[serde(default)]
    pub start_time_ms: Option<i64>,
    #[serde(default)]
    pub end_time_ms: Option<i64>,
    #[serde(default)]
    pub notes: Option<String>,
}

async fn practice_session_handler(
    auth: FabushiInitDataAuth,
    State(state): State<Arc<FabushiServerState>>,
    Json(req): Json<PracticeSessionRequest>,
) -> Response {
    let sutra = req.sutra.trim();
    if sutra.is_empty() {
        return err_response(StatusCode::BAD_REQUEST, "bad_request", "sutra must not be empty");
    }
    if let Err(e) = ensure_fabushi_user(&state, &auth) {
        return err_response(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &e);
    }
    let res = {
        let conn = state.db_lock();
        storage::record_practice_session(
            &conn, auth.user_id, sutra, req.duration_minutes, req.chant_count,
            req.start_time_ms, req.end_time_ms, req.notes.as_deref(),
        )
    };
    match res {
        Ok(ps) => {
            let notes_suffix = ps.record.notes.as_deref().map(|n| format!("\n• 修行感悟：{n}")).unwrap_or_default();
            let receipt = format!(
                "🪷 **禅室共修功德回执**\n• 修行功课：《{}》\n• 本次记录：诵持 {} 遍 · {} 分钟\n• 累计共修：{} 次 · 连续 {} 天{}\n随喜赞叹，愿以此功德庄严佛净土 🙏",
                ps.record.sutra_name, ps.record.chant_count, ps.record.duration_minutes,
                ps.profile.total_practice_sessions, ps.profile.consecutive_days, notes_suffix
            );
            send_bot_api_dm_receipt(&state, auth.user_id, &receipt).await;
            ok_payload(HttpResponsePayload::PracticeSessionSaved {
                record: ps.record,
                practice_stats: ps.practice_stats,
                profile: ps.profile,
            })
        }
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
pub struct PracticeRecordsQuery {
    #[serde(default = "default_records_limit")]
    pub limit: usize,
    #[serde(default)]
    pub offset: usize,
}

#[derive(Debug, Deserialize)]
pub struct ManualPracticeRecordRequest {
    #[serde(default)]
    pub id: Option<i64>,
    pub sutra_name: String,
    #[serde(default)]
    pub chant_count: u32,
    #[serde(default)]
    pub duration_minutes: u32,
    #[serde(default)]
    pub record_date: String,
    #[serde(default)]
    pub local_time: String,
    #[serde(default)]
    pub notes: Option<String>,
}

fn practice_records_response(
    res: rusqlite::Result<Option<(Vec<crate::state::PracticeRecordDto>, crate::state::PracticeStatsDto)>>,
) -> Response {
    match res {
        Ok(Some((practice_records, practice_stats))) => {
            ok_payload(HttpResponsePayload::PracticeRecordsRefreshed { practice_records, practice_stats })
        }
        Ok(None) => err_response(StatusCode::NOT_FOUND, "not_found", "Practice record not found"),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &e.to_string()),
    }
}

async fn list_practice_records_handler(
    auth: FabushiInitDataAuth,
    State(state): State<Arc<FabushiServerState>>,
    Query(q): Query<PracticeRecordsQuery>,
) -> Response {
    if let Err(e) = ensure_fabushi_user(&state, &auth) {
        return err_response(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &e);
    }
    let conn = state.db_lock();
    let res = storage::list_practice_records(&conn, auth.user_id, q.limit.clamp(1, 500), q.offset)
        .and_then(|records| Ok(Some((records, storage::compute_practice_stats(&conn, auth.user_id)?))));
    practice_records_response(res)
}

async fn create_practice_record_handler(
    auth: FabushiInitDataAuth,
    State(state): State<Arc<FabushiServerState>>,
    Json(req): Json<ManualPracticeRecordRequest>,
) -> Response {
    let sutra = req.sutra_name.trim();
    if sutra.is_empty() {
        return err_response(StatusCode::BAD_REQUEST, "bad_request", "sutra_name must not be empty");
    }
    if let Err(e) = ensure_fabushi_user(&state, &auth) {
        return err_response(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &e);
    }
    let conn = state.db_lock();
    let res = storage::create_manual_practice_record(
        &conn, auth.user_id, sutra, req.chant_count, req.duration_minutes,
        &req.record_date, &req.local_time, req.notes.as_deref(),
    )
    .and_then(|(_, stats)| Ok(Some((storage::list_practice_records(&conn, auth.user_id, 100, 0)?, stats))));
    practice_records_response(res)
}

async fn update_practice_record_by_id(
    auth: FabushiInitDataAuth,
    State(state): State<Arc<FabushiServerState>>,
    AxumPath(id): AxumPath<i64>,
    Json(req): Json<ManualPracticeRecordRequest>,
) -> Response {
    update_practice_record_impl(&auth, &state, id, req)
}

async fn update_practice_record_body(
    auth: FabushiInitDataAuth,
    State(state): State<Arc<FabushiServerState>>,
    Json(req): Json<ManualPracticeRecordRequest>,
) -> Response {
    let Some(id) = req.id else {
        return err_response(StatusCode::BAD_REQUEST, "bad_request", "record id is required");
    };
    update_practice_record_impl(&auth, &state, id, req)
}

fn update_practice_record_impl(
    auth: &FabushiInitDataAuth,
    state: &FabushiServerState,
    id: i64,
    req: ManualPracticeRecordRequest,
) -> Response {
    let sutra = req.sutra_name.trim();
    if sutra.is_empty() {
        return err_response(StatusCode::BAD_REQUEST, "bad_request", "sutra_name must not be empty");
    }
    if let Err(e) = ensure_fabushi_user(state, auth) {
        return err_response(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &e);
    }
    let conn = state.db_lock();
    let res = storage::update_practice_record(
        &conn, auth.user_id, id, sutra, req.chant_count, req.duration_minutes,
        &req.record_date, &req.local_time, req.notes.as_deref(),
    )
    .and_then(|updated| match updated {
        None => Ok(None),
        Some(_) => Ok(Some((
            storage::list_practice_records(&conn, auth.user_id, 100, 0)?,
            storage::compute_practice_stats(&conn, auth.user_id)?,
        ))),
    });
    practice_records_response(res)
}

async fn delete_practice_record_handler(
    auth: FabushiInitDataAuth,
    State(state): State<Arc<FabushiServerState>>,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    if let Err(e) = ensure_fabushi_user(&state, &auth) {
        return err_response(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &e);
    }
    let conn = state.db_lock();
    let res = storage::delete_practice_record(&conn, auth.user_id, id).and_then(|(deleted, stats)| {
        if !deleted {
            return Ok(None);
        }
        Ok(Some((storage::list_practice_records(&conn, auth.user_id, 100, 0)?, stats)))
    });
    practice_records_response(res)
}

async fn get_profile_handler(auth: FabushiInitDataAuth, State(state): State<Arc<FabushiServerState>>) -> Response {
    let profile = match ensure_fabushi_user(&state, &auth) {
        Ok(p) => p,
        Err(e) => return err_response(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &e),
    };
    let locked_practice = storage::get_locked_practice(&state.db_lock(), auth.user_id).ok().flatten();
    ok_payload(HttpResponsePayload::ProfileUpdated { profile, locked_practice })
}

#[derive(Debug, Deserialize)]
pub struct UpdateProfileRequest {
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub bio: Option<String>,
    #[serde(default)]
    pub locked_practice: Option<LockedPractice>,
    #[serde(default)]
    pub locale: Option<String>,
}

async fn update_profile_handler(
    auth: FabushiInitDataAuth,
    State(state): State<Arc<FabushiServerState>>,
    Json(req): Json<UpdateProfileRequest>,
) -> Response {
    if let Err(e) = ensure_fabushi_user(&state, &auth) {
        return err_response(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &e);
    }
    match storage::update_profile(
        &state.db_lock(), auth.user_id, req.display_name.as_deref(),
        req.bio.as_deref(), req.locked_practice.as_ref(), req.locale.as_deref(),
    ) {
        Ok((profile, locked_practice)) => ok_payload(HttpResponsePayload::ProfileUpdated { profile, locked_practice }),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
pub struct ActivateMembershipRequest {
    #[serde(default = "default_vip_plan")]
    pub plan: String,
}

async fn activate_membership_handler(
    auth: FabushiInitDataAuth,
    State(state): State<Arc<FabushiServerState>>,
    Json(req): Json<ActivateMembershipRequest>,
) -> Response {
    if let Err(e) = ensure_fabushi_user(&state, &auth) {
        return err_response(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &e);
    }
    match storage::activate_membership(&state.db_lock(), auth.user_id, &req.plan) {
        Ok(profile) => ok_payload(HttpResponsePayload::MembershipActivated { profile }),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
pub struct FollowRequest {
    pub target_username: String,
}

async fn follow_handler(
    auth: FabushiInitDataAuth,
    State(state): State<Arc<FabushiServerState>>,
    Json(req): Json<FollowRequest>,
) -> Response {
    let target = req.target_username.trim();
    if target.is_empty() {
        return err_response(StatusCode::BAD_REQUEST, "bad_request", "target_username must not be empty");
    }
    if let Err(e) = ensure_fabushi_user(&state, &auth) {
        return err_response(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &e);
    }
    match storage::toggle_follow(&state.db_lock(), auth.user_id, target) {
        Ok(f) => ok_payload(HttpResponsePayload::FollowToggled {
            target_username: f.target_username,
            is_following: f.is_following,
            follower_count: f.follower_count,
        }),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
pub struct LeaderboardQuery {
    #[serde(default = "default_leaderboard_kind")]
    pub kind: String,
    #[serde(default = "default_leaderboard_limit")]
    pub limit: usize,
}

async fn leaderboard_handler(
    auth: FabushiInitDataAuth,
    State(state): State<Arc<FabushiServerState>>,
    Query(q): Query<LeaderboardQuery>,
) -> Response {
    if let Err(e) = ensure_fabushi_user(&state, &auth) {
        return err_response(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &e);
    }
    let limit = q.limit.clamp(1, 100);
    let is_practice = q.kind.trim().eq_ignore_ascii_case("practice");
    let res = {
        let conn = state.db_lock();
        if is_practice {
            storage::get_practice_leaderboard(&conn, auth.user_id, limit)
        } else {
            storage::get_global_leaderboard(&conn, auth.user_id, limit)
        }
    };
    match res {
        Ok(entries) => ok_payload(HttpResponsePayload::LeaderboardFetched {
            kind: if is_practice { "practice" } else { "global" }.to_string(),
            entries,
        }),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
pub struct HeartbeatRequest {
    #[serde(default = "default_activity_type")]
    pub activity_type: String,
}

async fn heartbeat_handler(
    auth: FabushiInitDataAuth,
    State(state): State<Arc<FabushiServerState>>,
    Json(req): Json<HeartbeatRequest>,
) -> Response {
    if let Err(e) = ensure_fabushi_user(&state, &auth) {
        return err_response(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &e);
    }
    let activity = if req.activity_type.trim() == "zen_room" { "zen_room" } else { "global_sending" };
    match storage::upsert_online_heartbeat(&state.db_lock(), auth.user_id, activity) {
        Ok(online_count) => ok_payload(HttpResponsePayload::HeartbeatAck {
            activity_type: activity.to_string(),
            online_count,
        }),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
pub struct AiChatRequest {
    #[serde(alias = "prompt")]
    pub message: String,
    #[serde(default)]
    pub history: Vec<AiChatMessage>,
}

async fn call_external_ai_chat(
    state: &FabushiServerState,
    base_url: &str,
    locked_title: Option<&str>,
    history: &[AiChatMessage],
    question: &str,
) -> Option<String> {
    let trimmed = base_url.trim().trim_end_matches('/');
    let endpoint = if trimmed.ends_with("/chat/completions") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/chat/completions")
    };
    let model = state.config.ai_model.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("gpt-4o-mini");
    let mut sys = DEFAULT_AI_SYSTEM_PROMPT.to_string();
    if let Some(lp) = locked_title {
        sys.push_str(&format!("\n用户当前一门深入的主修功课：《{lp}》。"));
    }
    let mut msgs = vec![json!({ "role": "system", "content": sys })];
    for m in history.iter().rev().take(6).rev() {
        msgs.push(json!({ "role": if m.is_user { "user" } else { "assistant" }, "content": m.text.trim() }));
    }
    msgs.push(json!({ "role": "user", "content": question }));

    let mut req = state.http.post(&endpoint).json(&json!({ "model": model, "messages": msgs }));
    if let Some(key) = state.config.ai_api_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        req = req.bearer_auth(key);
    }
    let resp = req.send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let val: Value = resp.json().await.ok()?;
    val.pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

async fn ai_chat_handler(
    auth: FabushiInitDataAuth,
    State(state): State<Arc<FabushiServerState>>,
    Json(req): Json<AiChatRequest>,
) -> Response {
    let question = req.message.trim().to_string();
    if question.is_empty() {
        return err_response(StatusCode::BAD_REQUEST, "bad_request", "message must not be empty");
    }
    let profile = match ensure_fabushi_user(&state, &auth) {
        Ok(p) => p,
        Err(e) => return err_response(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &e),
    };
    let locked_title = storage::get_locked_practice(&state.db_lock(), auth.user_id)
        .ok()
        .flatten()
        .map(|lp| lp.title);

    if let Some(base_url) = state.config.ai_base_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(reply) = call_external_ai_chat(&state, base_url, locked_title.as_deref(), &req.history, &question).await {
            return ok_payload(HttpResponsePayload::AiChatReply { reply });
        }
    }
    let reply = dharma_ai_fallback_reply(&question, locked_title.as_deref(), &profile.locale);
    ok_payload(HttpResponsePayload::AiChatReply { reply })
}

fn infer_request_base_url(headers: &HeaderMap) -> Option<String> {
    if let Ok(public) = std::env::var("FABUSHI_MINIAPP_PUBLIC_URL") {
        let trimmed = public.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    let host = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get(header::HOST))
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 255
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
        })?;
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| *s == "http" || *s == "https")
        .unwrap_or("http");
    Some(format!("{proto}://{host}"))
}

async fn serve_capability_manifest(headers: HeaderMap) -> Response {
    let base_url = infer_request_base_url(&headers);
    let manifest = fabushi_miniapp_capability_manifest(base_url.as_deref());
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "public, max-age=300")],
        Json(manifest),
    )
        .into_response()
}

#[derive(Debug, Default, Deserialize)]
pub struct AgentActionUser {
    #[serde(default)]
    pub id: Option<i64>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub first_name: Option<String>,
    #[serde(default)]
    pub last_name: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AgentActionRequest {
    #[serde(default, alias = "tool_name", alias = "action", alias = "name")]
    pub tool: String,
    #[serde(default, alias = "args", alias = "params", alias = "input")]
    pub arguments: Value,
    #[serde(default)]
    pub user_id: Option<i64>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub user: Option<AgentActionUser>,
    #[serde(default)]
    pub resource_uri: Option<String>,
}

fn open_miniapp_button(state: &FabushiServerState, text: &str) -> Value {
    json!({
        "text": text,
        "action_type": "open_miniapp",
        "payload": format!("gpui-miniapp://{}/{}", state.config.bot_username, state.config.short_name)
    })
}

fn rich_tool_response(
    status: StatusCode,
    ok: bool,
    summary: impl Into<String>,
    data: Value,
    state_summary: Option<Value>,
    buttons: Vec<Value>,
) -> Response {
    (
        status,
        Json(json!({
            "ok": ok,
            "summary": summary.into(),
            "data": data,
            "state_summary": state_summary,
            "buttons": buttons,
            "media_urls": []
        })),
    )
        .into_response()
}

fn rich_tool_error(
    status: StatusCode,
    code: &str,
    summary: impl Into<String>,
    extra_data: Value,
) -> Response {
    let summary_str = summary.into();
    let mut obj = serde_json::Map::new();
    obj.insert("ok".to_string(), json!(false));
    obj.insert("error".to_string(), json!(code));
    obj.insert("summary".to_string(), json!(summary_str));
    if let Some(avail) = extra_data.get("available_sutras").cloned() {
        obj.insert("available_sutras".to_string(), avail);
    }
    if let Some(avail) = extra_data.get("available_packages").cloned() {
        obj.insert("available_packages".to_string(), avail);
    }
    obj.insert("data".to_string(), extra_data);
    obj.insert("state_summary".to_string(), Value::Null);
    obj.insert("buttons".to_string(), json!([]));
    obj.insert("media_urls".to_string(), json!([]));
    (status, Json(Value::Object(obj))).into_response()
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn resolve_bot_secret_user(headers: &HeaderMap, req: &AgentActionRequest) -> Option<FabushiInitDataAuth> {
    let user_id = req
        .user_id
        .or_else(|| req.user.as_ref().and_then(|u| u.id))
        .or_else(|| {
            header_str(headers, "x-fabushi-user-id").and_then(|s| s.parse::<i64>().ok())
        })
        .filter(|&id| id > 0)?;

    let username = req
        .username
        .as_deref()
        .or_else(|| req.user.as_ref().and_then(|u| u.username.as_deref()))
        .or_else(|| header_str(headers, "x-fabushi-username"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("user_{user_id}"));

    let display_name = req
        .display_name
        .as_deref()
        .or_else(|| req.user.as_ref().and_then(|u| u.display_name.as_deref()))
        .or_else(|| header_str(headers, "x-fabushi-display-name"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            let u = req.user.as_ref()?;
            let first = u.first_name.as_deref().map(str::trim).unwrap_or("");
            let last = u.last_name.as_deref().map(str::trim).unwrap_or("");
            match (first.is_empty(), last.is_empty()) {
                (false, false) => Some(format!("{first} {last}")),
                (false, true) => Some(first.to_string()),
                (true, false) => Some(last.to_string()),
                (true, true) => None,
            }
        })
        .unwrap_or_else(|| username.clone());

    Some(FabushiInitDataAuth {
        user_id,
        username,
        display_name,
    })
}

fn authenticate_agent_action(
    headers: &HeaderMap,
    state: &FabushiServerState,
    req: &AgentActionRequest,
) -> Result<Option<FabushiInitDataAuth>, Response> {
    if let Some(raw_init_data) = extract_init_data_from_headers(headers) {
        let Ok(parsed) = verify_telegram_init_data(&state.config.bot_token, &raw_init_data) else {
            return Err(rich_tool_error(
                StatusCode::UNAUTHORIZED,
                "invalid_init_data",
                "Invalid X-Telegram-Init-Data HMAC signature",
                json!({ "error": "invalid_init_data" }),
            ));
        };
        let Some((user_id, username, display_name)) = parse_init_data_user(&parsed) else {
            return Err(rich_tool_error(
                StatusCode::UNAUTHORIZED,
                "missing_init_data_user",
                "Signed X-Telegram-Init-Data does not contain a valid user payload",
                json!({ "error": "missing_init_data_user" }),
            ));
        };
        return Ok(Some(FabushiInitDataAuth {
            user_id,
            username,
            display_name,
        }));
    }

    if let Some(provided_token) = header_str(headers, "x-fabushi-bot-token") {
        let configured = state.config.bot_token.trim();
        if configured.is_empty() || !ct_eq_bytes(provided_token.as_bytes(), configured.as_bytes()) {
            return Err(rich_tool_error(
                StatusCode::UNAUTHORIZED,
                "invalid_bot_token",
                "Invalid X-Fabushi-Bot-Token secret",
                json!({ "error": "invalid_bot_token" }),
            ));
        }
        return Ok(resolve_bot_secret_user(headers, req));
    }

    Err(rich_tool_error(
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "Missing X-Telegram-Init-Data or X-Fabushi-Bot-Token header",
        json!({ "error": "unauthorized" }),
    ))
}

fn require_agent_user(auth: Option<FabushiInitDataAuth>) -> Result<FabushiInitDataAuth, Response> {
    auth.ok_or_else(|| {
        rich_tool_error(
            StatusCode::BAD_REQUEST,
            "missing_user_id",
            "请求缺少有效的 user_id（请通过签名 initData 或 user_id / X-Fabushi-User-Id 传入）",
            json!({ "error": "missing_user_id" }),
        )
    })
}

fn arg_str<'a>(args: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| args.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn arg_u32(args: &Value, keys: &[&str]) -> Option<u32> {
    keys.iter().find_map(|k| {
        args.get(*k).and_then(|v| {
            v.as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u32>().ok()))
        })
    })
}

fn arg_u64(args: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|k| {
        args.get(*k).and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        })
    })
}

fn derive_custom_sutra_title(
    explicit_title: Option<&str>,
    sutra_hint: Option<&str>,
    text: &str,
) -> String {
    if let Some(t) = explicit_title
        .map(normalize_scripture_query)
        .filter(|s| !s.is_empty())
    {
        return t;
    }
    if let Some(s) = sutra_hint
        .map(normalize_scripture_query)
        .filter(|s| !s.is_empty())
    {
        return s;
    }
    let trimmed = text.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        let mut chars = trimmed.chars();
        let short: String = chars.by_ref().take(60).collect();
        return if chars.next().is_some() {
            format!("{short}…")
        } else {
            short
        };
    }
    let head_window: String = trimmed.chars().take(120).collect();
    if let (Some(start), Some(end)) = (head_window.find('《'), head_window.find('》')) {
        if end > start + '《'.len_utf8() {
            let inner = normalize_scripture_query(&head_window[start + '《'.len_utf8()..end]);
            if !inner.is_empty() {
                return inner;
            }
        }
    }
    let mut chars = trimmed.chars();
    let short: String = chars.by_ref().take(36).collect();
    if short.is_empty() {
        "自定义经文".to_string()
    } else if chars.next().is_some() {
        format!("{short}…")
    } else {
        short
    }
}

#[derive(Debug, Clone)]
struct HeadlessFilePayload {
    file_name: String,
    mime_type: String,
    size_bytes: u64,
    sha256: Option<String>,
    loop_content_text: String,
}

fn sanitize_headless_file_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let base = trimmed
        .split(['/', '\\'])
        .rfind(|seg| !seg.trim().is_empty())
        .unwrap_or(trimmed)
        .trim();
    base.chars().take(255).collect()
}

fn infer_headless_mime_type(
    file_name: &str,
    explicit: Option<&str>,
    has_text_fallback: bool,
) -> String {
    if let Some(m) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return m.to_string();
    }
    let lower = file_name.to_ascii_lowercase();
    if lower.ends_with(".txt") {
        "text/plain; charset=utf-8"
    } else if lower.ends_with(".md") || lower.ends_with(".markdown") {
        "text/markdown; charset=utf-8"
    } else if lower.ends_with(".json") {
        "application/json"
    } else if lower.ends_with(".csv") {
        "text/csv; charset=utf-8"
    } else if lower.ends_with(".xml") {
        "application/xml"
    } else if lower.ends_with(".html") || lower.ends_with(".htm") {
        "text/html"
    } else if lower.ends_with(".pdf") {
        "application/pdf"
    } else if lower.ends_with(".zip") {
        "application/zip"
    } else if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else if lower.ends_with(".gif") {
        "image/gif"
    } else if lower.ends_with(".mp3") {
        "audio/mpeg"
    } else if lower.ends_with(".wav") {
        "audio/wav"
    } else if lower.ends_with(".mp4") {
        "video/mp4"
    } else if has_text_fallback {
        "text/plain; charset=utf-8"
    } else {
        "application/octet-stream"
    }
    .to_string()
}

fn decode_base64_strict(raw: &str) -> Result<Vec<u8>, String> {
    let cleaned: Vec<u8> = raw.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if cleaned.is_empty() {
        return Ok(Vec::new());
    }
    if cleaned.len() % 4 != 0 {
        return Err("无效的 Base64 文件内容编码（长度必须为 4 的倍数）".to_string());
    }
    let decode_val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity((cleaned.len() / 4) * 3);
    let total_chunks = cleaned.len() / 4;
    for (idx, chunk) in cleaned.chunks_exact(4).enumerate() {
        let is_last = idx + 1 == total_chunks;
        let v0 = decode_val(chunk[0]).ok_or_else(|| "无效的 Base64 文件内容编码".to_string())?;
        let v1 = decode_val(chunk[1]).ok_or_else(|| "无效的 Base64 文件内容编码".to_string())?;
        let pad2 = chunk[2] == b'=';
        let pad3 = chunk[3] == b'=';
        if (pad2 || pad3) && !is_last {
            return Err("无效的 Base64 填充位置".to_string());
        }
        if pad2 && !pad3 {
            return Err("无效的 Base64 末尾填充格式".to_string());
        }
        out.push((v0 << 2) | (v1 >> 4));
        if !pad2 {
            let v2 =
                decode_val(chunk[2]).ok_or_else(|| "无效的 Base64 文件内容编码".to_string())?;
            out.push((v1 << 4) | (v2 >> 2));
            if !pad3 {
                let v3 = decode_val(chunk[3])
                    .ok_or_else(|| "无效的 Base64 文件内容编码".to_string())?;
                out.push((v2 << 6) | v3);
            }
        }
    }
    Ok(out)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn resolve_headless_file_payload(
    args: &Value,
) -> Result<Option<HeadlessFilePayload>, (&'static str, String)> {
    let top_file_name = arg_str(args, &["file_name", "fileName"]);
    let top_file_mime = arg_str(args, &["file_mime_type", "fileMimeType", "mime_type", "mimeType"]);

    let att_opt = args
        .get("_fabushi_files")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .filter(|v| v.is_object())
        .or_else(|| {
            args.get("files")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .filter(|v| v.is_object())
        })
        .or_else(|| args.get("file").filter(|v| v.is_object()));

    if let Some(att) = att_opt {
        let raw_name = arg_str(att, &["file_name", "fileName", "name"])
            .or(top_file_name)
            .unwrap_or("未命名文件");
        let file_name = {
            let s = sanitize_headless_file_name(raw_name);
            if s.is_empty() {
                "未命名文件".to_string()
            } else {
                s
            }
        };
        let preview_opt = att
            .get("text_preview")
            .or_else(|| att.get("textPreview"))
            .and_then(Value::as_str);
        let b64_opt = arg_str(att, &["content_base64", "contentBase64"]);
        let decoded_opt = match b64_opt {
            Some(b64) => Some(
                decode_base64_strict(b64)
                    .map_err(|msg| ("invalid_file_base64", msg))?,
            ),
            None => None,
        };
        let mime_type = infer_headless_mime_type(
            &file_name,
            arg_str(att, &["mime_type", "mimeType"]).or(top_file_mime),
            preview_opt.is_some(),
        );
        let size_bytes = arg_u64(att, &["size_bytes", "sizeBytes", "size"])
            .or_else(|| decoded_opt.as_ref().map(|b| b.len() as u64))
            .or_else(|| preview_opt.map(|p| p.len() as u64))
            .unwrap_or(0);
        let sha256 = arg_str(att, &["sha256"])
            .map(ToString::to_string)
            .or_else(|| {
                decoded_opt
                    .as_ref()
                    .map(|b| bytes_to_lower_hex(&sha256_slices(&[b.as_slice()])))
            })
            .or_else(|| {
                let inline_avail = att
                    .get("inline_content_available")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let encoding = arg_str(att, &["encoding"]).unwrap_or("");
                if inline_avail && encoding == "utf8" {
                    preview_opt
                        .map(|p| bytes_to_lower_hex(&sha256_slices(&[p.as_bytes()])))
                } else {
                    None
                }
            });
        let loop_content_text = preview_opt
            .filter(|s| !s.trim().is_empty())
            .map(|s| truncate_chars(s, 4096))
            .unwrap_or_else(|| format!("file:{file_name} ({size_bytes} bytes)"));
        return Ok(Some(HeadlessFilePayload {
            file_name,
            mime_type,
            size_bytes,
            sha256,
            loop_content_text,
        }));
    }

    let inline_b64 = arg_str(args, &["file_base64", "fileBase64"]);
    let inline_text = args
        .get("file_text")
        .or_else(|| args.get("fileText"))
        .and_then(Value::as_str);
    let inline_size = arg_u64(args, &["file_size_bytes", "fileSizeBytes"]);
    let fallback_title = arg_str(args, &["custom_title", "customTitle", "title"]);

    if top_file_name.is_some()
        || inline_b64.is_some()
        || inline_text.is_some()
        || inline_size.is_some()
    {
        if let Some(b64) = inline_b64 {
            let decoded = decode_base64_strict(b64)
                .map_err(|msg| ("invalid_file_base64", msg))?;
            let raw_name = top_file_name.or(fallback_title).unwrap_or("attachment.bin");
            let file_name = {
                let s = sanitize_headless_file_name(raw_name);
                if s.is_empty() {
                    "attachment.bin".to_string()
                } else {
                    s
                }
            };
            let mime_type = infer_headless_mime_type(&file_name, top_file_mime, false);
            let size_bytes = decoded.len() as u64;
            let sha256 = Some(bytes_to_lower_hex(&sha256_slices(&[decoded.as_slice()])));
            let loop_content_text = if mime_type.starts_with("text/") {
                std::str::from_utf8(&decoded)
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| truncate_chars(s, 4096))
                    .unwrap_or_else(|| format!("file:{file_name} ({size_bytes} bytes)"))
            } else {
                format!("file:{file_name} ({size_bytes} bytes)")
            };
            return Ok(Some(HeadlessFilePayload {
                file_name,
                mime_type,
                size_bytes,
                sha256,
                loop_content_text,
            }));
        }

        let effective_text = inline_text.or_else(|| {
            if top_file_name.is_some() && inline_size.is_none() {
                args.get("custom_text")
                    .or_else(|| args.get("customText"))
                    .or_else(|| args.get("text"))
                    .and_then(Value::as_str)
            } else {
                None
            }
        });

        if let Some(txt) = effective_text {
            let raw_name = top_file_name.or(fallback_title).unwrap_or("custom_file.txt");
            let file_name = {
                let s = sanitize_headless_file_name(raw_name);
                if s.is_empty() {
                    "custom_file.txt".to_string()
                } else {
                    s
                }
            };
            let mime_type = infer_headless_mime_type(&file_name, top_file_mime, true);
            let size_bytes = txt.len() as u64;
            let sha256 = Some(bytes_to_lower_hex(&sha256_slices(&[txt.as_bytes()])));
            let loop_content_text = if txt.trim().is_empty() {
                format!("file:{file_name} ({size_bytes} bytes)")
            } else {
                truncate_chars(txt, 4096)
            };
            return Ok(Some(HeadlessFilePayload {
                file_name,
                mime_type,
                size_bytes,
                sha256,
                loop_content_text,
            }));
        }

        if let Some(sz) = inline_size {
            let raw_name = top_file_name.or(fallback_title).unwrap_or("local_file");
            let file_name = {
                let s = sanitize_headless_file_name(raw_name);
                if s.is_empty() {
                    "local_file".to_string()
                } else {
                    s
                }
            };
            let mime_type = infer_headless_mime_type(&file_name, top_file_mime, false);
            return Ok(Some(HeadlessFilePayload {
                file_name: file_name.clone(),
                mime_type,
                size_bytes: sz,
                sha256: None,
                loop_content_text: format!("file:{file_name} ({sz} bytes)"),
            }));
        }

        return Err((
            "missing_file_content",
            "已提供 file_name 但缺少文件内容；请传入 file_text、file_base64 或 file_size_bytes，或通过宿主 WebMCP 传入 file_path。".to_string(),
        ));
    }

    if arg_str(args, &["file_path", "filePath"]).is_some() {
        return Err((
            "unresolved_file_path",
            "无头服务端无法直接读取宿主本地路径，请通过宿主 WebMCP 解析注入 `_fabushi_files`，或直接提供 `file_name` + `file_text` / `file_base64`。".to_string(),
        ));
    }

    Ok(None)
}

#[allow(clippy::type_complexity)]
fn query_user_status_snapshot(
    state: &FabushiServerState,
    auth: &FabushiInitDataAuth,
) -> Result<
    (
        UserProfileDto,
        Option<LockedPractice>,
        crate::state::PracticeStatsDto,
        Option<storage::DharmaLoopJobDto>,
        Value,
    ),
    String,
> {
    let profile = ensure_fabushi_user(state, auth)?;
    let (locked_practice, practice_stats, active_loop, online_global, online_zen) = {
        let conn = state.db_lock();
        let lp = storage::get_locked_practice(&conn, auth.user_id).map_err(|e| e.to_string())?;
        let stats = storage::compute_practice_stats(&conn, auth.user_id).map_err(|e| e.to_string())?;
        let active = storage::get_active_dharma_loop_job(&conn, auth.user_id)
            .map_err(|e| e.to_string())?;
        let og = storage::get_online_count(&conn, "global_sending").unwrap_or(1);
        let oz = storage::get_online_count(&conn, "zen_room").unwrap_or(1);
        (lp, stats, active, og, oz)
    };
    let transfer_fmt = format_leaderboard_bytes(profile.total_transfer_bytes);
    let status_text = if let Some(ref job) = active_loop {
        let targets_label = format_targets_label(&job.target_countries);
        let rounds_suffix = if job.max_rounds > 0 {
            format!("第 {}/{} 轮", job.completed_rounds, job.max_rounds)
        } else {
            format!("第 {} 轮（持续循环）", job.completed_rounds)
        };
        format!(
            "后台循环法布施进行中：《{}》 → {} · {}（每 {} 秒）· 累计法布施 {}（{} 次）",
            job.content_title,
            targets_label,
            rounds_suffix,
            job.interval_secs,
            transfer_fmt,
            profile.total_transfer_count,
        )
    } else {
        format!(
            "累计法布施 {}（{} 次）· 禅室共修 {} 次 / {} 遍 / 连续 {} 天",
            transfer_fmt,
            profile.total_transfer_count,
            profile.total_practice_sessions,
            profile.total_practice_chants,
            profile.consecutive_days,
        )
    };
    let state_summary = json!({
        "active_tab": "headless",
        "execution_surface": "server_action",
        "is_transferring": active_loop.is_some(),
        "is_looping": active_loop.is_some(),
        "loop_job_id": active_loop.as_ref().map(|j| j.id),
        "loop_count": active_loop.as_ref().map(|j| j.completed_rounds).unwrap_or(0),
        "interval_secs": active_loop.as_ref().map(|j| j.interval_secs).unwrap_or(0),
        "max_rounds": active_loop.as_ref().map(|j| j.max_rounds).unwrap_or(0),
        "current_sending_scripture": active_loop.as_ref().map(|j| j.content_title.as_str()).unwrap_or(""),
        "current_sending_country": active_loop
            .as_ref()
            .map(|j| format_targets_label(&j.target_countries))
            .unwrap_or_default(),
        "is_in_session": false,
        "locked_practice": locked_practice,
        "total_transfer_bytes": profile.total_transfer_bytes,
        "total_transfer_bytes_formatted": transfer_fmt,
        "total_transfer_count": profile.total_transfer_count,
        "total_practice_sessions": profile.total_practice_sessions,
        "total_practice_minutes": profile.total_practice_minutes,
        "total_practice_chants": profile.total_practice_chants,
        "consecutive_days": profile.consecutive_days,
        "online_global_sending_count": online_global,
        "online_zen_room_count": online_zen,
        "status_text": status_text,
    });
    Ok((profile, locked_practice, practice_stats, active_loop, state_summary))
}

fn build_sutras_catalog_json() -> Value {
    let sutras: Vec<Value> = all_sutras()
        .iter()
        .map(|s| {
            json!({
                "id": s.id,
                "title": s.title,
                "category": s.category,
                "char_count": s.content.chars().count(),
                "byte_len": s.content.len(),
            })
        })
        .collect();
    let packages: Vec<Value> = all_dharma_packages()
        .iter()
        .map(|p| {
            json!({
                "key": p.key,
                "display_name": p.display_name,
                "size_bytes": p.size_bytes,
                "size_formatted": format_leaderboard_bytes(p.size_bytes),
                "uploaded": p.uploaded,
            })
        })
        .collect();
    json!({
        "sutras": sutras,
        "dharma_packages": packages,
        "total_sutras": all_sutras().len(),
        "total_packages": all_dharma_packages().len(),
    })
}

async fn agent_action_handler(
    headers: HeaderMap,
    State(state): State<Arc<FabushiServerState>>,
    Json(req): Json<AgentActionRequest>,
) -> Response {
    let auth_opt = match authenticate_agent_action(&headers, &state, &req) {
        Ok(a) => a,
        Err(resp) => return resp,
    };

    let tool = req.tool.trim();
    if tool == "read_resource"
        || tool == "webmcp_read_resource"
        || (tool.is_empty() && req.resource_uri.is_some())
    {
        let uri = req
            .resource_uri
            .as_deref()
            .or_else(|| arg_str(&req.arguments, &["uri", "resource_uri"]))
            .unwrap_or("");
        return match uri {
            "miniapp://fabushi/sutras" => rich_tool_response(
                StatusCode::OK,
                true,
                format!("已读取 {} 部规范佛经目录。", all_sutras().len()),
                json!({ "uri": uri, "sutras": all_sutras(), "count": all_sutras().len() }),
                None,
                vec![open_miniapp_button(&state, "📖 打开藏经阁")],
            ),
            "miniapp://fabushi/packages" => rich_tool_response(
                StatusCode::OK,
                true,
                format!("已读取 {} 个 R2 法宝包目录。", all_dharma_packages().len()),
                json!({
                    "uri": uri,
                    "dharma_packages": all_dharma_packages(),
                    "count": all_dharma_packages().len()
                }),
                None,
                vec![open_miniapp_button(&state, "🌍 打开 全球法布施")],
            ),
            "miniapp://fabushi/state" => {
                let auth = match require_agent_user(auth_opt) {
                    Ok(a) => a,
                    Err(resp) => return resp,
                };
                match query_user_status_snapshot(&state, &auth) {
                    Ok((profile, locked_practice, practice_stats, active_loop, state_summary)) => {
                        let status_text = state_summary["status_text"]
                            .as_str()
                            .unwrap_or("已读取用户状态")
                            .to_string();
                        rich_tool_response(
                            StatusCode::OK,
                            true,
                            status_text,
                            json!({
                                "uri": uri,
                                "profile": profile,
                                "locked_practice": locked_practice,
                                "practice_stats": practice_stats,
                                "active_loop_job": active_loop,
                            }),
                            Some(state_summary),
                            vec![open_miniapp_button(&state, "🪷 打开 全球法布施")],
                        )
                    }
                    Err(e) => rich_tool_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "internal_error",
                        e,
                        json!({ "error": "internal_error" }),
                    ),
                }
            }
            _ => rich_tool_error(
                StatusCode::OK,
                "unknown_resource",
                format!("未知小程序资源 URI：{uri}"),
                json!({
                    "error": "unknown_resource",
                    "uri": uri,
                    "available_resources": [
                        "miniapp://fabushi/sutras",
                        "miniapp://fabushi/packages",
                        "miniapp://fabushi/state"
                    ]
                }),
            ),
        };
    }

    match tool {
        "fabushi_list_sutras" => {
            let titles: Vec<&str> = all_sutras().iter().map(|s| s.title.as_str()).collect();
            let summary = format!(
                "全球法布施内置 {} 部规范佛经（{}）以及 {} 个 R2 法宝包。",
                all_sutras().len(),
                titles.join("、"),
                all_dharma_packages().len()
            );
            rich_tool_response(
                StatusCode::OK,
                true,
                summary,
                build_sutras_catalog_json(),
                None,
                vec![open_miniapp_button(&state, "📖 打开藏经阁")],
            )
        }
        "fabushi_read_sutra" => {
            let raw = arg_str(&req.arguments, &["sutra", "title", "name", "id"]).unwrap_or("");
            let available: Vec<&str> = all_sutras().iter().map(|s| s.title.as_str()).collect();
            if let Some(sutra) = find_sutra_fuzzy(raw) {
                let char_count = sutra.content.chars().count();
                let summary = format!(
                    "《{}》（{}）原文，共 {} 字。",
                    sutra.title, sutra.category, char_count
                );
                rich_tool_response(
                    StatusCode::OK,
                    true,
                    summary,
                    json!({
                        "id": sutra.id,
                        "title": sutra.title,
                        "category": sutra.category,
                        "content": sutra.content,
                        "char_count": char_count,
                        "byte_len": sutra.content.len(),
                    }),
                    None,
                    vec![open_miniapp_button(
                        &state,
                        &format!("📖 在小程序中诵读《{}》", sutra.title),
                    )],
                )
            } else {
                let summary = if raw.is_empty() {
                    format!(
                        "请指定要诵读的经名。全球法布施目前内置 8 部规范佛经：{}。",
                        available.join("、")
                    )
                } else {
                    format!(
                        "未找到经典「{raw}」。全球法布施目前内置 8 部规范佛经：{}。",
                        available.join("、")
                    )
                };
                rich_tool_error(
                    StatusCode::OK,
                    "sutra_not_found",
                    summary,
                    json!({
                        "error": "sutra_not_found",
                        "requested": raw,
                        "available_sutras": available,
                    }),
                )
            }
        }
        "fabushi_get_status" => {
            let auth = match require_agent_user(auth_opt) {
                Ok(a) => a,
                Err(resp) => return resp,
            };
            match query_user_status_snapshot(&state, &auth) {
                Ok((profile, locked_practice, practice_stats, active_loop, state_summary)) => {
                    let loop_note = active_loop
                        .as_ref()
                        .map(|job| {
                            let rounds_desc = if job.max_rounds > 0 {
                                format!("第 {}/{} 轮", job.completed_rounds, job.max_rounds)
                            } else {
                                format!("第 {} 轮（持续循环）", job.completed_rounds)
                            };
                            format!(
                                "；后台循环法布施进行中：《{}》 → {}（{}，每 {} 秒一轮）",
                                job.content_title,
                                format_targets_label(&job.target_countries),
                                rounds_desc,
                                job.interval_secs,
                            )
                        })
                        .unwrap_or_default();
                    let summary = format!(
                        "当前修行档案（@{}）：累计法布施 {}（共 {} 次），禅室共修 {} 次（累计 {} 遍、{} 分钟，连续 {} 天）{}{}。",
                        profile.username,
                        format_leaderboard_bytes(profile.total_transfer_bytes),
                        profile.total_transfer_count,
                        profile.total_practice_sessions,
                        profile.total_practice_chants,
                        profile.total_practice_minutes,
                        profile.consecutive_days,
                        locked_practice
                            .as_ref()
                            .map(|lp| format!("，一门深入主修《{}》", lp.title))
                            .unwrap_or_default(),
                        loop_note,
                    );
                    rich_tool_response(
                        StatusCode::OK,
                        true,
                        summary,
                        json!({
                            "profile": profile,
                            "locked_practice": locked_practice,
                            "practice_stats": practice_stats,
                            "active_loop_job": active_loop,
                            "is_looping": active_loop.is_some(),
                            "execution_surface": "server_action",
                        }),
                        Some(state_summary),
                        vec![open_miniapp_button(&state, "🪷 打开 全球法布施")],
                    )
                }
                Err(e) => rich_tool_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    e,
                    json!({ "error": "internal_error" }),
                ),
            }
        }
        "fabushi_send_dharma" | "dedicate_merit" => {
            let auth = match require_agent_user(auth_opt) {
                Ok(a) => a,
                Err(resp) => return resp,
            };
            if let Err(e) = ensure_fabushi_user(&state, &auth) {
                return rich_tool_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    e,
                    json!({ "error": "internal_error" }),
                );
            }

            let file_payload = match resolve_headless_file_payload(&req.arguments) {
                Ok(f) => f,
                Err((code, msg)) => {
                    return rich_tool_error(
                        StatusCode::OK,
                        code,
                        msg.clone(),
                        json!({ "error": code, "message": msg }),
                    );
                }
            };

            let pkg_arg = arg_str(
                &req.arguments,
                &["dharma_package", "dharmaPackage", "package", "package_key"],
            );
            let custom_text_arg =
                arg_str(&req.arguments, &["custom_text", "customText", "text", "url"]);
            let custom_title_arg =
                arg_str(&req.arguments, &["custom_title", "customTitle", "title"]);
            let sutra_arg = arg_str(&req.arguments, &["sutra", "title", "scripture"]);
            let looping = req
                .arguments
                .get("looping")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let interval_secs =
                arg_u64(&req.arguments, &["interval_secs", "intervalSecs", "interval"])
                    .unwrap_or(60)
                    .clamp(5, 86_400);
            let max_rounds = arg_u64(&req.arguments, &["max_rounds", "maxRounds", "rounds"])
                .unwrap_or(0)
                .min(100_000);

            let (content_title, content_kind, unit_bytes, resolved_id, loop_content_text): (
                String,
                &'static str,
                u64,
                Option<String>,
                String,
            ) = if let Some(ref file) = file_payload {
                (
                    file.file_name.clone(),
                    "本机文件",
                    file.size_bytes.max(1),
                    None,
                    file.loop_content_text.clone(),
                )
            } else if let Some(pkg_q) = pkg_arg {
                let Some(pkg) = find_dharma_package_fuzzy(pkg_q) else {
                    let avail: Vec<&str> = all_dharma_packages()
                        .iter()
                        .map(|p| p.display_name.as_str())
                        .collect();
                    return rich_tool_error(
                        StatusCode::OK,
                        "package_not_found",
                        format!("未找到 R2 法宝包「{pkg_q}」，请从内置 12 个法宝包中选择。"),
                        json!({
                            "error": "package_not_found",
                            "requested": pkg_q,
                            "available_packages": avail,
                        }),
                    );
                };
                (
                    pkg.display_name.clone(),
                    "素材文件",
                    pkg.size_bytes.max(1024),
                    Some(pkg.key.clone()),
                    pkg.display_name.clone(),
                )
            } else if let Some(text) = custom_text_arg {
                let is_url = text.starts_with("http://") || text.starts_with("https://");
                let sutra_hint = arg_str(&req.arguments, &["sutra", "scripture"]);
                let has_named_title = custom_title_arg.is_some() || sutra_hint.is_some();
                let kind = if is_url {
                    "链接"
                } else if has_named_title {
                    "佛典经文"
                } else {
                    "文本"
                };
                let title = derive_custom_sutra_title(custom_title_arg, sutra_hint, text);
                (
                    title,
                    kind,
                    (text.len() as u64).max(256),
                    None,
                    text.to_string(),
                )
            } else if let Some(sutra_q) = sutra_arg {
                let Some(sutra) = find_sutra_fuzzy(sutra_q) else {
                    let avail: Vec<&str> = all_sutras().iter().map(|s| s.title.as_str()).collect();
                    return rich_tool_error(
                        StatusCode::OK,
                        "sutra_not_found",
                        format!(
                            "未找到内置经典「{sutra_q}」。全球法布施内置 8 部规范佛经：{}；如需发送其他经典（如《僧伽吒经》），请改用 custom_title + custom_text 参数传入经名与正文。",
                            avail.join("、")
                        ),
                        json!({
                            "error": "sutra_not_found",
                            "requested": sutra_q,
                            "available_sutras": avail,
                        }),
                    );
                };
                (
                    sutra.title.clone(),
                    "佛典经文",
                    (sutra.content.len() as u64).max(1024),
                    Some(sutra.id.clone()),
                    sutra.title.clone(),
                )
            } else {
                let default_sutra = sutra_by_title("心经").unwrap_or(&all_sutras()[0]);
                (
                    default_sutra.title.clone(),
                    "佛典经文",
                    (default_sutra.content.len() as u64).max(1024),
                    Some(default_sutra.id.clone()),
                    default_sutra.title.clone(),
                )
            };

            let raw_target_owned: String = if let Some(s) = arg_str(
                &req.arguments,
                &["target_country", "targetCountry", "country", "region"],
            ) {
                s.to_string()
            } else if let Some(arr) = req.arguments.get("target_countries").and_then(Value::as_array) {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(",")
            } else {
                "ALL".to_string()
            };

            let targets = match resolve_country_targets(&raw_target_owned) {
                Ok(t) => t,
                Err(msg) => {
                    return rich_tool_error(
                        StatusCode::OK,
                        "invalid_target_country",
                        msg.clone(),
                        json!({
                            "error": "invalid_target_country",
                            "requested": raw_target_owned,
                            "message": msg,
                        }),
                    );
                }
            };

            let beams = if targets.iter().any(|c| c == "ALL") {
                all_countries().len().max(1) as u32
            } else {
                targets.len().max(1) as u32
            };
            let bytes = if file_payload.is_some() {
                unit_bytes.saturating_mul(beams as u64).max(1)
            } else {
                unit_bytes.saturating_mul(beams as u64).max(1024)
            };

            let recorded = {
                let conn = state.db_lock();
                storage::record_transfer(
                    &conn,
                    auth.user_id,
                    &content_title,
                    content_kind,
                    &targets,
                    bytes,
                    beams,
                )
            };

            match recorded {
                Ok(tr) => {
                    let targets_label = format_targets_label(&targets);
                    let bytes_fmt = format_leaderboard_bytes(bytes);
                    let total_fmt = format_leaderboard_bytes(tr.total_transfer_bytes);

                    let loop_job_opt = if looping {
                        let started_job = {
                            let conn = state.db_lock();
                            storage::start_dharma_loop_job(
                                &conn,
                                auth.user_id,
                                &content_title,
                                content_kind,
                                &loop_content_text,
                                &targets,
                                unit_bytes,
                                beams,
                                interval_secs,
                                max_rounds,
                                bytes,
                                beams,
                            )
                        };
                        match started_job {
                            Ok(job) => {
                                if job.status == "active" {
                                    spawn_background_loop_worker(&state);
                                    state.loop_notify.notify_one();
                                }
                                Some(job)
                            }
                            Err(e) => {
                                return rich_tool_error(
                                    StatusCode::INTERNAL_SERVER_ERROR,
                                    "internal_error",
                                    format!("启动后台循环法布施任务失败: {e}"),
                                    json!({ "error": "internal_error" }),
                                );
                            }
                        }
                    } else {
                        None
                    };

                    let is_loop_active = loop_job_opt
                        .as_ref()
                        .is_some_and(|j| j.status == "active");

                    let (receipt, summary) =
                        if let Some(job) = loop_job_opt.as_ref().filter(|j| j.status == "active") {
                        let rounds_label = if job.max_rounds > 0 {
                            format!("共计划 {} 轮", job.max_rounds)
                        } else {
                            "持续无限循环直至停止".to_string()
                        };
                        let rcpt = format!(
                            "🌍 **全球法布施后台循环已启动**\n• 布施内容：《{}》\n• 送达节点：{}（首轮 {} 束法光 / {}）\n• 循环策略：每 {} 秒自动循环（{}）\n• 累计法布施：{}（共 {} 次）\n随时可发送“停止法布施”结束循环并结算功德 🙏",
                            content_title,
                            targets_label,
                            beams,
                            bytes_fmt,
                            job.interval_secs,
                            rounds_label,
                            total_fmt,
                            tr.total_transfer_count
                        );
                        let sum = format!(
                            "已启动全球法布施后台循环：《{}》 → {}（第 1 轮已送出 {} 束法光 / {}；每 {} 秒自动循环，{}；累计法布施 {}，共 {} 次；可随时调用 fabushi_stop_dharma 停止）。",
                            content_title,
                            targets_label,
                            beams,
                            bytes_fmt,
                            job.interval_secs,
                            rounds_label,
                            total_fmt,
                            tr.total_transfer_count
                        );
                        (rcpt, sum)
                    } else {
                        let rcpt = format!(
                            "🌍 **全球法布施功德回执**\n• 布施内容：《{}》\n• 送达节点：{}（{} 束法光，本次 {}）\n• 累计法布施：{}（共 {} 次）\n愿法音遍传十方，一切有情同沾法喜 🙏",
                            content_title, targets_label, beams, bytes_fmt, total_fmt, tr.total_transfer_count
                        );
                        let sum = format!(
                            "已完成全球法布施：《{}》已向 {} 送出（{} 束法光，本次 {}），累计法布施 {}（共 {} 次）。",
                            content_title,
                            targets_label,
                            beams,
                            bytes_fmt,
                            total_fmt,
                            tr.total_transfer_count
                        );
                        (rcpt, sum)
                    };
                    send_bot_api_dm_receipt(&state, auth.user_id, &receipt).await;

                    let state_summary = json!({
                        "active_tab": "headless",
                        "execution_surface": "server_action",
                        "is_transferring": is_loop_active,
                        "is_looping": is_loop_active,
                        "loop_job_id": loop_job_opt.as_ref().map(|j| j.id),
                        "loop_count": loop_job_opt.as_ref().map(|j| j.completed_rounds).unwrap_or(0),
                        "interval_secs": loop_job_opt.as_ref().map(|j| j.interval_secs).unwrap_or(0),
                        "max_rounds": loop_job_opt.as_ref().map(|j| j.max_rounds).unwrap_or(0),
                        "current_sending_scripture": content_title,
                        "current_sending_country": targets_label,
                        "global_sent_count": beams,
                        "global_data_sent_formatted": bytes_fmt,
                        "total_transfer_bytes": tr.total_transfer_bytes,
                        "total_transfer_bytes_formatted": total_fmt,
                        "total_transfer_count": tr.total_transfer_count,
                        "status_text": summary,
                    });
                    rich_tool_response(
                        StatusCode::OK,
                        true,
                        summary,
                        json!({
                            "dispatched": true,
                            "content_title": content_title,
                            "content_kind": content_kind,
                            "resolved_id": resolved_id,
                            "file_name": file_payload.as_ref().map(|f| f.file_name.as_str()),
                            "file_mime_type": file_payload.as_ref().map(|f| f.mime_type.as_str()),
                            "file_size_bytes": file_payload.as_ref().map(|f| f.size_bytes),
                            "file_sha256": file_payload.as_ref().and_then(|f| f.sha256.as_deref()),
                            "unit_bytes": unit_bytes,
                            "target_countries": targets,
                            "target_label": targets_label,
                            "beam_count": beams,
                            "bytes_sent": bytes,
                            "bytes_sent_formatted": bytes_fmt,
                            "looping": looping,
                            "background_loop_active": is_loop_active,
                            "loop_job_id": loop_job_opt.as_ref().map(|j| j.id),
                            "loop_status": loop_job_opt.as_ref().map(|j| j.status.as_str()),
                            "loop_count": loop_job_opt.as_ref().map(|j| j.completed_rounds).unwrap_or(1),
                            "interval_secs": loop_job_opt.as_ref().map(|j| j.interval_secs).unwrap_or(0),
                            "max_rounds": loop_job_opt.as_ref().map(|j| j.max_rounds).unwrap_or(0),
                            "total_transfer_bytes": tr.total_transfer_bytes,
                            "total_transfer_bytes_formatted": total_fmt,
                            "total_transfer_count": tr.total_transfer_count,
                            "execution_surface": "server_action",
                        }),
                        Some(state_summary),
                        vec![open_miniapp_button(&state, "🌍 打开 全球法布施 查看地球法光")],
                    )
                }
                Err(e) => rich_tool_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    e.to_string(),
                    json!({ "error": "internal_error" }),
                ),
            }
        }
        "fabushi_record_practice" => {
            let auth = match require_agent_user(auth_opt) {
                Ok(a) => a,
                Err(resp) => return resp,
            };
            if let Err(e) = ensure_fabushi_user(&state, &auth) {
                return rich_tool_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    e,
                    json!({ "error": "internal_error" }),
                );
            }

            let raw_sutra = arg_str(&req.arguments, &["sutra", "sutra_name", "title"]);
            let chant_count = arg_u32(&req.arguments, &["chant_count", "count"])
                .unwrap_or(108)
                .clamp(1, 100_000);
            let duration_minutes = arg_u32(&req.arguments, &["duration_minutes", "minutes"])
                .unwrap_or(15)
                .clamp(0, 1_440);
            let note = arg_str(&req.arguments, &["note", "notes"]).or(Some("AI 伴生助手共修记录"));

            let saved = {
                let conn = state.db_lock();
                let resolved_sutra = if let Some(raw) = raw_sutra {
                    if let Some(canonical) = find_sutra_fuzzy(raw) {
                        canonical.title.clone()
                    } else {
                        let norm = normalize_scripture_query(raw);
                        if norm.is_empty() {
                            "心经".to_string()
                        } else {
                            norm
                        }
                    }
                } else {
                    storage::get_locked_practice(&conn, auth.user_id)
                        .ok()
                        .flatten()
                        .map(|lp| lp.title)
                        .unwrap_or_else(|| "心经".to_string())
                };
                storage::record_practice_session(
                    &conn,
                    auth.user_id,
                    &resolved_sutra,
                    duration_minutes,
                    chant_count,
                    None,
                    None,
                    note,
                )
            };

            match saved {
                Ok(ps) => {
                    let notes_suffix = ps
                        .record
                        .notes
                        .as_deref()
                        .map(|n| format!("\n• 修行感悟：{n}"))
                        .unwrap_or_default();
                    let receipt = format!(
                        "🪷 **禅室共修功德回执**\n• 修行功课：《{}》\n• 本次记录：诵持 {} 遍 · {} 分钟\n• 累计共修：{} 次 · 连续 {} 天{}\n随喜赞叹，愿以此功德庄严佛净土 🙏",
                        ps.record.sutra_name,
                        ps.record.chant_count,
                        ps.record.duration_minutes,
                        ps.profile.total_practice_sessions,
                        ps.profile.consecutive_days,
                        notes_suffix
                    );
                    send_bot_api_dm_receipt(&state, auth.user_id, &receipt).await;

                    let summary = format!(
                        "已记录《{}》共修功课：诵持 {} 遍、{} 分钟（累计共修 {} 次，连续 {} 天）。",
                        ps.record.sutra_name,
                        ps.record.chant_count,
                        ps.record.duration_minutes,
                        ps.profile.total_practice_sessions,
                        ps.profile.consecutive_days,
                    );
                    let state_summary = json!({
                        "active_tab": "headless",
                        "execution_surface": "server_action",
                        "is_in_session": false,
                        "total_practice_sessions": ps.profile.total_practice_sessions,
                        "total_practice_minutes": ps.profile.total_practice_minutes,
                        "total_practice_chants": ps.profile.total_practice_chants,
                        "consecutive_days": ps.profile.consecutive_days,
                        "total_transfer_bytes": ps.profile.total_transfer_bytes,
                        "total_transfer_count": ps.profile.total_transfer_count,
                        "status_text": summary,
                    });
                    rich_tool_response(
                        StatusCode::OK,
                        true,
                        summary,
                        json!({
                            "record": ps.record,
                            "practice_stats": ps.practice_stats,
                            "profile": ps.profile,
                            "unlocked_achievement_ids": ps.unlocked_achievement_ids,
                            "execution_surface": "server_action",
                        }),
                        Some(state_summary),
                        vec![open_miniapp_button(&state, "🧘 打开净心禅室查看修行记录")],
                    )
                }
                Err(e) => rich_tool_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    e.to_string(),
                    json!({ "error": "internal_error" }),
                ),
            }
        }
        "fabushi_stop_dharma" => {
            let auth = match require_agent_user(auth_opt) {
                Ok(a) => a,
                Err(resp) => return resp,
            };
            let stopped_job_res = {
                let conn = state.db_lock();
                storage::stop_active_dharma_loop_jobs(&conn, auth.user_id)
            };
            let stopped_job = match stopped_job_res {
                Ok(job) => job,
                Err(e) => {
                    return rich_tool_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "internal_error",
                        e.to_string(),
                        json!({ "error": "internal_error" }),
                    );
                }
            };
            if stopped_job.is_some() {
                state.loop_notify.notify_one();
            }
            match query_user_status_snapshot(&state, &auth) {
                Ok((profile, _, _, _, state_summary)) => {
                    if let Some(job) = stopped_job {
                        let targets_label = format_targets_label(&job.target_countries);
                        let session_bytes_fmt = format_leaderboard_bytes(job.total_session_bytes);
                        let total_fmt = format_leaderboard_bytes(profile.total_transfer_bytes);
                        let receipt = format!(
                            "🛑 **全球法布施后台循环已停止并结算**\n• 布施内容：《{}》\n• 送达节点：{}\n• 本次循环完成：{} 轮（{} 束法光，累计 {}）\n• 账户总法布施：{}（共 {} 次）\n愿以此功德普及一切众生 🙏",
                            job.content_title,
                            targets_label,
                            job.completed_rounds,
                            job.total_session_beams,
                            session_bytes_fmt,
                            total_fmt,
                            profile.total_transfer_count,
                        );
                        send_bot_api_dm_receipt(&state, auth.user_id, &receipt).await;
                        let summary = format!(
                            "已停止《{}》的后台循环法布施：本次共完成 {} 轮（{} 束法光 / {}），账户累计法布施 {}（共 {} 次）。",
                            job.content_title,
                            job.completed_rounds,
                            job.total_session_beams,
                            session_bytes_fmt,
                            total_fmt,
                            profile.total_transfer_count,
                        );
                        rich_tool_response(
                            StatusCode::OK,
                            true,
                            summary,
                            json!({
                                "stopped": true,
                                "background_loop_stopped": true,
                                "foreground_loop_active": false,
                                "loop_job_id": job.id,
                                "content_title": job.content_title,
                                "completed_rounds": job.completed_rounds,
                                "total_session_bytes": job.total_session_bytes,
                                "total_session_bytes_formatted": session_bytes_fmt,
                                "total_session_beams": job.total_session_beams,
                                "execution_surface": "server_action",
                                "total_transfer_bytes": profile.total_transfer_bytes,
                                "total_transfer_count": profile.total_transfer_count,
                            }),
                            Some(state_summary),
                            vec![open_miniapp_button(&state, "🪷 打开 全球法布施")],
                        )
                    } else {
                        let summary = "当前没有正在进行的后台循环法布施任务；若前台小程序窗口仍在循环发送，请在小程序界面点击停止。";
                        rich_tool_response(
                            StatusCode::OK,
                            true,
                            summary,
                            json!({
                                "stopped": false,
                                "background_loop_stopped": false,
                                "foreground_loop_active": false,
                                "execution_surface": "server_action",
                                "total_transfer_bytes": profile.total_transfer_bytes,
                                "total_transfer_count": profile.total_transfer_count,
                            }),
                            Some(state_summary),
                            vec![open_miniapp_button(&state, "🪷 打开 全球法布施")],
                        )
                    }
                }
                Err(e) => rich_tool_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    e,
                    json!({ "error": "internal_error" }),
                ),
            }
        }
        "fabushi_start_zen_practice" | "fabushi_switch_tab" | "fabushi_open_sheet" => {
            rich_tool_error(
                StatusCode::OK,
                "requires_webview_surface",
                format!(
                    "工具 `{tool}` 需要前台小程序界面（web_mcp），无法在无头服务端模式下执行，请打开「全球法布施」小程序操作。"
                ),
                json!({
                    "error": "requires_webview_surface",
                    "tool": tool,
                    "required_surface": "web_mcp",
                }),
            )
        }
        _ => rich_tool_error(
            StatusCode::OK,
            "unknown_tool",
            format!("未知小程序工具：{tool}"),
            json!({
                "error": "unknown_tool",
                "tool": tool,
                "supported_headless_tools": [
                    "fabushi_send_dharma",
                    "fabushi_stop_dharma",
                    "fabushi_get_status",
                    "fabushi_list_sutras",
                    "fabushi_read_sutra",
                    "fabushi_record_practice"
                ]
            }),
        ),
    }
}

async fn permissive_cors(req: Request, next: Next) -> Response {
    let mut resp = if req.method() == Method::OPTIONS {
        StatusCode::OK.into_response()
    } else {
        next.run(req).await
    };
    let h = resp.headers_mut();
    let star = HeaderValue::from_static("*");
    h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, star.clone());
    h.insert(header::ACCESS_CONTROL_ALLOW_METHODS, star.clone());
    h.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, star.clone());
    h.insert(header::ACCESS_CONTROL_EXPOSE_HEADERS, star);
    resp
}

pub fn build_router(state: Arc<FabushiServerState>) -> Router {
    spawn_background_loop_worker(&state);
    Router::new()
        .route("/health", get(health_handler))
        .route("/", get(serve_index))
        .route("/index.html", get(serve_index))
        .route("/.well-known/fabushi-miniapp.json", get(serve_capability_manifest))
        .route("/api/v1/fabushi-miniapp/manifest.json", get(serve_capability_manifest))
        .route(
            "/api/v1/fabushi-miniapp/agent-action",
            post(agent_action_handler).layer(DefaultBodyLimit::max(AGENT_ACTION_MAX_BODY_BYTES)),
        )
        .route("/js/telegram-web-app.js", get(serve_telegram_sdk_proxy))
        .route("/api/v1/fabushi-miniapp/app.wasm", get(serve_app_wasm))
        .route("/api/v1/fabushi-miniapp/assets/{*name}", get(serve_asset))
        .route("/api/v1/fabushi-miniapp/bootstrap", get(bootstrap_handler))
        .route("/api/v1/fabushi-miniapp/transfer", post(record_transfer_handler))
        .route("/api/v1/fabushi-miniapp/practice/session", post(practice_session_handler))
        .route(
            "/api/v1/fabushi-miniapp/practice/record",
            get(list_practice_records_handler)
                .post(create_practice_record_handler)
                .put(update_practice_record_body),
        )
        .route(
            "/api/v1/fabushi-miniapp/practice/record/{id}",
            put(update_practice_record_by_id).delete(delete_practice_record_handler),
        )
        .route(
            "/api/v1/fabushi-miniapp/profile",
            get(get_profile_handler).put(update_profile_handler).post(update_profile_handler),
        )
        .route("/api/v1/fabushi-miniapp/membership", post(activate_membership_handler))
        .route("/api/v1/fabushi-miniapp/follow", post(follow_handler))
        .route("/api/v1/fabushi-miniapp/leaderboard", get(leaderboard_handler))
        .route("/api/v1/fabushi-miniapp/heartbeat", post(heartbeat_handler))
        .route("/api/v1/fabushi-miniapp/ai-chat", post(ai_chat_handler))
        .layer(middleware::from_fn(permissive_cors))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sign_test_init_data(bot_token: &str, user_id: i64, username: &str) -> String {
        let user_json = json!({
            "id": user_id,
            "username": username,
            "first_name": "Test",
            "last_name": "User",
        })
        .to_string();
        let dcs = format!("auth_date=1700000000\nquery_id=qid_ext_1\nuser={user_json}");
        let secret = hmac_sha256(b"WebAppData", bot_token.as_bytes());
        let hash = bytes_to_lower_hex(&hmac_sha256(&secret, dcs.as_bytes()));
        format!("auth_date=1700000000&query_id=qid_ext_1&user={}&hash={hash}", url_encode(&user_json))
    }

    fn url_encode(s: &str) -> String {
        let mut out = String::new();
        for b in s.bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    }

    fn open_test_state(bot_token: &str) -> Arc<FabushiServerState> {
        Arc::new(
            FabushiServerState::open(FabushiServerConfig {
                im_server_url: String::new(),
                bot_token: bot_token.to_string(),
                bot_username: "fabushi_bot".to_string(),
                short_name: "fabushi".to_string(),
                db_path: PathBuf::from(":memory:"),
                ai_base_url: None,
                ai_api_key: None,
                ai_model: None,
            })
            .expect("open in-memory server state"),
        )
    }

    async fn response_json(resp: Response) -> (StatusCode, Value) {
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .expect("read body");
        let val: Value = serde_json::from_slice(&bytes).expect("valid JSON response");
        (status, val)
    }

    #[test]
    fn verifies_standard_telegram_webapp_init_data_hmac() {
        let token = "123456:AAFakeExternalBotTokenForUnitTests";
        let signed = sign_test_init_data(token, 100_042, "dharma_user");
        let verified = verify_telegram_init_data(token, &signed).expect("valid initData");
        let (uid, uname, display) = parse_init_data_user(&verified).expect("parsed user");
        assert_eq!(uid, 100_042);
        assert_eq!(uname, "dharma_user");
        assert_eq!(display, "Test User");

        let forged = signed.replace("100042", "999999");
        assert!(verify_telegram_init_data(token, &forged).is_err());
        assert!(verify_telegram_init_data("wrong_token", &signed).is_err());

        // RFC 4231 Test Case 2 (HMAC-SHA256)
        assert_eq!(
            bytes_to_lower_hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert!(ct_eq_bytes(b"abc", b"abc"));
        assert!(!ct_eq_bytes(b"abc", b"abd"));
        assert!(!ct_eq_bytes(b"abc", b"ab"));
    }

    #[tokio::test]
    async fn serves_well_known_manifest_with_cache_header_and_inferred_action_url() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:18090"));
        let resp = serve_capability_manifest(headers).await;
        assert_eq!(
            resp.headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("public, max-age=300")
        );
        let (status, body) = response_json(resp).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["schema_version"], 1);
        assert_eq!(body["short_name"], "fabushi");
        let action_url = body["server_action_url"]
            .as_str()
            .expect("server_action_url present");
        assert!(action_url.ends_with("/api/v1/fabushi-miniapp/agent-action"));
        if std::env::var("FABUSHI_MINIAPP_PUBLIC_URL")
            .ok()
            .map(|v| v.trim().is_empty())
            .unwrap_or(true)
        {
            assert_eq!(
                action_url,
                "http://127.0.0.1:18090/api/v1/fabushi-miniapp/agent-action"
            );
        }
    }

    #[tokio::test]
    async fn agent_action_enforces_auth_and_executes_hybrid_tools_against_sqlite() {
        let token = "123456:AAFakeExternalBotTokenForUnitTests";
        let state = open_test_state(token);

        // 1. Unauthenticated request is rejected fail-closed with 401.
        let (st, unauth) = response_json(
            agent_action_handler(
                HeaderMap::new(),
                State(state.clone()),
                Json(AgentActionRequest {
                    tool: "fabushi_list_sutras".to_string(),
                    arguments: json!({}),
                    user_id: None,
                    username: None,
                    display_name: None,
                    user: None,
                    resource_uri: None,
                }),
            )
            .await,
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
        assert_eq!(unauth["ok"], false);

        // 2. X-Fabushi-Bot-Token auth works for catalog & user-scoped headless tools.
        let mut bot_headers = HeaderMap::new();
        bot_headers.insert("x-fabushi-bot-token", HeaderValue::from_static(token));

        let (st, list_res) = response_json(
            agent_action_handler(
                bot_headers.clone(),
                State(state.clone()),
                Json(AgentActionRequest {
                    tool: "fabushi_list_sutras".to_string(),
                    arguments: json!({}),
                    user_id: None,
                    username: None,
                    display_name: None,
                    user: None,
                    resource_uri: None,
                }),
            )
            .await,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(list_res["ok"], true);
        assert_eq!(list_res["data"]["total_sutras"], 8);
        assert_eq!(list_res["data"]["total_packages"], 12);

        // 3. fabushi_read_sutra returns full canonical text and fails honestly on unknown sutra.
        let (_, read_ok) = response_json(
            agent_action_handler(
                bot_headers.clone(),
                State(state.clone()),
                Json(AgentActionRequest {
                    tool: "fabushi_read_sutra".to_string(),
                    arguments: json!({ "sutra": "《金刚经》" }),
                    user_id: None,
                    username: None,
                    display_name: None,
                    user: None,
                    resource_uri: None,
                }),
            )
            .await,
        )
        .await;
        assert_eq!(read_ok["ok"], true);
        assert_eq!(read_ok["data"]["title"], "金刚经");
        assert!(read_ok["data"]["content"].as_str().unwrap().contains("须菩提"));

        let (_, read_missing) = response_json(
            agent_action_handler(
                bot_headers.clone(),
                State(state.clone()),
                Json(AgentActionRequest {
                    tool: "fabushi_read_sutra".to_string(),
                    arguments: json!({ "sutra": "大悲咒" }),
                    user_id: None,
                    username: None,
                    display_name: None,
                    user: None,
                    resource_uri: None,
                }),
            )
            .await,
        )
        .await;
        assert_eq!(read_missing["ok"], false);
        assert_eq!(read_missing["available_sutras"].as_array().unwrap().len(), 8);

        // 4. fabushi_send_dharma via signed Telegram WebApp initData records real SQLite transfer.
        let mut tma_headers = HeaderMap::new();
        tma_headers.insert(
            "x-telegram-init-data",
            HeaderValue::from_str(&sign_test_init_data(token, 500_001, "lotus_agent")).unwrap(),
        );
        let (_, send_ok) = response_json(
            agent_action_handler(
                tma_headers.clone(),
                State(state.clone()),
                Json(AgentActionRequest {
                    tool: "fabushi_send_dharma".to_string(),
                    arguments: json!({ "sutra": "《金刚经》", "target_country": "CN" }),
                    user_id: None,
                    username: None,
                    display_name: None,
                    user: None,
                    resource_uri: None,
                }),
            )
            .await,
        )
        .await;
        assert_eq!(send_ok["ok"], true);
        assert_eq!(send_ok["data"]["content_title"], "金刚经");
        assert_eq!(send_ok["data"]["target_countries"], json!(["CN"]));
        assert_eq!(send_ok["data"]["total_transfer_count"], 1);
        assert!(!send_ok["buttons"].as_array().unwrap().is_empty());

        // 5. fabushi_send_dharma rejects unknown sutra honestly (no silent fallback).
        let (_, send_unknown) = response_json(
            agent_action_handler(
                tma_headers.clone(),
                State(state.clone()),
                Json(AgentActionRequest {
                    tool: "fabushi_send_dharma".to_string(),
                    arguments: json!({ "sutra": "阿弥陀经", "target_country": "ALL" }),
                    user_id: None,
                    username: None,
                    display_name: None,
                    user: None,
                    resource_uri: None,
                }),
            )
            .await,
        )
        .await;
        assert_eq!(send_unknown["ok"], false);
        assert_eq!(send_unknown["error"], "sutra_not_found");

        // 6. fabushi_record_practice persists to SQLite and fabushi_get_status reflects totals.
        let (_, prac_ok) = response_json(
            agent_action_handler(
                tma_headers.clone(),
                State(state.clone()),
                Json(AgentActionRequest {
                    tool: "fabushi_record_practice".to_string(),
                    arguments: json!({
                        "sutra": "心经",
                        "chant_count": 108,
                        "duration_minutes": 20,
                        "note": "早课回向"
                    }),
                    user_id: None,
                    username: None,
                    display_name: None,
                    user: None,
                    resource_uri: None,
                }),
            )
            .await,
        )
        .await;
        assert_eq!(prac_ok["ok"], true);
        assert_eq!(prac_ok["data"]["record"]["sutra_name"], "心经");
        assert_eq!(prac_ok["data"]["record"]["chant_count"], 108);

        let (_, status_ok) = response_json(
            agent_action_handler(
                tma_headers.clone(),
                State(state.clone()),
                Json(AgentActionRequest {
                    tool: "fabushi_get_status".to_string(),
                    arguments: json!({}),
                    user_id: None,
                    username: None,
                    display_name: None,
                    user: None,
                    resource_uri: None,
                }),
            )
            .await,
        )
        .await;
        assert_eq!(status_ok["ok"], true);
        assert_eq!(status_ok["state_summary"]["total_transfer_count"], 1);
        assert_eq!(status_ok["state_summary"]["total_practice_sessions"], 1);
        assert_eq!(status_ok["state_summary"]["total_practice_chants"], 108);

        // 7. fabushi_stop_dharma reports honest headless state.
        let (_, stop_ok) = response_json(
            agent_action_handler(
                tma_headers,
                State(state),
                Json(AgentActionRequest {
                    tool: "fabushi_stop_dharma".to_string(),
                    arguments: json!({}),
                    user_id: None,
                    username: None,
                    display_name: None,
                    user: None,
                    resource_uri: None,
                }),
            )
            .await,
        )
        .await;
        assert_eq!(stop_ok["ok"], true);
        assert_eq!(stop_ok["data"]["foreground_loop_active"], false);
    }

    #[tokio::test]
    async fn headless_custom_sutra_background_loop_starts_advances_and_stops() {
        let token = "777099:AAFabushiLoopTestToken";
        let state = Arc::new(
            FabushiServerState::open(FabushiServerConfig {
                im_server_url: "http://127.0.0.1:9".to_string(),
                bot_token: token.to_string(),
                bot_username: "fabushi_bot".to_string(),
                short_name: "fabushi".to_string(),
                db_path: PathBuf::from(":memory:"),
                ai_base_url: None,
                ai_api_key: None,
                ai_model: None,
            })
            .expect("open in-memory server state"),
        );

        let init_data = sign_test_init_data(token, 55_667, "sutra_looper");
        let mut tma_headers = HeaderMap::new();
        tma_headers.insert(
            "x-telegram-init-data",
            HeaderValue::from_str(&init_data).unwrap(),
        );

        // 1. Start background loop for downloaded non-built-in sutra 《僧伽吒经》
        let (_, started) = response_json(
            agent_action_handler(
                tma_headers.clone(),
                State(state.clone()),
                Json(AgentActionRequest {
                    tool: "fabushi_send_dharma".to_string(),
                    arguments: json!({
                        "custom_title": "《僧伽吒经》",
                        "custom_text": "如是我闻。一时婆伽婆住王舍城灵鹫山中，共大比丘众六万二千人俱。",
                        "target_country": "CN,JP",
                        "looping": true,
                        "interval_secs": 15,
                        "max_rounds": 5
                    }),
                    user_id: None,
                    username: None,
                    display_name: None,
                    user: None,
                    resource_uri: None,
                }),
            )
            .await,
        )
        .await;
        assert_eq!(started["ok"], true);
        assert_eq!(started["data"]["content_title"], "僧伽吒经");
        assert_eq!(started["data"]["content_kind"], "佛典经文");
        assert_eq!(started["data"]["looping"], true);
        assert_eq!(started["data"]["background_loop_active"], true);
        assert_eq!(started["data"]["loop_count"], 1);
        assert_eq!(started["data"]["interval_secs"], 15);
        assert_eq!(started["data"]["max_rounds"], 5);
        assert_eq!(started["state_summary"]["is_transferring"], true);
        assert_eq!(started["state_summary"]["is_looping"], true);
        let job_id = started["data"]["loop_job_id"].as_i64().expect("loop_job_id");

        // 2. Status and miniapp://fabushi/state reflect the active background loop
        let (_, status_active) = response_json(
            agent_action_handler(
                tma_headers.clone(),
                State(state.clone()),
                Json(AgentActionRequest {
                    tool: "fabushi_get_status".to_string(),
                    arguments: json!({}),
                    user_id: None,
                    username: None,
                    display_name: None,
                    user: None,
                    resource_uri: None,
                }),
            )
            .await,
        )
        .await;
        assert_eq!(status_active["ok"], true);
        assert_eq!(status_active["data"]["is_looping"], true);
        assert_eq!(status_active["state_summary"]["is_transferring"], true);
        assert_eq!(status_active["state_summary"]["loop_count"], 1);
        assert_eq!(
            status_active["state_summary"]["current_sending_scripture"],
            "僧伽吒经"
        );

        let (_, res_state) = response_json(
            agent_action_handler(
                tma_headers.clone(),
                State(state.clone()),
                Json(AgentActionRequest {
                    tool: "read_resource".to_string(),
                    arguments: json!({}),
                    user_id: None,
                    username: None,
                    display_name: None,
                    user: None,
                    resource_uri: Some("miniapp://fabushi/state".to_string()),
                }),
            )
            .await,
        )
        .await;
        assert_eq!(res_state["ok"], true);
        assert_eq!(res_state["data"]["active_loop_job"]["id"], job_id);

        // 3. Deterministically advance one scheduled background round
        {
            let conn = state.db_lock();
            conn.execute(
                "UPDATE fabushi_loop_jobs SET next_run_at_ms = 0 WHERE id = ?1",
                rusqlite::params![job_id],
            )
            .expect("make job due");
        }
        let processed = process_due_loop_jobs_once(&state).await;
        assert_eq!(processed, 1);

        let (_, status_round2) = response_json(
            agent_action_handler(
                tma_headers.clone(),
                State(state.clone()),
                Json(AgentActionRequest {
                    tool: "fabushi_get_status".to_string(),
                    arguments: json!({}),
                    user_id: None,
                    username: None,
                    display_name: None,
                    user: None,
                    resource_uri: None,
                }),
            )
            .await,
        )
        .await;
        assert_eq!(status_round2["state_summary"]["loop_count"], 2);
        assert_eq!(status_round2["state_summary"]["total_transfer_count"], 2);

        // 4. Stop the active background loop cleanly and verify cumulative totals
        let (_, stopped) = response_json(
            agent_action_handler(
                tma_headers.clone(),
                State(state.clone()),
                Json(AgentActionRequest {
                    tool: "fabushi_stop_dharma".to_string(),
                    arguments: json!({}),
                    user_id: None,
                    username: None,
                    display_name: None,
                    user: None,
                    resource_uri: None,
                }),
            )
            .await,
        )
        .await;
        assert_eq!(stopped["ok"], true);
        assert_eq!(stopped["data"]["stopped"], true);
        assert_eq!(stopped["data"]["background_loop_stopped"], true);
        assert_eq!(stopped["data"]["content_title"], "僧伽吒经");
        assert_eq!(stopped["data"]["completed_rounds"], 2);
        assert_eq!(stopped["state_summary"]["is_transferring"], false);
        assert_eq!(stopped["state_summary"]["is_looping"], false);
    }

    #[tokio::test]
    async fn headless_file_sending_supports_fabushi_files_inline_text_and_looping() {
        let token = "777108:AAFabushiFileSendTestToken";
        let state = Arc::new(
            FabushiServerState::open(FabushiServerConfig {
                im_server_url: "http://127.0.0.1:9".to_string(),
                bot_token: token.to_string(),
                bot_username: "fabushi_bot".to_string(),
                short_name: "fabushi".to_string(),
                db_path: PathBuf::from(":memory:"),
                ai_base_url: None,
                ai_api_key: None,
                ai_model: None,
            })
            .expect("open in-memory server state"),
        );

        let init_data = sign_test_init_data(token, 66_778, "file_sender");
        let mut tma_headers = HeaderMap::new();
        tma_headers.insert(
            "x-telegram-init-data",
            HeaderValue::from_str(&init_data).unwrap(),
        );

        // 1. Metadata-only large binary file via host-injected `_fabushi_files`
        let pdf_sha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let (_, pdf_res) = response_json(
            agent_action_handler(
                tma_headers.clone(),
                State(state.clone()),
                Json(AgentActionRequest {
                    tool: "fabushi_send_dharma".to_string(),
                    arguments: json!({
                        "_fabushi_files": [{
                            "file_name": "金刚经讲记.pdf",
                            "mime_type": "application/pdf",
                            "size_bytes": 12_582_912u64,
                            "sha256": pdf_sha,
                            "encoding": "metadata_only",
                            "content_base64": null,
                            "text_preview": null,
                            "inline_content_available": false
                        }],
                        "target_country": "CN"
                    }),
                    user_id: None,
                    username: None,
                    display_name: None,
                    user: None,
                    resource_uri: None,
                }),
            )
            .await,
        )
        .await;
        assert_eq!(pdf_res["ok"], true);
        assert_eq!(pdf_res["data"]["dispatched"], true);
        assert_eq!(pdf_res["data"]["content_title"], "金刚经讲记.pdf");
        assert_eq!(pdf_res["data"]["content_kind"], "本机文件");
        assert_eq!(pdf_res["data"]["file_name"], "金刚经讲记.pdf");
        assert_eq!(pdf_res["data"]["file_mime_type"], "application/pdf");
        assert_eq!(pdf_res["data"]["file_size_bytes"], 12_582_912u64);
        assert_eq!(pdf_res["data"]["file_sha256"], pdf_sha);
        assert_eq!(pdf_res["data"]["unit_bytes"], 12_582_912u64);
        assert_eq!(pdf_res["data"]["bytes_sent"], 12_582_912u64);

        // 2. Base64-encoded file via `_fabushi_files` computes exact bytes & sha256
        let expected_sha = bytes_to_lower_hex(&sha256_slices(&[b"Hello Dharma!"]));
        let (_, b64_res) = response_json(
            agent_action_handler(
                tma_headers.clone(),
                State(state.clone()),
                Json(AgentActionRequest {
                    tool: "fabushi_send_dharma".to_string(),
                    arguments: json!({
                        "_fabushi_files": [{
                            "file_name": "notes.txt",
                            "mime_type": "text/plain",
                            "encoding": "base64",
                            "content_base64": "SGVsbG8gRGhhcm1hIQ==",
                            "text_preview": "Hello Dharma!",
                            "inline_content_available": true
                        }],
                        "target_country": "CN,JP"
                    }),
                    user_id: None,
                    username: None,
                    display_name: None,
                    user: None,
                    resource_uri: None,
                }),
            )
            .await,
        )
        .await;
        assert_eq!(b64_res["ok"], true);
        assert_eq!(b64_res["data"]["content_kind"], "本机文件");
        assert_eq!(b64_res["data"]["file_size_bytes"], 13);
        assert_eq!(b64_res["data"]["unit_bytes"], 13);
        assert_eq!(b64_res["data"]["bytes_sent"], 26);
        assert_eq!(b64_res["data"]["file_sha256"], expected_sha);

        // 3. Inline `file_name` + `file_text` with `looping: true` starts & advances background loop
        let file_text = "愿以此功德，普及于一切，我等与众生，皆共成佛道。";
        let expected_text_len = file_text.len() as u64;
        let (_, loop_res) = response_json(
            agent_action_handler(
                tma_headers.clone(),
                State(state.clone()),
                Json(AgentActionRequest {
                    tool: "fabushi_send_dharma".to_string(),
                    arguments: json!({
                        "file_name": "回向偈.txt",
                        "file_text": file_text,
                        "target_country": "JP",
                        "looping": true,
                        "interval_secs": 15,
                        "max_rounds": 3
                    }),
                    user_id: None,
                    username: None,
                    display_name: None,
                    user: None,
                    resource_uri: None,
                }),
            )
            .await,
        )
        .await;
        assert_eq!(loop_res["ok"], true);
        assert_eq!(loop_res["data"]["content_title"], "回向偈.txt");
        assert_eq!(loop_res["data"]["content_kind"], "本机文件");
        assert_eq!(loop_res["data"]["file_size_bytes"], expected_text_len);
        assert_eq!(loop_res["data"]["unit_bytes"], expected_text_len);
        assert_eq!(loop_res["data"]["background_loop_active"], true);
        let job_id = loop_res["data"]["loop_job_id"].as_i64().expect("loop_job_id");

        {
            let conn = state.db_lock();
            conn.execute(
                "UPDATE fabushi_loop_jobs SET next_run_at_ms = 0 WHERE id = ?1",
                rusqlite::params![job_id],
            )
            .expect("make file loop job due");
        }
        assert_eq!(process_due_loop_jobs_once(&state).await, 1);

        let (_, stop_res) = response_json(
            agent_action_handler(
                tma_headers.clone(),
                State(state.clone()),
                Json(AgentActionRequest {
                    tool: "fabushi_stop_dharma".to_string(),
                    arguments: json!({}),
                    user_id: None,
                    username: None,
                    display_name: None,
                    user: None,
                    resource_uri: None,
                }),
            )
            .await,
        )
        .await;
        assert_eq!(stop_res["ok"], true);
        assert_eq!(stop_res["data"]["completed_rounds"], 2);
        assert_eq!(stop_res["data"]["content_title"], "回向偈.txt");

        // 4. Invalid base64 & unresolved raw `file_path` fail closed honestly
        let (_, bad_b64) = response_json(
            agent_action_handler(
                tma_headers.clone(),
                State(state.clone()),
                Json(AgentActionRequest {
                    tool: "fabushi_send_dharma".to_string(),
                    arguments: json!({
                        "file_name": "broken.bin",
                        "file_base64": "!!!not-base64!!!"
                    }),
                    user_id: None,
                    username: None,
                    display_name: None,
                    user: None,
                    resource_uri: None,
                }),
            )
            .await,
        )
        .await;
        assert_eq!(bad_b64["ok"], false);
        assert_eq!(bad_b64["error"], "invalid_file_base64");

        let (_, raw_path) = response_json(
            agent_action_handler(
                tma_headers,
                State(state),
                Json(AgentActionRequest {
                    tool: "fabushi_send_dharma".to_string(),
                    arguments: json!({ "file_path": "/tmp/sutra.txt" }),
                    user_id: None,
                    username: None,
                    display_name: None,
                    user: None,
                    resource_uri: None,
                }),
            )
            .await,
        )
        .await;
        assert_eq!(raw_path["ok"], false);
        assert_eq!(raw_path["error"], "unresolved_file_path");
    }
}
