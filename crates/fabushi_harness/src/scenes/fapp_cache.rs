//! Zero-copy bounded LRU caches (`axum::body::Bytes`) and ETag/header helpers for
//! [`super::runtime_server::LocalSceneRuntimeServer`].
//!
//! Caches prepared HTML documents, Three.js-rewritten JS modules, and cover images keyed by
//! content SHA-256 and runtime options so repeated swipes and reloads serve in microseconds
//! with zero multi-megabyte string scanning or `Vec<u8>` copies.

use std::collections::HashMap;

use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use parking_lot::Mutex;

use super::runtime_html::SceneInteractionMode;
use super::tour_bridge::SceneDprMode;

const MAX_PREPARED_HTML_ENTRIES: usize = 32;
const MAX_PREPARED_HTML_BYTES: usize = 48 * 1024 * 1024;
const MAX_REWRITTEN_JS_ENTRIES: usize = 128;
const MAX_REWRITTEN_JS_BYTES: usize = 16 * 1024 * 1024;
const MAX_LOOPBACK_COVER_ENTRIES: usize = 128;
const MAX_LOOPBACK_COVER_BYTES: usize = 16 * 1024 * 1024;

pub(super) const HTML_CACHE_CONTROL: &str = "private, max-age=60";
pub(super) const IMMUTABLE_ASSET_CACHE_CONTROL: &str = "private, max-age=31536000, immutable";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct PreparedHtmlCacheKey {
    pub app_or_slug: String,
    pub slot: &'static str,
    pub sha256: String,
    pub interaction: SceneInteractionMode,
    pub autoplay_tour: bool,
    pub muted: bool,
    pub preload: bool,
    pub dpr: SceneDprMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct RewrittenJsCacheKey {
    pub app_id: String,
    pub slot: &'static str,
    pub sha256: String,
}

#[derive(Debug, Clone)]
pub(super) struct CachedPreparedHtml {
    pub body: Bytes,
    pub etag: String,
    pub csp: String,
}

#[derive(Debug, Clone)]
pub(super) struct CachedLoopbackCover {
    pub body: Bytes,
    pub mime_type: String,
    pub etag: String,
}

struct LruEntry<V> {
    value: V,
    size_bytes: usize,
    tick: u64,
}

struct BoundedBytesLru<K, V> {
    entries: HashMap<K, LruEntry<V>>,
    total_bytes: usize,
    tick: u64,
    max_entries: usize,
    max_bytes: usize,
}

impl<K: Eq + std::hash::Hash + Clone, V: Clone> BoundedBytesLru<K, V> {
    fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            total_bytes: 0,
            tick: 0,
            max_entries,
            max_bytes,
        }
    }

    fn get(&mut self, key: &K) -> Option<V> {
        let next = self.tick.wrapping_add(1);
        self.tick = next;
        let entry = self.entries.get_mut(key)?;
        entry.tick = next;
        Some(entry.value.clone())
    }

    fn insert(&mut self, key: K, value: V, size_bytes: usize) {
        if size_bytes > self.max_bytes {
            return;
        }
        if let Some(prev) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.size_bytes);
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= self.max_entries
                || self.total_bytes.saturating_add(size_bytes) > self.max_bytes)
        {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.tick)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.size_bytes);
            }
        }
        let next = self.tick.wrapping_add(1);
        self.tick = next;
        self.total_bytes = self.total_bytes.saturating_add(size_bytes);
        self.entries.insert(
            key,
            LruEntry {
                value,
                size_bytes,
                tick: next,
            },
        );
    }
}

/// Process-local zero-copy HTTP response cache owned by [`super::runtime_server::RuntimeServerState`].
pub(super) struct PreparedResponseCache {
    html: Mutex<BoundedBytesLru<PreparedHtmlCacheKey, CachedPreparedHtml>>,
    rewritten_js: Mutex<BoundedBytesLru<RewrittenJsCacheKey, Bytes>>,
    covers: Mutex<BoundedBytesLru<(String, String), CachedLoopbackCover>>,
}

impl Default for PreparedResponseCache {
    fn default() -> Self {
        Self {
            html: Mutex::new(BoundedBytesLru::new(
                MAX_PREPARED_HTML_ENTRIES,
                MAX_PREPARED_HTML_BYTES,
            )),
            rewritten_js: Mutex::new(BoundedBytesLru::new(
                MAX_REWRITTEN_JS_ENTRIES,
                MAX_REWRITTEN_JS_BYTES,
            )),
            covers: Mutex::new(BoundedBytesLru::new(
                MAX_LOOPBACK_COVER_ENTRIES,
                MAX_LOOPBACK_COVER_BYTES,
            )),
        }
    }
}

impl PreparedResponseCache {
    pub(super) fn get_html(&self, key: &PreparedHtmlCacheKey) -> Option<CachedPreparedHtml> {
        self.html.lock().get(key)
    }

    pub(super) fn insert_html(&self, key: PreparedHtmlCacheKey, value: CachedPreparedHtml) {
        let sz = value.body.len();
        self.html.lock().insert(key, value, sz);
    }

    pub(super) fn get_js(&self, key: &RewrittenJsCacheKey) -> Option<Bytes> {
        self.rewritten_js.lock().get(key)
    }

    pub(super) fn insert_js(&self, key: RewrittenJsCacheKey, body: Bytes) {
        let sz = body.len();
        self.rewritten_js.lock().insert(key, body, sz);
    }

    pub(super) fn get_cover(&self, app_id: &str, version_key: &str) -> Option<CachedLoopbackCover> {
        self.covers
            .lock()
            .get(&(app_id.to_string(), version_key.to_string()))
    }

    pub(super) fn insert_cover(
        &self,
        app_id: String,
        version_key: String,
        cover: CachedLoopbackCover,
    ) {
        let sz = cover.body.len();
        self.covers.lock().insert((app_id, version_key), cover, sz);
    }
}

fn normalize_etag(tag: &str) -> &str {
    tag.trim()
        .trim_start_matches("W/")
        .trim_start_matches("w/")
        .trim()
}

/// Returns `true` when `If-None-Match` contains a matching ETag or `*`.
pub(super) fn if_none_match_matches(headers: &HeaderMap, etag: &str) -> bool {
    let Some(raw) = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let target = normalize_etag(etag);
    raw.split(',')
        .any(|cand| cand.trim() == "*" || normalize_etag(cand) == target)
}

/// Parses an optional query bool flag (`"1"` / `"true"` -> `true`, `"0"` / `"false"` -> `false`).
pub(super) fn parse_bool_query(raw: Option<&str>, default: bool) -> bool {
    match raw.map(str::trim) {
        Some(v) if v == "1" || v.eq_ignore_ascii_case("true") => true,
        Some(v) if v == "0" || v.eq_ignore_ascii_case("false") => false,
        _ => default,
    }
}

/// Builds a security-hardened loopback HTTP response backed by zero-copy [`Bytes`] with optional
/// CSP, ETag, and Cache-Control headers.
pub(super) fn security_headers_bytes_response(
    status: StatusCode,
    content_type: &str,
    body: Bytes,
    csp: Option<&str>,
    etag: Option<&str>,
    cache_control: Option<&str>,
) -> Response {
    let mut resp = (status, body).into_response();
    let headers = resp.headers_mut();
    if let Ok(ct) = HeaderValue::from_str(content_type) {
        headers.insert(header::CONTENT_TYPE, ct);
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
    );
    if let Some(policy) = csp
        && let Ok(val) = HeaderValue::from_str(policy)
    {
        headers.insert(header::CONTENT_SECURITY_POLICY, val);
    }
    if let Some(tag) = etag
        && let Ok(val) = HeaderValue::from_str(tag)
    {
        headers.insert(header::ETAG, val);
    }
    if let Some(cc) = cache_control
        && let Ok(val) = HeaderValue::from_str(cc)
    {
        headers.insert(header::CACHE_CONTROL, val);
    }
    resp
}

/// Builds a `304 Not Modified` response preserving `ETag` and `Cache-Control`.
pub(super) fn not_modified_response(etag: &str, cache_control: &str) -> Response {
    let mut resp = StatusCode::NOT_MODIFIED.into_response();
    let headers = resp.headers_mut();
    if let Ok(val) = HeaderValue::from_str(etag) {
        headers.insert(header::ETAG, val);
    }
    if let Ok(val) = HeaderValue::from_str(cache_control) {
        headers.insert(header::CACHE_CONTROL, val);
    }
    resp
}

const MAX_VIDEO_RANGE_CHUNK_BYTES: u64 = 2 * 1024 * 1024;

pub(super) fn parse_byte_range(range_header: &str, file_len: u64) -> Option<(u64, u64)> {
    if file_len == 0 {
        return None;
    }
    let spec = range_header.trim().strip_prefix("bytes=")?;
    let first_part = spec.split(',').next()?.trim();
    let (start_s, end_s) = first_part.split_once('-')?;
    if start_s.is_empty() {
        let suffix: u64 = end_s.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = file_len.saturating_sub(suffix);
        return Some((start, file_len - 1));
    }
    let start: u64 = start_s.parse().ok()?;
    if start >= file_len {
        return None;
    }
    let requested_end = if end_s.is_empty() {
        (start.saturating_add(MAX_VIDEO_RANGE_CHUNK_BYTES - 1)).min(file_len - 1)
    } else {
        end_s.parse::<u64>().ok()?.min(file_len - 1)
    };
    if requested_end < start {
        return None;
    }
    Some((
        start,
        requested_end.min(start.saturating_add(MAX_VIDEO_RANGE_CHUNK_BYTES - 1)),
    ))
}

/// Streams a local scene video file over loopback HTTP with RFC 7233 `Range` support.
pub(super) async fn serve_local_video_file(
    video_path: &std::path::Path,
    headers: &HeaderMap,
) -> Response {
    use std::io::SeekFrom;
    use tokio::io::{AsyncReadExt, AsyncSeekExt};

    let Ok(mut file) = tokio::fs::File::open(video_path).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(meta) = file.metadata().await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let file_len = meta.len();
    let content_type = if video_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("webm"))
    {
        "video/webm"
    } else {
        "video/mp4"
    };

    if let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        let Some((start, end)) = parse_byte_range(range_val, file_len) else {
            return (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{file_len}"))],
            )
                .into_response();
        };
        let chunk_len = end - start + 1;
        if file.seek(SeekFrom::Start(start)).await.is_err() {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        let mut buf = vec![0u8; chunk_len as usize];
        if file.read_exact(&mut buf).await.is_err() {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        let mut resp = (StatusCode::PARTIAL_CONTENT, axum::body::Body::from(buf)).into_response();
        let h = resp.headers_mut();
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        if let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{end}/{file_len}")) {
            h.insert(header::CONTENT_RANGE, v);
        }
        if let Ok(v) = HeaderValue::from_str(&chunk_len.to_string()) {
            h.insert(header::CONTENT_LENGTH, v);
        }
        return resp;
    }

    let first_len = file_len.min(MAX_VIDEO_RANGE_CHUNK_BYTES);
    let mut buf = vec![0u8; first_len as usize];
    if file.read_exact(&mut buf).await.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let status = if first_len < file_len {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    let mut resp = (status, axum::body::Body::from(buf)).into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if first_len < file_len
        && let Ok(v) = HeaderValue::from_str(&format!("bytes 0-{}/{file_len}", first_len - 1))
    {
        h.insert(header::CONTENT_RANGE, v);
    }
    if let Ok(v) = HeaderValue::from_str(&first_len.to_string()) {
        h.insert(header::CONTENT_LENGTH, v);
    }
    resp
}
