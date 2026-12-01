//! Configuration types and `RELAY_*` environment variable loading for `atproto_relay`.

use std::net::IpAddr;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::error::{RelayError, RelayResult};

/// Default HTTP/WebSocket listen port matching upstream `indigo/cmd/relay`.
pub const DEFAULT_RELAY_PORT: u16 = 2470;

/// Default PLC directory base URL.
pub const DEFAULT_PLC_URL: &str = "https://plc.directory";

/// Default bounded outbox channel capacity for downstream `subscribeRepos` firehose consumers.
pub const DEFAULT_OUTBOX_MAX_BUFFER_SIZE: usize = 500;

/// Default bounded outbox channel capacity for Jetstream `/subscribe` consumers.
pub const DEFAULT_JETSTREAM_MAX_BUFFER_SIZE: usize = 500;

/// Per-host sliding-window ingestion rate limits (`per_sec`, `per_hour`, `per_day`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostRateLimits {
    pub per_sec: u64,
    pub per_hour: u64,
    pub per_day: u64,
}

impl HostRateLimits {
    /// Upstream baseline PDS limits (`50/s`, `2,500/h`, `20,000/d`).
    pub const fn baseline() -> Self {
        Self {
            per_sec: 50,
            per_hour: 2_500,
            per_day: 20_000,
        }
    }

    /// Upstream trusted PDS limits (`5,000/s`, `50,000,000/h`, `500,000,000/d`).
    pub const fn trusted() -> Self {
        Self {
            per_sec: 5_000,
            per_hour: 50_000_000,
            per_day: 500_000_000,
        }
    }
}

/// Runtime configuration for an AT Protocol Relay + Jetstream instance.
#[derive(Clone, Debug)]
pub struct RelayConfig {
    pub hostname: String,
    pub port: u16,
    pub admin_password: String,
    pub db_path: PathBuf,
    pub plc_url: String,
    pub dev_mode: bool,
    pub outbox_max_buffer_size: usize,
    pub jetstream_max_buffer_size: usize,
    pub zstd_dictionary: Option<Vec<u8>>,
    pub baseline_limits: HostRateLimits,
    pub trusted_limits: HostRateLimits,
    pub enforce_pds_host_match: bool,
}

impl RelayConfig {
    /// Loads configuration from `RELAY_*` process environment variables.
    pub fn from_env() -> RelayResult<Self> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Loads configuration from a custom environment variable lookup closure.
    pub fn from_lookup<F>(lookup: F) -> RelayResult<Self>
    where
        F: Fn(&str) -> Option<String>,
    {
        let dev_mode = parse_bool(lookup("RELAY_DEV_MODE").as_deref(), false);

        let hostname = lookup("RELAY_HOSTNAME")
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "localhost".to_owned());

        if !dev_mode && hostname.parse::<IpAddr>().is_ok() {
            return Err(RelayError::InvalidRequest(
                "RELAY_HOSTNAME must be a DNS hostname when RELAY_DEV_MODE is false".to_owned(),
            ));
        }

        let port = match lookup("RELAY_PORT") {
            Some(raw) if !raw.trim().is_empty() => raw.trim().parse::<u16>().map_err(|e| {
                RelayError::InvalidRequest(format!("invalid RELAY_PORT '{raw}': {e}"))
            })?,
            _ => DEFAULT_RELAY_PORT,
        };

        let admin_password = lookup("RELAY_ADMIN_PASSWORD")
            .filter(|s| !s.trim().is_empty())
            .or_else(|| dev_mode.then(|| "dev-relay-admin-password".to_owned()))
            .ok_or_else(|| {
                RelayError::InvalidRequest("RELAY_ADMIN_PASSWORD is required".to_owned())
            })?;

        let db_path = lookup("RELAY_DB_PATH")
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("./relay-data/relay.sqlite"));

        let plc_url = lookup("RELAY_PLC_URL")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_PLC_URL.to_owned());

        let outbox_max_buffer_size =
            parse_usize_env(lookup("RELAY_OUTBOX_MAX_BUFFER_SIZE"), DEFAULT_OUTBOX_MAX_BUFFER_SIZE)?;
        let jetstream_max_buffer_size = parse_usize_env(
            lookup("RELAY_JETSTREAM_MAX_BUFFER_SIZE"),
            DEFAULT_JETSTREAM_MAX_BUFFER_SIZE,
        )?;

        let zstd_dictionary = match lookup("RELAY_ZSTD_DICT_PATH").filter(|s| !s.trim().is_empty())
        {
            Some(path) => Some(std::fs::read(&path).map_err(|e| {
                RelayError::InvalidRequest(format!("failed to read RELAY_ZSTD_DICT_PATH '{path}': {e}"))
            })?),
            None => None,
        };

        let enforce_pds_host_match =
            parse_bool(lookup("RELAY_ENFORCE_PDS_HOST_MATCH").as_deref(), true);

        Ok(Self {
            hostname,
            port,
            admin_password,
            db_path,
            plc_url,
            dev_mode,
            outbox_max_buffer_size,
            jetstream_max_buffer_size,
            zstd_dictionary,
            baseline_limits: HostRateLimits::baseline(),
            trusted_limits: HostRateLimits::trusted(),
            enforce_pds_host_match,
        })
    }

    /// Creates a deterministic local test configuration backed by `db_path`.
    pub fn for_testing(db_path: PathBuf) -> Self {
        Self {
            hostname: "relay.test".to_owned(),
            port: 0,
            admin_password: "test-relay-admin-password".to_owned(),
            db_path,
            plc_url: DEFAULT_PLC_URL.to_owned(),
            dev_mode: true,
            outbox_max_buffer_size: DEFAULT_OUTBOX_MAX_BUFFER_SIZE,
            jetstream_max_buffer_size: DEFAULT_JETSTREAM_MAX_BUFFER_SIZE,
            zstd_dictionary: None,
            baseline_limits: HostRateLimits::baseline(),
            trusted_limits: HostRateLimits::trusted(),
            enforce_pds_host_match: true,
        }
    }
}

fn parse_bool(raw: Option<&str>, default: bool) -> bool {
    match raw.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("true") || v == "1" || v.eq_ignore_ascii_case("yes") => {
            true
        }
        Some(v) if v.eq_ignore_ascii_case("false") || v == "0" || v.eq_ignore_ascii_case("no") => {
            false
        }
        _ => default,
    }
}

fn parse_usize_env(raw: Option<String>, default: usize) -> RelayResult<usize> {
    match raw {
        Some(s) if !s.trim().is_empty() => {
            let parsed = s.trim().parse::<usize>().map_err(|e| {
                RelayError::InvalidRequest(format!("invalid numeric buffer size '{s}': {e}"))
            })?;
            Ok(parsed.max(1))
        }
        _ => Ok(default),
    }
}
