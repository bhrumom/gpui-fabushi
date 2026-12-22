//! Zero-copy bounded L1 RAM LRU + persistent L2 disk cache (`~/.fabushi/cache/scenes_prepared/`),
//! immutable vendor/asset ETag helpers, and local video streaming for
//! [`super::runtime_server::LocalSceneRuntimeServer`].

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use parking_lot::{Mutex, RwLock};

use crate::apps::package::sha256_hex;

use super::disk_cache::PreparedDiskCache;
use super::runtime_html::{SceneInteractionMode, default_runtime_cache_epoch};
use super::runtime_server::RuntimeServerState;
use super::scene_profiler::ScenePerfProfile;
use super::tour_bridge::SceneDprMode;
use super::vendor::resolve_vendor_three_asset;

const MAX_PREPARED_HTML_ENTRIES: usize = 64;
const MAX_PREPARED_HTML_BYTES: usize = 96 * 1024 * 1024;
const MAX_REWRITTEN_JS_ENTRIES: usize = 192;
const MAX_REWRITTEN_JS_BYTES: usize = 32 * 1024 * 1024;
const MAX_LOOPBACK_COVER_ENTRIES: usize = 128;
const MAX_LOOPBACK_COVER_BYTES: usize = 16 * 1024 * 1024;
const MAX_BUNDLE_PROFILE_ENTRIES: usize = 256;
const MAX_BUNDLE_PROFILE_BYTES: usize = 64 * 1024;

pub(super) const HTML_CACHE_CONTROL: &str = "private, max-age=60";
pub(super) const IMMUTABLE_ASSET_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";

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

impl PreparedHtmlCacheKey {
    fn disk_key_hash(&self, epoch: &str) -> String {
        let raw = format!(
            "html\0{epoch}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}",
            self.app_or_slug,
            self.slot,
            self.sha256,
            self.interaction.as_str(),
            u8::from(self.autoplay_tour),
            u8::from(self.muted),
            u8::from(self.preload),
            self.dpr.as_str(),
        );
        sha256_hex(raw.as_bytes())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct RewrittenJsCacheKey {
    pub app_id: String,
    pub slot: &'static str,
    pub sha256: String,
}

impl RewrittenJsCacheKey {
    fn disk_key_hash(&self, epoch: &str) -> String {
        let raw = format!("js\0{epoch}\0{}\0{}\0{}", self.app_id, self.slot, self.sha256);
        sha256_hex(raw.as_bytes())
    }
}

#[derive(Debug, Clone)]
pub(super) struct CachedPreparedHtml {
    pub body: Bytes,
    pub etag: String,
    pub etag_header: Option<HeaderValue>,
    pub csp_header: Option<HeaderValue>,
}

impl CachedPreparedHtml {
    pub(super) fn new(body: Bytes, etag: String, csp: String) -> Self {
        let etag_header = HeaderValue::from_str(&etag).ok();
        let csp_header = (!csp.is_empty())
            .then(|| HeaderValue::from_str(&csp).ok())
            .flatten();
        Self {
            body,
            etag,
            etag_header,
            csp_header,
        }
    }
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

    fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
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

/// Process-local zero-copy L1 RAM + persistent L2 disk HTTP response cache owned by
/// [`super::runtime_server::RuntimeServerState`].
pub(super) struct PreparedResponseCache {
    html: Mutex<BoundedBytesLru<PreparedHtmlCacheKey, CachedPreparedHtml>>,
    rewritten_js: Mutex<BoundedBytesLru<RewrittenJsCacheKey, Bytes>>,
    covers: Mutex<BoundedBytesLru<(String, String), CachedLoopbackCover>>,
    bundle_profiles: Mutex<BoundedBytesLru<String, ScenePerfProfile>>,
    disk: RwLock<Option<Arc<PreparedDiskCache>>>,
    epoch: RwLock<String>,
}

impl Default for PreparedResponseCache {
    fn default() -> Self {
        Self::new_with_disk(None)
    }
}

impl PreparedResponseCache {
    fn new_with_disk(disk: Option<Arc<PreparedDiskCache>>) -> Self {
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
            bundle_profiles: Mutex::new(BoundedBytesLru::new(
                MAX_BUNDLE_PROFILE_ENTRIES,
                MAX_BUNDLE_PROFILE_BYTES,
            )),
            disk: RwLock::new(disk),
            epoch: RwLock::new(default_runtime_cache_epoch()),
        }
    }

    #[cfg(not(test))]
    pub(super) fn open_default() -> Self {
        use super::disk_cache::{
            DEFAULT_PREPARED_DISK_CACHE_MAX_BYTES, DEFAULT_PREPARED_DISK_CACHE_MAX_ENTRIES,
            SceneDiskCache,
        };
        let disk = SceneDiskCache::default_prepared_cache_dir().map(|dir| {
            Arc::new(PreparedDiskCache::new(
                dir,
                DEFAULT_PREPARED_DISK_CACHE_MAX_BYTES,
                DEFAULT_PREPARED_DISK_CACHE_MAX_ENTRIES,
            ))
        });
        Self::new_with_disk(disk)
    }

    pub(super) fn set_disk_cache_dir(
        &self,
        dir: Option<PathBuf>,
        max_bytes: u64,
        max_entries: usize,
    ) {
        *self.disk.write() =
            dir.map(|d| Arc::new(PreparedDiskCache::new(d, max_bytes, max_entries)));
    }

    pub(super) fn set_cache_epoch(&self, epoch: String) {
        let trimmed = epoch.trim();
        let next = if trimmed.is_empty() {
            default_runtime_cache_epoch()
        } else {
            trimmed.to_string()
        };
        let mut guard = self.epoch.write();
        if *guard != next {
            *guard = next;
            self.html.lock().clear();
            self.rewritten_js.lock().clear();
        }
    }

    pub(super) fn cache_epoch(&self) -> String {
        self.epoch.read().clone()
    }

    pub(super) fn has_disk_cache(&self) -> bool {
        self.disk.read().is_some()
    }

    pub(super) fn get_html(&self, key: &PreparedHtmlCacheKey) -> Option<CachedPreparedHtml> {
        self.html.lock().get(key)
    }

    pub(super) fn insert_html(&self, key: PreparedHtmlCacheKey, value: CachedPreparedHtml) {
        let sz = value.body.len();
        self.html.lock().insert(key, value, sz);
    }

    pub(super) fn get_html_disk_sync(
        &self,
        key: &PreparedHtmlCacheKey,
        session_token: &str,
    ) -> Option<CachedPreparedHtml> {
        let disk = self.disk.read().clone()?;
        let epoch = self.cache_epoch();
        let key_hash = key.disk_key_hash(&epoch);
        let (body, etag, csp) =
            disk.read_entry_sync(&key_hash, &epoch, "html", &key.sha256, session_token)?;
        let cached = CachedPreparedHtml::new(body, etag, csp);
        self.insert_html(key.clone(), cached.clone());
        Some(cached)
    }

    pub(super) async fn get_html_disk(
        &self,
        key: &PreparedHtmlCacheKey,
        session_token: &str,
    ) -> Option<CachedPreparedHtml> {
        let disk = self.disk.read().clone()?;
        let epoch = self.cache_epoch();
        let key_hash = key.disk_key_hash(&epoch);
        let source_sha = key.sha256.clone();
        let tok = session_token.to_string();
        let (body, etag, csp) = tokio::task::spawn_blocking(move || {
            disk.read_entry_sync(&key_hash, &epoch, "html", &source_sha, &tok)
        })
        .await
        .ok()??;
        let cached = CachedPreparedHtml::new(body, etag, csp);
        self.insert_html(key.clone(), cached.clone());
        Some(cached)
    }

    pub(super) fn put_html_disk_sync(
        &self,
        key: &PreparedHtmlCacheKey,
        epoch: &str,
        etag: &str,
        csp: &str,
        template_body: &[u8],
        token_offsets: &[u32],
    ) {
        let Some(disk) = self.disk.read().clone() else {
            return;
        };
        let key_hash = key.disk_key_hash(epoch);
        disk.write_entry_sync(
            &key_hash,
            epoch,
            "html",
            &key.sha256,
            etag,
            csp,
            template_body,
            token_offsets,
        );
    }

    pub(super) fn get_js(&self, key: &RewrittenJsCacheKey) -> Option<Bytes> {
        self.rewritten_js.lock().get(key)
    }

    pub(super) fn insert_js(&self, key: RewrittenJsCacheKey, body: Bytes) {
        let sz = body.len();
        self.rewritten_js.lock().insert(key, body, sz);
    }

    pub(super) async fn get_js_disk(
        &self,
        key: &RewrittenJsCacheKey,
        session_token: &str,
    ) -> Option<Bytes> {
        let disk = self.disk.read().clone()?;
        let epoch = self.cache_epoch();
        let key_hash = key.disk_key_hash(&epoch);
        let source_sha = key.sha256.clone();
        let tok = session_token.to_string();
        let (body, _, _) = tokio::task::spawn_blocking(move || {
            disk.read_entry_sync(&key_hash, &epoch, "js", &source_sha, &tok)
        })
        .await
        .ok()??;
        self.insert_js(key.clone(), body.clone());
        Some(body)
    }

    pub(super) fn put_js_disk_sync(
        &self,
        key: &RewrittenJsCacheKey,
        epoch: &str,
        etag: &str,
        template_body: &[u8],
        token_offsets: &[u32],
    ) {
        let Some(disk) = self.disk.read().clone() else {
            return;
        };
        let key_hash = key.disk_key_hash(epoch);
        disk.write_entry_sync(
            &key_hash,
            epoch,
            "js",
            &key.sha256,
            etag,
            "",
            template_body,
            token_offsets,
        );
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

    pub(super) fn get_bundle_profile(&self, pkg_sha: &str) -> Option<ScenePerfProfile> {
        let clean = pkg_sha.trim();
        if clean.is_empty() {
            return None;
        }
        self.bundle_profiles.lock().get(&clean.to_ascii_lowercase())
    }

    pub(super) fn insert_bundle_profile(&self, pkg_sha: String, profile: ScenePerfProfile) {
        let clean = pkg_sha.trim().to_ascii_lowercase();
        if clean.is_empty() {
            return;
        }
        let est_bytes = clean.len() + std::mem::size_of::<ScenePerfProfile>();
        self.bundle_profiles.lock().insert(clean, profile, est_bytes);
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

fn insert_common_security_headers(headers: &mut HeaderMap) {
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
}

/// Builds a security-hardened loopback HTTP response backed by zero-copy [`Bytes`].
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
    insert_common_security_headers(headers);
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

/// Fast-path response builder for cached HTML using pre-parsed `HeaderValue`s and zero-copy `Bytes`.
pub(super) fn cached_html_response(cached: CachedPreparedHtml, req_headers: &HeaderMap) -> Response {
    let cache_control = if cached.etag.starts_with("\"fapp-html-partial-") {
        "no-store"
    } else {
        HTML_CACHE_CONTROL
    };
    if if_none_match_matches(req_headers, &cached.etag) {
        return not_modified_response(&cached.etag, cache_control);
    }
    let mut resp = (StatusCode::OK, cached.body).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    insert_common_security_headers(headers);
    if let Some(csp) = cached.csp_header {
        headers.insert(header::CONTENT_SECURITY_POLICY, csp);
    }
    if let Some(etag) = cached.etag_header {
        headers.insert(header::ETAG, etag);
    }
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control),
    );
    resp
}

/// Fast-path response builder for immutable static assets (covers, JS, media).
pub(super) fn cached_immutable_asset_response(
    body: Bytes,
    mime_type: &str,
    etag: &str,
    req_headers: &HeaderMap,
) -> Response {
    if if_none_match_matches(req_headers, etag) {
        return not_modified_response(etag, IMMUTABLE_ASSET_CACHE_CONTROL);
    }
    security_headers_bytes_response(
        StatusCode::OK,
        mime_type,
        body,
        None,
        Some(etag),
        Some(IMMUTABLE_ASSET_CACHE_CONTROL),
    )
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

fn vendor_etag_cached(clean_rel: &str) -> HeaderValue {
    static VENDOR_ETAGS: OnceLock<RwLock<HashMap<String, HeaderValue>>> = OnceLock::new();
    let map = VENDOR_ETAGS.get_or_init(|| RwLock::new(HashMap::new()));
    if let Some(hit) = map.read().get(clean_rel).cloned() {
        return hit;
    }
    let tag = format!("\"three-r180-{}\"", &sha256_hex(clean_rel.as_bytes())[..16]);
    let val =
        HeaderValue::from_str(&tag).unwrap_or_else(|_| HeaderValue::from_static("\"three-r180\""));
    map.write().insert(clean_rel.to_string(), val.clone());
    val
}

/// Zero-copy static vendor Three.js r180 handler with memoized strong ETag & immutable caching.
pub(super) async fn serve_three_vendor_file(
    State(state): State<Arc<RuntimeServerState>>,
    Path((token, rel_path)): Path<(String, String)>,
    req_headers: HeaderMap,
) -> Response {
    if !state.verify_token(&token) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let clean = rel_path.trim().trim_start_matches('/');
    let Some(bytes) = resolve_vendor_three_asset(clean) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let etag_val = vendor_etag_cached(clean);
    if let Ok(etag_str) = etag_val.to_str()
        && if_none_match_matches(&req_headers, etag_str)
    {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        resp.headers_mut().insert(header::ETAG, etag_val);
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(IMMUTABLE_ASSET_CACHE_CONTROL),
        );
        return resp;
    }
    let mut resp = (StatusCode::OK, Bytes::from_static(bytes)).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/javascript; charset=utf-8"),
    );
    insert_common_security_headers(headers);
    headers.insert(header::ETAG, etag_val);
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(IMMUTABLE_ASSET_CACHE_CONTROL),
    );
    resp
}

const MAX_VIDEO_RANGE_CHUNK_BYTES: u64 = 2 * 1024 * 1024;

pub(super) fn parse_byte_range(range_header: &str, file_len: u64) -> Option<(u64, u64)> {
    if file_len == 0 {
        return None;
    }
    let spec = range_header.trim().strip_prefix("bytes=")?;
    let (start_s, end_s) = spec.split(',').next()?.trim().split_once('-')?;
    if start_s.is_empty() {
        let suffix: u64 = end_s.parse().ok()?;
        return (suffix > 0).then(|| (file_len.saturating_sub(suffix), file_len - 1));
    }
    let start: u64 = start_s.parse().ok()?;
    if start >= file_len {
        return None;
    }
    let requested_end = if end_s.is_empty() {
        start.saturating_add(MAX_VIDEO_RANGE_CHUNK_BYTES - 1).min(file_len - 1)
    } else {
        end_s.parse::<u64>().ok()?.min(file_len - 1)
    };
    (requested_end >= start).then(|| {
        (
            start,
            requested_end.min(start.saturating_add(MAX_VIDEO_RANGE_CHUNK_BYTES - 1)),
        )
    })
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
