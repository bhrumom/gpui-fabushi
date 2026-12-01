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
    #[serde(default = "default_log_format")]
    pub log_format: String,
    #[serde(default = "default_rate_limit_rps")]
    pub rate_limit_rps: u32,
    #[serde(default = "default_rate_limit_burst")]
    pub rate_limit_burst: u32,
    #[serde(default = "default_max_upload_bytes")]
    pub max_upload_bytes: usize,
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
            ws_inactivity_timeout_secs: 60,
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
            log_format: default_log_format(),
            rate_limit_rps: default_rate_limit_rps(),
            rate_limit_burst: default_rate_limit_burst(),
            max_upload_bytes: default_max_upload_bytes(),
        }
    }
}

impl ServerConfig {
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
        // Default bind host in daemon mode is 0.0.0.0 unless HOST explicitly overrides it
        config.host = std::env::var("HOST")
            .ok()
            .map(|h| h.trim().to_string())
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| "0.0.0.0".into());

        if let Ok(port_str) = std::env::var("PORT") {
            if let Ok(port) = port_str.trim().parse::<u16>() {
                config.port = port;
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

        if let Ok(expose) = std::env::var("GPUI_EXPOSE_DEBUG_OTP") {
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

        if let Ok(fmt) = std::env::var("LOG_FORMAT") {
            let trimmed = fmt.trim();
            if !trimmed.is_empty() {
                config.log_format = trimmed.to_ascii_lowercase();
            }
        }
        if let Ok(rps) = std::env::var("RATE_LIMIT_RPS") {
            if let Ok(v) = rps.trim().parse::<u32>() {
                config.rate_limit_rps = v;
            }
        }
        if let Ok(burst) = std::env::var("RATE_LIMIT_BURST") {
            if let Ok(v) = burst.trim().parse::<u32>() {
                config.rate_limit_burst = v;
            }
        }
        if let Ok(max_bytes) = std::env::var("MAX_UPLOAD_BYTES") {
            if let Ok(v) = max_bytes.trim().parse::<usize>() {
                if v > 0 {
                    config.max_upload_bytes = v;
                }
            }
        }
        config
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

    pub fn turn_enabled(&self) -> bool {
        !self.turn_urls.is_empty()
            && self
                .turn_secret
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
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
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn test_server_config_default_is_in_memory() {
        let config = ServerConfig::default();
        assert_eq!(config.database_url, ":memory:");
        assert_eq!(config.resolve_db_path(), ":memory:");
        assert!(config.is_in_memory());
    }

    #[test]
    fn test_server_config_from_env_defaults_to_disk() {
        let _lock = ENV_LOCK.lock().unwrap();
        let old_val = std::env::var("DATABASE_URL").ok();
        unsafe {
            std::env::remove_var("DATABASE_URL");
        }

        let config = ServerConfig::from_env();
        assert_eq!(config.database_url, "sqlite://data/gpui_telegram.db");
        assert_eq!(config.resolve_db_path(), "data/gpui_telegram.db");
        assert!(!config.is_in_memory());

        if let Some(v) = old_val {
            unsafe {
                std::env::set_var("DATABASE_URL", v);
            }
        }
    }

    #[test]
    fn test_server_config_from_env_custom_database_url() {
        let _lock = ENV_LOCK.lock().unwrap();
        let old_val = std::env::var("DATABASE_URL").ok();
        unsafe {
            std::env::set_var("DATABASE_URL", "sqlite:///opt/fabushi/data/gpui_telegram.db");
        }

        let config = ServerConfig::from_env();
        assert_eq!(config.database_url, "sqlite:///opt/fabushi/data/gpui_telegram.db");
        assert_eq!(config.resolve_db_path(), "/opt/fabushi/data/gpui_telegram.db");
        assert!(!config.is_in_memory());

        if let Some(v) = old_val {
            unsafe {
                std::env::set_var("DATABASE_URL", v);
            }
        } else {
            unsafe {
                std::env::remove_var("DATABASE_URL");
            }
        }
    }

    #[test]
    fn test_resolve_db_path_schemes() {
        let mut config = ServerConfig::default();

        config.database_url = ":memory:".into();
        assert_eq!(config.resolve_db_path(), ":memory:");
        assert!(config.is_in_memory());

        config.database_url = "sqlite://:memory:".into();
        assert_eq!(config.resolve_db_path(), ":memory:");
        assert!(config.is_in_memory());

        config.database_url = "sqlite::memory:".into();
        assert_eq!(config.resolve_db_path(), ":memory:");
        assert!(config.is_in_memory());

        config.database_url = "sqlite://data/custom.db".into();
        assert_eq!(config.resolve_db_path(), "data/custom.db");
        assert!(!config.is_in_memory());

        config.database_url = "sqlite:data/custom.db".into();
        assert_eq!(config.resolve_db_path(), "data/custom.db");
        assert!(!config.is_in_memory());

        config.database_url = "data/custom.db".into();
        assert_eq!(config.resolve_db_path(), "data/custom.db");
        assert!(!config.is_in_memory());

        for malformed in ["", "   ", "sqlite://", "sqlite:", "sqlite://   ", "sqlite:   "] {
            config.database_url = malformed.into();
            assert!(!config.is_in_memory(), "Malformed URL '{}' must not be treated as in-memory", malformed);
            assert_eq!(config.resolve_db_path(), "");
        }
    }

    #[test]
    fn test_m1_self_hosted_and_security_config_defaults_and_env() {
        let _lock = ENV_LOCK.lock().unwrap();
        let def = ServerConfig::default();
        assert_eq!(def.host, "127.0.0.1");
        assert_eq!(def.public_base_url, "https://connect.ombhrum.com");
        assert_eq!(def.normalized_public_base_url(), "https://connect.ombhrum.com");
        assert_eq!(def.webauthn_rp_id, "connect.ombhrum.com");
        assert_eq!(def.webauthn_origin, "https://connect.ombhrum.com");
        assert!(!def.expose_debug_otp);
        assert!(!def.ssrf_allow_private_nets);
        assert!(!def.turn_enabled());
        assert_eq!(def.max_upload_bytes, 50 * 1024 * 1024);

        let keys = [
            "HOST",
            "PUBLIC_BASE_URL",
            "WEBAUTHN_RP_ID",
            "WEBAUTHN_ORIGIN",
            "GPUI_EXPOSE_DEBUG_OTP",
            "GPUI_HIDE_DEBUG_CODE",
            "SSRF_ALLOW_PRIVATE_NETS",
            "STUN_URLS",
            "TURN_URLS",
            "TURN_SECRET",
            "LOG_FORMAT",
        ];
        let saved: Vec<(&str, Option<String>)> = keys
            .iter()
            .map(|k| (*k, std::env::var(k).ok()))
            .collect();
        for k in keys {
            unsafe {
                std::env::remove_var(k);
            }
        }

        let unset_env = ServerConfig::from_env();
        assert_eq!(unset_env.host, "0.0.0.0");
        assert_eq!(unset_env.public_base_url, "https://connect.ombhrum.com");
        assert!(!unset_env.should_expose_debug_otp());
        assert!(!unset_env.ssrf_allow_private_nets);
        assert!(!unset_env.turn_enabled());

        unsafe {
            std::env::set_var("HOST", "127.0.0.1");
            std::env::set_var("PUBLIC_BASE_URL", "https://chat.example.org///");
            std::env::set_var("GPUI_EXPOSE_DEBUG_OTP", "true");
            std::env::set_var("SSRF_ALLOW_PRIVATE_NETS", "1");
            std::env::set_var("STUN_URLS", "stun:stun.example.org:3478");
            std::env::set_var("TURN_URLS", "turn:turn.example.org:3478?transport=udp,turns:turn.example.org:5349");
            std::env::set_var("TURN_SECRET", "top_secret_coturn");
            std::env::set_var("LOG_FORMAT", "JSON");
        }
        let configured = ServerConfig::from_env();
        assert_eq!(configured.host, "127.0.0.1");
        assert_eq!(configured.normalized_public_base_url(), "https://chat.example.org");
        assert_eq!(configured.webauthn_rp_id, "chat.example.org");
        assert_eq!(configured.webauthn_origin, "https://chat.example.org");
        assert!(configured.should_expose_debug_otp());
        assert!(configured.ssrf_allow_private_nets);
        assert!(configured.turn_enabled());
        assert_eq!(configured.stun_urls.len(), 1);
        assert_eq!(configured.turn_urls.len(), 2);
        assert_eq!(configured.log_format, "json");

        for (k, v) in saved {
            unsafe {
                if let Some(val) = v {
                    std::env::set_var(k, val);
                } else {
                    std::env::remove_var(k);
                }
            }
        }
    }
}

