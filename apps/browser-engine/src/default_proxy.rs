//! Default egress proxy resolution for the CEF browser engine.
//!
//! Ensures the built-in CEF browser inherits the desktop client's configured egress proxy
//! (written by `fabushi_client` to `<app_dir>/browser-egress-proxy.json`, or configured via
//! `GPUI_TELEGRAM_PROXY_URL`, `<app_dir>/config.json`, or standard `HTTPS_PROXY` / `ALL_PROXY` /
//! `HTTP_PROXY` + `NO_PROXY` environment variables).
//!
//! Precedence (highest first):
//! 1. `<app_dir>/browser-egress-proxy.json` (`mode: "proxy"` | `"direct"` | `"inherit"`)
//! 2. `GPUI_TELEGRAM_PROXY_URL` environment variable
//! 3. `<app_dir>/config.json` (`proxy` object)
//! 4. Standard proxy env vars (`HTTPS_PROXY`, `https_proxy`, `ALL_PROXY`, `all_proxy`,
//!    `HTTP_PROXY`, `http_proxy`) with optional `NO_PROXY` / `no_proxy` bypass list
//! 5. System default (`DefaultEgressProxy::System`)
//!
//! Isolated `Preview`, `Artifact`, `RemoteServer`, and proxied `FingerprintProfile` contexts
//! NEVER use this module; their existing isolation and strict loopback-bridge policies remain
//! untouched.

use std::net::Ipv6Addr;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Deserialize;
use url::Url;

use crate::wire::RemoteProxyConfig;

pub const BROWSER_EGRESS_PROXY_FILENAME: &str = "browser-egress-proxy.json";
const CLIENT_CONFIG_FILENAME: &str = "config.json";

/// Effective default egress proxy for `Default`, `Private`, and unproxied `FingerprintProfile`
/// browser contexts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DefaultEgressProxy {
    Fixed {
        /// `"http"` or `"socks5"` (Chromium `fixed_servers` scheme).
        scheme: String,
        host: String,
        port: u16,
        username: Option<String>,
        password: Option<String>,
        /// Semicolon-separated Chromium bypass list derived from `NO_PROXY` / `no_proxy`.
        bypass_list: Option<String>,
    },
    Direct,
    System,
}

impl DefaultEgressProxy {
    pub fn is_fixed(&self) -> bool {
        matches!(self, Self::Fixed { .. })
    }

    /// Formats `Fixed` as a Chromium `proxy.server` string (`http://host:port` or
    /// `socks5://host:port`, bracketing IPv6 literals).
    pub fn chromium_server(&self) -> Option<String> {
        let Self::Fixed {
            scheme, host, port, ..
        } = self
        else {
            return None;
        };
        let trimmed = host.trim();
        let bracketed = if trimmed.contains(':') && !trimmed.starts_with('[') {
            format!("[{trimmed}]")
        } else {
            trimmed.to_owned()
        };
        Some(format!("{scheme}://{bracketed}:{port}"))
    }

    pub fn bypass_list(&self) -> Option<&str> {
        match self {
            Self::Fixed { bypass_list, .. } => bypass_list.as_deref(),
            Self::Direct | Self::System => None,
        }
    }

    /// Returns a `RemoteProxyConfig` with wildcard realm (`"*"`) ONLY when the inherited default
    /// proxy carries Basic-auth credentials, so CEF's `auth_credentials(is_proxy == 1)` callback
    /// can satisfy proxy auth automatically without weakening `RemoteServer` / profile realm checks.
    pub fn to_remote_proxy_config(&self) -> Option<RemoteProxyConfig> {
        let Self::Fixed {
            host,
            port,
            username: Some(user),
            password,
            ..
        } = self
        else {
            return None;
        };
        if user.is_empty() {
            return None;
        }
        Some(RemoteProxyConfig {
            host: host.clone(),
            port: *port,
            username: Some(user.clone()),
            password: password.clone(),
            realm: Some("*".to_owned()),
        })
    }
}

#[derive(Debug, Deserialize)]
struct ClientProxyJson {
    proxy_type: String,
    #[serde(default)]
    host: String,
    #[serde(default)]
    port: u16,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    password: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BrowserEgressProxyHandoff {
    #[serde(default)]
    mode: String,
    #[serde(default)]
    proxy: Option<ClientProxyJson>,
}

#[derive(Debug, Deserialize)]
struct PartialClientConfig {
    #[serde(default)]
    proxy: Option<ClientProxyJson>,
}

fn validate_host(raw: &str) -> Option<String> {
    let host = raw.trim().trim_start_matches('[').trim_end_matches(']');
    if host.is_empty() {
        return None;
    }
    if host
        .chars()
        .any(|c| c.is_ascii_control() || c.is_whitespace())
    {
        return None;
    }
    if host.contains("://")
        || host.chars().any(|c| {
            matches!(
                c,
                '@' | '/' | '\\' | '?' | '#' | '[' | ']' | '%' | ',' | ';' | '&' | '='
            )
        })
    {
        return None;
    }
    if host.contains(':') && host.parse::<Ipv6Addr>().is_err() {
        return None;
    }
    Some(host.to_owned())
}

fn sanitize_cred(raw: Option<String>, disallow_colon: bool) -> Option<String> {
    let s = raw?;
    if s.is_empty() || s.len() > 255 {
        return None;
    }
    if s.chars().any(|c| c.is_control() || (disallow_colon && c == ':')) {
        return None;
    }
    Some(s)
}

fn parse_client_proxy_json(
    p: &ClientProxyJson,
    bypass_list: Option<String>,
) -> Option<DefaultEgressProxy> {
    match p.proxy_type.trim().to_ascii_lowercase().as_str() {
        "direct" | "none" => Some(DefaultEgressProxy::Direct),
        "http" | "https" => {
            let host = validate_host(&p.host)?;
            if p.port == 0 {
                return None;
            }
            let username = sanitize_cred(p.username.clone(), true);
            let password = if username.is_some() {
                sanitize_cred(p.password.clone(), false)
            } else {
                None
            };
            Some(DefaultEgressProxy::Fixed {
                scheme: "http".to_owned(),
                host,
                port: p.port,
                username,
                password,
                bypass_list,
            })
        }
        "socks5" | "socks5h" => {
            let host = validate_host(&p.host)?;
            if p.port == 0 {
                return None;
            }
            let username = sanitize_cred(p.username.clone(), true);
            let password = if username.is_some() {
                sanitize_cred(p.password.clone(), false)
            } else {
                None
            };
            Some(DefaultEgressProxy::Fixed {
                scheme: "socks5".to_owned(),
                host,
                port: p.port,
                username,
                password,
                bypass_list,
            })
        }
        _ => None,
    }
}

pub fn parse_proxy_url(raw: &str, bypass_list: Option<String>) -> Option<DefaultEgressProxy> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("direct") || trimmed.starts_with("direct://") {
        return Some(DefaultEgressProxy::Direct);
    }
    let parsed = Url::parse(trimmed).ok()?;
    let scheme = match parsed.scheme().to_ascii_lowercase().as_str() {
        "http" | "https" => "http",
        "socks5" | "socks5h" => "socks5",
        "direct" => return Some(DefaultEgressProxy::Direct),
        _ => return None,
    };
    let host = validate_host(parsed.host_str()?)?;
    let port = parsed.port_or_known_default().filter(|&p| p > 0)?;
    let username = (!parsed.username().is_empty())
        .then(|| sanitize_cred(Some(parsed.username().to_owned()), true))
        .flatten();
    let password = if username.is_some() {
        sanitize_cred(parsed.password().map(str::to_owned), false)
    } else {
        None
    };
    Some(DefaultEgressProxy::Fixed {
        scheme: scheme.to_owned(),
        host,
        port,
        username,
        password,
        bypass_list,
    })
}

/// Converts a standard `NO_PROXY` / `no_proxy` comma-separated list into Chromium's
/// semicolon-separated `bypass_list` preference string.
pub fn parse_no_proxy_bypass_list(raw: &str) -> Option<String> {
    let mut entries = Vec::new();
    for part in raw.split([',', ';']) {
        let item = part.trim();
        if item.is_empty()
            || item
                .chars()
                .any(|c| c.is_ascii_control() || c.is_whitespace())
        {
            continue;
        }
        if !entries.iter().any(|e: &String| e.eq_ignore_ascii_case(item)) {
            entries.push(item.to_owned());
        }
    }
    (!entries.is_empty()).then(|| entries.join(";"))
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

fn file_stamp(path: &Path) -> Option<(Option<SystemTime>, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok(), meta.len()))
}

pub(crate) fn discover_app_dir(profile_root: &Path) -> Option<PathBuf> {
    discover_app_dir_with(profile_root, |k| std::env::var(k).ok())
}

fn discover_app_dir_with<F>(profile_root: &Path, mut get_env: F) -> Option<PathBuf>
where
    F: FnMut(&str) -> Option<String>,
{
    if let Some(dir) = get_env("GPUI_TELEGRAM_CONFIG_DIR")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    {
        return Some(PathBuf::from(dir));
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !candidates.iter().any(|existing| existing == &p) {
            candidates.push(p);
        }
    };

    // Walk up from `profile_root` (and `FABUSHI_BROWSER_PROFILE` if set) to catch custom config layouts.
    for start in [
        Some(profile_root.to_path_buf()),
        get_env("FABUSHI_BROWSER_PROFILE")
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from),
    ]
    .into_iter()
    .flatten()
    {
        let mut cur = Some(start.as_path());
        for _ in 0..4 {
            let Some(dir) = cur else { break };
            if dir.join(BROWSER_EGRESS_PROXY_FILENAME).exists()
                || dir.join(CLIENT_CONFIG_FILENAME).exists()
            {
                push_unique(dir.to_path_buf());
            }
            cur = dir.parent();
        }
    }

    // Standard client config directories (`gpui_telegram_beta` and `gpui_telegram`).
    let home = get_env("HOME")
        .or_else(|| get_env("USERPROFILE"))
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    if let Some(home) = home {
        push_unique(home.join(".config").join("gpui_telegram_beta"));
        push_unique(home.join(".config").join("gpui_telegram"));
    }

    // Prefer a directory with a runtime handoff file (newest mtime wins if both beta & stable exist).
    let mut best_handoff: Option<(Option<SystemTime>, PathBuf)> = None;
    for dir in &candidates {
        let p = dir.join(BROWSER_EGRESS_PROXY_FILENAME);
        if p.exists() {
            let mt = file_mtime(&p);
            if best_handoff
                .as_ref()
                .is_none_or(|(prev, _)| mt > *prev)
            {
                best_handoff = Some((mt, dir.clone()));
            }
        }
    }
    if let Some((_, dir)) = best_handoff {
        return Some(dir);
    }

    // Otherwise prefer a directory with `config.json` (newest mtime wins).
    let mut best_config: Option<(Option<SystemTime>, PathBuf)> = None;
    for dir in &candidates {
        let p = dir.join(CLIENT_CONFIG_FILENAME);
        if p.exists() {
            let mt = file_mtime(&p);
            if best_config
                .as_ref()
                .is_none_or(|(prev, _)| mt > *prev)
            {
                best_config = Some((mt, dir.clone()));
            }
        }
    }
    best_config.map(|(_, dir)| dir)
}

fn resolve_with<F>(app_dir: Option<&Path>, mut get_env: F) -> DefaultEgressProxy
where
    F: FnMut(&str) -> Option<String>,
{
    let bypass_list = get_env("NO_PROXY")
        .or_else(|| get_env("no_proxy"))
        .and_then(|raw| parse_no_proxy_bypass_list(&raw));

    // 1. Runtime handoff file written by `fabushi_client` (`browser-egress-proxy.json`).
    if let Some(dir) = app_dir {
        let handoff_path = dir.join(BROWSER_EGRESS_PROXY_FILENAME);
        if let Ok(raw) = std::fs::read_to_string(&handoff_path)
            && let Ok(handoff) = serde_json::from_str::<BrowserEgressProxyHandoff>(&raw)
        {
            match handoff.mode.trim().to_ascii_lowercase().as_str() {
                "direct" => return DefaultEgressProxy::Direct,
                "proxy" => {
                    if let Some(ref p) = handoff.proxy
                        && let Some(resolved) = parse_client_proxy_json(p, bypass_list.clone())
                    {
                        return resolved;
                    }
                }
                "inherit" => {}
                _ => {}
            }
        }
    }

    // 2. Explicit client env var (`GPUI_TELEGRAM_PROXY_URL`).
    if let Some(raw) = get_env("GPUI_TELEGRAM_PROXY_URL")
        && let Some(resolved) = parse_proxy_url(&raw, bypass_list.clone())
    {
        return resolved;
    }

    // 3. Persisted client config (`config.json` `proxy` field).
    if let Some(dir) = app_dir {
        let cfg_path = dir.join(CLIENT_CONFIG_FILENAME);
        if let Ok(raw) = std::fs::read_to_string(&cfg_path)
            && let Ok(cfg) = serde_json::from_str::<PartialClientConfig>(&raw)
            && let Some(ref p) = cfg.proxy
            && let Some(resolved) = parse_client_proxy_json(p, bypass_list.clone())
        {
            return resolved;
        }
    }

    // 4. Standard proxy environment variables.
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ] {
        if let Some(raw) = get_env(key)
            && let Some(resolved) = parse_proxy_url(&raw, bypass_list.clone())
            && resolved.is_fixed()
        {
            return resolved;
        }
    }

    // 5. Fallback to system proxy settings.
    DefaultEgressProxy::System
}

/// Lightweight stat-based watcher so `EngineManager` can pick up runtime client proxy changes
/// (via `browser-egress-proxy.json` or `config.json`) without polling timers or per-nav JSON reads.
pub struct DefaultProxyWatcher {
    profile_root: PathBuf,
    last_app_dir: Option<PathBuf>,
    last_handoff_stamp: Option<(Option<SystemTime>, u64)>,
    last_config_stamp: Option<(Option<SystemTime>, u64)>,
    current: DefaultEgressProxy,
}

impl DefaultProxyWatcher {
    pub fn new(profile_root: PathBuf) -> Self {
        let app_dir = discover_app_dir_with(&profile_root, |k| std::env::var(k).ok());
        let handoff_stamp = app_dir
            .as_deref()
            .and_then(|d| file_stamp(&d.join(BROWSER_EGRESS_PROXY_FILENAME)));
        let config_stamp = app_dir
            .as_deref()
            .and_then(|d| file_stamp(&d.join(CLIENT_CONFIG_FILENAME)));
        let current = resolve_with(app_dir.as_deref(), |k| std::env::var(k).ok());
        Self {
            profile_root,
            last_app_dir: app_dir,
            last_handoff_stamp: handoff_stamp,
            last_config_stamp: config_stamp,
            current,
        }
    }

    pub fn current(&self) -> &DefaultEgressProxy {
        &self.current
    }

    /// Re-stats the watched proxy files; returns `Some(new_proxy)` only if the effective
    /// `DefaultEgressProxy` actually changed.
    pub fn check_changed(&mut self) -> Option<DefaultEgressProxy> {
        let app_dir = discover_app_dir_with(&self.profile_root, |k| std::env::var(k).ok());
        let handoff_stamp = app_dir
            .as_deref()
            .and_then(|d| file_stamp(&d.join(BROWSER_EGRESS_PROXY_FILENAME)));
        let config_stamp = app_dir
            .as_deref()
            .and_then(|d| file_stamp(&d.join(CLIENT_CONFIG_FILENAME)));

        if app_dir == self.last_app_dir
            && handoff_stamp == self.last_handoff_stamp
            && config_stamp == self.last_config_stamp
        {
            return None;
        }

        self.last_app_dir = app_dir.clone();
        self.last_handoff_stamp = handoff_stamp;
        self.last_config_stamp = config_stamp;

        let next = resolve_with(app_dir.as_deref(), |k| std::env::var(k).ok());
        if next != self.current {
            self.current = next.clone();
            Some(next)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "fabushi_default_proxy_{label}_{}_{}",
            std::process::id(),
            TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn resolves_loopback_http_proxy_from_config_json() {
        let dir = temp_dir("config");
        std::fs::write(
            dir.join(CLIENT_CONFIG_FILENAME),
            r#"{"proxy":{"proxy_type":"Http","host":"127.0.0.1","port":18081,"fallback_to_direct":false}}"#,
        )
        .unwrap();

        let resolved = resolve_with(Some(&dir), |_| None);
        assert_eq!(
            resolved,
            DefaultEgressProxy::Fixed {
                scheme: "http".to_owned(),
                host: "127.0.0.1".to_owned(),
                port: 18081,
                username: None,
                password: None,
                bypass_list: None,
            }
        );
        assert_eq!(
            resolved.chromium_server().as_deref(),
            Some("http://127.0.0.1:18081")
        );
        assert!(resolved.to_remote_proxy_config().is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn handoff_file_overrides_env_and_config() {
        let dir = temp_dir("handoff");
        std::fs::write(
            dir.join(CLIENT_CONFIG_FILENAME),
            r#"{"proxy":{"proxy_type":"Http","host":"127.0.0.1","port":18081}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join(BROWSER_EGRESS_PROXY_FILENAME),
            r#"{"schema":1,"mode":"proxy","proxy":{"proxy_type":"Socks5","host":"127.0.0.1","port":1080,"username":"u","password":"p"}}"#,
        )
        .unwrap();

        let resolved = resolve_with(Some(&dir), |k| match k {
            "GPUI_TELEGRAM_PROXY_URL" => Some("http://127.0.0.1:9999".to_owned()),
            "NO_PROXY" => Some("localhost, 127.0.0.1, .corp.local".to_owned()),
            _ => None,
        });
        assert_eq!(
            resolved.chromium_server().as_deref(),
            Some("socks5://127.0.0.1:1080")
        );
        assert_eq!(
            resolved.bypass_list(),
            Some("localhost;127.0.0.1;.corp.local")
        );
        let auth = resolved.to_remote_proxy_config().expect("auth proxy");
        assert_eq!(auth.host, "127.0.0.1");
        assert_eq!(auth.port, 1080);
        assert_eq!(auth.username.as_deref(), Some("u"));
        assert_eq!(auth.password.as_deref(), Some("p"));
        assert_eq!(auth.realm.as_deref(), Some("*"));

        // Explicit direct handoff overrides env & config.
        std::fs::write(
            dir.join(BROWSER_EGRESS_PROXY_FILENAME),
            r#"{"schema":1,"mode":"direct"}"#,
        )
        .unwrap();
        let direct = resolve_with(Some(&dir), |k| match k {
            "HTTPS_PROXY" => Some("http://127.0.0.1:18081".to_owned()),
            _ => None,
        });
        assert_eq!(direct, DefaultEgressProxy::Direct);

        // Inherit mode falls through to GPUI_TELEGRAM_PROXY_URL / config / HTTPS_PROXY.
        std::fs::write(
            dir.join(BROWSER_EGRESS_PROXY_FILENAME),
            r#"{"schema":1,"mode":"inherit"}"#,
        )
        .unwrap();
        let inherited = resolve_with(Some(&dir), |k| match k {
            "GPUI_TELEGRAM_PROXY_URL" => Some("http://127.0.0.1:18082".to_owned()),
            _ => None,
        });
        assert_eq!(
            inherited.chromium_server().as_deref(),
            Some("http://127.0.0.1:18082")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn standard_env_fallback_and_system_default() {
        let resolved = resolve_with(None, |k| match k {
            "HTTPS_PROXY" => Some("http://127.0.0.1:18081".to_owned()),
            "NO_PROXY" => Some("127.0.0.1,localhost".to_owned()),
            _ => None,
        });
        assert_eq!(
            resolved.chromium_server().as_deref(),
            Some("http://127.0.0.1:18081")
        );
        assert_eq!(resolved.bypass_list(), Some("127.0.0.1;localhost"));

        let sys = resolve_with(None, |_| None);
        assert_eq!(sys, DefaultEgressProxy::System);
    }

    #[test]
    fn ipv6_proxy_brackets_host_for_chromium() {
        let resolved = parse_proxy_url("http://[::1]:18081", None).expect("ipv6 proxy");
        assert_eq!(
            resolved.chromium_server().as_deref(),
            Some("http://[::1]:18081")
        );
    }
}
