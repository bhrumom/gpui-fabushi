use crate::net::egress_guard::{EgressGuardConfig, EgressGuardMode, ResidentialProxyConfig};
use crate::net::proxy::ClientProxyConfig;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::env;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Canonical, filesystem-safe account isolation identity scoped by `(normalized_server_url, user_id)`.
///
/// Guarantees that:
/// - Two different users on the same server have disjoint storage roots (`<hash>_u<uid>`).
/// - Two users with the same numeric `user_id` on different servers (e.g. prod vs staging) never collide.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AccountScopeKey {
    pub server_url: String,
    pub user_id: u64,
    pub slug: String,
}

impl AccountScopeKey {
    pub fn new(server_url: &str, user_id: u64) -> Self {
        let trimmed = server_url.trim();
        let normalized = if trimmed.is_empty() {
            String::new()
        } else {
            ClientConfig::normalize_url(trimmed).to_ascii_lowercase()
        };
        let digest = Sha256::digest(normalized.as_bytes());
        let mut srv_hex = String::with_capacity(12);
        for b in &digest[..6] {
            use std::fmt::Write as _;
            let _ = write!(&mut srv_hex, "{:02x}", b);
        }
        let slug = format!("{srv_hex}_u{user_id}");
        Self {
            server_url: normalized,
            user_id,
            slug,
        }
    }

    pub fn matches(&self, server_url: &str, user_id: u64) -> bool {
        if self.user_id != user_id {
            return false;
        }
        let other = Self::new(server_url, user_id);
        self.slug == other.slug
    }
}

pub const DEFAULT_SERVER_URL: &str = "https://connect.ombhrum.com";
pub const DEFAULT_HTTP_TIMEOUT_SECS: u64 = 10;
pub const DEFAULT_WS_PING_INTERVAL_SECS: u64 = 25;
pub const DEFAULT_MAX_RECONNECT_ATTEMPTS: u32 = 10;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ConfigSource {
    CliArgument,
    EnvironmentVariable,
    ConfigFile(PathBuf),
    #[default]
    DefaultFallback,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientConfig {
    pub server_url: String,
    pub http_timeout_secs: u64,
    pub ws_ping_interval_secs: u64,
    pub max_reconnect_attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<ClientProxyConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub residential_proxy: Option<ResidentialProxyConfig>,
    #[serde(default)]
    pub egress_guard: EgressGuardConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_cert_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_feed_url: Option<String>,
    #[serde(skip)]
    pub residential_proxy_error: Option<String>,
    #[serde(skip)]
    pub config_source: ConfigSource,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            server_url: DEFAULT_SERVER_URL.to_string(),
            http_timeout_secs: DEFAULT_HTTP_TIMEOUT_SECS,
            ws_ping_interval_secs: DEFAULT_WS_PING_INTERVAL_SECS,
            max_reconnect_attempts: DEFAULT_MAX_RECONNECT_ATTEMPTS,
            proxy: None,
            residential_proxy: None,
            egress_guard: EgressGuardConfig::default(),
            ca_cert_path: None,
            update_feed_url: None,
            residential_proxy_error: None,
            config_source: ConfigSource::DefaultFallback,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UserConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ws_ping_interval_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_reconnect_attempts: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<ClientProxyConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub residential_proxy: Option<ResidentialProxyConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress_guard: Option<EgressGuardConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_cert_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_feed_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoredSession {
    pub server_url: String,
    pub user_id: u64,
    pub username: String,
    pub token: String,
    pub session_id: String,
    pub created_at_ms: i64,
}

impl ClientConfig {
    /// Resolves configuration from environment arguments, environment variables,
    /// user config file (~/.config/gpui_telegram/config.json), or fallback default.
    pub fn resolve() -> Self {
        let args: Vec<String> = env::args().collect();
        Self::resolve_with_args(&args)
    }

    /// Resolves configuration with explicit command-line arguments.
    /// Follows the 4-tier precedence:
    /// 1. CLI arguments (`--server-url <url>`, `--server-url=<url>`, `-s <url>`, `--proxy-url`, `--ca-cert-file`)
    /// 2. Environment variables `GPUI_TELEGRAM_SERVER_URL` / `FABUSHI_SERVER_URL`, `GPUI_TELEGRAM_PROXY_URL`, `FABUSHI_CA_CERT_FILE` / `GPUI_TELEGRAM_CA_CERT_FILE`
    /// 3. Configuration file `~/.config/gpui_telegram/config.json`
    /// 4. Fallback default (`https://connect.ombhrum.com`)
    pub fn resolve_with_args(args: &[String]) -> Self {
        let mut cli_url: Option<String> = None;
        let mut cli_proxy: Option<String> = None;
        let mut cli_residential_proxy: Option<String> = None;
        let mut cli_residential_via_proxy: Option<String> = None;
        let mut cli_egress_guard: Option<String> = None;
        let mut cli_ca_cert_path: Option<String> = None;
        let mut i = 1;
        while i < args.len() {
            if args[i] == "--server-url" || args[i] == "-s" {
                if i + 1 < args.len() {
                    cli_url = Some(args[i + 1].clone());
                    i += 1;
                }
            } else if let Some(stripped) = args[i].strip_prefix("--server-url=") {
                cli_url = Some(stripped.to_string());
            } else if let Some(stripped) = args[i].strip_prefix("-s=") {
                cli_url = Some(stripped.to_string());
            } else if args[i] == "--proxy-url" {
                if i + 1 < args.len() {
                    cli_proxy = Some(args[i + 1].clone());
                    i += 1;
                }
            } else if let Some(stripped) = args[i].strip_prefix("--proxy-url=") {
                cli_proxy = Some(stripped.to_string());
            } else if args[i] == "--residential-proxy-url" {
                if i + 1 < args.len() {
                    cli_residential_proxy = Some(args[i + 1].clone());
                    i += 1;
                }
            } else if let Some(stripped) = args[i].strip_prefix("--residential-proxy-url=") {
                cli_residential_proxy = Some(stripped.to_string());
            } else if args[i] == "--residential-via-proxy-url" {
                if i + 1 < args.len() {
                    cli_residential_via_proxy = Some(args[i + 1].clone());
                    i += 1;
                }
            } else if let Some(stripped) = args[i].strip_prefix("--residential-via-proxy-url=") {
                cli_residential_via_proxy = Some(stripped.to_string());
            } else if args[i] == "--egress-guard" {
                if i + 1 < args.len() {
                    cli_egress_guard = Some(args[i + 1].clone());
                    i += 1;
                }
            } else if let Some(stripped) = args[i].strip_prefix("--egress-guard=") {
                cli_egress_guard = Some(stripped.to_string());
            } else if args[i] == "--ca-cert-file" {
                if i + 1 < args.len() {
                    cli_ca_cert_path = Some(args[i + 1].clone());
                    i += 1;
                }
            } else if let Some(stripped) = args[i].strip_prefix("--ca-cert-file=") {
                cli_ca_cert_path = Some(stripped.to_string());
            }
            i += 1;
        }

        // Layer 4: Base Default
        let mut final_url = DEFAULT_SERVER_URL.to_string();
        let mut http_timeout_secs = DEFAULT_HTTP_TIMEOUT_SECS;
        let mut ws_ping_interval_secs = DEFAULT_WS_PING_INTERVAL_SECS;
        let mut max_reconnect_attempts = DEFAULT_MAX_RECONNECT_ATTEMPTS;
        let mut proxy_cfg: Option<ClientProxyConfig> = None;
        let mut residential_proxy_cfg: Option<ResidentialProxyConfig> = None;
        let mut residential_proxy_error: Option<String> = None;
        let mut egress_guard_cfg = EgressGuardConfig::default();
        let mut ca_cert_path: Option<String> = None;
        let mut update_feed_url: Option<String> = None;
        let mut source = ConfigSource::DefaultFallback;

        // Layer 3: User Config File (~/.config/gpui_telegram/config.json)
        let config_path = Self::get_config_path();
        if config_path.is_file() {
            if let Ok(content) = fs::read_to_string(&config_path) {
                if let Ok(raw_json) = serde_json::from_str::<serde_json::Value>(&content) {
                    if let Some(res_val) = raw_json.get("residential_proxy")
                        && !res_val.is_null()
                    {
                        match serde_json::from_value::<ResidentialProxyConfig>(res_val.clone()) {
                            Ok(parsed) => match parsed.validate() {
                                Ok(()) => residential_proxy_cfg = Some(parsed),
                                Err(e) => residential_proxy_error = Some(e.to_string()),
                            },
                            Err(e) => {
                                residential_proxy_error = Some(format!(
                                    "Invalid residential_proxy in {}: {e}",
                                    config_path.display()
                                ));
                            }
                        }
                    }
                }
                if let Ok(cfg_file) = serde_json::from_str::<UserConfigFile>(&content) {
                    if let Some(url) = cfg_file.server_url {
                        let trimmed = url.trim();
                        if !trimmed.is_empty() {
                            final_url = Self::normalize_url(trimmed);
                            source = ConfigSource::ConfigFile(config_path.clone());
                        }
                    }
                    if let Some(to) = cfg_file.http_timeout_secs {
                        http_timeout_secs = to;
                    }
                    if let Some(pi) = cfg_file.ws_ping_interval_secs {
                        ws_ping_interval_secs = pi;
                    }
                    if let Some(ra) = cfg_file.max_reconnect_attempts {
                        max_reconnect_attempts = ra;
                    }
                    if let Some(p) = cfg_file.proxy {
                        proxy_cfg = Some(p);
                    }
                    if let Some(res) = cfg_file.residential_proxy {
                        match res.validate() {
                            Ok(()) => {
                                residential_proxy_cfg = Some(res);
                                residential_proxy_error = None;
                            }
                            Err(e) => residential_proxy_error = Some(e.to_string()),
                        }
                    }
                    if let Some(eg) = cfg_file.egress_guard {
                        egress_guard_cfg = eg;
                    }
                    if let Some(ca) = cfg_file.ca_cert_path {
                        let trimmed = ca.trim();
                        if !trimmed.is_empty() {
                            ca_cert_path = Some(trimmed.to_string());
                        }
                    }
                    if let Some(feed) = cfg_file.update_feed_url {
                        let trimmed = feed.trim();
                        if !trimmed.is_empty() {
                            update_feed_url = Some(trimmed.to_string());
                        }
                    }
                }
            }
        }

        // Layer 2: Environment Variable (GPUI_TELEGRAM_SERVER_URL / FABUSHI_SERVER_URL, GPUI_TELEGRAM_PROXY_URL, FABUSHI_CA_CERT_FILE)
        for env_key in ["GPUI_TELEGRAM_SERVER_URL", "FABUSHI_SERVER_URL"] {
            if let Ok(env_url) = env::var(env_key) {
                let trimmed = env_url.trim();
                if !trimmed.is_empty() {
                    final_url = Self::normalize_url(trimmed);
                    source = ConfigSource::EnvironmentVariable;
                    break;
                }
            }
        }
        if let Ok(env_proxy) = env::var("GPUI_TELEGRAM_PROXY_URL") {
            if !env_proxy.trim().is_empty() {
                if let Ok(p) = ClientProxyConfig::from_url(&env_proxy) {
                    proxy_cfg = Some(p);
                }
            }
        }
        for env_key in ["FABUSHI_CA_CERT_FILE", "GPUI_TELEGRAM_CA_CERT_FILE"] {
            if let Ok(env_ca) = env::var(env_key) {
                let trimmed = env_ca.trim();
                if !trimmed.is_empty() {
                    ca_cert_path = Some(trimmed.to_string());
                    break;
                }
            }
        }
        for env_key in ["FABUSHI_UPDATE_FEED_URL", "GPUI_TELEGRAM_UPDATE_FEED_URL"] {
            if let Ok(env_feed) = env::var(env_key) {
                let trimmed = env_feed.trim();
                if !trimmed.is_empty() {
                    update_feed_url = Some(trimmed.to_string());
                    break;
                }
            }
        }

        // Layer 1: CLI Argument (--server-url, --proxy-url, --ca-cert-file)
        if let Some(raw_cli) = cli_url {
            let trimmed = raw_cli.trim();
            if !trimmed.is_empty() {
                final_url = Self::normalize_url(trimmed);
                source = ConfigSource::CliArgument;
            }
        }
        if let Some(raw_cli_proxy) = cli_proxy {
            if !raw_cli_proxy.trim().is_empty() {
                if let Ok(p) = ClientProxyConfig::from_url(&raw_cli_proxy) {
                    proxy_cfg = Some(p);
                }
            }
        }
        let env_res_via = env::var("FABUSHI_RESIDENTIAL_VIA_PROXY_URL")
            .ok()
            .filter(|s| !s.trim().is_empty());
        if let Ok(env_res_url) = env::var("FABUSHI_RESIDENTIAL_PROXY_URL") {
            let trimmed = env_res_url.trim();
            if !trimmed.is_empty() {
                match ResidentialProxyConfig::from_urls(trimmed, env_res_via.as_deref()) {
                    Ok(parsed) => {
                        residential_proxy_cfg = Some(parsed);
                        residential_proxy_error = None;
                    }
                    Err(e) => {
                        residential_proxy_cfg = None;
                        residential_proxy_error = Some(format!(
                            "Invalid FABUSHI_RESIDENTIAL_PROXY_URL (fail-closed): {e}"
                        ));
                    }
                }
            }
        }
        if let Ok(env_guard_mode) = env::var("FABUSHI_EGRESS_GUARD") {
            let trimmed = env_guard_mode.trim();
            if !trimmed.is_empty() {
                if let Some(mode) = EgressGuardMode::parse_str(trimmed) {
                    egress_guard_cfg.mode = mode;
                }
            }
        }
        if let Ok(env_probe_url) = env::var("FABUSHI_EGRESS_PROBE_URL") {
            let trimmed = env_probe_url.trim();
            if !trimmed.is_empty() {
                egress_guard_cfg.probe_url_override = Some(trimmed.to_string());
            }
        }

        if let Some(raw_cli_res) = cli_residential_proxy {
            let trimmed = raw_cli_res.trim();
            if !trimmed.is_empty() {
                let via_effective = cli_residential_via_proxy
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .or(env_res_via.as_deref());
                match ResidentialProxyConfig::from_urls(trimmed, via_effective) {
                    Ok(parsed) => {
                        residential_proxy_cfg = Some(parsed);
                        residential_proxy_error = None;
                    }
                    Err(e) => {
                        residential_proxy_cfg = None;
                        residential_proxy_error = Some(format!(
                            "Invalid --residential-proxy-url (fail-closed): {e}"
                        ));
                    }
                }
            }
        }
        if let Some(raw_cli_guard) = cli_egress_guard {
            let trimmed = raw_cli_guard.trim();
            if !trimmed.is_empty() {
                if let Some(mode) = EgressGuardMode::parse_str(trimmed) {
                    egress_guard_cfg.mode = mode;
                }
            }
        }
        if let Some(raw_cli_ca) = cli_ca_cert_path {
            let trimmed = raw_cli_ca.trim();
            if !trimmed.is_empty() {
                ca_cert_path = Some(trimmed.to_string());
            }
        }

        Self {
            server_url: final_url,
            http_timeout_secs,
            ws_ping_interval_secs,
            max_reconnect_attempts,
            proxy: proxy_cfg,
            residential_proxy: residential_proxy_cfg,
            egress_guard: egress_guard_cfg,
            ca_cert_path,
            update_feed_url,
            residential_proxy_error,
            config_source: source,
        }
    }

    /// Normalizes URL by trimming whitespace, stripping trailing slashes,
    /// and ensuring standard http:// or https:// scheme prefix.
    pub fn normalize_url(raw: &str) -> String {
        let trimmed = raw.trim().trim_end_matches('/');
        if trimmed
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
            || trimmed
                .get(..8)
                .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
        {
            trimmed.to_string()
        } else {
            format!("http://{}", trimmed)
        }
    }

    fn resolve_home_dir() -> Option<String> {
        env::var("HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                env::var("USERPROFILE")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
    }

    /// Returns `true` when `version` carries a SemVer prerelease suffix (e.g. `3.0.0-beta.4`).
    pub fn is_prerelease_version(version: &str) -> bool {
        version.trim().contains('-')
    }

    /// Returns `true` when the compiled crate version is a prerelease/beta build.
    pub fn is_prerelease_build() -> bool {
        Self::is_prerelease_version(env!("CARGO_PKG_VERSION"))
    }

    /// Resolves base application configuration directory for the specified release channel.
    /// Stable uses `.config/gpui_telegram`; prerelease/beta uses `.config/gpui_telegram_beta`
    /// so Stable and Beta desktop apps can run side-by-side without sharing or corrupting state.
    pub fn resolve_app_dir_for_channel(
        config_dir: Option<&str>,
        home: Option<&str>,
        is_prerelease: bool,
    ) -> PathBuf {
        if let Some(dir) = config_dir.map(str::trim).filter(|s| !s.is_empty()) {
            return PathBuf::from(dir);
        }
        let leaf = if is_prerelease {
            "gpui_telegram_beta"
        } else {
            "gpui_telegram"
        };
        if let Some(home_dir) = home.map(str::trim).filter(|s| !s.is_empty()) {
            return PathBuf::from(home_dir).join(".config").join(leaf);
        }
        PathBuf::from(".config").join(leaf)
    }

    fn resolve_app_dir(config_dir: Option<&str>, home: Option<&str>) -> PathBuf {
        Self::resolve_app_dir_for_channel(config_dir, home, false)
    }

    /// Returns base application configuration directory (`GPUI_TELEGRAM_CONFIG_DIR`,
    /// `$HOME/.config/gpui_telegram` for Stable, or `$HOME/.config/gpui_telegram_beta` for Beta).
    pub fn get_app_dir() -> PathBuf {
        let config_dir = env::var("GPUI_TELEGRAM_CONFIG_DIR").ok();
        let home = Self::resolve_home_dir();
        Self::resolve_app_dir_for_channel(
            config_dir.as_deref(),
            home.as_deref(),
            Self::is_prerelease_build(),
        )
    }

    /// Returns path to user configuration file (~/.config/gpui_telegram/config.json).
    pub fn get_config_path() -> PathBuf {
        Self::get_app_dir().join("config.json")
    }

    /// Persists user-configured server URL to ~/.config/gpui_telegram/config.json.
    pub fn save_server_url(raw_url: &str) -> Result<String, std::io::Error> {
        let normalized = Self::normalize_url(raw_url);
        let dir = Self::get_app_dir();
        fs::create_dir_all(&dir)?;
        let config_path = Self::get_config_path();
        let mut existing = if config_path.is_file() {
            fs::read_to_string(&config_path)
                .ok()
                .and_then(|s| serde_json::from_str::<UserConfigFile>(&s).ok())
                .unwrap_or_default()
        } else {
            UserConfigFile::default()
        };
        existing.server_url = Some(normalized.clone());
        let json = serde_json::to_string_pretty(&existing)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        fs::write(&config_path, json.as_bytes())?;
        Ok(normalized)
    }

    /// Persists user-configured external residential proxy and egress guard policy to `<dir>/config.json`.
    pub fn save_egress_settings_in_dir(
        dir: &std::path::Path,
        residential_proxy: Option<&ResidentialProxyConfig>,
        egress_guard: Option<&EgressGuardConfig>,
    ) -> Result<(), std::io::Error> {
        fs::create_dir_all(dir)?;
        let config_path = dir.join("config.json");
        let mut root = if config_path.is_file() {
            fs::read_to_string(&config_path)
                .ok()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                .filter(|v| v.is_object())
                .unwrap_or_else(|| serde_json::json!({}))
        } else {
            serde_json::json!({})
        };
        if let Some(obj) = root.as_object_mut() {
            match residential_proxy {
                Some(res) => {
                    let val = serde_json::to_value(res)
                        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
                    obj.insert("residential_proxy".to_string(), val);
                }
                None => {
                    obj.remove("residential_proxy");
                }
            }
            if let Some(eg) = egress_guard {
                let val = serde_json::to_value(eg)
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
                obj.insert("egress_guard".to_string(), val);
            }
        }
        let json = serde_json::to_string_pretty(&root)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = dir.join(format!(".config.tmp.{}.{}", std::process::id(), seq));
        use std::io::Write;
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(json.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp_path, &config_path)?;
        Ok(())
    }

    pub fn save_egress_settings(
        residential_proxy: Option<&ResidentialProxyConfig>,
        egress_guard: Option<&EgressGuardConfig>,
    ) -> Result<(), std::io::Error> {
        let dir = Self::get_app_dir();
        Self::save_egress_settings_in_dir(&dir, residential_proxy, egress_guard)
    }

    /// Returns path to session persistence file (~/.config/gpui_telegram/session.json).
    pub fn get_session_path() -> PathBuf {
        Self::get_app_dir().join("session.json")
    }

    /// Returns `true` when two server URLs match after normalization (or when `stored_url` is empty).
    pub fn server_urls_match(stored_url: &str, active_url: &str) -> bool {
        let stored_trim = stored_url.trim();
        if stored_trim.is_empty() {
            return true;
        }
        Self::normalize_url(stored_trim).eq_ignore_ascii_case(&Self::normalize_url(active_url))
    }

    /// Persists session data atomically inside `dir/session.json` with strictly enforced POSIX 0600 mode.
    pub fn save_session_in_dir(
        dir: &std::path::Path,
        session: &StoredSession,
    ) -> Result<(), std::io::Error> {
        fs::create_dir_all(dir)?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }

        let target_path = dir.join("session.json");
        let counter = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tid_raw = format!("{:?}", std::thread::current().id());
        let tid = tid_raw
            .strip_prefix("ThreadId(")
            .and_then(|s| s.strip_suffix(')'))
            .unwrap_or(&tid_raw);
        let tmp_path = dir.join(format!(
            ".session.tmp.{}.{}.{}",
            std::process::id(),
            tid,
            counter
        ));

        let json = serde_json::to_string_pretty(session)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

        let write_result = (|| -> Result<(), std::io::Error> {
            use std::io::Write;

            let mut open_opts = fs::OpenOptions::new();
            open_opts.write(true).create(true).truncate(true);

            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                open_opts.mode(0o600); // Created atomically with 0600 permissions
            }

            let mut file = open_opts.open(&tmp_path)?;
            file.write_all(json.as_bytes())?;
            file.sync_all()?; // Flush to disk blocks
            drop(file);

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
            }

            fs::rename(&tmp_path, &target_path)?;
            Ok(())
        })();

        if let Err(e) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(e);
        }

        Ok(())
    }

    /// Persists session data atomically with strictly enforced POSIX 0600 mode at creation time.
    pub fn save_session(session: &StoredSession) -> Result<(), std::io::Error> {
        let dir = Self::get_app_dir();
        Self::save_session_in_dir(&dir, session)
    }

    /// Loads persisted session from `dir/session.json`.
    pub fn load_session_in_dir(dir: &std::path::Path) -> Option<StoredSession> {
        let path = dir.join("session.json");
        if path.is_file() {
            if let Ok(content) = fs::read_to_string(&path) {
                if let Ok(sess) = serde_json::from_str::<StoredSession>(&content) {
                    return Some(sess);
                }
            }
        }
        None
    }

    /// Clears persisted session file from `dir/session.json`.
    pub fn clear_session_in_dir(dir: &std::path::Path) {
        let path = dir.join("session.json");
        if path.is_file() {
            let _ = fs::remove_file(path);
        }
    }

    /// Returns path to secondary XDG Data Home session persistence file (~/.local/share/fabushi/session.json).
    pub fn get_xdg_data_session_path() -> PathBuf {
        if let Ok(data_home) = env::var("XDG_DATA_HOME").map(|s| s.trim().to_string()) {
            if !data_home.is_empty() {
                return PathBuf::from(data_home)
                    .join("gpui_telegram")
                    .join("session.json");
            }
        }
        if let Some(home) = Self::resolve_home_dir() {
            PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("gpui_telegram")
                .join("session.json")
        } else {
            PathBuf::from(".local")
                .join("share")
                .join("gpui_telegram")
                .join("session.json")
        }
    }

    /// Loads persisted session from ~/.config/gpui_telegram/session.json or ~/.local/share/gpui_telegram/session.json
    pub fn load_session() -> Option<StoredSession> {
        let candidates = [Self::get_session_path(), Self::get_xdg_data_session_path()];
        for path in candidates {
            if path.is_file() {
                if let Ok(content) = fs::read_to_string(&path) {
                    if let Ok(sess) = serde_json::from_str::<StoredSession>(&content) {
                        return Some(sess);
                    }
                }
            }
        }
        None
    }

    /// Clears any cached session from disk across primary and fallback locations.
    pub fn clear_session() {
        let p1 = Self::get_session_path();
        if p1.is_file() {
            let _ = fs::remove_file(p1);
        }
        let p2 = Self::get_xdg_data_session_path();
        if p2.is_file() {
            let _ = fs::remove_file(p2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_url_normalization() {
        assert_eq!(
            ClientConfig::normalize_url("34.46.77.133:8080"),
            "http://34.46.77.133:8080"
        );
        assert_eq!(
            ClientConfig::normalize_url("http://34.46.77.133:8080/"),
            "http://34.46.77.133:8080"
        );
        assert_eq!(
            ClientConfig::normalize_url("https://secure.example.com/api/"),
            "https://secure.example.com/api"
        );
    }

    #[test]
    fn test_cli_precedence() {
        let _env = CleanEnv::new();
        let args = vec![
            "gpui_telegram".to_string(),
            "--server-url".to_string(),
            "http://custom.cloud:8080".to_string(),
        ];
        let cfg = ClientConfig::resolve_with_args(&args);
        assert_eq!(cfg.server_url, "http://custom.cloud:8080");
        assert_eq!(cfg.config_source, ConfigSource::CliArgument);
    }

    #[test]
    fn test_cli_equals_syntax() {
        let _env = CleanEnv::new();
        let args = vec![
            "gpui_telegram".to_string(),
            "--server-url=http://custom-eq.cloud:8080/".to_string(),
        ];
        let cfg = ClientConfig::resolve_with_args(&args);
        assert_eq!(cfg.server_url, "http://custom-eq.cloud:8080");
        assert_eq!(cfg.config_source, ConfigSource::CliArgument);
    }

    #[test]
    fn test_cli_short_flag() {
        let _env = CleanEnv::new();
        let args = vec![
            "gpui_telegram".to_string(),
            "-s".to_string(),
            "http://short.cloud:8080".to_string(),
        ];
        let cfg = ClientConfig::resolve_with_args(&args);
        assert_eq!(cfg.server_url, "http://short.cloud:8080");
        assert_eq!(cfg.config_source, ConfigSource::CliArgument);
    }

    #[test]
    fn test_stored_session_serde() {
        let session = StoredSession {
            server_url: "http://34.46.77.133:8080".to_string(),
            user_id: 100077,
            username: "probe_user".to_string(),
            token: "sess_token_123.456".to_string(),
            session_id: "sess_123".to_string(),
            created_at_ms: 1762543098000,
        };
        let json = serde_json::to_string(&session).unwrap();
        let loaded: StoredSession = serde_json::from_str(&json).unwrap();
        assert_eq!(session, loaded);
    }

    #[test]
    fn test_cli_empty_url_falls_through() {
        let _env = CleanEnv::new();
        let args = vec![
            "gpui_telegram".to_string(),
            "--server-url".to_string(),
            "".to_string(),
        ];
        let cfg = ClientConfig::resolve_with_args(&args);
        assert_eq!(cfg.server_url, DEFAULT_SERVER_URL);
        assert_eq!(cfg.config_source, ConfigSource::DefaultFallback);
    }

    #[test]
    fn test_cli_whitespace_url_falls_through() {
        let _env = CleanEnv::new();
        let args = vec!["gpui_telegram".to_string(), "--server-url=   ".to_string()];
        let cfg = ClientConfig::resolve_with_args(&args);
        assert_eq!(cfg.server_url, DEFAULT_SERVER_URL);
        assert_eq!(cfg.config_source, ConfigSource::DefaultFallback);
    }

    static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct EnvGuard {
        key: &'static str,
        prev: Option<String>,
    }

    impl EnvGuard {
        fn capture(key: &'static str) -> Self {
            Self {
                key,
                prev: env::var(key).ok(),
            }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.prev {
                    Some(val) => env::set_var(self.key, val),
                    None => env::remove_var(self.key),
                }
            }
        }
    }

    /// Serializes with the env-mutating tests and hides any ambient server URL or saved config.
    /// Field order matters: variables are restored before the lock is released.
    struct CleanEnv {
        _guards: [EnvGuard; 3],
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl CleanEnv {
        fn new() -> Self {
            let lock = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let guards = [
                EnvGuard::capture("GPUI_TELEGRAM_SERVER_URL"),
                EnvGuard::capture("FABUSHI_SERVER_URL"),
                EnvGuard::capture("GPUI_TELEGRAM_CONFIG_DIR"),
            ];
            let empty_dir =
                env::temp_dir().join(format!("fabushi_clean_env_{}", std::process::id()));
            unsafe {
                env::remove_var("GPUI_TELEGRAM_SERVER_URL");
                env::remove_var("FABUSHI_SERVER_URL");
                env::set_var("GPUI_TELEGRAM_CONFIG_DIR", &empty_dir);
            }
            Self {
                _guards: guards,
                _lock: lock,
            }
        }
    }

    #[test]
    fn test_app_dir_gpui_telegram_config_dir_override() {
        // Pure helper precedence and trimming checks
        assert_eq!(
            ClientConfig::resolve_app_dir(Some("  /custom/gpui-cfg  "), Some("/Users/alice")),
            PathBuf::from("/custom/gpui-cfg")
        );
        assert_eq!(
            ClientConfig::resolve_app_dir(Some("   "), Some("/Users/alice")),
            PathBuf::from("/Users/alice/.config/gpui_telegram")
        );
        assert_eq!(
            ClientConfig::resolve_app_dir(None, None),
            PathBuf::from(".config/gpui_telegram")
        );

        // Live environment variable override check on ClientConfig::get_app_dir()
        let _lock = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = EnvGuard::capture("GPUI_TELEGRAM_CONFIG_DIR");

        let override_dir = env::temp_dir().join(format!(
            "gpui_telegram_config_override_{}",
            std::process::id()
        ));
        let padded = format!("  {}  ", override_dir.display());
        unsafe {
            env::set_var("GPUI_TELEGRAM_CONFIG_DIR", &padded);
        }

        assert_eq!(ClientConfig::get_app_dir(), override_dir);
        assert_eq!(
            ClientConfig::get_config_path(),
            override_dir.join("config.json")
        );
        assert_eq!(
            ClientConfig::get_session_path(),
            override_dir.join("session.json")
        );

        unsafe {
            env::set_var("GPUI_TELEGRAM_CONFIG_DIR", "   ");
        }
        let expected_fallback =
            ClientConfig::resolve_app_dir(None, ClientConfig::resolve_home_dir().as_deref());
        assert_eq!(ClientConfig::get_app_dir(), expected_fallback);
    }

    #[test]
    fn test_app_dir_falls_back_to_userprofile_when_home_unset() {
        let _lock = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _g_cfg = EnvGuard::capture("GPUI_TELEGRAM_CONFIG_DIR");
        let _g_home = EnvGuard::capture("HOME");
        let _g_up = EnvGuard::capture("USERPROFILE");
        let _g_xdg = EnvGuard::capture("XDG_DATA_HOME");

        let fake_profile =
            env::temp_dir().join(format!("fabushi_win_userprofile_{}", std::process::id()));
        unsafe {
            env::remove_var("GPUI_TELEGRAM_CONFIG_DIR");
            env::remove_var("HOME");
            env::remove_var("XDG_DATA_HOME");
            env::set_var("USERPROFILE", &fake_profile);
        }

        assert_eq!(
            ClientConfig::get_app_dir(),
            fake_profile.join(".config").join("gpui_telegram")
        );
        assert_eq!(
            ClientConfig::get_xdg_data_session_path(),
            fake_profile
                .join(".local")
                .join("share")
                .join("gpui_telegram")
                .join("session.json")
        );
    }

    #[test]
    fn test_default_server_url_is_self_hosted_https() {
        assert_eq!(DEFAULT_SERVER_URL, "https://connect.ombhrum.com");
        assert_eq!(
            ClientConfig::default().server_url,
            "https://connect.ombhrum.com"
        );
    }

    #[test]
    fn test_fabushi_server_url_env_fallback() {
        let _lock = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _g1 = EnvGuard::capture("GPUI_TELEGRAM_SERVER_URL");
        let _g2 = EnvGuard::capture("FABUSHI_SERVER_URL");
        let _g3 = EnvGuard::capture("GPUI_TELEGRAM_CONFIG_DIR");
        let tmp = env::temp_dir().join(format!("fabushi_env_fallback_{}", std::process::id()));
        unsafe {
            env::remove_var("GPUI_TELEGRAM_SERVER_URL");
            env::set_var("FABUSHI_SERVER_URL", "https://selfhosted.example.org/");
            env::set_var("GPUI_TELEGRAM_CONFIG_DIR", &tmp);
        }
        let cfg = ClientConfig::resolve_with_args(&["app".into()]);
        assert_eq!(cfg.server_url, "https://selfhosted.example.org");
        assert_eq!(cfg.config_source, ConfigSource::EnvironmentVariable);
    }

    #[test]
    fn test_ca_cert_path_cli_and_env_precedence() {
        let _lock = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _g1 = EnvGuard::capture("FABUSHI_CA_CERT_FILE");
        let _g2 = EnvGuard::capture("GPUI_TELEGRAM_CA_CERT_FILE");
        let _g3 = EnvGuard::capture("GPUI_TELEGRAM_CONFIG_DIR");
        let tmp = env::temp_dir().join(format!("fabushi_ca_cfg_{}", std::process::id()));
        unsafe {
            env::set_var("GPUI_TELEGRAM_CONFIG_DIR", &tmp);
            env::set_var("FABUSHI_CA_CERT_FILE", "/etc/ssl/certs/env-ca.pem");
            env::remove_var("GPUI_TELEGRAM_CA_CERT_FILE");
        }
        let env_cfg = ClientConfig::resolve_with_args(&["app".into()]);
        assert_eq!(
            env_cfg.ca_cert_path.as_deref(),
            Some("/etc/ssl/certs/env-ca.pem")
        );

        let cli_cfg = ClientConfig::resolve_with_args(&[
            "app".into(),
            "--ca-cert-file=/etc/ssl/certs/cli-ca.pem".into(),
        ]);
        assert_eq!(
            cli_cfg.ca_cert_path.as_deref(),
            Some("/etc/ssl/certs/cli-ca.pem")
        );
    }
}

#[cfg(test)]
mod beta_channel_isolation_tests {
    use super::*;

    #[test]
    fn prerelease_version_detection_and_side_by_side_data_dir() {
        assert!(!ClientConfig::is_prerelease_version("2.72.0"));
        assert!(!ClientConfig::is_prerelease_version("3.0.0"));
        assert!(ClientConfig::is_prerelease_version("3.0.0-beta.4"));
        assert!(ClientConfig::is_prerelease_version("3.0.0-rc.1"));

        let stable = ClientConfig::resolve_app_dir_for_channel(None, Some("/tmp/user"), false);
        let beta = ClientConfig::resolve_app_dir_for_channel(None, Some("/tmp/user"), true);
        assert_eq!(stable, PathBuf::from("/tmp/user/.config/gpui_telegram"));
        assert_eq!(beta, PathBuf::from("/tmp/user/.config/gpui_telegram_beta"));
        assert_ne!(stable, beta);

        let custom = ClientConfig::resolve_app_dir_for_channel(
            Some("/tmp/custom_dir"),
            Some("/tmp/user"),
            true,
        );
        assert_eq!(custom, PathBuf::from("/tmp/custom_dir"));
    }
}
