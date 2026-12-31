use serde::{Deserialize, Serialize};

pub const DEFAULT_PUBLIC_BASE_URL: &str = "https://connect.ombhrum.com";
pub const DEFAULT_WEBAUTHN_RP_ID: &str = "connect.ombhrum.com";
pub const DEFAULT_WEBAUTHN_ORIGIN: &str = "https://connect.ombhrum.com";
pub const DEFAULT_MAX_UPLOAD_BYTES: usize = 50 * 1024 * 1024; // 50 MiB

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub database_url: String,
    pub media_storage_path: String,
    pub session_timeout_secs: u64,
    pub ws_heartbeat_interval_secs: u64,
    pub ws_inactivity_timeout_secs: u64,
    #[serde(default = "default_agent_model")]
    pub default_agent_model: String,
    #[serde(default)]
    pub allow_deterministic_bot_fallback: bool,
    #[serde(default = "default_public_base_url")]
    pub public_base_url: String,
    #[serde(default = "default_webauthn_rp_id")]
    pub webauthn_rp_id: String,
    #[serde(default = "default_webauthn_origin")]
    pub webauthn_origin: String,
    #[serde(default)]
    pub expose_debug_otp: bool,
    #[serde(default)]
    pub ssrf_allow_private_nets: bool,
    #[serde(default)]
    pub stun_urls: Vec<String>,
    #[serde(default)]
    pub turn_urls: Vec<String>,
    #[serde(default)]
    pub turn_secret: Option<String>,
    #[serde(default)]
    pub cloudflare_turn_key_id: Option<String>,
    #[serde(default)]
    pub cloudflare_turn_api_token: Option<String>,
    #[serde(default = "default_cloudflare_turn_ttl_secs")]
    pub cloudflare_turn_ttl_secs: u64,
    #[serde(default = "default_tantivy_writer_heap_mb")]
    pub tantivy_writer_heap_mb: usize,
    #[serde(default = "default_log_format")]
    pub log_format: String,
    #[serde(default = "default_rate_limit_rps")]
    pub rate_limit_rps: u32,
    #[serde(default = "default_rate_limit_burst")]
    pub rate_limit_burst: u32,
    #[serde(default = "default_max_upload_bytes")]
    pub max_upload_bytes: usize,
    /// Forces strict server-side live official AI moderation even in `:memory:` mode.
    /// Always `true` in production (`ServerConfig::from_env()` and all file-backed DBs).
    #[serde(skip)]
    pub require_live_moderation: bool,
}

fn default_agent_model() -> String {
    "deepseek-flash".into()
}

fn default_public_base_url() -> String {
    DEFAULT_PUBLIC_BASE_URL.into()
}

fn default_webauthn_rp_id() -> String {
    DEFAULT_WEBAUTHN_RP_ID.into()
}

fn default_webauthn_origin() -> String {
    DEFAULT_WEBAUTHN_ORIGIN.into()
}

fn default_log_format() -> String {
    "pretty".into()
}

fn default_rate_limit_rps() -> u32 {
    100
}

fn default_rate_limit_burst() -> u32 {
    200
}

fn default_max_upload_bytes() -> usize {
    DEFAULT_MAX_UPLOAD_BYTES
}

fn default_cloudflare_turn_ttl_secs() -> u64 {
    43_200
}

fn default_tantivy_writer_heap_mb() -> usize {
    50
}

fn parse_env_bool(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn legacy_hide_debug_code_active() -> bool {
    std::env::var("GPUI_HIDE_DEBUG_CODE")
        .ok()
        .map(|v| {
            let t = v.trim();
            !t.is_empty() && !t.eq_ignore_ascii_case("0") && !t.eq_ignore_ascii_case("false")
        })
        .unwrap_or(false)
}

fn parse_csv_env(multi_key: &str, single_key: &str) -> Vec<String> {
    if let Ok(raw) = std::env::var(multi_key) {
        let items: Vec<String> = raw
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if !items.is_empty() {
            return items;
        }
    }
    if let Ok(raw) = std::env::var(single_key) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return vec![trimmed.to_string()];
        }
    }
    Vec::new()
}

fn derive_rp_id_from_base_url(base_url: &str) -> String {
    url::Url::parse(base_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| DEFAULT_WEBAUTHN_RP_ID.to_string())
}

fn derive_origin_from_base_url(base_url: &str) -> String {
    if let Ok(u) = url::Url::parse(base_url) {
        if let Some(host) = u.host_str() {
            return match u.port() {
                Some(port) => format!("{}://{}:{}", u.scheme(), host, port),
                None => format!("{}://{}", u.scheme(), host),
            };
        }
    }
    DEFAULT_WEBAUTHN_ORIGIN.to_string()
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: 8080,
            database_url: ":memory:".into(),
            media_storage_path: "data/media".into(),
            session_timeout_secs: 30 * 24 * 3600, // 30 days
            ws_heartbeat_interval_secs: 30,
            ws_inactivity_timeout_secs: 150,
            default_agent_model: default_agent_model(),
            allow_deterministic_bot_fallback: false,
            public_base_url: default_public_base_url(),
            webauthn_rp_id: default_webauthn_rp_id(),
            webauthn_origin: default_webauthn_origin(),
            expose_debug_otp: false,
            ssrf_allow_private_nets: false,
            stun_urls: Vec::new(),
            turn_urls: Vec::new(),
            turn_secret: None,
            cloudflare_turn_key_id: None,
            cloudflare_turn_api_token: None,
            cloudflare_turn_ttl_secs: default_cloudflare_turn_ttl_secs(),
            tantivy_writer_heap_mb: default_tantivy_writer_heap_mb(),
            log_format: default_log_format(),
            rate_limit_rps: default_rate_limit_rps(),
            rate_limit_burst: default_rate_limit_burst(),
            max_upload_bytes: default_max_upload_bytes(),
            require_live_moderation: false,
        }
    }
}

impl ServerConfig {
    /// Returns `true` when server-side live official AI moderation MUST run fail-closed.
    /// Always `true` in production (`ServerConfig::from_env()` sets `require_live_moderation = true`,
    /// and any persistent non-temp DB path enforces live moderation).
    pub fn enforces_live_moderation(&self) -> bool {
        if self.require_live_moderation {
            return true;
        }
        if self.is_in_memory() {
            return false;
        }
        let raw = self
            .database_url
            .strip_prefix("sqlite://")
            .unwrap_or(&self.database_url);
        let temp_dir = std::env::temp_dir();
        let db = std::path::Path::new(raw);
        !db.starts_with(&temp_dir) && !raw.starts_with("/tmp/") && !raw.starts_with("/var/folders/")
    }

    /// Loads environment variables from standard `.env` files if not already present
    /// in the process environment. Called from `main.rs` (kept separate from `from_env`
    /// so unit tests stay isolated).
    pub fn load_dotenv_files() {
        let candidates = [
            ".env",
            "inherited/fabushi-backend/ai-backend/.env",
            "/opt/fabushi/gpui-server/.env",
            "/opt/fabushi/ai-backend/.env",
            "/opt/fabushi/.env",
            "/opt/dacheng-ai/.env",
        ];
        for path in candidates {
            let Ok(raw) = std::fs::read_to_string(path) else {
                continue;
            };
            for line in raw.lines() {
                let mut trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                if let Some(rest) = trimmed.strip_prefix("export ") {
                    trimmed = rest.trim_start();
                }
                let Some((k, v)) = trimmed.split_once('=') else {
                    continue;
                };
                let key = k.trim();
                if key.is_empty() {
                    continue;
                }
                let mut val = v.trim();
                if (val.starts_with('"') && val.ends_with('"') && val.len() >= 2)
                    || (val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2)
                {
                    val = &val[1..val.len() - 1];
                }
                let already_set = std::env::var(key)
                    .map(|existing| !existing.trim().is_empty())
                    .unwrap_or(false);
                if !already_set {
                    unsafe {
                        std::env::set_var(key, val);
                    }
                }
            }
        }
    }

    /// Read server configuration from environment variables with sensible defaults.
    /// When DATABASE_URL is unset, defaults to physical storage "sqlite://data/gpui_telegram.db"
    /// for production and standalone daemon execution.
    pub fn from_env() -> Self {
        let mut config = Self::default();
        // Production/daemon mode ALWAYS enforces live official AI moderation fail-closed.
        config.require_live_moderation = true;
        // Default bind host in daemon mode is 0.0.0.0 unless HOST explicitly overrides it
        config.host = std::env::var("HOST")
            .ok()
            .map(|h| h.trim().to_string())
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| "0.0.0.0".into());

        if let Ok(port_str) = std::env::var("PORT") {
            let trimmed = port_str.trim();
            if !trimmed.is_empty() {
                match trimmed.parse::<u16>() {
                    Ok(port) => config.port = port,
                    Err(err) => tracing::warn!(
                        env_key = "PORT",
                        raw_value = %trimmed,
                        phase = "config_parse",
                        error_code = "invalid_env_u16",
                        error = %err,
                        "Ignoring invalid PORT env var; keeping default"
                    ),
                }
            }
        }
        let db_url = std::env::var("DATABASE_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "sqlite://data/gpui_telegram.db".into());
        config.database_url = db_url;

        if let Ok(media_path) = std::env::var("MEDIA_STORAGE_PATH") {
            let media_trimmed = media_path.trim();
            if !media_trimmed.is_empty() {
                config.media_storage_path = media_trimmed.to_string();
            }
        }
        if let Ok(model) = std::env::var("DEFAULT_AGENT_MODEL") {
            let model_trimmed = model.trim();
            if !model_trimmed.is_empty() {
                config.default_agent_model = model_trimmed.to_string();
            }
        }
        if let Ok(base) = std::env::var("PUBLIC_BASE_URL") {
            let trimmed = base.trim().trim_end_matches('/');
            if !trimmed.is_empty() {
                config.public_base_url = trimmed.to_string();
            }
        }
        config.webauthn_rp_id = std::env::var("WEBAUTHN_RP_ID")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| derive_rp_id_from_base_url(&config.public_base_url));
        config.webauthn_origin = std::env::var("WEBAUTHN_ORIGIN")
            .ok()
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| derive_origin_from_base_url(&config.public_base_url));

        if let Ok(expose) =
            std::env::var("FABUSHI_EXPOSE_DEBUG_OTP").or_else(|_| std::env::var("GPUI_EXPOSE_DEBUG_OTP"))
        {
            config.expose_debug_otp = parse_env_bool(&expose);
        }
        if legacy_hide_debug_code_active() {
            config.expose_debug_otp = false;
        }
        if let Ok(allow) = std::env::var("SSRF_ALLOW_PRIVATE_NETS") {
            config.ssrf_allow_private_nets = parse_env_bool(&allow);
        }
        config.stun_urls = parse_csv_env("STUN_URLS", "STUN_URL");
        config.turn_urls = parse_csv_env("TURN_URLS", "TURN_URL");
        config.turn_secret = std::env::var("TURN_SECRET")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        config.cloudflare_turn_key_id = std::env::var("CLOUDFLARE_TURN_KEY_ID")
            .or_else(|_| std::env::var("TURN_KEY_ID"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        config.cloudflare_turn_api_token = std::env::var("CLOUDFLARE_TURN_API_TOKEN")
            .or_else(|_| std::env::var("TURN_KEY_API_TOKEN"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if let Ok(ttl) = std::env::var("CLOUDFLARE_TURN_TTL_SECS") {
            let trimmed = ttl.trim();
            if !trimmed.is_empty() {
                match trimmed.parse::<u64>() {
                    Ok(v) if (60..=172_800).contains(&v) => config.cloudflare_turn_ttl_secs = v,
                    _ => tracing::warn!(
                        env_key = "CLOUDFLARE_TURN_TTL_SECS",
                        raw_value = %trimmed,
                        phase = "config_parse",
                        error_code = "invalid_env_u64",
                        "Ignoring out-of-range CLOUDFLARE_TURN_TTL_SECS (expected 60..=172800)"
                    ),
                }
            }
        }
        if let Ok(mb) = std::env::var("FABUSHI_TANTIVY_WRITER_MB") {
            let trimmed = mb.trim();
            if !trimmed.is_empty() {
                match trimmed.parse::<usize>() {
                    Ok(v) if (15..=256).contains(&v) => config.tantivy_writer_heap_mb = v,
                    _ => tracing::warn!(
                        env_key = "FABUSHI_TANTIVY_WRITER_MB",
                        raw_value = %trimmed,
                        phase = "config_parse",
                        error_code = "invalid_env_usize",
                        "Ignoring out-of-range FABUSHI_TANTIVY_WRITER_MB (expected 15..=256)"
                    ),
                }
            }
        }

        if let Ok(fmt) =
            std::env::var("FABUSHI_LOG_FORMAT").or_else(|_| std::env::var("LOG_FORMAT"))
        {
            let trimmed = fmt.trim();
            if !trimmed.is_empty() {
                config.log_format = trimmed.to_ascii_lowercase();
            }
        }
        if let Ok(rps) = std::env::var("RATE_LIMIT_RPS") {
            let trimmed = rps.trim();
            if !trimmed.is_empty() {
                match trimmed.parse::<u32>() {
                    Ok(v) => config.rate_limit_rps = v,
                    Err(err) => tracing::warn!(
                        env_key = "RATE_LIMIT_RPS",
                        raw_value = %trimmed,
                        phase = "config_parse",
                        error_code = "invalid_env_u32",
                        error = %err,
                        "Ignoring invalid RATE_LIMIT_RPS env var; keeping default"
                    ),
                }
            }
        }
        if let Ok(burst) = std::env::var("RATE_LIMIT_BURST") {
            let trimmed = burst.trim();
            if !trimmed.is_empty() {
                match trimmed.parse::<u32>() {
                    Ok(v) => config.rate_limit_burst = v,
                    Err(err) => tracing::warn!(
                        env_key = "RATE_LIMIT_BURST",
                        raw_value = %trimmed,
                        phase = "config_parse",
                        error_code = "invalid_env_u32",
                        error = %err,
                        "Ignoring invalid RATE_LIMIT_BURST env var; keeping default"
                    ),
                }
            }
        }
        if let Ok(max_bytes) = std::env::var("MAX_UPLOAD_BYTES") {
            let trimmed = max_bytes.trim();
            if !trimmed.is_empty() {
                match trimmed.parse::<usize>() {
                    Ok(v) if v > 0 => config.max_upload_bytes = v,
                    _ => tracing::warn!(
                        env_key = "MAX_UPLOAD_BYTES",
                        raw_value = %trimmed,
                        phase = "config_parse",
                        error_code = "invalid_env_usize",
                        "Ignoring invalid or zero MAX_UPLOAD_BYTES env var; keeping default"
                    ),
                }
            }
        }
        config
    }

    /// Fails fast at startup if any critical server configuration field is invalid,
    /// returning an actionable fix hint (never including secrets).
    pub fn validate(&self) -> Result<(), String> {
        if self.host.trim().is_empty() {
            return Err(
                "Invalid ServerConfig: `host` cannot be empty. Fix: set HOST=127.0.0.1 or HOST=0.0.0.0"
                    .into(),
            );
        }
        if self.database_url.trim().is_empty() {
            return Err(
                "Invalid ServerConfig: `database_url` cannot be empty. Fix: set DATABASE_URL=sqlite://data/gpui_telegram.db or `:memory:`"
                    .into(),
            );
        }
        if !self.is_in_memory() && self.resolve_db_path().is_empty() {
            return Err(format!(
                "Invalid ServerConfig: `database_url` (`{}`) resolves to an empty SQLite file path. Fix: use `sqlite://data/gpui_telegram.db` or `:memory:`",
                self.database_url
            ));
        }
        let base = self.public_base_url.trim();
        if !base.is_empty() {
            let parsed = url::Url::parse(base).map_err(|e| {
                format!(
                    "Invalid ServerConfig: `public_base_url` (`{base}`) is not a valid URL ({e}). Fix: set PUBLIC_BASE_URL=https://your-domain.example"
                )
            })?;
            if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
                return Err(format!(
                    "Invalid ServerConfig: `public_base_url` (`{base}`) must use http:// or https:// with a host. Fix: set PUBLIC_BASE_URL=https://your-domain.example"
                ));
            }
        }
        if !matches!(self.log_format.trim(), "pretty" | "json") {
            return Err(format!(
                "Invalid ServerConfig: unsupported `log_format` (`{}`). Fix: set FABUSHI_LOG_FORMAT=pretty or FABUSHI_LOG_FORMAT=json",
                self.log_format
            ));
        }
        if self.max_upload_bytes == 0 {
            return Err(
                "Invalid ServerConfig: `max_upload_bytes` must be > 0. Fix: set MAX_UPLOAD_BYTES=52428800 (50 MiB)"
                    .into(),
            );
        }
        if self.ws_heartbeat_interval_secs == 0 || self.ws_inactivity_timeout_secs == 0 {
            return Err(
                "Invalid ServerConfig: WebSocket heartbeat/inactivity timeouts must be > 0 seconds."
                    .into(),
            );
        }
        if !self.turn_urls.is_empty() && !self.static_turn_enabled() && !self.cloudflare_turn_enabled() {
            tracing::warn!(
                phase = "config_validate",
                error_code = "turn_secret_missing",
                "TURN_URLS configured without TURN_SECRET; TURN relay credentials remain disabled"
            );
        }
        let has_cf_id = self
            .cloudflare_turn_key_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let has_cf_tok = self
            .cloudflare_turn_api_token
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        if has_cf_id ^ has_cf_tok {
            tracing::warn!(
                phase = "config_validate",
                error_code = "cloudflare_turn_partial_config",
                "Set both CLOUDFLARE_TURN_KEY_ID and CLOUDFLARE_TURN_API_TOKEN to enable Cloudflare Realtime TURN"
            );
        }
        Ok(())
    }

    pub fn normalized_public_base_url(&self) -> &str {
        let trimmed = self.public_base_url.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            DEFAULT_PUBLIC_BASE_URL
        } else {
            trimmed
        }
    }

    pub fn should_expose_debug_otp(&self) -> bool {
        if legacy_hide_debug_code_active() {
            return false;
        }
        self.expose_debug_otp
    }

    pub fn cloudflare_turn_enabled(&self) -> bool {
        self.cloudflare_turn_key_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            && self
                .cloudflare_turn_api_token
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
    }

    pub fn static_turn_enabled(&self) -> bool {
        !self.turn_urls.is_empty()
            && self
                .turn_secret
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
    }

    pub fn turn_enabled(&self) -> bool {
        self.cloudflare_turn_enabled() || self.static_turn_enabled()
    }

    pub fn turn_provider_name(&self) -> &'static str {
        if self.cloudflare_turn_enabled() {
            "cloudflare_realtime"
        } else if self.static_turn_enabled() {
            "coturn"
        } else {
            "disabled"
        }
    }

    pub fn tantivy_writer_heap_bytes(&self) -> usize {
        self.tantivy_writer_heap_mb
            .clamp(15, 256)
            .saturating_mul(1_000_000)
    }

    /// Returns true only when `database_url` explicitly opts into in-memory SQLite
    /// (`":memory:"`, `"sqlite::memory:"`, or `"sqlite://:memory:"`).
    /// Empty or whitespace-only URLs and bare scheme prefixes (`"sqlite://"`, `"sqlite:"`)
    /// are NOT treated as in-memory mode.
    pub fn is_in_memory(&self) -> bool {
        matches!(
            self.database_url.trim(),
            ":memory:" | "sqlite::memory:" | "sqlite://:memory:"
        )
    }

    /// Resolves SQLite URI schemes (e.g. "sqlite://path" -> "path")
    pub fn resolve_db_path(&self) -> &str {
        let trimmed = self.database_url.trim();
        if let Some(stripped) = trimmed.strip_prefix("sqlite://") {
            stripped.trim()
        } else if let Some(stripped) = trimmed.strip_prefix("sqlite:") {
            stripped.trim()
        } else {
            trimmed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_config_validate_fails_fast_with_actionable_hints() {
        assert!(ServerConfig::default().validate().is_ok());

        let mut bad_fmt = ServerConfig::default();
        bad_fmt.log_format = "xml".into();
        let err = bad_fmt.validate().expect_err("invalid log_format must fail");
        assert!(err.contains("FABUSHI_LOG_FORMAT"));

        let mut bad_url = ServerConfig::default();
        bad_url.public_base_url = "ftp://example.com".into();
        let err = bad_url.validate().expect_err("ftp base url must fail");
        assert!(err.contains("PUBLIC_BASE_URL"));

        let mut bad_db = ServerConfig::default();
        bad_db.database_url = "sqlite://".into();
        let err = bad_db.validate().expect_err("bare sqlite:// must fail");
        assert!(err.contains("DATABASE_URL") || err.contains("sqlite://"));
    }

    #[test]
    fn cloudflare_realtime_turn_and_tantivy_budget_helpers_behave_deterministically() {
        let mut cfg = ServerConfig::default();
        assert!(!cfg.turn_enabled());
        assert_eq!(cfg.turn_provider_name(), "disabled");
        assert_eq!(cfg.tantivy_writer_heap_bytes(), 50_000_000);

        cfg.tantivy_writer_heap_mb = 4;
        assert_eq!(cfg.tantivy_writer_heap_bytes(), 15_000_000);
        cfg.tantivy_writer_heap_mb = 512;
        assert_eq!(cfg.tantivy_writer_heap_bytes(), 256_000_000);

        cfg.turn_urls = vec!["turn:turn.example.com:3478".into()];
        cfg.turn_secret = Some("secret".into());
        assert!(cfg.turn_enabled());
        assert_eq!(cfg.turn_provider_name(), "coturn");

        cfg.cloudflare_turn_key_id = Some("key_123".into());
        cfg.cloudflare_turn_api_token = Some("k1_secret".into());
        assert!(cfg.cloudflare_turn_enabled());
        assert!(cfg.turn_enabled());
        assert_eq!(cfg.turn_provider_name(), "cloudflare_realtime");
    }
}
