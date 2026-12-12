//! Chrome-style portable browser data sync payloads, bounded gzip codecs, cookie/storage
//! sanitizers, and deterministic conflict-free merge engines for Fabushi Cloud Browser Sync.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Cursor, Read, Write};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::engine::bookmarks::BrowserBookmark;
use crate::engine::history::HistoryVisit;
use crate::engine::prompts::SiteDecision;
use crate::engine::protocol::{CookieSameSite, WireCookie};
use crate::session_import::LocalStorageMap;
use crate::types::{BotBrowserError, BrowserCookie, SameSitePolicy};

pub const BROWSER_SYNC_SCHEMA_VERSION: u32 = 1;

/// Canonical encrypted item keys stored inside `user_vault_items`.
pub const BROWSER_SESSION_SYNC_ITEM_KEY: &str = "browser_profile_session_v1";
pub const BROWSER_HISTORY_SYNC_ITEM_KEY: &str = "history_v1";
pub const BROWSER_BOOKMARKS_SYNC_ITEM_KEY: &str = "bookmarks_v1";
pub const BROWSER_TABS_SYNC_ITEM_KEY: &str = "tabs_v1";
pub const BROWSER_SETTINGS_SYNC_ITEM_KEY: &str = "settings_v1";

pub const MAX_SYNC_COOKIES: usize = 20_000;
pub const MAX_SYNC_LOCAL_STORAGE_ORIGINS: usize = 256;
pub const MAX_SYNC_LOCAL_STORAGE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_SYNC_HISTORY_ENTRIES: usize = 10_000;
pub const MAX_SYNC_OPEN_TABS: usize = 25;
pub const MAX_SYNC_CLOSED_TABS: usize = 25;
pub const MAX_SYNC_COMPRESSED_BYTES: usize = 12 * 1024 * 1024;
pub const MAX_SYNC_UNPACKED_BYTES: usize = 32 * 1024 * 1024;

const PROBE_COOKIE_HOST: &str = "cookie-check.opencode.invalid";
const PROBE_COOKIE_NAME: &str = "opencode_cookie_check";

fn default_schema_v1() -> u32 {
    BROWSER_SYNC_SCHEMA_VERSION
}

fn default_profile_id() -> String {
    "default".to_string()
}

/// Portable encrypted website login state (cookies + per-origin `localStorage`).
/// Strictly redacted in `Debug` and zeroized on drop.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserSessionSyncPayload {
    #[serde(default = "default_schema_v1")]
    pub schema_version: u32,
    #[serde(default)]
    pub cookies: Vec<BrowserCookie>,
    #[serde(default)]
    pub local_storage: LocalStorageMap,
    #[serde(default)]
    pub cleared_before_ms: i64,
    #[serde(default)]
    pub updated_at_ms: i64,
}

impl std::fmt::Debug for BrowserSessionSyncPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserSessionSyncPayload")
            .field("schema_version", &self.schema_version)
            .field("cookie_count", &self.cookies.len())
            .field("local_storage_origins", &self.local_storage.len())
            .field("cleared_before_ms", &self.cleared_before_ms)
            .field("updated_at_ms", &self.updated_at_ms)
            .finish()
    }
}

impl Zeroize for BrowserSessionSyncPayload {
    fn zeroize(&mut self) {
        for c in &mut self.cookies {
            c.zeroize();
        }
        self.cookies.clear();
        for (_origin, kv) in &mut self.local_storage {
            for (_k, v) in kv.iter_mut() {
                v.zeroize();
            }
            kv.clear();
        }
        self.local_storage.clear();
        self.cleared_before_ms.zeroize();
        self.updated_at_ms.zeroize();
    }
}

impl Drop for BrowserSessionSyncPayload {
    fn drop(&mut self) {
        self.zeroize();
    }
}

impl ZeroizeOnDrop for BrowserSessionSyncPayload {}

/// Syncable browsing history snapshot with per-URL deletion tombstones and clear-all watermark.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserHistorySyncPayload {
    #[serde(default = "default_schema_v1")]
    pub schema_version: u32,
    #[serde(default)]
    pub visits: Vec<HistoryVisit>,
    #[serde(default)]
    pub deleted_urls: BTreeMap<String, i64>,
    #[serde(default)]
    pub cleared_before_ms: i64,
    #[serde(default)]
    pub updated_at_ms: i64,
}

/// Syncable bookmark collection including recent deletion tombstones.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserBookmarksSyncPayload {
    #[serde(default = "default_schema_v1")]
    pub schema_version: u32,
    #[serde(default)]
    pub bookmarks: Vec<BrowserBookmark>,
    #[serde(default)]
    pub updated_at_ms: i64,
}

/// Single user-owned `http(s)` tab synced across devices.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncedBrowserTab {
    pub id: String,
    #[serde(default)]
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub nav_history: Vec<String>,
    #[serde(default)]
    pub nav_index: usize,
    #[serde(default = "default_profile_id")]
    pub profile_id: String,
    #[serde(default)]
    pub updated_at_ms: i64,
}

/// Recently closed user tab synced for cross-device reopen (`Cmd/Ctrl+Shift+T`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncedClosedBrowserTab {
    #[serde(default)]
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub closed_at_ms: i64,
}

/// Syncable open & recently closed browser tabs snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserTabsSyncPayload {
    #[serde(default = "default_schema_v1")]
    pub schema_version: u32,
    #[serde(default)]
    pub tabs: Vec<SyncedBrowserTab>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tab_id: Option<String>,
    #[serde(default)]
    pub closed_tabs: Vec<SyncedClosedBrowserTab>,
    #[serde(default)]
    pub source_device: String,
    #[serde(default)]
    pub updated_at_ms: i64,
}

/// Syncable cross-device site permissions, page zoom levels, and portable browser preferences.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BrowserSettingsSyncPayload {
    #[serde(default = "default_schema_v1")]
    pub schema_version: u32,
    #[serde(default)]
    pub site_permissions: Vec<SiteDecision>,
    #[serde(default)]
    pub site_zoom: BTreeMap<String, f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_search_engine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_links_in_builtin_browser: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_open_agent_pages: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_signins_with_remote: Option<bool>,
    #[serde(default)]
    pub agent_allowed_origins: Vec<String>,
    #[serde(default)]
    pub agent_blocked_origins: Vec<String>,
    #[serde(default)]
    pub updated_at_ms: i64,
}

/// Returns `true` when `host` refers to machine-local loopback (`localhost`, `127.0.0.0/8`, `::1`).
pub fn is_loopback_cookie_host(host: &str) -> bool {
    let bare = host
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if bare.is_empty() {
        return true;
    }
    if bare == "localhost" || bare.ends_with(".localhost") {
        return true;
    }
    match bare.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => v4.is_loopback(),
        Ok(std::net::IpAddr::V6(v6)) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        Err(_) => false,
    }
}

/// Returns `true` if `cookie` is valid, non-loopback, non-probe, and unexpired at `now_unix_secs`.
/// Retains session cookies (`expires == None`) so active logins survive cross-device restore.
pub fn is_syncable_cookie(cookie: &BrowserCookie, now_unix_secs: i64) -> bool {
    let name = cookie.name.trim();
    let domain = cookie.domain.trim();
    if name.is_empty() || domain.is_empty() {
        return false;
    }
    if domain
        .trim_start_matches('.')
        .eq_ignore_ascii_case(PROBE_COOKIE_HOST)
        && name == PROBE_COOKIE_NAME
    {
        return false;
    }
    if is_loopback_cookie_host(domain) {
        return false;
    }
    if cookie.is_expired_at(now_unix_secs) {
        return false;
    }
    true
}

/// Converts a CEF `WireCookie` into a portable `BrowserCookie`.
pub fn wire_cookie_to_browser_cookie(wc: &WireCookie) -> BrowserCookie {
    let same_site = match wc.same_site {
        CookieSameSite::Strict => Some(SameSitePolicy::Strict),
        CookieSameSite::Lax => Some(SameSitePolicy::Lax),
        CookieSameSite::NoRestriction => Some(SameSitePolicy::None),
        CookieSameSite::Unspecified => None,
    };
    let host_only = !wc.host.starts_with('.');
    let expires = wc
        .expires
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| v.round() as i64);
    BrowserCookie {
        name: wc.name.clone(),
        value: wc.value.clone(),
        domain: wc.host.clone(),
        path: if wc.path.is_empty() {
            "/".to_string()
        } else {
            wc.path.clone()
        },
        secure: wc.secure,
        http_only: wc.http_only,
        same_site,
        expires,
        host_only,
        session: expires.is_none(),
    }
}

/// Converts a portable `BrowserCookie` into a CEF `WireCookie`.
pub fn browser_cookie_to_wire_cookie(c: &BrowserCookie) -> WireCookie {
    let host = if c.host_only {
        c.domain.trim().trim_start_matches('.').to_string()
    } else if c.domain.trim().starts_with('.') {
        c.domain.trim().to_string()
    } else {
        format!(".{}", c.domain.trim())
    };
    WireCookie {
        host,
        name: c.name.clone(),
        value: c.value.clone(),
        path: if c.path.is_empty() {
            "/".to_string()
        } else {
            c.path.clone()
        },
        secure: c.secure,
        http_only: c.http_only,
        expires: c.expires.map(|s| s as f64),
        same_site: match c.same_site {
            Some(SameSitePolicy::Strict) => CookieSameSite::Strict,
            Some(SameSitePolicy::Lax) => CookieSameSite::Lax,
            Some(SameSitePolicy::None) => CookieSameSite::NoRestriction,
            None => CookieSameSite::Unspecified,
        },
    }
}

pub fn wire_cookies_to_browser_cookies(cookies: &[WireCookie]) -> Vec<BrowserCookie> {
    cookies.iter().map(wire_cookie_to_browser_cookie).collect()
}

pub fn browser_cookies_to_wire_cookies(cookies: &[BrowserCookie]) -> Vec<WireCookie> {
    cookies.iter().map(browser_cookie_to_wire_cookie).collect()
}

fn cookie_identity_key(c: &BrowserCookie) -> (String, String, String) {
    (
        c.domain.trim().to_ascii_lowercase(),
        if c.path.is_empty() {
            "/".to_string()
        } else {
            c.path.clone()
        },
        c.name.clone(),
    )
}

/// Sanitizes a `LocalStorageMap` by dropping loopback/non-http(s) origins and bounding size.
pub fn sanitize_sync_local_storage(raw: &LocalStorageMap) -> LocalStorageMap {
    let mut out = LocalStorageMap::new();
    let mut total_bytes = 0usize;
    for (origin, kv) in raw {
        if out.len() >= MAX_SYNC_LOCAL_STORAGE_ORIGINS {
            break;
        }
        let Some(norm_origin) = browser_policy::destination_origin(origin) else {
            continue;
        };
        if let Ok(parsed) = url::Url::parse(&norm_origin) {
            if parsed.host_str().is_none_or(is_loopback_cookie_host) {
                continue;
            }
        } else {
            continue;
        }
        let mut clean_kv = BTreeMap::new();
        for (k, v) in kv {
            let entry_bytes = k.len().saturating_add(v.len());
            if total_bytes.saturating_add(entry_bytes) > MAX_SYNC_LOCAL_STORAGE_BYTES {
                break;
            }
            total_bytes = total_bytes.saturating_add(entry_bytes);
            clean_kv.insert(k.clone(), v.clone());
        }
        if !clean_kv.is_empty() {
            out.insert(norm_origin, clean_kv);
        }
    }
    out
}

/// Filters and deduplicates cookies for cloud sync (retaining non-expired, non-loopback cookies).
pub fn sanitize_sync_cookies(cookies: &[BrowserCookie], now_unix_secs: i64) -> Vec<BrowserCookie> {
    let mut by_key: HashMap<(String, String, String), BrowserCookie> = HashMap::new();
    for cookie in cookies {
        if !is_syncable_cookie(cookie, now_unix_secs) {
            continue;
        }
        let key = cookie_identity_key(cookie);
        by_key.insert(key, cookie.clone());
    }
    let mut out: Vec<BrowserCookie> = by_key.into_values().collect();
    out.sort_by(|a, b| {
        a.domain
            .cmp(&b.domain)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.name.cmp(&b.name))
    });
    out.truncate(MAX_SYNC_COOKIES);
    out
}

/// Conflict-free merge of local and remote website login sessions (cookies + `localStorage`).
/// Respects explicit `cleared_before_ms` browsing-data wipes so signed-out sessions do not resurrect.
pub fn merge_session_payloads(
    local: &BrowserSessionSyncPayload,
    remote: &BrowserSessionSyncPayload,
    now_unix_secs: i64,
) -> BrowserSessionSyncPayload {
    let effective_cleared = local.cleared_before_ms.max(remote.cleared_before_ms);
    let local_valid = local.updated_at_ms > effective_cleared || effective_cleared == 0;
    let remote_valid = remote.updated_at_ms > effective_cleared || effective_cleared == 0;

    let mut cookie_map: HashMap<(String, String, String), BrowserCookie> = HashMap::new();
    let mut ls_map: LocalStorageMap = LocalStorageMap::new();

    // Apply older side first so the newer side wins on identical `(domain, path, name)` or `(origin, key)`.
    let (first, second) = if remote.updated_at_ms >= local.updated_at_ms {
        ((local, local_valid), (remote, remote_valid))
    } else {
        ((remote, remote_valid), (local, local_valid))
    };

    for (src, valid) in [first, second] {
        if !valid {
            continue;
        }
        for c in &src.cookies {
            if is_syncable_cookie(c, now_unix_secs) {
                cookie_map.insert(cookie_identity_key(c), c.clone());
            }
        }
        for (origin, kv) in &src.local_storage {
            let Some(norm_origin) = browser_policy::destination_origin(origin) else {
                continue;
            };
            let entry = ls_map.entry(norm_origin).or_default();
            for (k, v) in kv {
                entry.insert(k.clone(), v.clone());
            }
        }
    }

    let mut cookies: Vec<BrowserCookie> = cookie_map.into_values().collect();
    cookies.sort_by(|a, b| {
        a.domain
            .cmp(&b.domain)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.name.cmp(&b.name))
    });
    cookies.truncate(MAX_SYNC_COOKIES);

    BrowserSessionSyncPayload {
        schema_version: BROWSER_SYNC_SCHEMA_VERSION,
        cookies,
        local_storage: sanitize_sync_local_storage(&ls_map),
        cleared_before_ms: effective_cleared,
        updated_at_ms: local.updated_at_ms.max(remote.updated_at_ms),
    }
}

/// Sanitizes synced tabs payload: allows only safe `http(s)` URLs and enforces tab caps.
pub fn sanitize_tabs_payload(mut payload: BrowserTabsSyncPayload) -> BrowserTabsSyncPayload {
    payload.schema_version = BROWSER_SYNC_SCHEMA_VERSION;
    let mut seen_ids = HashSet::new();
    payload.tabs.retain_mut(|tab| {
        tab.id = tab.id.trim().to_string();
        tab.url = tab.url.trim().to_string();
        if tab.id.is_empty()
            || browser_policy::destination_origin(&tab.url).is_none()
            || !seen_ids.insert(tab.id.clone())
        {
            return false;
        }
        tab.title = tab.title.trim().chars().take(512).collect();
        if tab.profile_id.trim().is_empty() {
            tab.profile_id = default_profile_id();
        }
        tab.nav_history
            .retain(|u| browser_policy::destination_origin(u.trim()).is_some());
        if tab.nav_history.is_empty() {
            tab.nav_history.push(tab.url.clone());
            tab.nav_index = 0;
        } else {
            tab.nav_history.truncate(32);
            tab.nav_index = tab.nav_index.min(tab.nav_history.len().saturating_sub(1));
        }
        true
    });
    payload.tabs.truncate(MAX_SYNC_OPEN_TABS);

    let live_ids: HashSet<&str> = payload.tabs.iter().map(|t| t.id.as_str()).collect();
    payload.active_tab_id = payload
        .active_tab_id
        .as_deref()
        .map(str::trim)
        .filter(|id| live_ids.contains(id))
        .map(ToOwned::to_owned)
        .or_else(|| payload.tabs.first().map(|t| t.id.clone()));

    let mut seen_closed = HashSet::new();
    payload.closed_tabs.retain_mut(|ct| {
        ct.url = ct.url.trim().to_string();
        ct.title = ct.title.trim().chars().take(512).collect();
        browser_policy::destination_origin(&ct.url).is_some() && seen_closed.insert(ct.url.clone())
    });
    payload.closed_tabs.truncate(MAX_SYNC_CLOSED_TABS);
    payload
}

/// Encodes any serializable sync payload as gzipped JSON bounded by `max_bytes`.
pub fn encode_sync_payload_gzip<T: Serialize>(
    payload: &T,
    max_bytes: usize,
) -> Result<Zeroizing<Vec<u8>>, BotBrowserError> {
    let raw = Zeroizing::new(serde_json::to_vec(payload).map_err(|e| {
        BotBrowserError::Storage(format!("failed serializing browser sync payload: {e}"))
    })?);
    let mut gz_out = Zeroizing::new(Vec::new());
    {
        let mut encoder = GzEncoder::new(&mut *gz_out, Compression::default());
        encoder.write_all(&raw)?;
        encoder.finish()?;
    }
    if gz_out.len() > max_bytes {
        return Err(BotBrowserError::Storage(format!(
            "encoded browser sync payload ({} bytes) exceeds limit ({max_bytes} bytes)",
            gz_out.len()
        )));
    }
    Ok(gz_out)
}

/// Decodes a gzipped (or raw JSON fallback) sync payload with a strict unpacked byte cap
/// to prevent decompression bomb OOM attacks.
pub fn decode_sync_payload_gzip<T: DeserializeOwned>(
    bytes: &[u8],
    max_unpacked_bytes: usize,
) -> Result<T, BotBrowserError> {
    if bytes.is_empty() {
        return Err(BotBrowserError::Storage(
            "empty browser sync payload".to_string(),
        ));
    }
    let is_gzip = bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b;
    let unpacked = if is_gzip {
        let mut decoder = GzDecoder::new(Cursor::new(bytes));
        let mut out = Zeroizing::new(Vec::new());
        (&mut decoder)
            .take((max_unpacked_bytes as u64).saturating_add(1))
            .read_to_end(&mut out)?;
        if out.len() > max_unpacked_bytes {
            return Err(BotBrowserError::Storage(format!(
                "decompressed browser sync payload exceeds {max_unpacked_bytes} bytes"
            )));
        }
        out
    } else {
        if bytes.len() > max_unpacked_bytes {
            return Err(BotBrowserError::Storage(format!(
                "browser sync payload exceeds {max_unpacked_bytes} bytes"
            )));
        }
        Zeroizing::new(bytes.to_vec())
    };
    serde_json::from_slice(&unpacked).map_err(|e| {
        BotBrowserError::Storage(format!("failed deserializing browser sync payload: {e}"))
    })
}

/// Computes a deterministic SHA-256 hex digest of a sync payload for change-detection dedup.
pub fn sync_payload_fingerprint_hex<T: Serialize>(payload: &T) -> Option<String> {
    let bytes = Zeroizing::new(serde_json::to_vec(payload).ok()?);
    let digest = Sha256::digest(&*bytes);
    Some(hex::encode(digest))
}
