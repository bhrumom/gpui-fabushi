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
/// Prefix for encrypted per-fingerprint-profile login sessions stored under `browser_cookie`.
/// Uses purely URL-safe unreserved characters so reverse proxies never need percent-encoding.
pub const FINGERPRINT_SESSION_SYNC_ITEM_PREFIX: &str = "fp_session_v1_";

/// Builds the canonical encrypted `user_vault` item key for a fingerprint profile's login session.
pub fn fingerprint_session_sync_item_key(profile_id: &str) -> String {
    format!("{FINGERPRINT_SESSION_SYNC_ITEM_PREFIX}{}", profile_id.trim())
}

/// Extracts `profile_id` from a fingerprint session `user_vault` item key (`fp_session_v1_<id>`).
pub fn parse_fingerprint_session_sync_item_key(item_key: &str) -> Option<&str> {
    let trimmed_key = item_key.trim();
    let id = trimmed_key
        .strip_prefix(FINGERPRINT_SESSION_SYNC_ITEM_PREFIX)
        .or_else(|| trimmed_key.strip_prefix("fp_session_v1:"))?;
    let trimmed = id.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keepalive_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keepalive_interval_minutes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keepalive_fingerprint_profiles: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keepalive_excluded_domains: Vec<String>,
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

/// Returns `true` if `(host, name)` is a single-page-load ephemeral login-handshake nonce cookie
/// that is tightly bound to an in-memory JS challenge (e.g., `mp.weixin.qq.com`'s `uuid` issued by
/// `/cgi-bin/bizlogin?action=startlogin`) and must NEVER be synced, cached across sessions, or
/// re-injected over live browser tabs.
pub fn is_ephemeral_login_handshake_host_name(host: &str, name: &str) -> bool {
    let bare = host.trim().trim_start_matches('.').to_ascii_lowercase();
    let trimmed_name = name.trim();
    bare == "mp.weixin.qq.com" && trimmed_name == "uuid"
}

/// Returns `true` if `cookie` is a single-page-load ephemeral login-handshake nonce cookie.
pub fn is_ephemeral_login_handshake_cookie(cookie: &BrowserCookie) -> bool {
    is_ephemeral_login_handshake_host_name(&cookie.domain, &cookie.name)
}

/// Returns `true` for cookies known to be strictly host-only per RFC 6265bis (`__Host-`) or
/// authoritative server `Set-Cookie` contracts (e.g., WeChat Official Accounts Platform
/// `mp.weixin.qq.com` session & login cookies, which never include a `Domain=` attribute).
///
/// If an older sync/CDP bug previously converted one of these into a `.host` domain cookie,
/// normalizing it back to host-only prevents it from shadowing fresh server-issued cookies.
pub fn is_strictly_host_only_known_cookie(host: &str, name: &str) -> bool {
    let trimmed_name = name.trim();
    if trimmed_name.starts_with("__Host-") {
        return true;
    }
    let bare = host.trim().trim_start_matches('.').to_ascii_lowercase();
    if bare == "mp.weixin.qq.com" {
        return matches!(
            trimmed_name,
            "uuid"
                | "master_sid"
                | "master_user"
                | "slave_sid"
                | "slave_user"
                | "master_ticket"
                | "bizuin"
                | "data_bizuin"
                | "data_ticket"
                | "sp_user"
                | "sp_sid"
                | "sp_slave_user"
                | "safecode"
                | "ticket"
                | "ticket_id"
                | "rand_info"
                | "slave_bizuin"
        );
    }
    false
}

/// Normalizes cookie host/domain scope in-place so host-only and strictly-host-only cookies never
/// carry a leading `.` domain prefix.
pub fn normalize_cookie_scope(cookie: &mut BrowserCookie) {
    let trimmed = cookie.domain.trim().to_ascii_lowercase();
    if cookie.host_only || is_strictly_host_only_known_cookie(&trimmed, &cookie.name) {
        cookie.host_only = true;
        cookie.domain = trimmed.trim_start_matches('.').to_string();
    } else {
        cookie.domain = trimmed;
    }
    if cookie.path.trim().is_empty() {
        cookie.path = "/".to_string();
    }
}

/// Removes exact-same-host shadowing domain cookies (`.example.com`) when a host-only cookie
/// (`example.com`) with the exact same `(bare_host, path, name)` is also present.
///
/// Legitimate parent-domain cookies (e.g., `.weixin.qq.com` alongside `mp.weixin.qq.com`) have
/// different bare hosts and are never touched.
pub fn deduplicate_shadowing_cookies(cookies: Vec<BrowserCookie>) -> Vec<BrowserCookie> {
    let mut host_only_keys: HashSet<(String, String, String)> = HashSet::new();
    for c in &cookies {
        if c.host_only {
            let bare = c.domain.trim().trim_start_matches('.').to_ascii_lowercase();
            let path = if c.path.is_empty() {
                "/".to_string()
            } else {
                c.path.clone()
            };
            host_only_keys.insert((bare, path, c.name.clone()));
        }
    }
    if host_only_keys.is_empty() {
        return cookies;
    }
    cookies
        .into_iter()
        .filter(|c| {
            if c.host_only {
                return true;
            }
            let bare = c.domain.trim().trim_start_matches('.').to_ascii_lowercase();
            let path = if c.path.is_empty() {
                "/".to_string()
            } else {
                c.path.clone()
            };
            !host_only_keys.contains(&(bare, path, c.name.clone()))
        })
        .collect()
}

/// Returns `true` if `cookie` is valid, non-loopback, non-probe, non-ephemeral-handshake, and
/// unexpired at `now_unix_secs`. Retains persistent and auth session cookies (`expires == None`)
/// so active logins survive cross-device restore.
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
    if is_ephemeral_login_handshake_cookie(cookie) {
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
    let host_only = !wc.host.starts_with('.') || wc.name.starts_with("__Host-");
    let expires = wc
        .expires
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| v.round() as i64);
    let domain = if host_only {
        wc.host.trim().trim_start_matches('.').to_string()
    } else {
        wc.host.trim().to_string()
    };
    BrowserCookie {
        name: wc.name.clone(),
        value: wc.value.clone(),
        domain,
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
    let trimmed = c.domain.trim();
    let host = if c.host_only || is_strictly_host_only_known_cookie(trimmed, &c.name) {
        trimmed.trim_start_matches('.').to_string()
    } else if trimmed.starts_with('.') {
        trimmed.to_string()
    } else {
        format!(".{trimmed}")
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

fn same_browser_cookie_attrs(a: &BrowserCookie, b: &BrowserCookie) -> bool {
    a.value == b.value
        && a.secure == b.secure
        && a.http_only == b.http_only
        && a.same_site == b.same_site
        && a.expires == b.expires
        && a.host_only == b.host_only
}

/// Computes the minimal set of cookies that actually arrived or changed from `remote` during a
/// cloud-sync pull, preventing unchanged stale disk cookies from being re-injected over live
/// browser tabs.
pub fn compute_remote_cookie_delta(
    local_before: &[BrowserCookie],
    merged: &[BrowserCookie],
    remote: &[BrowserCookie],
) -> Vec<BrowserCookie> {
    let mut local_map: HashMap<(String, String, String), BrowserCookie> = HashMap::new();
    for c in local_before {
        let mut norm = c.clone();
        normalize_cookie_scope(&mut norm);
        local_map.insert(cookie_identity_key(&norm), norm);
    }

    let mut remote_keys: HashSet<(String, String, String)> = HashSet::new();
    for c in remote {
        if is_ephemeral_login_handshake_cookie(c) {
            continue;
        }
        let mut norm = c.clone();
        normalize_cookie_scope(&mut norm);
        remote_keys.insert(cookie_identity_key(&norm));
    }

    let mut delta = Vec::new();
    for c in merged {
        if is_ephemeral_login_handshake_cookie(c) {
            continue;
        }
        let key = cookie_identity_key(c);
        if !remote_keys.contains(&key) {
            continue;
        }
        let unchanged = local_map
            .get(&key)
            .is_some_and(|prev| same_browser_cookie_attrs(prev, c));
        if !unchanged {
            delta.push(c.clone());
        }
    }
    delta
}

/// Computes strictly additive cookies present in `stored` (e.g. `BrowserProfileStore` synced from
/// cloud or saved before restart) that are missing from `live_cef` by `(bare_host, path, name)`.
///
/// Never overwrites an existing live CEF cookie (so fresh logins, rotated refresh tokens, and
/// active sessions in Chromium are never clobbered), while reliably hydrating cookies on fresh
/// devices, post-startup CEF connects, or recovery from a temporary profile fallback.
pub fn compute_additive_missing_cookies(
    live_cef: &[BrowserCookie],
    stored: &[BrowserCookie],
    now_unix_secs: i64,
) -> Vec<BrowserCookie> {
    let mut live_keys: HashSet<(String, String, String)> = HashSet::with_capacity(live_cef.len());
    for c in live_cef {
        let bare = c.domain.trim().trim_start_matches('.').to_ascii_lowercase();
        let path = if c.path.trim().is_empty() {
            "/".to_string()
        } else {
            c.path.trim().to_string()
        };
        live_keys.insert((bare, path, c.name.clone()));
    }

    let mut seen_out: HashSet<(String, String, String)> = HashSet::new();
    let mut missing = Vec::new();
    for c in stored {
        if !is_syncable_cookie(c, now_unix_secs) {
            continue;
        }
        let mut norm = c.clone();
        normalize_cookie_scope(&mut norm);
        let bare = norm
            .domain
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase();
        let path = if norm.path.trim().is_empty() {
            "/".to_string()
        } else {
            norm.path.trim().to_string()
        };
        let key = (bare, path, norm.name.clone());
        if live_keys.contains(&key) || !seen_out.insert(key) {
            continue;
        }
        missing.push(norm);
    }
    deduplicate_shadowing_cookies(missing)
}

/// One surgical CEF profile cookie repair action: delete matching cookies at `delete_urls` for
/// `name`, then immediately re-import `restore_cookies` so live host-only cookies and any
/// parent-domain cookies sharing `name` remain completely intact.
#[derive(Clone, Debug, PartialEq)]
pub struct ProfileCookieHealAction {
    pub bare_host: String,
    pub name: String,
    pub delete_urls: Vec<String>,
    pub restore_cookies: Vec<WireCookie>,
    pub removed_count: usize,
    pub migrated_count: usize,
}

/// Self-healing plan computed over a live CEF `WireCookie` snapshot.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProfileCookieHealPlan {
    pub actions: Vec<ProfileCookieHealAction>,
    pub healed_count: usize,
}

impl ProfileCookieHealPlan {
    pub fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }
}

/// Self-healing plan computed over a live `WKHTTPCookieStore` (`BrowserCookie`) snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BrowserCookieHealPlan {
    /// Exact indices in the input slice that should be deleted from `WKHTTPCookieStore`.
    pub delete_indices: Vec<usize>,
    /// Cookies that should be re-inserted as host-only cookies after deletion (e.g., migrating a
    /// lone poisoned `.mp.weixin.qq.com` `slave_sid` to host-only `mp.weixin.qq.com`).
    pub migrate_cookies: Vec<BrowserCookie>,
}

impl BrowserCookieHealPlan {
    pub fn is_empty(&self) -> bool {
        self.delete_indices.is_empty() && self.migrate_cookies.is_empty()
    }
}

fn normalize_cookie_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        "/".to_string()
    } else if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    }
}

fn cookie_path_matches_url_path(cookie_path: &str, url_path: &str) -> bool {
    let cp = normalize_cookie_path(cookie_path);
    let up = normalize_cookie_path(url_path);
    up == cp || (up.starts_with(&cp) && (cp.ends_with('/') || up.as_bytes().get(cp.len()) == Some(&b'/')))
}

fn wire_cookie_matches_delete_url(cookie: &WireCookie, delete_host: &str, delete_path: &str) -> bool {
    let raw_host = cookie.host.trim();
    let c_bare = raw_host.trim_start_matches('.').to_ascii_lowercase();
    let d_bare = delete_host.trim().trim_start_matches('.').to_ascii_lowercase();
    if c_bare.is_empty() || d_bare.is_empty() {
        return false;
    }
    let domain_match = if raw_host.starts_with('.') {
        d_bare == c_bare || d_bare.ends_with(&format!(".{c_bare}"))
    } else {
        d_bare == c_bare
    };
    domain_match && cookie_path_matches_url_path(&cookie.path, delete_path)
}

fn cookie_delete_url(bare_host: &str, path: &str) -> String {
    let bracketed = if bare_host.contains(':') && !bare_host.starts_with('[') {
        format!("[{bare_host}]")
    } else {
        bare_host.to_string()
    };
    let norm_path = normalize_cookie_path(path);
    format!("https://{bracketed}{norm_path}")
}

/// Inspects a live CEF `WireCookie` jar and plans surgical repairs for:
/// 1. Poisoned `.mp.weixin.qq.com` `uuid` (ephemeral login-handshake cookie that never legitimately
///    carries a leading dot, permanently breaking WeChat quick login and QR login).
/// 2. Known strictly host-only cookies corrupted into `.host` domain cookies (dropped if a live
///    host-only twin already exists; migrated to host-only otherwise).
/// 3. Any exact-same-host shadowing duplicate where BOTH `(.host, path, name)` and
///    `(host, path, name)` coexist (drops only the shadowing `.host` copy while preserving the
///    host-only cookie and any parent-domain cookies sharing `name`).
pub fn plan_profile_cookie_healing(cookies: &[WireCookie]) -> ProfileCookieHealPlan {
    let mut host_only_present: HashSet<(String, String, String)> = HashSet::new();
    for c in cookies {
        let raw_host = c.host.trim();
        if !raw_host.is_empty() && !raw_host.starts_with('.') {
            host_only_present.insert((
                raw_host.to_ascii_lowercase(),
                normalize_cookie_path(&c.path),
                c.name.clone(),
            ));
        }
    }

    // Track poisoned cookie indices and optional host-only migrations.
    let mut poisoned_indices: HashSet<usize> = HashSet::new();
    let mut migrated_by_target: HashMap<(String, String), Vec<WireCookie>> = HashMap::new();
    let mut target_paths: HashMap<(String, String), Vec<String>> = HashMap::new();
    let mut removed_counts: HashMap<(String, String), usize> = HashMap::new();

    for (idx, c) in cookies.iter().enumerate() {
        let raw_host = c.host.trim();
        if !raw_host.starts_with('.') {
            continue;
        }
        let bare = raw_host.trim_start_matches('.').to_ascii_lowercase();
        if bare.is_empty() {
            continue;
        }
        let path = normalize_cookie_path(&c.path);
        let key3 = (bare.clone(), path.clone(), c.name.clone());
        let has_host_only_twin = host_only_present.contains(&key3);
        let is_ephemeral_domain = is_ephemeral_login_handshake_host_name(raw_host, &c.name);
        let is_strict_host_only = is_strictly_host_only_known_cookie(raw_host, &c.name);

        if is_ephemeral_domain || has_host_only_twin || is_strict_host_only {
            poisoned_indices.insert(idx);
            let target_key = (bare.clone(), c.name.clone());
            *removed_counts.entry(target_key.clone()).or_insert(0) += 1;
            let paths = target_paths.entry(target_key.clone()).or_default();
            if !paths.contains(&path) {
                paths.push(path.clone());
            }
            if is_strict_host_only && !is_ephemeral_domain && !has_host_only_twin {
                let mut migrated = c.clone();
                migrated.host = bare;
                migrated.path = path;
                migrated_by_target.entry(target_key).or_default().push(migrated);
            }
        }
    }

    if poisoned_indices.is_empty() {
        return ProfileCookieHealPlan::default();
    }

    let mut targets: Vec<(String, String)> = target_paths.keys().cloned().collect();
    targets.sort();

    let mut actions = Vec::with_capacity(targets.len());
    let mut healed_count = 0usize;

    for (bare_host, name) in targets {
        let key = (bare_host.clone(), name.clone());
        let mut paths = target_paths.remove(&key).unwrap_or_default();
        // Sort longest path first so nested paths and `/` are both covered deterministically.
        paths.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));

        let delete_urls: Vec<String> = paths
            .iter()
            .map(|p| cookie_delete_url(&bare_host, p))
            .collect();

        let mut restore_map: BTreeMap<(String, String, String), WireCookie> = BTreeMap::new();
        for (idx, c) in cookies.iter().enumerate() {
            if poisoned_indices.contains(&idx) || c.name != name {
                continue;
            }
            if paths
                .iter()
                .any(|p| wire_cookie_matches_delete_url(c, &bare_host, p))
            {
                let rk = (
                    c.host.trim().to_ascii_lowercase(),
                    normalize_cookie_path(&c.path),
                    c.name.clone(),
                );
                restore_map.insert(rk, c.clone());
            }
        }
        let migrated = migrated_by_target.remove(&key).unwrap_or_default();
        let migrated_count = migrated.len();
        for mc in migrated {
            let rk = (
                mc.host.trim().to_ascii_lowercase(),
                normalize_cookie_path(&mc.path),
                mc.name.clone(),
            );
            restore_map.entry(rk).or_insert(mc);
        }

        let removed_count = removed_counts.get(&key).copied().unwrap_or(0);
        healed_count = healed_count.saturating_add(removed_count);
        actions.push(ProfileCookieHealAction {
            bare_host,
            name,
            delete_urls,
            restore_cookies: restore_map.into_values().collect(),
            removed_count,
            migrated_count,
        });
    }

    ProfileCookieHealPlan {
        actions,
        healed_count,
    }
}

/// Inspects a live `BrowserCookie` jar (such as macOS `WKHTTPCookieStore`) and returns exact
/// poisoned indices to delete plus any host-only migrations to re-insert.
pub fn plan_browser_cookie_healing(cookies: &[BrowserCookie]) -> BrowserCookieHealPlan {
    let mut host_only_present: HashSet<(String, String, String)> = HashSet::new();
    for c in cookies {
        let raw_host = c.domain.trim();
        if c.host_only && !raw_host.is_empty() && !raw_host.starts_with('.') {
            host_only_present.insert((
                raw_host.to_ascii_lowercase(),
                normalize_cookie_path(&c.path),
                c.name.clone(),
            ));
        }
    }

    let mut plan = BrowserCookieHealPlan::default();
    let mut migrated_keys: HashSet<(String, String, String)> = HashSet::new();

    for (idx, c) in cookies.iter().enumerate() {
        let raw_host = c.domain.trim();
        let is_domain_scoped = !c.host_only || raw_host.starts_with('.');
        if !is_domain_scoped {
            continue;
        }
        let bare = raw_host.trim_start_matches('.').to_ascii_lowercase();
        if bare.is_empty() {
            continue;
        }
        let path = normalize_cookie_path(&c.path);
        let key3 = (bare.clone(), path.clone(), c.name.clone());
        let has_host_only_twin = host_only_present.contains(&key3);
        let is_ephemeral_domain = is_ephemeral_login_handshake_host_name(raw_host, &c.name);
        let is_strict_host_only = is_strictly_host_only_known_cookie(raw_host, &c.name);

        if is_ephemeral_domain || has_host_only_twin || is_strict_host_only {
            plan.delete_indices.push(idx);
            if is_strict_host_only
                && !is_ephemeral_domain
                && !has_host_only_twin
                && migrated_keys.insert(key3)
            {
                let mut migrated = c.clone();
                migrated.domain = bare;
                migrated.path = path;
                migrated.host_only = true;
                plan.migrate_cookies.push(migrated);
            }
        }
    }

    plan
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

/// Filters and deduplicates cookies for cloud sync (retaining non-expired, non-loopback cookies,
/// excluding ephemeral login-handshake nonces and exact-host shadowing `.domain` duplicates).
pub fn sanitize_sync_cookies(cookies: &[BrowserCookie], now_unix_secs: i64) -> Vec<BrowserCookie> {
    let mut by_key: HashMap<(String, String, String), BrowserCookie> = HashMap::new();
    for cookie in cookies {
        if !is_syncable_cookie(cookie, now_unix_secs) {
            continue;
        }
        let mut normalized = cookie.clone();
        normalize_cookie_scope(&mut normalized);
        let key = cookie_identity_key(&normalized);
        by_key.insert(key, normalized);
    }
    let mut out = deduplicate_shadowing_cookies(by_key.into_values().collect());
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
                let mut normalized = c.clone();
                normalize_cookie_scope(&mut normalized);
                cookie_map.insert(cookie_identity_key(&normalized), normalized);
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

    let mut cookies = deduplicate_shadowing_cookies(cookie_map.into_values().collect());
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::SameSitePolicy;

    fn mk_cookie(domain: &str, name: &str, value: &str, expires: Option<i64>) -> BrowserCookie {
        BrowserCookie {
            name: name.to_string(),
            value: value.to_string(),
            domain: domain.to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            same_site: Some(SameSitePolicy::Lax),
            expires,
            host_only: !domain.starts_with('.'),
            session: expires.is_none(),
        }
    }

    #[test]
    fn fingerprint_session_sync_key_roundtrips_and_rejects_empty() {
        let key = fingerprint_session_sync_item_key("fp_wechat_01");
        assert_eq!(key, "fp_session_v1_fp_wechat_01");
        assert_eq!(
            parse_fingerprint_session_sync_item_key(&key),
            Some("fp_wechat_01")
        );
        assert_eq!(
            parse_fingerprint_session_sync_item_key("fp_session_v1:fp_wechat_01"),
            Some("fp_wechat_01")
        );
        assert_eq!(parse_fingerprint_session_sync_item_key("fp_session_v1_"), None);
        assert_eq!(parse_fingerprint_session_sync_item_key("fp_session_v1:"), None);
        assert_eq!(parse_fingerprint_session_sync_item_key("default_session_v1"), None);
    }

    #[test]
    fn compute_additive_missing_cookies_preserves_live_and_filters_expired_or_poisoned() {
        let now = 1_750_000_000i64;
        let live = vec![mk_cookie(".github.com", "user_session", "fresh_live", Some(now + 3600))];
        let stored = vec![
            // Same key as live -> MUST NOT overwrite live cookie
            mk_cookie(".github.com", "user_session", "older_disk", Some(now + 7200)),
            // Missing on live -> SHOULD be hydrated
            mk_cookie(".google.com", "SID", "google_sid_xyz", Some(now + 86_400)),
            // Expired -> MUST NOT be hydrated
            mk_cookie(".expired.com", "sid", "old", Some(now - 60)),
            // Loopback -> MUST NOT be hydrated
            mk_cookie("127.0.0.1", "dev", "local", Some(now + 3600)),
            // Ephemeral WeChat uuid -> MUST NOT be hydrated
            mk_cookie("mp.weixin.qq.com", "uuid", "nonce_123", None),
        ];
        let missing = compute_additive_missing_cookies(&live, &stored, now);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].domain, ".google.com");
        assert_eq!(missing[0].name, "SID");
        assert_eq!(missing[0].value, "google_sid_xyz");
    }
}

