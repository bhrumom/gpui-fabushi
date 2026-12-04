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
//!    native `CFNetworkCopyProxiesForURL` + PAC execution + `scutil --proxy` HTTP/HTTPS/SOCKS5h +
//!    `ExceptionsList`, Windows Registry `Internet Settings` including per-protocol
//!    `http=...;https=...;socks=...` + `AutoConfigURL` + `ProxyOverride`) + optional login-shell
//!    proxy fallback with a short TTL cache (invalidatable on demand), unconditional loopback
//!    safety, ordered multi-route failover candidates, custom CA support, and IPv4-preferred DNS
//!    fallback on retry.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::time::{Duration, Instant};

/// Short cache TTL for OS system proxy queries so toggling Clash/V2Ray/Surge/VPN takes effect
/// immediately without restarting the desktop app, while avoiding redundant OS queries during
/// concurrent requests.
const SYSTEM_PROXY_CACHE_TTL: Duration = Duration::from_secs(3);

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
    let Some(origin_key) = origin_cache_key(target) else {
        return;
    };
    let fp = current_proxy_fingerprint();
    if let Ok(mut guard) = STICKY_WORKING_ROUTES.lock() {
        if guard.len() > 128 {
            guard.retain(|_, (ts, _, _)| ts.elapsed() < STICKY_ROUTE_CACHE_TTL);
        }
        guard.insert(origin_key, (Instant::now(), fp, route.clone()));
    }
}

fn read_sticky_working_route(target: &reqwest::Url, current_fp: &str) -> Option<ProxyRouteCandidate> {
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
    Some(format!("{}://{}:{}", target.scheme().to_ascii_lowercase(), host, port))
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
        let mut parts = line.splitn(3, char::is_whitespace).filter(|s| !s.is_empty());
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

/// Extracts fallback proxy directives (e.g. `"PROXY 127.0.0.1:1087; SOCKS5 127.0.0.1:1080; DIRECT;"`)
/// from a local PAC JavaScript body (such as V2rayU / Clash / ShadowsocksX-NG PAC files).
///
/// On macOS, native `CFNetworkExecuteProxyAutoConfigurationURL` evaluates JavaScriptCore first;
/// this parser provides a fast, zero-dependency fallback when native PAC evaluation is unavailable
/// (e.g. Windows `AutoConfigURL` or fallback recovery).
pub fn extract_pac_candidates_from_script(script: &str) -> Vec<ProxyRouteCandidate> {
    let mut out = Vec::new();
    let bytes = script.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let quote = bytes[i];
        if quote == b'"' || quote == b'\'' {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end] != quote {
                if bytes[end] == b'\\' && end + 1 < bytes.len() {
                    end += 2;
                } else {
                    end += 1;
                }
            }
            if end <= bytes.len() && end > start {
                let literal = &script[start..end];
                let upper = literal.to_ascii_uppercase();
                if upper.contains("PROXY ")
                    || upper.contains("SOCKS5 ")
                    || upper.contains("SOCKS ")
                    || upper.contains("HTTPS ")
                {
                    for cand in parse_pac_result_string(literal) {
                        if matches!(cand, ProxyRouteCandidate::Proxy(_)) && !out.contains(&cand) {
                            out.push(cand);
                        }
                    }
                }
            }
            i = (end + 1).min(bytes.len());
        } else {
            i += 1;
        }
    }
    out
}

/// Fetches a loopback-only local PAC URL (e.g., `http://127.0.0.1:1085/pac/proxy.js`) using a
/// raw direct HTTP/1.0 loopback socket with a tight timeout and extracts proxy candidates.
fn fetch_loopback_pac_candidates_cached(pac_url: &str) -> Vec<ProxyRouteCandidate> {
    if std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
        return Vec::new();
    }
    let Ok(parsed) = reqwest::Url::parse(pac_url) else {
        return Vec::new();
    };
    if parsed.scheme() != "http" {
        return Vec::new();
    }
    let Some(host) = parsed.host_str() else {
        return Vec::new();
    };
    if !is_loopback_host(host) {
        return Vec::new();
    }
    let key = pac_url.to_string();
    if let Ok(guard) = LOCAL_PAC_CANDIDATES_CACHE.lock() {
        if let Some((fetched_at, cands)) = guard.get(&key) {
            if fetched_at.elapsed() < SYSTEM_PROXY_CACHE_TTL {
                return cands.clone();
            }
        }
    }

    let cands = fetch_loopback_pac_candidates_uncached(&parsed);
    if let Ok(mut guard) = LOCAL_PAC_CANDIDATES_CACHE.lock() {
        if guard.len() > 32 {
            guard.clear();
        }
        guard.insert(key, (Instant::now(), cands.clone()));
    }
    cands
}

fn fetch_loopback_pac_candidates_uncached(parsed: &reqwest::Url) -> Vec<ProxyRouteCandidate> {
    use std::io::{Read, Write};
    let Some(host) = parsed.host_str() else {
        return Vec::new();
    };
    let port = parsed.port_or_known_default().unwrap_or(80);
    let Ok(mut addrs) = (host, port).to_socket_addrs() else {
        return Vec::new();
    };
    let Some(addr) = addrs.next() else {
        return Vec::new();
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(500)) else {
        return Vec::new();
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1200)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));

    let mut path_and_query = parsed.path().to_string();
    if path_and_query.is_empty() {
        path_and_query.push('/');
    }
    if let Some(q) = parsed.query() {
        path_and_query.push('?');
        path_and_query.push_str(q);
    }
    let req = format!(
        "GET {path_and_query} HTTP/1.0\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(req.as_bytes()).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::with_capacity(8192);
    let mut chunk = [0u8; 4096];
    const MAX_PAC_BYTES: usize = 256 * 1024;
    while buf.len() < MAX_PAC_BYTES {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
    }
    let raw = String::from_utf8_lossy(&buf);
    let body = raw
        .split_once("\r\n\r\n")
        .or_else(|| raw.split_once("\n\n"))
        .map(|(_, b)| b)
        .unwrap_or(&raw);
    extract_pac_candidates_from_script(body)
}

/// Checks quickly (<= 40ms, cached 3s) whether a loopback proxy URL (`127.0.0.1` / `localhost` /
/// `[::1]`) is actively accepting TCP connections. Used to safely promote an active login-shell
/// proxy while skipping stale/closed `~/.zshrc` proxy exports without adding latency.
fn is_loopback_proxy_listening(proxy_url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(proxy_url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if !is_loopback_host(host) {
        return false;
    }
    let port = parsed.port().unwrap_or_else(|| match parsed.scheme() {
        "socks4" | "socks4a" | "socks5" | "socks5h" => 1080,
        "https" => 443,
        _ => 80,
    });
    if port == 0 {
        return false;
    }
    let key = format!("{host}:{port}");
    if let Ok(guard) = LOOPBACK_LISTEN_CACHE.lock() {
        if let Some((checked_at, alive)) = guard.get(&key) {
            if checked_at.elapsed() < SYSTEM_PROXY_CACHE_TTL {
                return *alive;
            }
        }
    }

    let alive = (host, port)
        .to_socket_addrs()
        .ok()
        .map(|addrs| {
            addrs
                .into_iter()
                .any(|addr| TcpStream::connect_timeout(&addr, Duration::from_millis(40)).is_ok())
        })
        .unwrap_or(false);

    if let Ok(mut guard) = LOOPBACK_LISTEN_CACHE.lock() {
        if guard.len() > 64 {
            guard.clear();
        }
        guard.insert(key, (Instant::now(), alive));
    }
    alive
}

#[cfg(target_os = "macos")]
mod macos_cfnetwork {
    use super::{ProxyRouteCandidate, format_os_proxy_endpoint};
    use std::ffi::{CStr, c_char, c_void};
    use std::ptr;
    use std::time::{Duration, Instant};

    type CFTypeRef = *const c_void;
    type CFAllocatorRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFURLRef = *const c_void;
    type CFArrayRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFNumberRef = *const c_void;
    type CFErrorRef = *const c_void;
    type CFRunLoopRef = *const c_void;
    type CFRunLoopSourceRef = *const c_void;
    type CFIndex = isize;
    type CFTimeInterval = f64;
    type CFTypeID = usize;
    type CFStringEncoding = u32;
    type CFNumberType = isize;

    const K_CF_STRING_ENCODING_UTF8: CFStringEncoding = 0x0800_0100;
    const K_CF_NUMBER_SINT32_TYPE: CFNumberType = 3;
    const PAC_TIMEOUT: Duration = Duration::from_millis(2500);

    #[repr(C)]
    struct CFStreamClientContext {
        version: CFIndex,
        info: *mut c_void,
        retain: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
        release: Option<unsafe extern "C" fn(*mut c_void)>,
        copy_description: Option<unsafe extern "C" fn(*mut c_void) -> CFStringRef>,
    }

    type CFProxyAutoConfigurationResultCallback =
        unsafe extern "C" fn(*mut c_void, CFArrayRef, CFErrorRef);

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFAllocatorDefault: CFAllocatorRef;
        static kCFRunLoopDefaultMode: CFStringRef;

        fn CFRelease(cf: CFTypeRef);
        fn CFEqual(cf1: CFTypeRef, cf2: CFTypeRef) -> u8;
        fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
        fn CFStringGetTypeID() -> CFTypeID;
        fn CFNumberGetTypeID() -> CFTypeID;
        fn CFURLGetTypeID() -> CFTypeID;
        fn CFDictionaryGetTypeID() -> CFTypeID;

        fn CFStringCreateWithBytes(
            alloc: CFAllocatorRef,
            bytes: *const u8,
            num_bytes: CFIndex,
            encoding: CFStringEncoding,
            is_external_representation: u8,
        ) -> CFStringRef;
        fn CFStringGetLength(the_string: CFStringRef) -> CFIndex;
        fn CFStringGetMaximumSizeForEncoding(
            length: CFIndex,
            encoding: CFStringEncoding,
        ) -> CFIndex;
        fn CFStringGetCString(
            the_string: CFStringRef,
            buffer: *mut c_char,
            buffer_size: CFIndex,
            encoding: CFStringEncoding,
        ) -> u8;
        fn CFNumberGetValue(
            number: CFNumberRef,
            the_type: CFNumberType,
            value_ptr: *mut c_void,
        ) -> u8;
        fn CFURLCreateWithString(
            allocator: CFAllocatorRef,
            url_string: CFStringRef,
            base_url: CFURLRef,
        ) -> CFURLRef;
        fn CFURLGetString(an_url: CFURLRef) -> CFStringRef;
        fn CFArrayGetCount(the_array: CFArrayRef) -> CFIndex;
        fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: CFIndex) -> *const c_void;
        fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: *const c_void) -> *const c_void;

        fn CFRunLoopGetCurrent() -> CFRunLoopRef;
        fn CFRunLoopAddSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
        fn CFRunLoopRemoveSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
        fn CFRunLoopRunInMode(
            mode: CFStringRef,
            seconds: CFTimeInterval,
            return_after_source_handled: u8,
        ) -> i32;
        fn CFRunLoopStop(rl: CFRunLoopRef);
        fn CFRunLoopSourceInvalidate(source: CFRunLoopSourceRef);
    }

    #[link(name = "SystemConfiguration", kind = "framework")]
    unsafe extern "C" {
        fn SCDynamicStoreCopyProxies(store: CFTypeRef) -> CFDictionaryRef;
    }

    #[link(name = "CFNetwork", kind = "framework")]
    unsafe extern "C" {
        static kCFProxyTypeKey: CFStringRef;
        static kCFProxyHostNameKey: CFStringRef;
        static kCFProxyPortNumberKey: CFStringRef;
        static kCFProxyUsernameKey: CFStringRef;
        static kCFProxyPasswordKey: CFStringRef;
        static kCFProxyAutoConfigurationURLKey: CFStringRef;
        static kCFProxyAutoConfigurationJavaScriptKey: CFStringRef;
        static kCFProxyTypeNone: CFStringRef;
        static kCFProxyTypeHTTP: CFStringRef;
        static kCFProxyTypeHTTPS: CFStringRef;
        static kCFProxyTypeSOCKS: CFStringRef;
        static kCFProxyTypeAutoConfigurationURL: CFStringRef;
        static kCFProxyTypeAutoConfigurationJavaScript: CFStringRef;

        fn CFNetworkCopyProxiesForURL(
            url: CFURLRef,
            proxy_settings: CFDictionaryRef,
        ) -> CFArrayRef;
        fn CFNetworkExecuteProxyAutoConfigurationURL(
            proxy_auto_config_url: CFURLRef,
            target_url: CFURLRef,
            callback: CFProxyAutoConfigurationResultCallback,
            client_context: *mut CFStreamClientContext,
        ) -> CFRunLoopSourceRef;
        fn CFNetworkExecuteProxyAutoConfigurationScript(
            proxy_auto_config_script: CFStringRef,
            target_url: CFURLRef,
            callback: CFProxyAutoConfigurationResultCallback,
            client_context: *mut CFStreamClientContext,
        ) -> CFRunLoopSourceRef;
    }

    struct OwnedCf(CFTypeRef);

    impl OwnedCf {
        fn new(ptr: CFTypeRef) -> Option<Self> {
            if ptr.is_null() { None } else { Some(Self(ptr)) }
        }
    }

    impl Drop for OwnedCf {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) };
            }
        }
    }

    fn create_cf_string(s: &str) -> Option<OwnedCf> {
        let bytes = s.as_bytes();
        let ptr = unsafe {
            CFStringCreateWithBytes(
                kCFAllocatorDefault,
                bytes.as_ptr(),
                bytes.len() as CFIndex,
                K_CF_STRING_ENCODING_UTF8,
                0,
            )
        };
        OwnedCf::new(ptr)
    }

    fn create_cf_url(url_str: &str) -> Option<OwnedCf> {
        let s = create_cf_string(url_str)?;
        let ptr = unsafe { CFURLCreateWithString(kCFAllocatorDefault, s.0, ptr::null()) };
        OwnedCf::new(ptr)
    }

    unsafe fn cf_string_to_rust(cf_str: CFStringRef) -> Option<String> {
        if cf_str.is_null() {
            return None;
        }
        unsafe {
            if CFGetTypeID(cf_str) != CFStringGetTypeID() {
                return None;
            }
            let len = CFStringGetLength(cf_str);
            if len <= 0 {
                return Some(String::new());
            }
            let max_size = CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) + 1;
            if max_size <= 0 || max_size > 1024 * 1024 {
                return None;
            }
            let mut buf = vec![0u8; max_size as usize];
            let ok = CFStringGetCString(
                cf_str,
                buf.as_mut_ptr().cast::<c_char>(),
                max_size,
                K_CF_STRING_ENCODING_UTF8,
            );
            if ok == 0 {
                return None;
            }
            let cstr = CStr::from_ptr(buf.as_ptr().cast::<c_char>());
            Some(cstr.to_string_lossy().into_owned())
        }
    }

    unsafe fn dict_string(dict: CFDictionaryRef, key: CFStringRef) -> Option<String> {
        unsafe {
            let val = CFDictionaryGetValue(dict, key);
            cf_string_to_rust(val)
        }
    }

    unsafe fn dict_url_or_string(dict: CFDictionaryRef, key: CFStringRef) -> Option<String> {
        unsafe {
            let val = CFDictionaryGetValue(dict, key);
            if val.is_null() {
                return None;
            }
            let tid = CFGetTypeID(val);
            if tid == CFURLGetTypeID() {
                cf_string_to_rust(CFURLGetString(val))
            } else if tid == CFStringGetTypeID() {
                cf_string_to_rust(val)
            } else {
                None
            }
        }
    }

    unsafe fn dict_port(dict: CFDictionaryRef, key: CFStringRef) -> Option<u16> {
        unsafe {
            let val = CFDictionaryGetValue(dict, key);
            if val.is_null() || CFGetTypeID(val) != CFNumberGetTypeID() {
                return None;
            }
            let mut num: i32 = 0;
            if CFNumberGetValue(
                val,
                K_CF_NUMBER_SINT32_TYPE,
                (&mut num as *mut i32).cast::<c_void>(),
            ) != 0
                && num > 0
                && num <= u16::MAX as i32
            {
                Some(num as u16)
            } else {
                None
            }
        }
    }

    unsafe fn extract_concrete_proxy(dict: CFDictionaryRef, scheme: &str) -> Option<String> {
        unsafe {
            let host = dict_string(dict, kCFProxyHostNameKey)?;
            let port = dict_port(dict, kCFProxyPortNumberKey);
            let mut base = format_os_proxy_endpoint(scheme, &host, port)?;
            if let Some(user) = dict_string(dict, kCFProxyUsernameKey).filter(|u| !u.is_empty()) {
                let pass = dict_string(dict, kCFProxyPasswordKey).unwrap_or_default();
                if let Ok(mut parsed) = reqwest::Url::parse(&base) {
                    let _ = parsed.set_username(&user);
                    if !pass.is_empty() {
                        let _ = parsed.set_password(Some(&pass));
                    }
                    base = parsed.to_string().trim_end_matches('/').to_string();
                }
            }
            Some(base)
        }
    }

    unsafe fn collect_candidates_from_array(
        proxies: CFArrayRef,
        target_url_str: &str,
        allow_pac: bool,
        out: &mut Vec<ProxyRouteCandidate>,
    ) {
        if proxies.is_null() {
            return;
        }
        unsafe {
            let count = CFArrayGetCount(proxies);
            for idx in 0..count {
                let entry = CFArrayGetValueAtIndex(proxies, idx);
                if entry.is_null() || CFGetTypeID(entry) != CFDictionaryGetTypeID() {
                    continue;
                }
                let ptype = CFDictionaryGetValue(entry, kCFProxyTypeKey);
                if ptype.is_null() {
                    continue;
                }
                if CFEqual(ptype, kCFProxyTypeNone) != 0 {
                    if !out.contains(&ProxyRouteCandidate::Direct) {
                        out.push(ProxyRouteCandidate::Direct);
                    }
                } else if CFEqual(ptype, kCFProxyTypeHTTP) != 0
                    || CFEqual(ptype, kCFProxyTypeHTTPS) != 0
                {
                    if let Some(url) = extract_concrete_proxy(entry, "http") {
                        let c = ProxyRouteCandidate::Proxy(url);
                        if !out.contains(&c) {
                            out.push(c);
                        }
                    }
                } else if CFEqual(ptype, kCFProxyTypeSOCKS) != 0 {
                    if let Some(url) = extract_concrete_proxy(entry, "socks5h") {
                        let c = ProxyRouteCandidate::Proxy(url);
                        if !out.contains(&c) {
                            out.push(c);
                        }
                    }
                } else if allow_pac && CFEqual(ptype, kCFProxyTypeAutoConfigurationURL) != 0 {
                    if let Some(pac_url) =
                        dict_url_or_string(entry, kCFProxyAutoConfigurationURLKey)
                    {
                        for c in execute_pac_in_isolated_thread(
                            PacInput::Url(pac_url),
                            target_url_str.to_string(),
                        ) {
                            if !out.contains(&c) {
                                out.push(c);
                            }
                        }
                    }
                } else if allow_pac
                    && CFEqual(ptype, kCFProxyTypeAutoConfigurationJavaScript) != 0
                {
                    if let Some(script) =
                        dict_string(entry, kCFProxyAutoConfigurationJavaScriptKey)
                    {
                        for c in execute_pac_in_isolated_thread(
                            PacInput::Script(script),
                            target_url_str.to_string(),
                        ) {
                            if !out.contains(&c) {
                                out.push(c);
                            }
                        }
                    }
                }
            }
        }
    }

    enum PacInput {
        Url(String),
        Script(String),
    }

    struct PacRunLoopState {
        done: bool,
        target_url: String,
        candidates: Vec<ProxyRouteCandidate>,
    }

    unsafe extern "C" fn pac_result_callback(
        client: *mut c_void,
        proxies: CFArrayRef,
        error: CFErrorRef,
    ) {
        if client.is_null() {
            return;
        }
        unsafe {
            let state = &mut *client.cast::<PacRunLoopState>();
            if error.is_null() && !proxies.is_null() {
                collect_candidates_from_array(
                    proxies,
                    &state.target_url,
                    false,
                    &mut state.candidates,
                );
            }
            state.done = true;
            CFRunLoopStop(CFRunLoopGetCurrent());
        }
    }

    fn execute_pac_in_isolated_thread(
        input: PacInput,
        target_url: String,
    ) -> Vec<ProxyRouteCandidate> {
        // Execute CFNetwork PAC evaluation on a dedicated short-lived OS thread with its own
        // CFRunLoop so it can NEVER interfere with GPUI/AppKit's main runloop.
        std::thread::spawn(move || {
            let Some(cf_target) = create_cf_url(&target_url) else {
                return Vec::new();
            };
            let mut state = PacRunLoopState {
                done: false,
                target_url: target_url.clone(),
                candidates: Vec::new(),
            };
            let mut ctx = CFStreamClientContext {
                version: 0,
                info: (&mut state as *mut PacRunLoopState).cast::<c_void>(),
                retain: None,
                release: None,
                copy_description: None,
            };

            let source = match input {
                PacInput::Url(ref pac_url) => {
                    let Some(cf_pac_url) = create_cf_url(pac_url) else {
                        return Vec::new();
                    };
                    OwnedCf::new(unsafe {
                        CFNetworkExecuteProxyAutoConfigurationURL(
                            cf_pac_url.0,
                            cf_target.0,
                            pac_result_callback,
                            &mut ctx,
                        )
                    })
                }
                PacInput::Script(ref script) => {
                    let Some(cf_script) = create_cf_string(script) else {
                        return Vec::new();
                    };
                    OwnedCf::new(unsafe {
                        CFNetworkExecuteProxyAutoConfigurationScript(
                            cf_script.0,
                            cf_target.0,
                            pac_result_callback,
                            &mut ctx,
                        )
                    })
                }
            };
            let Some(source) = source else {
                return Vec::new();
            };

            unsafe {
                let run_loop = CFRunLoopGetCurrent();
                let mode = kCFRunLoopDefaultMode;
                CFRunLoopAddSource(run_loop, source.0, mode);
                let started = Instant::now();
                while !state.done && started.elapsed() < PAC_TIMEOUT {
                    CFRunLoopRunInMode(mode, 0.05, 1);
                }
                CFRunLoopSourceInvalidate(source.0);
                CFRunLoopRemoveSource(run_loop, source.0, mode);
            }
            state.candidates
        })
        .join()
        .unwrap_or_default()
    }

    /// Resolves ordered per-URL proxy candidates using native macOS SystemConfiguration +
    /// CFNetwork (honoring global proxies, per-interface Scoped VPN proxies, `ExceptionsList`,
    /// SOCKS5, and PAC URL / JavaScript auto-configuration).
    pub(super) fn resolve_candidates_for_url(
        target_url: &str,
    ) -> Option<Vec<ProxyRouteCandidate>> {
        let cf_target = create_cf_url(target_url)?;
        let settings = OwnedCf::new(unsafe { SCDynamicStoreCopyProxies(ptr::null()) })?;
        let proxies =
            OwnedCf::new(unsafe { CFNetworkCopyProxiesForURL(cf_target.0, settings.0) })?;
        let mut out = Vec::new();
        unsafe {
            collect_candidates_from_array(proxies.0, target_url, true, &mut out);
        }
        Some(out)
    }
}

#[cfg(target_os = "macos")]
fn query_os_system_proxy_uncached() -> SystemProxyConfig {
    let output = std::process::Command::new("/usr/sbin/scutil")
        .arg("--proxy")
        .output()
        .or_else(|_| std::process::Command::new("scutil").arg("--proxy").output());
    match output {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout);
            parse_macos_scutil_proxy_output(&text)
        }
        _ => SystemProxyConfig::default(),
    }
}

#[cfg(target_os = "windows")]
fn query_os_system_proxy_uncached() -> SystemProxyConfig {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = std::process::Command::new("reg")
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    match output {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout);
            parse_windows_reg_query_output(&text)
        }
        _ => SystemProxyConfig::default(),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn query_os_system_proxy_uncached() -> SystemProxyConfig {
    SystemProxyConfig::default()
}

fn read_os_system_proxy_cached() -> SystemProxyConfig {
    if std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
        return SystemProxyConfig::default();
    }
    if let Ok(guard) = OS_PROXY_CACHE.lock() {
        if let Some((fetched_at, ref cfg)) = *guard {
            if fetched_at.elapsed() < SYSTEM_PROXY_CACHE_TTL {
                return cfg.clone();
            }
        }
    }
    let fresh = query_os_system_proxy_uncached();
    if let Ok(mut guard) = OS_PROXY_CACHE.lock() {
        *guard = Some((Instant::now(), fresh.clone()));
    }
    fresh
}

#[cfg(target_os = "macos")]
fn read_os_origin_routes_cached(target: &reqwest::Url) -> Option<Vec<ProxyRouteCandidate>> {
    if std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
        return None;
    }
    let key = origin_cache_key(target)?;
    if let Ok(guard) = OS_ORIGIN_ROUTES_CACHE.lock() {
        if let Some((fetched_at, cands)) = guard.get(&key) {
            if fetched_at.elapsed() < SYSTEM_PROXY_CACHE_TTL {
                return Some(cands.clone());
            }
        }
    }
    let probe_url = format!(
        "{}://{}/",
        target.scheme(),
        target.host_str()?,
    );
    let fresh = macos_cfnetwork::resolve_candidates_for_url(&probe_url)?;
    if let Ok(mut guard) = OS_ORIGIN_ROUTES_CACHE.lock() {
        if guard.len() > 128 {
            guard.clear();
        }
        guard.insert(key, (Instant::now(), fresh.clone()));
    }
    Some(fresh)
}

#[cfg(not(target_os = "macos"))]
fn read_os_origin_routes_cached(_target: &reqwest::Url) -> Option<Vec<ProxyRouteCandidate>> {
    None
}

fn merge_proxy_configs(base: SystemProxyConfig, overlay: SystemProxyConfig) -> SystemProxyConfig {
    let mut no_proxy = base.no_proxy;
    for entry in overlay.no_proxy {
        if !no_proxy.iter().any(|e| e.eq_ignore_ascii_case(&entry)) {
            no_proxy.push(entry);
        }
    }
    SystemProxyConfig {
        http_proxy: overlay.http_proxy.or(base.http_proxy),
        https_proxy: overlay.https_proxy.or(base.https_proxy),
        all_proxy: overlay.all_proxy.or(base.all_proxy),
        pac_url: overlay.pac_url.or(base.pac_url),
        no_proxy,
        exclude_simple_hostnames: base.exclude_simple_hostnames || overlay.exclude_simple_hostnames,
    }
}

/// Returns the currently active merged proxy configuration:
/// `OS system proxy` < `in-app proxy override` < `process env vars`.
pub fn current_effective_proxy_config() -> SystemProxyConfig {
    let mut cfg = read_os_system_proxy_cached();
    if let Ok(guard) = APP_PROXY_OVERRIDE.lock() {
        if let Some(ref app_override) = *guard {
            cfg = merge_proxy_configs(cfg, app_override.clone());
        }
    }
    let env_cfg = parse_proxy_config_from_env();
    merge_proxy_configs(cfg, env_cfg)
}

/// Returns a compact fingerprint of the active proxy configuration (OS + app override + process
/// env + login-shell env) so long-lived HTTP clients can automatically flush stale connection
/// pools whenever the user switches Clash/V2Ray/Surge/VPN settings at runtime.
pub fn current_proxy_fingerprint() -> String {
    let eff = current_effective_proxy_config();
    let shell = read_shell_env_proxy_config();
    format!("{}||shell:{}", eff.fingerprint(), shell.fingerprint())
}

fn is_loopback_host(host: &str) -> bool {
    let h = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if h == "localhost" || h.ends_with(".localhost") || h == "0.0.0.0" {
        return true;
    }
    h.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn parse_ipv4_cidr_rule(rule: &str) -> Option<(u32, u32)> {
    // Supports standard CIDR (`10.0.0.0/8`, `192.168.0.0/16`), macOS shorthand CIDR
    // (`169.254/16`, `10/8`, `192.168.1/24`), and Windows IPv4 wildcards (`127.*`, `192.168.*`).
    if let Some((ip_part, prefix_str)) = rule.split_once('/') {
        let prefix: u32 = prefix_str.parse().ok()?;
        if prefix > 32 {
            return None;
        }
        let octets_str: Vec<&str> = ip_part.split('.').collect();
        if octets_str.is_empty() || octets_str.len() > 4 {
            return None;
        }
        let mut octets = [0u8; 4];
        for (idx, seg) in octets_str.iter().enumerate() {
            octets[idx] = seg.parse::<u8>().ok()?;
        }
        let net = u32::from(Ipv4Addr::from(octets));
        let mask = if prefix == 0 {
            0u32
        } else {
            !0u32 << (32 - prefix)
        };
        return Some((net & mask, mask));
    }

    if rule.contains('*') {
        let parts: Vec<&str> = rule.split('.').collect();
        let first_wild = parts.iter().position(|p| *p == "*")?;
        if first_wild == 0 || first_wild > 3 || parts[first_wild..].iter().any(|p| *p != "*") {
            return None;
        }
        let mut octets = [0u8; 4];
        for (idx, seg) in parts[..first_wild].iter().enumerate() {
            octets[idx] = seg.parse::<u8>().ok()?;
        }
        let prefix = (first_wild as u32) * 8;
        let net = u32::from(Ipv4Addr::from(octets));
        let mask = !0u32 << (32 - prefix);
        return Some((net & mask, mask));
    }

    None
}

fn parse_ipv6_cidr_rule(rule: &str) -> Option<(u128, u128)> {
    let (ip_part, prefix_str) = rule.split_once('/')?;
    let prefix: u32 = prefix_str.parse().ok()?;
    if prefix > 128 {
        return None;
    }
    let ip: Ipv6Addr = ip_part
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse()
        .ok()?;
    let net = u128::from(ip);
    let mask = if prefix == 0 {
        0u128
    } else {
        !0u128 << (128 - prefix)
    };
    Some((net & mask, mask))
}

/// Checks whether `host` should bypass proxying given `no_proxy` rules, `exclude_simple_hostnames`,
/// and `bypass_loopback`.
pub fn host_matches_no_proxy(
    host: &str,
    no_proxy: &[String],
    exclude_simple_hostnames: bool,
    bypass_loopback: bool,
) -> bool {
    let clean_host = host.trim().trim_start_matches('[').trim_end_matches(']');
    if clean_host.is_empty() {
        return true;
    }
    if bypass_loopback && is_loopback_host(clean_host) {
        return true;
    }
    let host_ip = clean_host.parse::<IpAddr>().ok();
    if exclude_simple_hostnames && host_ip.is_none() && !clean_host.contains('.') {
        return true;
    }

    for raw_rule in no_proxy {
        let rule = raw_rule.trim();
        if rule.is_empty() {
            continue;
        }
        if rule == "*" {
            return true;
        }
        if let Some(ip) = host_ip {
            match ip {
                IpAddr::V4(v4) => {
                    if let Some((net, mask)) = parse_ipv4_cidr_rule(rule) {
                        if (u32::from(v4) & mask) == net {
                            return true;
                        }
                        continue;
                    }
                    if let Ok(IpAddr::V4(rule_v4)) = rule.parse::<IpAddr>() {
                        if v4 == rule_v4 {
                            return true;
                        }
                    }
                }
                IpAddr::V6(v6) => {
                    if let Some((net, mask)) = parse_ipv6_cidr_rule(rule) {
                        if (u128::from(v6) & mask) == net {
                            return true;
                        }
                        continue;
                    }
                    let bare = rule.trim_start_matches('[').trim_end_matches(']');
                    if let Ok(IpAddr::V6(rule_v6)) = bare.parse::<IpAddr>() {
                        if v6 == rule_v6 {
                            return true;
                        }
                    }
                }
            }
            continue;
        }

        // Domain suffix rule (supports `*.example.com`, `.example.com`, `example.com`)
        let suffix = rule
            .strip_prefix("*.")
            .or_else(|| rule.strip_prefix('.'))
            .unwrap_or(rule);
        if suffix.is_empty() {
            continue;
        }
        if clean_host.eq_ignore_ascii_case(suffix) {
            return true;
        }
        if clean_host.len() > suffix.len() {
            let split_idx = clean_host.len() - suffix.len();
            if clean_host.as_bytes().get(split_idx - 1) == Some(&b'.')
                && clean_host[split_idx..].eq_ignore_ascii_case(suffix)
            {
                return true;
            }
        }
    }

    false
}

/// Resolves the primary proxy URL (if any) that should be used for `target` under `cfg`.
pub fn resolve_proxy_url_for_target(
    cfg: &SystemProxyConfig,
    target: &reqwest::Url,
    bypass_loopback: bool,
) -> Option<String> {
    if cfg.is_empty() {
        return None;
    }
    let host = target.host_str()?;
    if host_matches_no_proxy(
        host,
        &cfg.no_proxy,
        cfg.exclude_simple_hostnames,
        bypass_loopback,
    ) {
        return None;
    }
    match target.scheme() {
        "https" => cfg.https_proxy.clone().or_else(|| cfg.all_proxy.clone()),
        "http" => cfg.http_proxy.clone().or_else(|| cfg.all_proxy.clone()),
        _ => None,
    }
}

fn collect_config_proxy_candidates(
    cfg: &SystemProxyConfig,
    target: &reqwest::Url,
    bypass_loopback: bool,
) -> Vec<String> {
    let mut out = Vec::new();
    let Some(host) = target.host_str() else {
        return out;
    };
    if host_matches_no_proxy(
        host,
        &cfg.no_proxy,
        cfg.exclude_simple_hostnames,
        bypass_loopback,
    ) {
        return out;
    }
    let ordered: [Option<&String>; 3] = match target.scheme() {
        "https" => [
            cfg.https_proxy.as_ref(),
            cfg.all_proxy.as_ref(),
            cfg.http_proxy.as_ref(),
        ],
        "http" => [
            cfg.http_proxy.as_ref(),
            cfg.all_proxy.as_ref(),
            cfg.https_proxy.as_ref(),
        ],
        _ => [None, None, None],
    };
    for opt in ordered.into_iter().flatten() {
        if !out.iter().any(|existing| existing == opt) {
            out.push(opt.clone());
        }
    }
    out
}

/// Builds the ordered, deduplicated list of outbound transport route candidates for `target`:
/// 1. Loopback hosts & `GPUI_OFFLINE_TEST` -> `[Direct]` only.
/// 2. Recently verified sticky working route (if still valid under current proxy fingerprint).
/// 3. Process env vars (`HTTPS_PROXY` / `HTTP_PROXY` / `ALL_PROXY`).
/// 4. Explicit in-app Fabushi proxy override.
/// 5. Live OS per-URL proxy resolution (macOS `CFNetwork` + PAC + Scoped proxies, plus `scutil` /
///    Windows Registry HTTP/HTTPS/SOCKS5h + loopback PAC fallback).
/// 6. Login-shell proxy env vars (`~/.zshrc` `HTTPS_PROXY`/`ALL_PROXY`): active listening loopback
///    proxies are promoted cleanly when OS proxy is empty, while stale/closed loopback ports are
///    skipped in <1ms so TUN/Direct stays fast.
/// 7. `Direct` as the final resilient fallback (heals stale OS proxy when TUN/direct works).
pub fn resolve_proxy_route_candidates(target: &reqwest::Url) -> Vec<ProxyRouteCandidate> {
    let Some(host) = target.host_str() else {
        return vec![ProxyRouteCandidate::Direct];
    };
    if is_loopback_host(host) || std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
        return vec![ProxyRouteCandidate::Direct];
    }

    let mut out: Vec<ProxyRouteCandidate> = Vec::new();
    let push_unique = |list: &mut Vec<ProxyRouteCandidate>, cand: ProxyRouteCandidate| {
        if !list.contains(&cand) {
            list.push(cand);
        }
    };

    let current_fp = current_proxy_fingerprint();
    if let Some(sticky) = read_sticky_working_route(target, &current_fp) {
        push_unique(&mut out, sticky);
    }

    // 1. Explicit process environment variables
    let env_cfg = parse_proxy_config_from_env();
    for proxy_url in collect_config_proxy_candidates(&env_cfg, target, true) {
        push_unique(&mut out, ProxyRouteCandidate::Proxy(proxy_url));
    }

    // 2. Explicit in-app proxy override
    if let Ok(guard) = APP_PROXY_OVERRIDE.lock() {
        if let Some(ref app_cfg) = *guard {
            for proxy_url in collect_config_proxy_candidates(app_cfg, target, true) {
                push_unique(&mut out, ProxyRouteCandidate::Proxy(proxy_url));
            }
        }
    }

    // 3. Live OS per-URL resolution (macOS CFNetwork + PAC + Scoped VPN proxies)
    let mut os_explicit_direct = false;
    if let Some(os_routes) = read_os_origin_routes_cached(target) {
        for cand in os_routes {
            match cand {
                ProxyRouteCandidate::Proxy(u) => push_unique(&mut out, ProxyRouteCandidate::Proxy(u)),
                ProxyRouteCandidate::Direct => {
                    os_explicit_direct = true;
                }
            }
        }
    }

    // 4. OS static config (`scutil --proxy` / Windows Registry) + loopback PAC fallback
    let os_cfg = read_os_system_proxy_cached();
    for proxy_url in collect_config_proxy_candidates(&os_cfg, target, true) {
        push_unique(&mut out, ProxyRouteCandidate::Proxy(proxy_url));
    }
    if let Some(ref pac_url) = os_cfg.pac_url {
        let already_has_proxy = out
            .iter()
            .any(|c| matches!(c, ProxyRouteCandidate::Proxy(_)));
        if !already_has_proxy && !os_explicit_direct {
            for cand in fetch_loopback_pac_candidates_cached(pac_url) {
                if matches!(cand, ProxyRouteCandidate::Proxy(_)) {
                    push_unique(&mut out, cand);
                }
            }
        }
    }

    // 5. Login-shell proxy env vars (e.g. `~/.zshrc` on macOS GUI launch)
    let shell_cfg = read_shell_env_proxy_config();
    if !shell_cfg.is_empty() {
        let shell_proxies = collect_config_proxy_candidates(&shell_cfg, target, true);
        let has_higher_proxy = out
            .iter()
            .any(|c| matches!(c, ProxyRouteCandidate::Proxy(_)));
        for proxy_url in shell_proxies {
            let is_local = reqwest::Url::parse(&proxy_url)
                .ok()
                .and_then(|u| u.host_str().map(is_loopback_host))
                .unwrap_or(false);
            if is_local {
                // Only include a loopback shell proxy if its port is actually listening right now;
                // stale `~/.zshrc` exports with closed ports are skipped in <1ms!
                if is_loopback_proxy_listening(&proxy_url) {
                    push_unique(&mut out, ProxyRouteCandidate::Proxy(proxy_url));
                }
            } else if !has_higher_proxy {
                push_unique(&mut out, ProxyRouteCandidate::Proxy(proxy_url));
            }
        }
    }

    // 6. Direct connection is always available as final fallback (heals stale/dead OS proxies when
    // TUN mode or direct internet is working).
    push_unique(&mut out, ProxyRouteCandidate::Direct);
    out
}

fn resolve_dynamic_proxy_for_url(target: &reqwest::Url) -> Option<String> {
    let candidates = resolve_proxy_route_candidates(target);
    match candidates.into_iter().next() {
        Some(ProxyRouteCandidate::Proxy(url)) => Some(url),
        _ => None,
    }
}

/// Address-family ordering policy for DNS resolution on dual-stack hosts.
///
/// Many desktop users run IPv4-only TUN proxies/VPNs (e.g. v2rayN/sing-box, Clash, Surge,
/// corporate VPNs) on dual-stack ISPs without enabling OS HTTP/SOCKS system proxies. When
/// OS DNS returns IPv6 (AAAA) ahead of IPv4 (A), TCP connects directly over the physical
/// interface's IPv6 address (bypassing the IPv4 TUN) and then resets during TLS handshake,
/// preventing Happy Eyeballs from falling back to IPv4. Preferring IPv4 while keeping all
/// IPv6 addresses as fallback solves IPv4-only TUN escape without breaking IPv6-only hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpPreference {
    /// Order IPv4 addresses ahead of IPv6 addresses while keeping all IPv6 addresses as fallback.
    Ipv4First,
    /// Order IPv6 addresses ahead of IPv4 addresses while keeping all IPv4 addresses as fallback.
    Ipv6First,
    /// Keep the exact address order returned by the OS resolver.
    System,
}

impl IpPreference {
    /// Parses `FABUSHI_IP_PREFERENCE` values (`ipv4`, `ipv6`, `system`), defaulting to `Ipv4First`.
    pub fn parse_env_value(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ipv6" | "v6" | "ipv6_first" | "ipv6-first" => Self::Ipv6First,
            "system" | "default" | "os" | "auto" => Self::System,
            _ => Self::Ipv4First,
        }
    }
}

/// Returns the default IP address-family preference (reads `FABUSHI_IP_PREFERENCE`, defaulting
/// to [`IpPreference::Ipv4First`]).
pub fn default_ip_preference() -> IpPreference {
    std::env::var("FABUSHI_IP_PREFERENCE")
        .ok()
        .map(|v| IpPreference::parse_env_value(&v))
        .unwrap_or(IpPreference::Ipv4First)
}

/// Stably reorders resolved socket addresses according to `pref` without dropping any address.
pub fn order_socket_addrs(mut addrs: Vec<SocketAddr>, pref: IpPreference) -> Vec<SocketAddr> {
    match pref {
        IpPreference::Ipv4First => {
            addrs.sort_by_key(|addr| addr.is_ipv6());
        }
        IpPreference::Ipv6First => {
            addrs.sort_by_key(|addr| addr.is_ipv4());
        }
        IpPreference::System => {}
    }
    addrs
}

/// Dual-stack aware `reqwest` DNS resolver that orders addresses according to [`IpPreference`]
/// while keeping every resolved address available for Happy Eyeballs fallback.
#[derive(Debug, Clone, Copy)]
pub struct PreferredIpDnsResolver {
    preference: IpPreference,
}

impl PreferredIpDnsResolver {
    pub const fn new(preference: IpPreference) -> Self {
        Self { preference }
    }
}

impl reqwest::dns::Resolve for PreferredIpDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        let pref = self.preference;
        Box::pin(async move {
            let resolved: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0u16))
                .await
                .map_err(|err| -> Box<dyn std::error::Error + Send + Sync> { Box::new(err) })?
                .collect();
            let ordered = order_socket_addrs(resolved, pref);
            let addrs: reqwest::dns::Addrs = Box::new(ordered.into_iter());
            Ok(addrs)
        })
    }
}

/// Returns a shared [`PreferredIpDnsResolver`] for the given [`IpPreference`].
pub fn preferred_dns_resolver(pref: IpPreference) -> Arc<PreferredIpDnsResolver> {
    Arc::new(PreferredIpDnsResolver::new(pref))
}

/// Returns a shared IPv4-first [`PreferredIpDnsResolver`] (keeps all IPv6 addresses as fallback).
pub fn ipv4_preferred_dns_resolver() -> Arc<PreferredIpDnsResolver> {
    preferred_dns_resolver(IpPreference::Ipv4First)
}

/// Redacts sensitive query parameter values (`key`, `api_key`, `token`, `access_token`, `secret`,
/// `password`) inside URL strings embedded in error messages.
pub fn redact_url_query_secrets(text: &str) -> String {
    if !text.contains('?') || !text.contains('=') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(q_idx) = rest.find('?') {
        out.push_str(&rest[..=q_idx]);
        let after_q = &rest[q_idx + 1..];
        let end_idx = after_q
            .find(|c: char| c.is_whitespace() || matches!(c, ')' | ']' | '"' | '\'' | '>'))
            .unwrap_or(after_q.len());
        let query = &after_q[..end_idx];
        let mut first = true;
        for pair in query.split('&') {
            if !first {
                out.push('&');
            }
            first = false;
            if let Some((k, v)) = pair.split_once('=') {
                let kl = k.to_ascii_lowercase();
                let is_sensitive = matches!(
                    kl.as_str(),
                    "key"
                        | "api_key"
                        | "apikey"
                        | "token"
                        | "access_token"
                        | "refresh_token"
                        | "secret"
                        | "client_secret"
                        | "password"
                        | "auth"
                ) || kl.ends_with("_key")
                    || kl.ends_with("_token")
                    || kl.ends_with("_secret");
                out.push_str(k);
                out.push('=');
                if is_sensitive && !v.is_empty() {
                    out.push_str("[REDACTED]");
                } else {
                    out.push_str(v);
                }
            } else {
                out.push_str(pair);
            }
        }
        rest = &after_q[end_idx..];
    }
    out.push_str(rest);
    out
}

/// Loads any custom root CA certificates configured via standard environment variables
/// (`CODEX_CA_CERTIFICATE`, `SSL_CERT_FILE`, `REQUESTS_CA_BUNDLE`, `NODE_EXTRA_CA_CERTS`).
/// Best-effort and non-fatal so an unreadable or missing path never breaks client construction.
fn load_custom_ca_certificates_from_env() -> Vec<reqwest::Certificate> {
    let mut certs = Vec::new();
    let mut seen_paths = Vec::<String>::new();
    for var in [
        "CODEX_CA_CERTIFICATE",
        "SSL_CERT_FILE",
        "REQUESTS_CA_BUNDLE",
        "NODE_EXTRA_CA_CERTS",
    ] {
        let Ok(raw_path) = std::env::var(var) else {
            continue;
        };
        let path = raw_path.trim().to_string();
        if path.is_empty() || seen_paths.contains(&path) {
            continue;
        }
        seen_paths.push(path.clone());
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if let Ok(bundle) = reqwest::Certificate::from_pem_bundle(&bytes) {
            certs.extend(bundle);
        } else if let Ok(single) = reqwest::Certificate::from_pem(&bytes) {
            certs.push(single);
        }
    }
    certs
}

fn apply_common_transport_tuning(mut builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    builder = builder
        .pool_idle_timeout(Duration::from_secs(30))
        .tcp_keepalive(Duration::from_secs(15))
        .tcp_nodelay(true)
        .http2_keep_alive_interval(Duration::from_secs(20))
        .http2_keep_alive_timeout(Duration::from_secs(10))
        .http2_keep_alive_while_idle(true);
    for cert in load_custom_ca_certificates_from_env() {
        builder = builder.add_root_certificate(cert);
    }
    builder
}

fn build_client_with_native_roots_fallback(
    make_builder: impl Fn(bool) -> reqwest::ClientBuilder,
) -> reqwest::Client {
    make_builder(true)
        .build()
        .or_else(|_| make_builder(false).build())
        .unwrap_or_else(|_| reqwest::Client::new())
}

/// Returns a [`reqwest::ClientBuilder`] pre-configured with our dynamic, loopback-safe,
/// cross-platform (macOS CFNetwork + PAC + HTTP/HTTPS/SOCKS5h + `ExceptionsList`, Windows
/// Registry + PAC, login-shell fallback, Linux env vars) proxy resolver, TCP/HTTP2 keepalives,
/// custom CA support, and the requested IP address-family preference.
pub fn build_proxy_aware_http_client_builder_with_ip_preference(
    pref: IpPreference,
) -> reqwest::ClientBuilder {
    let builder = apply_common_transport_tuning(
        reqwest::Client::builder()
            .no_proxy()
            .proxy(reqwest::Proxy::custom(resolve_dynamic_proxy_for_url)),
    );
    match pref {
        IpPreference::System => builder,
        IpPreference::Ipv4First | IpPreference::Ipv6First => {
            builder.dns_resolver(preferred_dns_resolver(pref))
        }
    }
}

/// Returns a [`reqwest::ClientBuilder`] pre-configured with our dynamic, loopback-safe,
/// cross-platform proxy resolver and IPv4-first dual-stack DNS ordering (with IPv6 Happy Eyeballs
/// fallback).
pub fn build_proxy_aware_http_client_builder() -> reqwest::ClientBuilder {
    build_proxy_aware_http_client_builder_with_ip_preference(default_ip_preference())
}

/// Builds a proxy-aware [`reqwest::Client`] with an explicit IP preference and optional timeouts,
/// automatically falling back to bundled WebPKI roots if OS native root store loading ever fails.
pub fn build_proxy_aware_http_client_with_ip_preference(
    pref: IpPreference,
    connect_timeout: Option<Duration>,
    timeout: Option<Duration>,
) -> reqwest::Client {
    build_client_with_native_roots_fallback(|use_native_certs| {
        let mut builder = build_proxy_aware_http_client_builder_with_ip_preference(pref)
            .tls_built_in_native_certs(use_native_certs);
        if let Some(ct) = connect_timeout {
            builder = builder.connect_timeout(ct);
        }
        if let Some(t) = timeout {
            builder = builder.timeout(t);
        }
        builder
    })
}

/// Builds a proxy-aware [`reqwest::Client`] with optional connect and overall request timeouts,
/// automatically falling back to bundled WebPKI roots if OS native root store loading ever fails.
pub fn build_proxy_aware_http_client(
    connect_timeout: Option<Duration>,
    timeout: Option<Duration>,
) -> reqwest::Client {
    build_proxy_aware_http_client_with_ip_preference(
        default_ip_preference(),
        connect_timeout,
        timeout,
    )
}

/// Builds an isolated, fresh [`reqwest::Client`] pinned to a specific [`ProxyRouteCandidate`]
/// and [`IpPreference`] (used for automatic transport-error recovery, HTTP/1.1 fallback,
/// dual-stack IPv4/IPv6 failover, and proxy-to-SOCKS/Direct failover).
pub fn build_http_client_for_route_with_ip_preference(
    route: &ProxyRouteCandidate,
    pref: IpPreference,
    connect_timeout: Option<Duration>,
    timeout: Option<Duration>,
    http1_only: bool,
    user_agent: Option<&str>,
) -> reqwest::Client {
    build_client_with_native_roots_fallback(|use_native_certs| {
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .tls_built_in_native_certs(use_native_certs);
        builder = apply_common_transport_tuning(builder);
        if let ProxyRouteCandidate::Proxy(ref proxy_url) = *route {
            if let Ok(proxy) = reqwest::Proxy::all(proxy_url) {
                builder = builder.proxy(proxy);
            }
        }
        if let Some(ct) = connect_timeout {
            builder = builder.connect_timeout(ct);
        }
        if let Some(t) = timeout {
            builder = builder.timeout(t);
        }
        if http1_only {
            builder = builder.http1_only();
        }
        match pref {
            IpPreference::System => {}
            IpPreference::Ipv4First | IpPreference::Ipv6First => {
                builder = builder.dns_resolver(preferred_dns_resolver(pref));
            }
        }
        if let Some(ua) = user_agent.map(str::trim).filter(|s| !s.is_empty()) {
            builder = builder.user_agent(ua);
        }
        builder
    })
}

/// Builds an isolated, fresh [`reqwest::Client`] pinned to a specific [`ProxyRouteCandidate`]
/// (used for automatic transport-error recovery, HTTP/1.1 fallback, IPv4-first DNS fallback,
/// and proxy-to-SOCKS/Direct failover).
pub fn build_http_client_for_route(
    route: &ProxyRouteCandidate,
    connect_timeout: Option<Duration>,
    timeout: Option<Duration>,
    http1_only: bool,
    prefer_ipv4: bool,
    user_agent: Option<&str>,
) -> reqwest::Client {
    let pref = if prefer_ipv4 {
        IpPreference::Ipv4First
    } else {
        default_ip_preference()
    };
    build_http_client_for_route_with_ip_preference(
        route,
        pref,
        connect_timeout,
        timeout,
        http1_only,
        user_agent,
    )
}

/// Formats a `reqwest::Error` together with its deduplicated underlying `Error::source()` chain
/// (e.g. `connection reset by peer (os error 54)`, DNS lookup failures, TLS errors) with
/// sensitive query parameters redacted so transport failures surface actionable root causes
/// instead of stopping at `error sending request for url`.
pub fn format_reqwest_error_chain(err: &reqwest::Error) -> String {
    let mut parts = vec![redact_url_query_secrets(&err.to_string())];
    let mut src = std::error::Error::source(err);
    while let Some(cause) = src {
        let msg = redact_url_query_secrets(&cause.to_string());
        let trimmed = msg.trim();
        if !trimmed.is_empty() && !parts.iter().any(|existing| existing.contains(trimmed)) {
            parts.push(trimmed.to_string());
        }
        src = cause.source();
    }
    if err.is_timeout()
        && !parts
            .iter()
            .any(|p| p.to_ascii_lowercase().contains("timed out"))
    {
        parts.push("operation timed out".to_string());
    }
    if err.is_connect()
        && !parts
            .iter()
            .any(|p| p.to_ascii_lowercase().contains("connect"))
    {
        parts.push("connection failed".to_string());
    }
    parts.join(": ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_macos_scutil_clash_http_https_socks_and_exceptions() {
        let sample = r#"
<dictionary> {
  ExceptionsList : <array> {
    0 : 127.0.0.1
    1 : localhost
    2 : *.local
    3 : 169.254/16
    4 : 192.168.0.0/16
  }
  ExcludeSimpleHostnames : 1
  FTPPassive : 1
  HTTPEnable : 1
  HTTPPort : 7890
  HTTPProxy : 127.0.0.1
  HTTPSEnable : 1
  HTTPSPort : 7890
  HTTPSProxy : 127.0.0.1
  SOCKSEnable : 1
  SOCKSPort : 7891
  SOCKSProxy : 127.0.0.1
}
"#;
        let cfg = parse_macos_scutil_proxy_output(sample);
        assert_eq!(cfg.http_proxy.as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(cfg.https_proxy.as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(cfg.all_proxy.as_deref(), Some("socks5h://127.0.0.1:7891"));
        assert_eq!(cfg.pac_url, None);
        assert!(cfg.exclude_simple_hostnames);
        assert_eq!(
            cfg.no_proxy,
            vec![
                "127.0.0.1",
                "localhost",
                "*.local",
                "169.254/16",
                "192.168.0.0/16"
            ]
        );

        // Google & OpenAI OAuth endpoints must route through proxy
        let google_url = reqwest::Url::parse("https://oauth2.googleapis.com/token").unwrap();
        assert_eq!(
            resolve_proxy_url_for_target(&cfg, &google_url, true).as_deref(),
            Some("http://127.0.0.1:7890")
        );
        let openai_url = reqwest::Url::parse("https://auth.openai.com/oauth/token").unwrap();
        assert_eq!(
            resolve_proxy_url_for_target(&cfg, &openai_url, true).as_deref(),
            Some("http://127.0.0.1:7890")
        );

        // Loopback, LAN, link-local, *.local, and simple hostnames must bypass proxy
        for direct in [
            "http://127.0.0.1:8080/api/v1/hermes/magpie/state",
            "http://localhost:11434/v1/models",
            "http://[::1]:1455/auth/callback",
            "http://192.168.1.42:8080/health",
            "http://169.254.169.254/latest/meta-data",
            "http://macbook.local:8080/ping",
            "http://intranet:8080/v1",
        ] {
            let u = reqwest::Url::parse(direct).unwrap();
            assert_eq!(
                resolve_proxy_url_for_target(&cfg, &u, true),
                None,
                "expected direct bypass for {direct}"
            );
        }
    }

    #[test]
    fn parse_macos_scutil_pac_mode_zero_port_and_scoped_dict() {
        let sample = r#"
<dictionary> {
  ExceptionsList : <array> {
    0 : *.local
    1 : 169.254/16
  }
  FTPPassive : 1
  HTTPEnable : 0
  HTTPSEnable : 1
  HTTPSProxy : 127.0.0.1
  HTTPSPort : 0
  ProxyAutoConfigEnable : 1
  ProxyAutoConfigURLString : http://127.0.0.1:1085/pac/proxy.js
  __SCOPED__ : <dictionary> {
    en0 : <dictionary> {
      HTTPEnable : 1
      HTTPProxy : 10.0.0.1
      HTTPPort : 9999
    }
  }
}
"#;
        let cfg = parse_macos_scutil_proxy_output(sample);
        assert_eq!(cfg.http_proxy, None, "nested __SCOPED__ must not overwrite global HTTPEnable");
        assert_eq!(cfg.https_proxy, None, "zero port HTTPSPort: 0 must not emit port-80 proxy");
        assert_eq!(
            cfg.pac_url.as_deref(),
            Some("http://127.0.0.1:1085/pac/proxy.js")
        );
        assert!(!cfg.is_empty());
    }

    #[test]
    fn parse_pac_result_and_v2rayu_script_directives() {
        let parsed = parse_pac_result_string("PROXY 127.0.0.1:1087; SOCKS5 127.0.0.1:1080; DIRECT");
        assert_eq!(
            parsed,
            vec![
                ProxyRouteCandidate::Proxy("http://127.0.0.1:1087".to_string()),
                ProxyRouteCandidate::Proxy("socks5h://127.0.0.1:1080".to_string()),
                ProxyRouteCandidate::Direct,
            ]
        );

        let v2rayu_pac = r#"
var proxy = "PROXY 127.0.0.1:1087; SOCKS5 127.0.0.1:1080; DIRECT;";
var direct = "DIRECT;";
function FindProxyForURL(url, host) { return proxy; }
"#;
        let extracted = extract_pac_candidates_from_script(v2rayu_pac);
        assert_eq!(
            extracted,
            vec![
                ProxyRouteCandidate::Proxy("http://127.0.0.1:1087".to_string()),
                ProxyRouteCandidate::Proxy("socks5h://127.0.0.1:1080".to_string()),
            ]
        );
    }

    #[test]
    fn socks5_urls_upgrade_to_socks5h_for_remote_dns() {
        let cfg = parse_proxy_config_from_lookup(|k| match k {
            "ALL_PROXY" => Some("socks5://127.0.0.1:1080".to_string()),
            _ => None,
        });
        assert_eq!(cfg.all_proxy.as_deref(), Some("socks5h://127.0.0.1:1080"));
        assert_eq!(
            redact_proxy_url_credentials("http://alice:secret@127.0.0.1:7890"),
            "http://127.0.0.1:7890"
        );
    }

    #[test]
    fn parse_macos_scutil_socks_only_routes_https_and_http_via_socks5h() {
        let sample = r#"
<dictionary> {
  HTTPEnable : 0
  HTTPPort : 7890
  HTTPProxy : 127.0.0.1
  HTTPSEnable : 0
  HTTPSPort : 7890
  HTTPSProxy : 127.0.0.1
  SOCKSEnable : 1
  SOCKSPort : 1080
  SOCKSProxy : 127.0.0.1
}
"#;
        let cfg = parse_macos_scutil_proxy_output(sample);
        assert_eq!(cfg.http_proxy, None);
        assert_eq!(cfg.https_proxy, None);
        assert_eq!(cfg.all_proxy.as_deref(), Some("socks5h://127.0.0.1:1080"));

        let google = reqwest::Url::parse("https://oauth2.googleapis.com/token").unwrap();
        assert_eq!(
            resolve_proxy_url_for_target(&cfg, &google, true).as_deref(),
            Some("socks5h://127.0.0.1:1080")
        );
        let loopback = reqwest::Url::parse("http://127.0.0.1:43210/api/v1/health").unwrap();
        assert_eq!(resolve_proxy_url_for_target(&cfg, &loopback, true), None);
    }

    #[test]
    fn parse_windows_reg_query_per_protocol_and_override() {
        let sample = r#"
HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Internet Settings
    ProxyEnable    REG_DWORD    0x1
    ProxyServer    REG_SZ    http=127.0.0.1:7890;https=127.0.0.1:7890;socks=127.0.0.1:7891
    ProxyOverride  REG_SZ    localhost;127.*;10.*;192.168.*;*.corp.internal;<local>
    AutoConfigURL  REG_SZ    http://127.0.0.1:1085/pac.js
"#;
        let cfg = parse_windows_reg_query_output(sample);
        assert_eq!(cfg.http_proxy.as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(cfg.https_proxy.as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(cfg.all_proxy.as_deref(), Some("socks5h://127.0.0.1:7891"));
        assert_eq!(cfg.pac_url.as_deref(), Some("http://127.0.0.1:1085/pac.js"));
        assert!(cfg.exclude_simple_hostnames);

        let ext = reqwest::Url::parse("https://chatgpt.com/backend-api/codex/responses").unwrap();
        assert_eq!(
            resolve_proxy_url_for_target(&cfg, &ext, true).as_deref(),
            Some("http://127.0.0.1:7890")
        );
        for direct in [
            "http://10.12.34.56:8080/v1",
            "http://192.168.50.2/v1",
            "https://api.corp.internal/v1",
            "http://devbox/v1",
        ] {
            let u = reqwest::Url::parse(direct).unwrap();
            assert_eq!(
                resolve_proxy_url_for_target(&cfg, &u, true),
                None,
                "expected direct bypass for {direct}"
            );
        }

        // Disabled Windows proxy yields empty config
        let disabled = parse_windows_proxy_settings(0, "127.0.0.1:7890", Some("<local>"));
        assert!(disabled.is_empty());
    }

    #[test]
    fn build_proxy_aware_http_client_constructs_cleanly() {
        let _client = build_proxy_aware_http_client(
            Some(Duration::from_secs(5)),
            Some(Duration::from_secs(15)),
        );
        let _route_client = build_http_client_for_route(
            &ProxyRouteCandidate::Direct,
            Some(Duration::from_secs(5)),
            Some(Duration::from_secs(15)),
            true,
            true,
            Some("hermes-rust/1.0"),
        );
        invalidate_system_proxy_cache();
    }

    #[test]
    fn merge_proxy_configs_respects_overlay_precedence_and_ipv6_hosts() {
        let os_cfg = SystemProxyConfig {
            http_proxy: Some("http://127.0.0.1:7890".to_string()),
            https_proxy: Some("http://127.0.0.1:7890".to_string()),
            all_proxy: Some("socks5h://127.0.0.1:7891".to_string()),
            pac_url: None,
            no_proxy: vec!["*.local".to_string()],
            exclude_simple_hostnames: true,
        };
        let app_override = SystemProxyConfig::from_all_proxy_url("socks5h://[::1]:10808");
        let merged = merge_proxy_configs(os_cfg, app_override);
        let target = reqwest::Url::parse("https://oauth2.googleapis.com/token").unwrap();
        assert_eq!(
            resolve_proxy_url_for_target(&merged, &target, true).as_deref(),
            Some("socks5h://[::1]:10808")
        );
        assert!(merged.exclude_simple_hostnames);
        assert_eq!(merged.no_proxy, vec!["*.local"]);
        assert_eq!(
            format_proxy_endpoint("socks5h", "::1", Some(1080)).as_deref(),
            Some("socks5h://[::1]:1080")
        );
    }

    #[tokio::test]
    async fn format_reqwest_error_chain_surfaces_underlying_connect_refused() {
        // Bind then immediately drop a loopback TCP listener to get an unused port
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let addr = listener.local_addr().expect("local addr");
        drop(listener);

        let client = build_http_client_for_route(
            &ProxyRouteCandidate::Direct,
            Some(Duration::from_secs(2)),
            Some(Duration::from_secs(2)),
            true,
            true,
            None,
        );
        let err = client
            .get(format!("http://{addr}/health"))
            .send()
            .await
            .expect_err("closed port must fail");
        let detailed = format_reqwest_error_chain(&err);
        let lower = detailed.to_ascii_lowercase();
        assert!(
            lower.contains("refused") || lower.contains("connect"),
            "expected underlying TCP connect error instead of opaque reqwest message, got: {detailed}"
        );
    }

    #[test]
    fn order_socket_addrs_prefers_ipv4_while_preserving_ipv6_fallback() {
        let v6_a: SocketAddr = "[2606:4700:4408::ac40:9bd1]:443".parse().unwrap();
        let v6_b: SocketAddr = "[2a06:98c1:3101::6812:202f]:443".parse().unwrap();
        let v4_a: SocketAddr = "172.64.155.209:443".parse().unwrap();
        let v4_b: SocketAddr = "104.18.32.47:443".parse().unwrap();
        let dual = vec![v6_a, v6_b, v4_a, v4_b];

        assert_eq!(
            order_socket_addrs(dual.clone(), IpPreference::Ipv4First),
            vec![v4_a, v4_b, v6_a, v6_b]
        );
        assert_eq!(
            order_socket_addrs(dual.clone(), IpPreference::Ipv6First),
            vec![v6_a, v6_b, v4_a, v4_b]
        );
        assert_eq!(
            order_socket_addrs(dual, IpPreference::System),
            vec![v6_a, v6_b, v4_a, v4_b]
        );

        assert_eq!(
            order_socket_addrs(vec![v6_a], IpPreference::Ipv4First),
            vec![v6_a]
        );
        assert_eq!(
            order_socket_addrs(vec![v4_a], IpPreference::Ipv6First),
            vec![v4_a]
        );
        assert!(order_socket_addrs(Vec::new(), IpPreference::Ipv4First).is_empty());
    }

    #[test]
    fn parse_ip_preference_env_values() {
        assert_eq!(IpPreference::parse_env_value("ipv4"), IpPreference::Ipv4First);
        assert_eq!(IpPreference::parse_env_value(""), IpPreference::Ipv4First);
        assert_eq!(IpPreference::parse_env_value("unknown"), IpPreference::Ipv4First);
        assert_eq!(IpPreference::parse_env_value("ipv6"), IpPreference::Ipv6First);
        assert_eq!(IpPreference::parse_env_value("v6"), IpPreference::Ipv6First);
        assert_eq!(IpPreference::parse_env_value("ipv6-first"), IpPreference::Ipv6First);
        assert_eq!(IpPreference::parse_env_value("system"), IpPreference::System);
        assert_eq!(IpPreference::parse_env_value("os"), IpPreference::System);
    }

    #[test]
    fn redact_url_query_secrets_masks_credentials_only() {
        let gemini = "error sending request for url (https://generativelanguage.googleapis.com/v1beta/models/gemini:generateContent?key=AIzaSySecretValue&alt=sse)";
        assert_eq!(
            redact_url_query_secrets(gemini),
            "error sending request for url (https://generativelanguage.googleapis.com/v1beta/models/gemini:generateContent?key=[REDACTED]&alt=sse)"
        );

        let token_url = "https://example.com/oauth?access_token=tok_123&scope=read&api_key=sk-999";
        assert_eq!(
            redact_url_query_secrets(token_url),
            "https://example.com/oauth?access_token=[REDACTED]&scope=read&api_key=[REDACTED]"
        );

        let plain = "https://chatgpt.com/backend-api/codex/responses";
        assert_eq!(redact_url_query_secrets(plain), plain);
    }

    #[tokio::test]
    async fn format_reqwest_error_chain_surfaces_underlying_connect_cause() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let client = build_proxy_aware_http_client_with_ip_preference(
            IpPreference::Ipv4First,
            Some(Duration::from_secs(2)),
            Some(Duration::from_secs(2)),
        );
        let err = client
            .get(format!("http://127.0.0.1:{port}/health?api_key=sk-test-secret"))
            .send()
            .await
            .expect_err("closed local port must fail");
        let raw = err.to_string();
        let formatted = format_reqwest_error_chain(&err);
        assert!(
            formatted.contains("error sending request for url"),
            "missing reqwest summary: {formatted}"
        );
        assert!(
            formatted.contains("api_key=[REDACTED]") && !formatted.contains("sk-test-secret"),
            "sensitive query param was not redacted: {formatted}"
        );
        assert!(
            formatted.len() > raw.len(),
            "expected source cause chain appended beyond Display: raw={raw:?}, formatted={formatted:?}"
        );
    }
}
