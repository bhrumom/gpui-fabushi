//! Dynamic OS system-proxy, PAC, login-shell-proxy & environment-proxy aware HTTP client builder.
//!
//! Why this exists alongside `reqwest`'s `"system-proxy"` feature:
//! 1. macOS GUI `.app` bundles launched from Finder/Dock do NOT inherit shell `HTTPS_PROXY` /
//!    `HTTP_PROXY` / `ALL_PROXY` environment variables.
//! 2. `hyper-util`'s built-in `client-proxy-system` snapshots system proxy once at `Client::build()`
//!    time (missing runtime Clash/V2Ray/Surge/VPN toggles), does NOT read macOS `SOCKSEnable` /
//!    `SOCKSProxy`, does NOT execute macOS PAC (`ProxyAutoConfigEnable`), and does NOT populate
//!    macOS `ExceptionsList` (`NO_PROXY`), which would otherwise route `127.0.0.1` / `localhost`
//!    through the user's HTTP proxy.
//! 3. This module resolves process env vars + optional in-app proxy + live OS system proxy (macOS
//!    native `CFNetworkCopyProxiesForURL` + PAC execution + in-process `SCDynamicStoreCopyProxies`
//!    HTTP/HTTPS/SOCKS5h + `ExceptionsList`, Windows Registry `Internet Settings` including
//!    per-protocol `http=...;https=...;socks=...` + `AutoConfigURL` + `ProxyOverride`) + optional
//!    login-shell proxy fallback with a TTL cache (invalidated immediately on proxy connect error
//!    or on demand), unconditional loopback safety, ordered multi-route failover candidates, custom
//!    CA support, and IPv4-preferred DNS fallback on retry.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::time::{Duration, Instant};

/// Cache TTL for OS system proxy queries (invalidated immediately on proxy connect errors or
/// explicit refresh so toggling Clash/V2Ray/Surge/VPN heals immediately without frequent re-reads).
const SYSTEM_PROXY_CACHE_TTL: Duration = Duration::from_secs(30);

/// Short TTL for remembering a verified working failover route (e.g. SOCKS5h or Direct after
/// primary HTTP proxy failed) so consecutive requests succeed on Attempt 1 without repeating
/// timeouts. Cleared immediately whenever proxy config changes or cache is invalidated.
const STICKY_ROUTE_CACHE_TTL: Duration = Duration::from_secs(60);

/// Resolved proxy configuration (from env vars, in-app override, login shell, or OS system settings).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemProxyConfig {
    pub http_proxy: Option<String>,
    pub https_proxy: Option<String>,
    pub all_proxy: Option<String>,
    pub pac_url: Option<String>,
    pub no_proxy: Vec<String>,
    pub exclude_simple_hostnames: bool,
}

impl SystemProxyConfig {
    pub fn is_empty(&self) -> bool {
        self.http_proxy.is_none()
            && self.https_proxy.is_none()
            && self.all_proxy.is_none()
            && self.pac_url.is_none()
    }

    /// Creates a config routing both HTTP and HTTPS traffic through the given single proxy URL
    /// (e.g., `http://127.0.0.1:7890` or `socks5h://127.0.0.1:1080`).
    pub fn from_all_proxy_url(url: impl Into<String>) -> Self {
        let raw = url.into();
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Self::default();
        }
        let normalized =
            normalize_proxy_value(trimmed, "http").unwrap_or_else(|| trimmed.to_string());
        Self {
            http_proxy: Some(normalized.clone()),
            https_proxy: Some(normalized.clone()),
            all_proxy: Some(normalized),
            pac_url: None,
            no_proxy: Vec::new(),
            exclude_simple_hostnames: false,
        }
    }

    /// Deterministic compact fingerprint used to detect runtime proxy changes and flush stale
    /// pooled HTTP connections automatically.
    pub fn fingerprint(&self) -> String {
        format!(
            "http={}|https={}|all={}|pac={}|excl={}|no={}",
            self.http_proxy.as_deref().unwrap_or(""),
            self.https_proxy.as_deref().unwrap_or(""),
            self.all_proxy.as_deref().unwrap_or(""),
            self.pac_url.as_deref().unwrap_or(""),
            self.exclude_simple_hostnames,
            self.no_proxy.join(","),
        )
    }
}

/// A concrete outbound transport route candidate for an HTTP/HTTPS destination.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ProxyRouteCandidate {
    /// Route through the given normalized proxy URL (`http://...`, `https://...`, `socks5h://...`).
    Proxy(String),
    /// Connect directly without an outbound proxy.
    Direct,
}

impl ProxyRouteCandidate {
    /// Returns a credential-redacted human-readable label safe for logs and user error messages.
    pub fn display_label(&self) -> String {
        match self {
            Self::Direct => "direct".to_string(),
            Self::Proxy(raw) => format!("proxy {}", redact_proxy_url_credentials(raw)),
        }
    }
}

/// Redacts embedded `user:pass@` credentials from a proxy URL before logging or displaying.
pub fn redact_proxy_url_credentials(raw: &str) -> String {
    if let Ok(mut parsed) = reqwest::Url::parse(raw) {
        if !parsed.username().is_empty() || parsed.password().is_some() {
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
        }
        return parsed.to_string().trim_end_matches('/').to_string();
    }
    if let Some((scheme, rest)) = raw.split_once("://") {
        if let Some((_, host_part)) = rest.rsplit_once('@') {
            return format!("{scheme}://{host_part}");
        }
    }
    raw.to_string()
}

type ShellProxyResolverFn = fn() -> SystemProxyConfig;

static OS_PROXY_CACHE: LazyLock<Mutex<Option<(Instant, SystemProxyConfig)>>> =
    LazyLock::new(|| Mutex::new(None));

static OS_ORIGIN_ROUTES_CACHE: LazyLock<
    Mutex<HashMap<String, (Instant, Vec<ProxyRouteCandidate>)>>,
> = LazyLock::new(|| Mutex::new(HashMap::new()));

static LOCAL_PAC_CANDIDATES_CACHE: LazyLock<
    Mutex<HashMap<String, (Instant, Vec<ProxyRouteCandidate>)>>,
> = LazyLock::new(|| Mutex::new(HashMap::new()));

static LOOPBACK_LISTEN_CACHE: LazyLock<Mutex<HashMap<String, (Instant, bool)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

static APP_PROXY_OVERRIDE: LazyLock<Mutex<Option<SystemProxyConfig>>> =
    LazyLock::new(|| Mutex::new(None));

static SHELL_ENV_PROXY_RESOLVER: LazyLock<RwLock<Option<ShellProxyResolverFn>>> =
    LazyLock::new(|| RwLock::new(None));

static STICKY_WORKING_ROUTES: LazyLock<
    Mutex<HashMap<String, (Instant, String, ProxyRouteCandidate)>>,
> = LazyLock::new(|| Mutex::new(HashMap::new()));

static STICKY_WORKING_IP_PREFS: LazyLock<Mutex<HashMap<String, (Instant, String, IpPreference)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Clears all cached OS system proxy, PAC, loopback-reachability, and sticky-route snapshots so
/// the very next HTTP request reads fresh OS network/proxy settings immediately (e.g., when
/// clicking "Refresh & Activate" after enabling or switching a VPN/Clash/V2Ray/Surge proxy).
pub fn invalidate_system_proxy_cache() {
    if let Ok(mut guard) = OS_PROXY_CACHE.lock() {
        *guard = None;
    }
    if let Ok(mut guard) = OS_ORIGIN_ROUTES_CACHE.lock() {
        guard.clear();
    }
    if let Ok(mut guard) = LOCAL_PAC_CANDIDATES_CACHE.lock() {
        guard.clear();
    }
    if let Ok(mut guard) = LOOPBACK_LISTEN_CACHE.lock() {
        guard.clear();
    }
    if let Ok(mut guard) = STICKY_WORKING_ROUTES.lock() {
        guard.clear();
    }
    if let Ok(mut guard) = STICKY_WORKING_IP_PREFS.lock() {
        guard.clear();
    }
}

/// Explicitly invalidates cached OS system proxy snapshots and sticky routes upon a proxy
/// connection error so the retry immediately picks up freshly toggled Clash/V2Ray/VPN settings.
pub fn note_proxy_connect_error(_target: Option<&reqwest::Url>) {
    invalidate_system_proxy_cache();
}

/// Installs or clears an in-app proxy override (e.g. configured in Fabushi Connection Settings).
/// Process environment variables (`HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`) still take precedence.
pub fn set_app_proxy_override(proxy: Option<SystemProxyConfig>) {
    if let Ok(mut guard) = APP_PROXY_OVERRIDE.lock() {
        *guard = proxy;
    }
    invalidate_system_proxy_cache();
}

/// Registers an optional login-shell proxy resolver (e.g. backed by `shell_env::resolve_env_var`
/// for macOS GUI `.app` launches that do not inherit `~/.zshrc` `HTTPS_PROXY`/`ALL_PROXY`).
pub fn set_shell_env_proxy_resolver(resolver: Option<ShellProxyResolverFn>) {
    if let Ok(mut guard) = SHELL_ENV_PROXY_RESOLVER.write() {
        *guard = resolver;
    }
    invalidate_system_proxy_cache();
}

/// Records a verified working outbound route for `target`'s origin under the current proxy
/// configuration so subsequent turns use it immediately on Attempt 1 without repeating timeouts.
pub fn note_working_route_for_url(target: &reqwest::Url, route: &ProxyRouteCandidate) {
    note_working_route_and_ip_preference_for_url(target, route, None);
}

/// Records both a verified working outbound route and an optional verified [`IpPreference`]
/// (e.g. `Ipv4Only` on IPv4-only TUN hosts or `Ipv6Only` on IPv6-only/IPv4-blocked networks)
/// under the current proxy fingerprint so subsequent turns succeed on Attempt 1 without repeating
/// dual-stack Happy Eyeballs escapes or wrong-family retries.
pub fn note_working_route_and_ip_preference_for_url(
    target: &reqwest::Url,
    route: &ProxyRouteCandidate,
    ip_pref: Option<IpPreference>,
) {
    let Some(origin_key) = origin_cache_key(target) else {
        return;
    };
    let fp = current_proxy_fingerprint();
    if let Ok(mut guard) = STICKY_WORKING_ROUTES.lock() {
        if guard.len() > 128 {
            guard.retain(|_, (ts, _, _)| ts.elapsed() < STICKY_ROUTE_CACHE_TTL);
        }
        guard.insert(origin_key, (Instant::now(), fp.clone(), route.clone()));
    }
    if let (Some(host), Some(pref)) = (target.host_str(), ip_pref) {
        let host_key = host.trim().to_ascii_lowercase();
        if !host_key.is_empty() && !is_loopback_host(&host_key) {
            if let Ok(mut guard) = STICKY_WORKING_IP_PREFS.lock() {
                if guard.len() > 128 {
                    guard.retain(|_, (ts, _, _)| ts.elapsed() < STICKY_ROUTE_CACHE_TTL);
                }
                guard.insert(host_key, (Instant::now(), fp, pref));
            }
        }
    }
}

/// Returns the cached verified [`IpPreference`] for `host` under the current proxy fingerprint,
/// if one was recently recorded by a successful transport recovery.
pub fn sticky_ip_preference_for_host(host: &str) -> Option<IpPreference> {
    let host_key = host.trim().to_ascii_lowercase();
    if host_key.is_empty() || is_loopback_host(&host_key) {
        return None;
    }
    let current_fp = current_proxy_fingerprint();
    let mut guard = STICKY_WORKING_IP_PREFS.lock().ok()?;
    let (ts, fp, pref) = guard.get(&host_key).cloned()?;
    if ts.elapsed() < STICKY_ROUTE_CACHE_TTL && fp == current_fp {
        Some(pref)
    } else {
        guard.remove(&host_key);
        None
    }
}

fn read_sticky_working_route(
    target: &reqwest::Url,
    current_fp: &str,
) -> Option<ProxyRouteCandidate> {
    let origin_key = origin_cache_key(target)?;
    let mut guard = STICKY_WORKING_ROUTES.lock().ok()?;
    let (ts, fp, route) = guard.get(&origin_key)?.clone();
    if ts.elapsed() < STICKY_ROUTE_CACHE_TTL && fp == current_fp {
        Some(route)
    } else {
        guard.remove(&origin_key);
        None
    }
}

fn origin_cache_key(target: &reqwest::Url) -> Option<String> {
    let host = target.host_str()?.to_ascii_lowercase();
    let port = target.port_or_known_default().unwrap_or(0);
    Some(format!(
        "{}://{}:{}",
        target.scheme().to_ascii_lowercase(),
        host,
        port
    ))
}

/// Normalizes a proxy host/URL string by ensuring it has an explicit scheme, upgrading
/// `socks5://` -> `socks5h://` (and `socks4://` -> `socks4a://`) for proxy-side DNS resolution,
/// and bracketing IPv6 literals when combining host + port.
pub fn format_proxy_endpoint(scheme: &str, host: &str, port: Option<u16>) -> Option<String> {
    let raw = host.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.contains("://") {
        return normalize_proxy_value(raw, scheme);
    }
    let effective_scheme = upgrade_socks_scheme(scheme);
    let formatted_host = if raw.contains(':') && !raw.starts_with('[') && !raw.ends_with(']') {
        // Distinguish bare IPv6 literal (multiple colons) from `host:port` (single colon).
        if raw.matches(':').count() > 1 {
            format!("[{raw}]")
        } else {
            return Some(format!("{effective_scheme}://{raw}"));
        }
    } else {
        raw.to_string()
    };
    match port.filter(|p| *p > 0) {
        Some(p) => Some(format!("{effective_scheme}://{formatted_host}:{p}")),
        None => Some(format!("{effective_scheme}://{formatted_host}")),
    }
}

fn upgrade_socks_scheme(scheme: &str) -> &str {
    if scheme.eq_ignore_ascii_case("socks5") {
        "socks5h"
    } else if scheme.eq_ignore_ascii_case("socks4") {
        "socks4a"
    } else {
        scheme
    }
}

fn normalize_proxy_value(raw: &str, default_scheme: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let rest_trimmed = rest.trim();
        if rest_trimmed.is_empty() {
            return None;
        }
        let lower_scheme = scheme.trim().to_ascii_lowercase();
        let upgraded = upgrade_socks_scheme(&lower_scheme);
        return Some(format!("{upgraded}://{rest_trimmed}"));
    }
    format_proxy_endpoint(default_scheme, trimmed, None)
}

/// Formats a proxy host+port from OS settings where a zero port (`Some(0)`) indicates an invalid
/// or cleared proxy entry unless `host` already carries an explicit scheme or `:port`.
fn format_os_proxy_endpoint(scheme: &str, host: &str, port: Option<u16>) -> Option<String> {
    let raw = host.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.contains("://") {
        return normalize_proxy_value(raw, scheme);
    }
    let has_inline_port = raw.matches(':').count() == 1 && !raw.starts_with('[');
    if !has_inline_port && matches!(port, Some(0)) {
        return None;
    }
    format_proxy_endpoint(scheme, raw, port)
}

/// Parses the output of macOS `/usr/sbin/scutil --proxy` into a [`SystemProxyConfig`].
///
/// Supports:
/// - `HTTPEnable` / `HTTPProxy` / `HTTPPort` -> `http://host:port`
/// - `HTTPSEnable` / `HTTPSProxy` / `HTTPSPort` -> `http://host:port` (HTTP CONNECT tunnel)
/// - `SOCKSEnable` / `SOCKSProxy` / `SOCKSPort` -> `socks5h://host:port` (proxy-side DNS)
/// - `ProxyAutoConfigEnable` / `ProxyAutoConfigURLString` -> `pac_url`
/// - `ExcludeSimpleHostnames`
/// - `ExceptionsList` array entries
/// - Safely ignores nested `Scoped` sub-dictionaries and bogus zero-port entries.
pub fn parse_macos_scutil_proxy_output(output: &str) -> SystemProxyConfig {
    let mut http_enable = false;
    let mut http_host: Option<String> = None;
    let mut http_port: Option<u16> = None;

    let mut https_enable = false;
    let mut https_host: Option<String> = None;
    let mut https_port: Option<u16> = None;

    let mut socks_enable = false;
    let mut socks_host: Option<String> = None;
    let mut socks_port: Option<u16> = None;

    let mut pac_enable = false;
    let mut pac_url_raw: Option<String> = None;

    let mut exclude_simple_hostnames = false;
    let mut no_proxy = Vec::new();
    let mut in_exceptions_list = false;
    let mut brace_depth: usize = 0;

    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let opens = line.matches('{').count();
        let closes = line.matches('}').count();

        if in_exceptions_list {
            if line == "}" || closes > opens {
                in_exceptions_list = false;
                brace_depth = brace_depth.saturating_add(opens).saturating_sub(closes);
                continue;
            }
            if let Some((_, val)) = line.split_once(':') {
                let entry = val.trim().trim_matches('"');
                if !entry.is_empty() {
                    no_proxy.push(entry.to_string());
                }
            }
            brace_depth = brace_depth.saturating_add(opens).saturating_sub(closes);
            continue;
        }

        // Only parse top-level dictionary entries (depth 0 before `<dictionary> {` or depth 1 inside it).
        let is_top_level = brace_depth <= 1;
        if is_top_level {
            if let Some((k, v)) = line.split_once(':') {
                let key = k.trim();
                let val = v.trim();
                match key {
                    "ExceptionsList" => {
                        if val.contains('{') && !val.contains('}') {
                            in_exceptions_list = true;
                        }
                    }
                    "ExcludeSimpleHostnames" => {
                        exclude_simple_hostnames = val == "1" || val.eq_ignore_ascii_case("true");
                    }
                    "HTTPEnable" => {
                        http_enable = val == "1" || val.eq_ignore_ascii_case("true");
                    }
                    "HTTPProxy" => {
                        if !val.is_empty() {
                            http_host = Some(val.trim_matches('"').to_string());
                        }
                    }
                    "HTTPPort" => {
                        http_port = val.parse::<u16>().ok();
                    }
                    "HTTPSEnable" => {
                        https_enable = val == "1" || val.eq_ignore_ascii_case("true");
                    }
                    "HTTPSProxy" => {
                        if !val.is_empty() {
                            https_host = Some(val.trim_matches('"').to_string());
                        }
                    }
                    "HTTPSPort" => {
                        https_port = val.parse::<u16>().ok();
                    }
                    "SOCKSEnable" => {
                        socks_enable = val == "1" || val.eq_ignore_ascii_case("true");
                    }
                    "SOCKSProxy" => {
                        if !val.is_empty() {
                            socks_host = Some(val.trim_matches('"').to_string());
                        }
                    }
                    "SOCKSPort" => {
                        socks_port = val.parse::<u16>().ok();
                    }
                    "ProxyAutoConfigEnable" => {
                        pac_enable = val == "1" || val.eq_ignore_ascii_case("true");
                    }
                    "ProxyAutoConfigURLString" => {
                        let cleaned = val.trim_matches('"').trim();
                        if !cleaned.is_empty() {
                            pac_url_raw = Some(cleaned.to_string());
                        }
                    }
                    _ => {}
                }
            }
        }

        brace_depth = brace_depth.saturating_add(opens).saturating_sub(closes);
    }

    let http_proxy = if http_enable {
        http_host
            .as_deref()
            .and_then(|h| format_os_proxy_endpoint("http", h, http_port))
    } else {
        None
    };
    // macOS Secure Web Proxy (HTTPSProxy) speaks HTTP CONNECT on the proxy hop, so its URI scheme
    // is `http://` unless the user explicitly specified `https://`.
    let https_proxy = if https_enable {
        https_host
            .as_deref()
            .and_then(|h| format_os_proxy_endpoint("http", h, https_port))
    } else {
        None
    };
    let all_proxy = if socks_enable {
        socks_host
            .as_deref()
            .and_then(|h| format_os_proxy_endpoint("socks5h", h, socks_port))
    } else {
        None
    };
    let pac_url = if pac_enable { pac_url_raw } else { None };

    SystemProxyConfig {
        http_proxy,
        https_proxy,
        all_proxy,
        pac_url,
        no_proxy,
        exclude_simple_hostnames,
    }
}

/// Parses Windows Internet Settings (`ProxyEnable`, `ProxyServer`, `ProxyOverride`) into a
/// [`SystemProxyConfig`], supporting both unified (`127.0.0.1:7890`) and per-protocol
/// (`http=127.0.0.1:7890;https=127.0.0.1:7890;socks=127.0.0.1:7891`) registry values.
pub fn parse_windows_proxy_settings(
    proxy_enable: u32,
    proxy_server: &str,
    proxy_override: Option<&str>,
) -> SystemProxyConfig {
    if proxy_enable == 0 {
        return SystemProxyConfig::default();
    }
    let mut cfg = SystemProxyConfig::default();
    let trimmed = proxy_server.trim();
    if !trimmed.is_empty() {
        if trimmed.contains('=') {
            for part in trimmed.split(';') {
                let Some((proto, addr)) = part.trim().split_once('=') else {
                    continue;
                };
                match proto.trim().to_ascii_lowercase().as_str() {
                    "http" => {
                        cfg.http_proxy = normalize_proxy_value(addr, "http");
                    }
                    "https" => {
                        cfg.https_proxy = normalize_proxy_value(addr, "http");
                    }
                    "socks" | "socks5" | "socks5h" => {
                        cfg.all_proxy = normalize_proxy_value(addr, "socks5h");
                    }
                    "socks4" | "socks4a" => {
                        cfg.all_proxy = normalize_proxy_value(addr, "socks4a");
                    }
                    _ => {}
                }
            }
        } else if trimmed.to_ascii_lowercase().starts_with("socks") {
            cfg.all_proxy = normalize_proxy_value(trimmed, "socks5h");
        } else {
            let normalized = normalize_proxy_value(trimmed, "http");
            cfg.http_proxy = normalized.clone();
            cfg.https_proxy = normalized;
        }
    }

    if let Some(raw_override) = proxy_override {
        for part in raw_override.split([';', ',']) {
            let item = part.trim();
            if item.is_empty() {
                continue;
            }
            if item.eq_ignore_ascii_case("<local>") {
                cfg.exclude_simple_hostnames = true;
            } else {
                cfg.no_proxy.push(item.to_string());
            }
        }
    }

    cfg
}

/// Parses `reg query "HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings"` output.
pub fn parse_windows_reg_query_output(output: &str) -> SystemProxyConfig {
    let mut enable: u32 = 0;
    let mut server = String::new();
    let mut override_list: Option<String> = None;
    let mut auto_config_url: Option<String> = None;

    for raw_line in output.lines() {
        let line = raw_line.trim();
        let mut parts = line
            .splitn(3, char::is_whitespace)
            .filter(|s| !s.is_empty());
        let Some(name) = parts.next() else {
            continue;
        };
        let rest = line[name.len()..].trim_start();
        let Some((reg_type, val_part)) = rest.split_once(char::is_whitespace) else {
            continue;
        };
        if !reg_type.starts_with("REG_") {
            continue;
        }
        let val = val_part.trim();
        if name.eq_ignore_ascii_case("ProxyEnable") {
            enable = if let Some(hex) = val.strip_prefix("0x").or_else(|| val.strip_prefix("0X")) {
                u32::from_str_radix(hex, 16).unwrap_or(0)
            } else {
                val.parse::<u32>().unwrap_or(0)
            };
        } else if name.eq_ignore_ascii_case("ProxyServer") {
            server = val.to_string();
        } else if name.eq_ignore_ascii_case("ProxyOverride") && !val.is_empty() {
            override_list = Some(val.to_string());
        } else if name.eq_ignore_ascii_case("AutoConfigURL") && !val.is_empty() {
            auto_config_url = Some(val.to_string());
        }
    }

    let mut cfg = parse_windows_proxy_settings(enable, &server, override_list.as_deref());
    cfg.pac_url = auto_config_url;
    cfg
}

/// Builds a [`SystemProxyConfig`] from an arbitrary key-value env lookup function (used for both
/// process env vars and login-shell env snapshots on macOS GUI launches).
pub fn parse_proxy_config_from_lookup(
    lookup: impl Fn(&str) -> Option<String>,
) -> SystemProxyConfig {
    let read_first = |names: &[&str]| -> Option<String> {
        for name in names {
            if let Some(val) = lookup(name) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        None
    };

    let http_proxy =
        read_first(&["HTTP_PROXY", "http_proxy"]).and_then(|v| normalize_proxy_value(&v, "http"));
    let https_proxy =
        read_first(&["HTTPS_PROXY", "https_proxy"]).and_then(|v| normalize_proxy_value(&v, "http"));
    let all_proxy =
        read_first(&["ALL_PROXY", "all_proxy"]).and_then(|v| normalize_proxy_value(&v, "http"));
    let no_proxy = read_first(&["NO_PROXY", "no_proxy"])
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    SystemProxyConfig {
        http_proxy,
        https_proxy,
        all_proxy,
        pac_url: None,
        no_proxy,
        exclude_simple_hostnames: false,
    }
}

/// Reads standard curl-compatible proxy environment variables (`HTTPS_PROXY`, `HTTP_PROXY`,
/// `ALL_PROXY`, `NO_PROXY`, upper or lower case).
pub fn parse_proxy_config_from_env() -> SystemProxyConfig {
    parse_proxy_config_from_lookup(|name| std::env::var(name).ok())
}

fn read_shell_env_proxy_config() -> SystemProxyConfig {
    if std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
        return SystemProxyConfig::default();
    }
    let resolver = SHELL_ENV_PROXY_RESOLVER.read().ok().and_then(|g| *g);
    match resolver {
        Some(f) => f(),
        None => SystemProxyConfig::default(),
    }
}

/// Parses a standard PAC return string (e.g. `"PROXY 127.0.0.1:1087; SOCKS5 127.0.0.1:1080; DIRECT"`)
/// into ordered [`ProxyRouteCandidate`] entries.
pub fn parse_pac_result_string(pac_result: &str) -> Vec<ProxyRouteCandidate> {
    let mut out = Vec::new();
    for raw_part in pac_result.split(';') {
        let part = raw_part.trim();
        if part.is_empty() {
            continue;
        }
        let mut tokens = part.split_whitespace();
        let Some(directive) = tokens.next() else {
            continue;
        };
        let cand = if directive.eq_ignore_ascii_case("DIRECT") {
            Some(ProxyRouteCandidate::Direct)
        } else if let Some(host_port) = tokens.next() {
            let clean_hp = host_port.trim_matches(|c| matches!(c, '"' | '\'' | ',' | ';'));
            if directive.eq_ignore_ascii_case("PROXY") || directive.eq_ignore_ascii_case("HTTP") {
                normalize_proxy_value(clean_hp, "http").map(ProxyRouteCandidate::Proxy)
            } else if directive.eq_ignore_ascii_case("HTTPS") {
                normalize_proxy_value(clean_hp, "https").map(ProxyRouteCandidate::Proxy)
            } else if directive.eq_ignore_ascii_case("SOCKS5")
                || directive.eq_ignore_ascii_case("SOCKS")
                || directive.eq_ignore_ascii_case("SOCKS5H")
            {
                normalize_proxy_value(clean_hp, "socks5h").map(ProxyRouteCandidate::Proxy)
            } else if directive.eq_ignore_ascii_case("SOCKS4")
                || directive.eq_ignore_ascii_case("SOCKS4A")
            {
                normalize_proxy_value(clean_hp, "socks4a").map(ProxyRouteCandidate::Proxy)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(c) = cand {
            if !out.contains(&c) {
                out.push(c);
            }
        }
    }
    out
}

mod part_2;
use part_2::fetch_loopback_pac_candidates_cached;
use part_2::is_loopback_proxy_listening;
#[cfg(target_os = "macos")]
use part_2::macos_cfnetwork;
use part_2::read_os_system_proxy_cached;
pub use part_2::*;
mod part_3;
use part_3::apply_common_transport_tuning;
use part_3::build_client_with_native_roots_fallback;
use part_3::is_loopback_host;
pub use part_3::*;
mod part_4;
pub use part_4::*;
