//! Automatic browser login session keep-alive & proactive sliding-expiration refresh engine.
//!
//! Analyzes cookies per browser profile (`"default"` or any fingerprint `profile_id`), tracks
//! authenticated sites with sliding-expiration or session-only cookies, schedules safe background
//! keep-alive refreshes with strict cooldown/backoff/SSRF guards, and honestly surfaces
//! `NeedsReauth` whenever a site redirects to login, QR, MFA, or CAPTCHA verification.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::browser_sync::{is_ephemeral_login_handshake_cookie, is_loopback_cookie_host};
use crate::types::BrowserCookie;

/// Default periodic keep-alive refresh interval (3 hours).
pub const DEFAULT_KEEPALIVE_INTERVAL_MINUTES: u32 = 180;
/// Minimum configurable keep-alive interval (30 minutes).
pub const MIN_KEEPALIVE_INTERVAL_MINUTES: u32 = 30;
/// Maximum configurable keep-alive interval (24 hours).
pub const MAX_KEEPALIVE_INTERVAL_MINUTES: u32 = 1440;
/// Default proactive renewal window before an auth cookie's expiry (6 hours).
pub const DEFAULT_RENEW_BEFORE_EXPIRY_MINUTES: u32 = 360;
/// Hard per-site minimum cooldown between automatic background keep-alive refreshes (30 minutes).
pub const MIN_PER_SITE_COOLDOWN_SECS: i64 = 1800;
/// Maximum backoff window after repeated transient refresh errors (24 hours).
pub const MAX_BACKOFF_SECS: i64 = 86_400;
/// Persistent JSON filename stored under `<user_browser_dir>/session_keepalive.json`.
pub const KEEPALIVE_STORE_FILENAME: &str = "session_keepalive.json";

/// User-pinned or paused site rule for automatic login keep-alive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeepAliveSiteRule {
    #[serde(default = "default_profile_namespace")]
    pub profile_id: String,
    pub site_domain: String,
    pub keepalive_url: String,
    #[serde(default)]
    pub paused: bool,
}

fn default_profile_namespace() -> String {
    "default".to_owned()
}

fn default_true() -> bool {
    true
}

fn default_interval_minutes() -> u32 {
    DEFAULT_KEEPALIVE_INTERVAL_MINUTES
}

fn default_renew_before_minutes() -> u32 {
    DEFAULT_RENEW_BEFORE_EXPIRY_MINUTES
}

/// Configurable preferences for automatic browser login session keep-alive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionKeepAlivePreferences {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_interval_minutes")]
    pub interval_minutes: u32,
    #[serde(default = "default_renew_before_minutes")]
    pub renew_before_expiry_minutes: u32,
    #[serde(default = "default_true")]
    pub keep_alive_fingerprint_profiles: bool,
    #[serde(default)]
    pub excluded_domains: Vec<String>,
    #[serde(default)]
    pub pinned_sites: Vec<KeepAliveSiteRule>,
}

impl Default for SessionKeepAlivePreferences {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_minutes: DEFAULT_KEEPALIVE_INTERVAL_MINUTES,
            renew_before_expiry_minutes: DEFAULT_RENEW_BEFORE_EXPIRY_MINUTES,
            keep_alive_fingerprint_profiles: true,
            excluded_domains: Vec::new(),
            pinned_sites: Vec::new(),
        }
    }
}

impl SessionKeepAlivePreferences {
    pub fn clamped_interval_minutes(&self) -> u32 {
        self.interval_minutes
            .clamp(MIN_KEEPALIVE_INTERVAL_MINUTES, MAX_KEEPALIVE_INTERVAL_MINUTES)
    }

    pub fn clamped_renew_before_secs(&self) -> i64 {
        i64::from(self.renew_before_expiry_minutes.clamp(15, 2880)) * 60
    }

    pub fn is_domain_excluded(&self, site_domain: &str) -> bool {
        let needle = site_domain.trim().trim_start_matches('.').to_ascii_lowercase();
        self.excluded_domains.iter().any(|d| {
            let ex = d.trim().trim_start_matches('.').to_ascii_lowercase();
            !ex.is_empty() && (needle == ex || needle.ends_with(&format!(".{ex}")))
        })
    }
}

/// Honest health status of a tracked website login session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeepAliveHealth {
    #[default]
    Healthy,
    ExpiringSoon,
    Refreshing,
    NeedsReauth,
    Paused,
}

/// Per-site tracked login session state inside a specific browser profile (`"default"` or
/// fingerprint `profile_id`). Never stores plaintext cookie values.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeepAliveSiteState {
    pub profile_id: String,
    pub site_domain: String,
    pub keepalive_url: String,
    #[serde(default)]
    pub auth_cookie_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub earliest_auth_expiry_secs: Option<i64>,
    #[serde(default)]
    pub has_session_only_auth: bool,
    #[serde(default)]
    pub status: KeepAliveHealth,
    #[serde(default)]
    pub last_refreshed_at_ms: i64,
    #[serde(default)]
    pub next_refresh_at_ms: i64,
    #[serde(default)]
    pub consecutive_failures: u32,
    /// SHA-256 hex fingerprint of auth cookie keys+values (never plaintext) to detect re-login.
    #[serde(default)]
    pub auth_cookie_fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub paused: bool,
}

impl KeepAliveSiteState {
    pub fn key(&self) -> (String, String) {
        (self.profile_id.clone(), self.site_domain.clone())
    }
}

/// Result of executing one background keep-alive refresh visit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeepAliveRefreshOutcome {
    Refreshed { extended_cookies: usize },
    NeedsReauth { reason: String },
    TransientError { reason: String },
}

/// Validates that `raw_url` is a safe `https://` non-loopback URL suitable for a background
/// keep-alive refresh (rejects `file://`, `javascript:`, loopback hosts, and destructive/logout
/// or payment paths).
pub fn is_safe_keepalive_url(raw_url: &str) -> bool {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return false;
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if is_loopback_cookie_host(host) {
        return false;
    }
    if browser_policy::destination_origin(trimmed).is_none() {
        return false;
    }
    let lower_path = parsed.path().to_ascii_lowercase();
    const FORBIDDEN_PATHS: &[&str] = &[
        "/logout",
        "/log-out",
        "/signout",
        "/sign-out",
        "/delete",
        "/remove",
        "/revoke",
        "/checkout",
        "/payment",
        "/pay/",
        "/oauth/authorize",
        "/oauth2/authorize",
    ];
    if FORBIDDEN_PATHS.iter().any(|p| lower_path.contains(p)) {
        return false;
    }
    true
}

/// Returns `true` if `cookie` is a known analytics/tracking/telemetry cookie that should never
/// be mistaken for an authenticated login session.
fn is_tracking_cookie_name(name: &str) -> bool {
    let trimmed = name.trim();
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "_ga"
            | "_gid"
            | "_gat"
            | "_fbp"
            | "_fbc"
            | "_gcl_au"
            | "_clck"
            | "_clsk"
            | "_tt_enable_cookie"
            | "_ttp"
            | "nid"
            | "aec"
            | "soc"
            | "socs"
            | "consent"
            | "cf_clearance"
            | "__cf_bm"
            | "intercom-id"
            | "ajs_anonymous_id"
    ) {
        return true;
    }
    lower.starts_with("_ga_")
        || lower.starts_with("_gat_")
        || lower.starts_with("__utm")
        || lower.starts_with("hm_lvt_")
        || lower.starts_with("hm_lpvt_")
        || lower.starts_with("amcv_")
        || lower.starts_with("optimizely")
        || lower.starts_with("ajs_")
}

/// Returns `true` when `cookie` strongly indicates an authenticated user session rather than an
/// anonymous preference or tracking cookie.
pub fn is_likely_auth_cookie(cookie: &BrowserCookie) -> bool {
    let name = cookie.name.trim();
    let val = cookie.value.trim();
    if name.is_empty() || val.len() < 4 || is_tracking_cookie_name(name) {
        return false;
    }
    if is_ephemeral_login_handshake_cookie(cookie) {
        return false;
    }
    let bare = cookie
        .domain
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();

    // Known high-signal platform authentication cookies.
    if bare == "mp.weixin.qq.com" || bare.ends_with(".mp.weixin.qq.com") {
        if matches!(
            name,
            "slave_sid"
                | "master_sid"
                | "data_ticket"
                | "slave_user"
                | "master_user"
                | "bizuin"
                | "data_bizuin"
                | "sp_sid"
        ) {
            return true;
        }
    }
    if bare == "google.com"
        || bare.ends_with(".google.com")
        || bare == "youtube.com"
        || bare.ends_with(".youtube.com")
    {
        if matches!(
            name,
            "SID"
                | "HSID"
                | "SSID"
                | "APISID"
                | "SAPISID"
                | "__Secure-1PSID"
                | "__Secure-3PSID"
                | "__Secure-1PAPISID"
                | "__Secure-3PAPISID"
                | "__Secure-1PSIDTS"
                | "__Secure-3PSIDTS"
                | "OSID"
                | "__Secure-OSID"
                | "LSID"
        ) {
            return true;
        }
    }
    if bare == "github.com" || bare.ends_with(".github.com") {
        if matches!(
            name,
            "user_session" | "__Host-user_session_same_site" | "dotcom_user"
        ) {
            return true;
        }
    }
    if bare == "x.com"
        || bare.ends_with(".x.com")
        || bare == "twitter.com"
        || bare.ends_with(".twitter.com")
    {
        if matches!(name, "auth_token" | "ct0" | "twid") {
            return true;
        }
    }
    if bare == "chatgpt.com"
        || bare.ends_with(".chatgpt.com")
        || bare == "openai.com"
        || bare.ends_with(".openai.com")
    {
        if name.contains("session-token") || name == "_puid" {
            return true;
        }
    }
    if bare.ends_with("xiaohongshu.com") {
        if matches!(name, "web_session" | "customer-sso-sid" | "galaxy_creator_session_id") {
            return true;
        }
    }
    if bare.ends_with("douyin.com") || bare.ends_with("tiktok.com") {
        if matches!(name, "sessionid" | "sessionid_ss" | "sid_tt" | "uid_tt" | "sid_guard") {
            return true;
        }
    }
    if bare.ends_with("bilibili.com") && matches!(name, "SESSDATA" | "bili_jct" | "DedeUserID") {
        return true;
    }
    if bare.ends_with("zhihu.com") && name == "z_c0" {
        return true;
    }
    if (bare.ends_with("taobao.com") || bare.ends_with("tmall.com"))
        && matches!(name, "cookie2" | "unb" | "sgcookie" | "_tb_token_")
    {
        return true;
    }

    let lower = name.to_ascii_lowercase();
    let auth_keyword = lower.contains("session")
        || lower.contains("sess")
        || lower.ends_with("_sid")
        || lower == "sid"
        || lower.contains("auth")
        || lower.contains("token")
        || lower.contains("jwt")
        || lower.contains("sso")
        || lower.contains("remember_me")
        || lower.contains("logged_in")
        || lower.contains("access_key")
        || lower.starts_with("__host-")
        || lower.starts_with("__secure-");

    if auth_keyword && (cookie.http_only || cookie.secure || val.len() >= 12) {
        return true;
    }
    cookie.http_only && cookie.secure && val.len() >= 20
}

/// Normalizes a cookie domain into a canonical tracked site domain so related cookies group
/// cleanly while preserving distinct sub-apps like `mp.weixin.qq.com` or `creator.xiaohongshu.com`.
pub fn canonical_site_domain(raw_domain: &str) -> Option<String> {
    let bare = raw_domain
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if bare.is_empty() || is_loopback_cookie_host(&bare) || !bare.contains('.') {
        return None;
    }
    // Preserve dedicated web-app subdomains that have independent login cookies.
    const KEEP_SUBDOMAINS: &[&str] = &[
        "mp.weixin.qq.com",
        "wx.qq.com",
        "channels.weixin.qq.com",
        "creator.xiaohongshu.com",
        "creator.douyin.com",
        "studio.youtube.com",
        "mail.google.com",
        "myaccount.google.com",
        "console.cloud.google.com",
        "business.facebook.com",
        "seller.tiktok.com",
        "member.bilibili.com",
        "mp.toutiao.com",
        "baijiahao.baidu.com",
        "mp.sohu.com",
        "weibo.com",
    ];
    for &exact in KEEP_SUBDOMAINS {
        if bare == exact {
            return Some(exact.to_owned());
        }
    }
    if bare == "accounts.google.com" || bare.ends_with(".google.com") {
        return Some("google.com".to_owned());
    }
    if bare == "www.github.com" || bare.ends_with(".github.com") {
        return Some("github.com".to_owned());
    }
    if bare.starts_with("www.") && bare.len() > 4 {
        return Some(bare[4..].to_owned());
    }
    Some(bare)
}

fn default_keepalive_url_for_site(site_domain: &str) -> String {
    match site_domain {
        "mp.weixin.qq.com" => "https://mp.weixin.qq.com/".to_owned(),
        "google.com" => "https://myaccount.google.com/".to_owned(),
        "youtube.com" => "https://www.youtube.com/".to_owned(),
        "github.com" => "https://github.com/".to_owned(),
        "x.com" | "twitter.com" => "https://x.com/home".to_owned(),
        "chatgpt.com" => "https://chatgpt.com/".to_owned(),
        "xiaohongshu.com" => "https://www.xiaohongshu.com/".to_owned(),
        "creator.xiaohongshu.com" => "https://creator.xiaohongshu.com/".to_owned(),
        "bilibili.com" => "https://www.bilibili.com/".to_owned(),
        "zhihu.com" => "https://www.zhihu.com/".to_owned(),
        other => format!("https://{other}/"),
    }
}

fn pick_keepalive_url(site_domain: &str, known_urls: &[String]) -> String {
    for raw in known_urls {
        if !is_safe_keepalive_url(raw) {
            continue;
        }
        let Ok(parsed) = url::Url::parse(raw) else {
            continue;
        };
        let Some(host) = parsed.host_str() else {
            continue;
        };
        if canonical_site_domain(host).as_deref() == Some(site_domain) {
            let lower_path = parsed.path().to_ascii_lowercase();
            let is_login_page = lower_path.contains("/login")
                || lower_path.contains("/signin")
                || lower_path.contains("/sign-in")
                || lower_path.contains("/servicelogin");
            if !is_login_page {
                return raw.clone();
            }
        }
    }
    default_keepalive_url_for_site(site_domain)
}

fn compute_auth_cookie_fingerprint(cookies: &[&BrowserCookie]) -> String {
    let mut parts: Vec<(&str, &str, &str, &str, Option<i64>)> = cookies
        .iter()
        .map(|c| {
            (
                c.domain.as_str(),
                c.path.as_str(),
                c.name.as_str(),
                c.value.as_str(),
                c.expires,
            )
        })
        .collect();
    parts.sort_unstable();
    let mut hasher = Sha256::new();
    for (d, p, n, v, e) in parts {
        hasher.update(d.as_bytes());
        hasher.update(b"\0");
        hasher.update(p.as_bytes());
        hasher.update(b"\0");
        hasher.update(n.as_bytes());
        hasher.update(b"\0");
        hasher.update(v.as_bytes());
        hasher.update(b"\0");
        if let Some(exp) = e {
            hasher.update(exp.to_le_bytes());
        }
        hasher.update(b"\n");
    }
    let digest = hasher.finalize();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Analyzes live/stored cookies for `profile_id` and reconciles them with existing tracked
/// `KeepAliveSiteState` rows and user preferences.
pub fn analyze_profile_sessions(
    profile_id: &str,
    cookies: &[BrowserCookie],
    known_urls: &[String],
    existing: &[KeepAliveSiteState],
    prefs: &SessionKeepAlivePreferences,
    now_unix_secs: i64,
) -> Vec<KeepAliveSiteState> {
    let pid = if profile_id.trim().is_empty() {
        "default"
    } else {
        profile_id.trim()
    };
    let now_ms = now_unix_secs.saturating_mul(1000);
    let renew_window_secs = prefs.clamped_renew_before_secs();
    let interval_ms = i64::from(prefs.clamped_interval_minutes()) * 60_000;

    let mut grouped: BTreeMap<String, Vec<&BrowserCookie>> = BTreeMap::new();
    for c in cookies {
        if c.is_expired_at(now_unix_secs) || !is_likely_auth_cookie(c) {
            continue;
        }
        let Some(site) = canonical_site_domain(&c.domain) else {
            continue;
        };
        grouped.entry(site).or_default().push(c);
    }

    let existing_by_site: HashMap<String, &KeepAliveSiteState> = existing
        .iter()
        .filter(|s| s.profile_id == pid)
        .map(|s| (s.site_domain.clone(), s))
        .collect();

    let pinned_by_site: HashMap<String, &KeepAliveSiteRule> = prefs
        .pinned_sites
        .iter()
        .filter(|r| r.profile_id == pid)
        .map(|r| (r.site_domain.trim().to_ascii_lowercase(), r))
        .collect();

    let mut all_sites: HashSet<String> = grouped.keys().cloned().collect();
    for pinned_site in pinned_by_site.keys() {
        all_sites.insert(pinned_site.clone());
    }
    // Keep sites currently marked `NeedsReauth` visible in UI until cleared or removed.
    for (site, prev) in &existing_by_site {
        if prev.status == KeepAliveHealth::NeedsReauth {
            all_sites.insert(site.clone());
        }
    }

    let mut sorted_sites: Vec<String> = all_sites.into_iter().collect();
    sorted_sites.sort();

    let mut out = Vec::with_capacity(sorted_sites.len());
    for site in sorted_sites {
        let auth_cookies = grouped.get(&site).map(Vec::as_slice).unwrap_or(&[]);
        let prev = existing_by_site.get(&site).copied();
        let pinned_rule = pinned_by_site.get(&site).copied();
        let pinned = pinned_rule.is_some() || prev.is_some_and(|p| p.pinned);
        let paused = prefs.is_domain_excluded(&site)
            || pinned_rule.is_some_and(|r| r.paused)
            || prev.is_some_and(|p| p.paused);

        let keepalive_url = pinned_rule
            .map(|r| r.keepalive_url.clone())
            .filter(|u| is_safe_keepalive_url(u))
            .or_else(|| {
                prev.map(|p| p.keepalive_url.clone())
                    .filter(|u| is_safe_keepalive_url(u))
            })
            .unwrap_or_else(|| pick_keepalive_url(&site, known_urls));

        if !is_safe_keepalive_url(&keepalive_url) {
            continue;
        }

        let earliest_auth_expiry_secs = auth_cookies.iter().filter_map(|c| c.expires).min();
        let has_session_only_auth = auth_cookies.iter().any(|c| c.expires.is_none());
        let fp = compute_auth_cookie_fingerprint(auth_cookies);

        let mut last_refreshed_at_ms = prev.map(|p| p.last_refreshed_at_ms).unwrap_or(0);
        let mut consecutive_failures = prev.map(|p| p.consecutive_failures).unwrap_or(0);
        let mut last_error = prev.and_then(|p| p.last_error.clone());
        let prev_status = prev.map(|p| p.status).unwrap_or(KeepAliveHealth::Healthy);
        let cookies_changed = prev.is_some_and(|p| p.auth_cookie_fingerprint != fp)
            && !auth_cookies.is_empty();

        // If user re-authenticated (auth cookies changed), clear `NeedsReauth` automatically!
        let mut status = if paused {
            KeepAliveHealth::Paused
        } else if prev_status == KeepAliveHealth::NeedsReauth {
            if cookies_changed {
                consecutive_failures = 0;
                last_error = None;
                last_refreshed_at_ms = now_ms;
                KeepAliveHealth::Healthy
            } else {
                KeepAliveHealth::NeedsReauth
            }
        } else if auth_cookies.is_empty() {
            if pinned {
                KeepAliveHealth::NeedsReauth
            } else {
                continue;
            }
        } else {
            let expiring_soon = earliest_auth_expiry_secs
                .is_some_and(|exp| exp.saturating_sub(now_unix_secs) <= renew_window_secs);
            if expiring_soon {
                KeepAliveHealth::ExpiringSoon
            } else {
                KeepAliveHealth::Healthy
            }
        };

        if status == KeepAliveHealth::Refreshing {
            status = KeepAliveHealth::Healthy;
        }

        let base_next = if last_refreshed_at_ms > 0 {
            last_refreshed_at_ms.saturating_add(interval_ms)
        } else {
            now_ms.saturating_add(interval_ms)
        };
        let next_refresh_at_ms = match earliest_auth_expiry_secs {
            Some(exp) => {
                let target_ms = exp.saturating_sub(renew_window_secs).saturating_mul(1000);
                base_next.min(target_ms.max(now_ms))
            }
            None => base_next,
        };

        out.push(KeepAliveSiteState {
            profile_id: pid.to_owned(),
            site_domain: site,
            keepalive_url,
            auth_cookie_count: auth_cookies.len(),
            earliest_auth_expiry_secs,
            has_session_only_auth,
            status,
            last_refreshed_at_ms,
            next_refresh_at_ms,
            consecutive_failures,
            auth_cookie_fingerprint: fp,
            last_error,
            pinned,
            paused,
        });
    }

    out
}

/// Selects tracked sites due for a background keep-alive refresh at `now_unix_secs`.
///
/// Honors `prefs.enabled`, `prefs.keep_alive_fingerprint_profiles`, per-site `paused`/exclusions,
/// `MIN_PER_SITE_COOLDOWN_SECS` (30 minutes), exponential failure backoff, and skips
/// `NeedsReauth` sites until the user signs back in or clicks manual refresh.
pub fn select_due_refreshes(
    sites: &[KeepAliveSiteState],
    prefs: &SessionKeepAlivePreferences,
    now_unix_secs: i64,
    max_batch: usize,
    force_manual: bool,
) -> Vec<KeepAliveSiteState> {
    if max_batch == 0 || (!force_manual && !prefs.enabled) {
        return Vec::new();
    }
    let now_ms = now_unix_secs.saturating_mul(1000);
    let interval_secs = i64::from(prefs.clamped_interval_minutes()) * 60;
    let renew_window_secs = prefs.clamped_renew_before_secs();

    let mut due: Vec<KeepAliveSiteState> = sites
        .iter()
        .filter(|s| {
            if !is_safe_keepalive_url(&s.keepalive_url) {
                return false;
            }
            if !force_manual {
                if s.paused || prefs.is_domain_excluded(&s.site_domain) {
                    return false;
                }
                if s.profile_id != "default" && !prefs.keep_alive_fingerprint_profiles {
                    return false;
                }
                if matches!(
                    s.status,
                    KeepAliveHealth::NeedsReauth | KeepAliveHealth::Paused | KeepAliveHealth::Refreshing
                ) {
                    return false;
                }
                let elapsed_secs = if s.last_refreshed_at_ms > 0 {
                    now_ms.saturating_sub(s.last_refreshed_at_ms) / 1000
                } else {
                    i64::MAX
                };
                if elapsed_secs < MIN_PER_SITE_COOLDOWN_SECS {
                    return false;
                }
                let backoff_factor = 1i64 << s.consecutive_failures.min(4);
                let effective_interval = (interval_secs.saturating_mul(backoff_factor))
                    .min(MAX_BACKOFF_SECS)
                    .max(MIN_PER_SITE_COOLDOWN_SECS);
                let expiring_soon = s
                    .earliest_auth_expiry_secs
                    .is_some_and(|exp| exp.saturating_sub(now_unix_secs) <= renew_window_secs);
                let due_by_interval = elapsed_secs >= effective_interval;
                let due_by_expiry = expiring_soon && elapsed_secs >= MIN_PER_SITE_COOLDOWN_SECS;
                if !due_by_interval && !due_by_expiry {
                    return false;
                }
            }
            true
        })
        .cloned()
        .collect();

    // Prioritize expiring-soon sites first, then oldest refreshed.
    due.sort_by(|a, b| {
        let a_urgent = a.status == KeepAliveHealth::ExpiringSoon;
        let b_urgent = b.status == KeepAliveHealth::ExpiringSoon;
        b_urgent
            .cmp(&a_urgent)
            .then_with(|| a.last_refreshed_at_ms.cmp(&b.last_refreshed_at_ms))
            .then_with(|| a.site_domain.cmp(&b.site_domain))
    });
    due.truncate(max_batch);
    due
}

fn looks_like_login_or_challenge_url(raw_url: &str) -> Option<&'static str> {
    let Ok(parsed) = url::Url::parse(raw_url.trim()) else {
        return None;
    };
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    let path = parsed.path().to_ascii_lowercase();
    let query = parsed.query().unwrap_or_default().to_ascii_lowercase();

    if host == "accounts.google.com"
        && (path.contains("signin")
            || path.contains("servicelogin")
            || path.contains("interactive")
            || path.contains("challenge"))
    {
        return Some("Redirected to Google Sign-In");
    }
    if host == "login.microsoftonline.com" || host == "login.live.com" {
        return Some("Redirected to Microsoft Sign-In");
    }
    if host.starts_with("passport.") || host.starts_with("login.") || host.starts_with("signin.") {
        return Some("Redirected to account login portal");
    }
    if path.contains("/login")
        || path.contains("/signin")
        || path.contains("/sign-in")
        || path.contains("/sign_in")
        || path.contains("/i/flow/login")
        || path.contains("/auth/login")
        || path.contains("/passport/login")
        || path.contains("/cgi-bin/loginpage")
    {
        return Some("Redirected to website login page");
    }
    if path.contains("/captcha")
        || path.contains("/challenge")
        || query.contains("captcha")
        || query.contains("return_to=") && path.contains("session")
    {
        return Some("Site requested verification or CAPTCHA");
    }
    None
}

fn looks_like_login_title(title: &str) -> bool {
    let lower = title.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    lower.contains("sign in")
        || lower.contains("log in")
        || lower.contains("login")
        || lower.contains("captcha")
        || lower.contains("verify you are human")
        || title.contains("登录")
        || title.contains("扫码登录")
        || title.contains("安全验证")
}

/// Honestly classifies the outcome of a background keep-alive visit by inspecting the final URL,
/// final document title, and before/after site auth cookies.
pub fn classify_keepalive_outcome(
    site_domain: &str,
    initial_url: &str,
    final_url: &str,
    final_title: &str,
    cookies_before: &[BrowserCookie],
    cookies_after: &[BrowserCookie],
    now_unix_secs: i64,
) -> KeepAliveRefreshOutcome {
    fn collect_site_cookies<'a>(
        list: &'a [BrowserCookie],
        site_domain: &str,
        now_unix_secs: i64,
    ) -> HashMap<(String, String, String), &'a BrowserCookie> {
        let mut map = HashMap::new();
        for c in list {
            if c.is_expired_at(now_unix_secs) || !is_likely_auth_cookie(c) {
                continue;
            }
            if canonical_site_domain(&c.domain).as_deref() == Some(site_domain) {
                map.insert(
                    (
                        c.domain.trim().to_ascii_lowercase(),
                        c.path.clone(),
                        c.name.clone(),
                    ),
                    c,
                );
            }
        }
        map
    }

    let before_map = collect_site_cookies(cookies_before, site_domain, now_unix_secs);
    let after_map = collect_site_cookies(cookies_after, site_domain, now_unix_secs);

    if let Some(reason) = looks_like_login_or_challenge_url(final_url) {
        if looks_like_login_or_challenge_url(initial_url).is_none() {
            return KeepAliveRefreshOutcome::NeedsReauth {
                reason: reason.to_owned(),
            };
        }
    }

    // WeChat MP keeps the URL at `https://mp.weixin.qq.com/` when logged out (no `?token=...`
    // redirect to `/cgi-bin/home`), so check whether auth cookies disappeared or login page rendered.
    if site_domain == "mp.weixin.qq.com" {
        let logged_in_url = final_url.contains("/cgi-bin/home") || final_url.contains("token=");
        if !logged_in_url && (after_map.is_empty() || !after_map.keys().any(|(_, _, n)| n == "slave_sid" || n == "data_ticket")) {
            return KeepAliveRefreshOutcome::NeedsReauth {
                reason: "WeChat Official Account session expired (QR re-login required)".to_owned(),
            };
        }
    }

    if after_map.is_empty() && !before_map.is_empty() {
        return KeepAliveRefreshOutcome::NeedsReauth {
            reason: "Session cookies were invalidated by the website".to_owned(),
        };
    }

    if looks_like_login_title(final_title) && after_map.len() < before_map.len() {
        return KeepAliveRefreshOutcome::NeedsReauth {
            reason: format!("Page requested sign-in ({})", final_title.trim()),
        };
    }

    let mut extended_cookies = 0usize;
    for (k, after_c) in &after_map {
        match before_map.get(k) {
            None => extended_cookies += 1,
            Some(before_c) => {
                if after_c.value != before_c.value
                    || after_c.expires.unwrap_or(0) > before_c.expires.unwrap_or(0)
                {
                    extended_cookies += 1;
                }
            }
        }
    }

    KeepAliveRefreshOutcome::Refreshed { extended_cookies }
}

/// Persistent on-disk state file for tracked keep-alive sites across all browser profiles.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct KeepAliveStoreSnapshot {
    #[serde(default)]
    pub sites: Vec<KeepAliveSiteState>,
    #[serde(default)]
    pub updated_at_ms: i64,
}

/// Atomic file-backed persistence for [`KeepAliveStoreSnapshot`].
pub struct KeepAliveStore {
    path: PathBuf,
}

impl KeepAliveStore {
    pub fn open(user_browser_dir: impl AsRef<Path>) -> Self {
        Self {
            path: user_browser_dir.as_ref().join(KEEPALIVE_STORE_FILENAME),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> KeepAliveStoreSnapshot {
        let Ok(bytes) = std::fs::read(&self.path) else {
            return KeepAliveStoreSnapshot::default();
        };
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    pub fn save(&self, snapshot: &KeepAliveStoreSnapshot) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        let data = serde_json::to_vec_pretty(snapshot)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(&tmp, data)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    /// Merges updated states for `profile_id` without disturbing other profiles' tracked sites.
    pub fn replace_profile_sites(
        &self,
        profile_id: &str,
        profile_sites: Vec<KeepAliveSiteState>,
        now_ms: i64,
    ) -> std::io::Result<KeepAliveStoreSnapshot> {
        let mut snap = self.load();
        snap.sites.retain(|s| s.profile_id != profile_id);
        snap.sites.extend(profile_sites);
        snap.sites.sort_by(|a, b| {
            let a_def = a.profile_id == "default";
            let b_def = b.profile_id == "default";
            b_def
                .cmp(&a_def)
                .then_with(|| a.profile_id.cmp(&b.profile_id))
                .then_with(|| a.site_domain.cmp(&b.site_domain))
        });
        snap.updated_at_ms = now_ms;
        self.save(&snap)?;
        Ok(snap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_cookie(domain: &str, name: &str, value: &str, expires: Option<i64>, http_only: bool) -> BrowserCookie {
        BrowserCookie {
            name: name.to_owned(),
            value: value.to_owned(),
            domain: domain.to_owned(),
            path: "/".to_owned(),
            secure: true,
            http_only,
            same_site: None,
            expires,
            host_only: !domain.starts_with('.'),
            session: expires.is_none(),
        }
    }

    #[test]
    fn analyzes_wechat_google_and_excludes_tracking_and_loopback() {
        let now = 1_800_000_000;
        let cookies = vec![
            mk_cookie("mp.weixin.qq.com", "slave_sid", "secret_sid_value_123", Some(now + 1800), true),
            mk_cookie("mp.weixin.qq.com", "uuid", "ephemeral_qr_uuid", None, true),
            mk_cookie(".google.com", "__Secure-3PSID", "google_session_token_abc", Some(now + 86_400 * 30), true),
            mk_cookie(".google.com", "_ga", "GA1.2.123456789.123456789", Some(now + 86_400 * 90), false),
            mk_cookie("127.0.0.1", "session_id", "local_dev_session_token", Some(now + 7200), true),
        ];
        let prefs = SessionKeepAlivePreferences::default();
        let sites = analyze_profile_sessions("default", &cookies, &[], &[], &prefs, now);
        assert_eq!(sites.len(), 2);
        let wx = sites.iter().find(|s| s.site_domain == "mp.weixin.qq.com").unwrap();
        assert_eq!(wx.status, KeepAliveHealth::ExpiringSoon);
        assert_eq!(wx.auth_cookie_count, 1);
        assert_eq!(wx.keepalive_url, "https://mp.weixin.qq.com/");

        let g = sites.iter().find(|s| s.site_domain == "google.com").unwrap();
        assert_eq!(g.status, KeepAliveHealth::Healthy);
        assert_eq!(g.auth_cookie_count, 1);
        assert_eq!(g.keepalive_url, "https://myaccount.google.com/");
    }

    #[test]
    fn enforces_cooldown_backoff_exclusions_and_needs_reauth_skip() {
        let now = 1_800_000_000;
        let prefs = SessionKeepAlivePreferences {
            interval_minutes: 60,
            excluded_domains: vec!["excluded.example.com".to_owned()],
            ..Default::default()
        };
        let sites = vec![
            KeepAliveSiteState {
                profile_id: "default".to_owned(),
                site_domain: "due.example.com".to_owned(),
                keepalive_url: "https://due.example.com/".to_owned(),
                auth_cookie_count: 1,
                earliest_auth_expiry_secs: Some(now + 7200),
                has_session_only_auth: false,
                status: KeepAliveHealth::ExpiringSoon,
                last_refreshed_at_ms: (now - 4000) * 1000,
                next_refresh_at_ms: now * 1000,
                consecutive_failures: 0,
                auth_cookie_fingerprint: "a".to_owned(),
                last_error: None,
                pinned: false,
                paused: false,
            },
            KeepAliveSiteState {
                profile_id: "default".to_owned(),
                site_domain: "cooldown.example.com".to_owned(),
                keepalive_url: "https://cooldown.example.com/".to_owned(),
                auth_cookie_count: 1,
                earliest_auth_expiry_secs: Some(now + 600),
                has_session_only_auth: false,
                status: KeepAliveHealth::ExpiringSoon,
                last_refreshed_at_ms: (now - 600) * 1000,
                next_refresh_at_ms: now * 1000,
                consecutive_failures: 0,
                auth_cookie_fingerprint: "b".to_owned(),
                last_error: None,
                pinned: false,
                paused: false,
            },
            KeepAliveSiteState {
                profile_id: "default".to_owned(),
                site_domain: "reauth.example.com".to_owned(),
                keepalive_url: "https://reauth.example.com/".to_owned(),
                auth_cookie_count: 1,
                earliest_auth_expiry_secs: Some(now + 600),
                has_session_only_auth: false,
                status: KeepAliveHealth::NeedsReauth,
                last_refreshed_at_ms: 0,
                next_refresh_at_ms: 0,
                consecutive_failures: 1,
                auth_cookie_fingerprint: "c".to_owned(),
                last_error: Some("login required".to_owned()),
                pinned: false,
                paused: false,
            },
            KeepAliveSiteState {
                profile_id: "default".to_owned(),
                site_domain: "excluded.example.com".to_owned(),
                keepalive_url: "https://excluded.example.com/".to_owned(),
                auth_cookie_count: 1,
                earliest_auth_expiry_secs: Some(now + 600),
                has_session_only_auth: false,
                status: KeepAliveHealth::ExpiringSoon,
                last_refreshed_at_ms: 0,
                next_refresh_at_ms: 0,
                consecutive_failures: 0,
                auth_cookie_fingerprint: "d".to_owned(),
                last_error: None,
                pinned: false,
                paused: false,
            },
        ];

        let due = select_due_refreshes(&sites, &prefs, now, 10, false);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].site_domain, "due.example.com");
    }

    #[test]
    fn classifies_google_login_redirect_and_wechat_expiry_as_needs_reauth() {
        let now = 1_800_000_000;
        let before = vec![mk_cookie(
            ".google.com",
            "__Secure-3PSID",
            "old_tok_12345678",
            Some(now + 3600),
            true,
        )];
        let outcome = classify_keepalive_outcome(
            "google.com",
            "https://myaccount.google.com/",
            "https://accounts.google.com/v3/signin/identifier",
            "Sign in - Google Accounts",
            &before,
            &before,
            now,
        );
        assert!(matches!(outcome, KeepAliveRefreshOutcome::NeedsReauth { .. }));

        let after_extended = vec![mk_cookie(
            ".google.com",
            "__Secure-3PSID",
            "new_tok_98765432",
            Some(now + 86_400 * 30),
            true,
        )];
        let ok = classify_keepalive_outcome(
            "google.com",
            "https://myaccount.google.com/",
            "https://myaccount.google.com/",
            "Google Account",
            &before,
            &after_extended,
            now,
        );
        assert_eq!(ok, KeepAliveRefreshOutcome::Refreshed { extended_cookies: 1 });
    }

    #[test]
    fn re_login_clears_needs_reauth_automatically() {
        let now = 1_800_000_000;
        let prefs = SessionKeepAlivePreferences::default();
        let old_cookies = vec![mk_cookie("github.com", "user_session", "old_session_val_1", Some(now + 3600), true)];
        let mut tracked = analyze_profile_sessions("default", &old_cookies, &[], &[], &prefs, now);
        tracked[0].status = KeepAliveHealth::NeedsReauth;
        tracked[0].last_error = Some("expired".to_owned());

        let new_cookies = vec![mk_cookie("github.com", "user_session", "fresh_session_val_2", Some(now + 86_400 * 14), true)];
        let updated = analyze_profile_sessions("default", &new_cookies, &[], &tracked, &prefs, now + 60);
        assert_eq!(updated[0].status, KeepAliveHealth::Healthy);
        assert_eq!(updated[0].last_error, None);
    }

    #[test]
    fn rejects_unsafe_keepalive_urls() {
        assert!(!is_safe_keepalive_url("http://example.com/"));
        assert!(!is_safe_keepalive_url("https://localhost:8080/"));
        assert!(!is_safe_keepalive_url("https://127.0.0.1/admin"));
        assert!(!is_safe_keepalive_url("https://example.com/logout"));
        assert!(!is_safe_keepalive_url("https://example.com/checkout"));
        assert!(!is_safe_keepalive_url("file:///etc/passwd"));
        assert!(is_safe_keepalive_url("https://mp.weixin.qq.com/"));
        assert!(is_safe_keepalive_url("https://myaccount.google.com/"));
    }
}
