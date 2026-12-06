//! Configuration types and `PDS_*` environment variable loading for `atproto_pds`.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use atproto_core::syntax::Did;

use crate::error::{PdsError, PdsResult};

/// Default HTTP port matching upstream `bluesky-social/pds`.
pub const DEFAULT_PDS_PORT: u16 = 3000;

/// Default blob upload size limit (`300 MiB` = `314,572,800` bytes, matching upstream `sample.env`).
pub const DEFAULT_BLOB_UPLOAD_LIMIT: u64 = 314_572_800;

/// Default live WebSocket outbox buffer size per subscriber (matching upstream `pds/src/sequencer/outbox.ts`).
pub const DEFAULT_OUTBOX_MAX_BUFFER_SIZE: usize = 500;

/// Runtime configuration for a Personal Data Server instance.
#[derive(Clone, Debug)]
pub struct PdsConfig {
    pub hostname: String,
    pub port: u16,
    pub service_did: Did,
    pub public_url: String,
    pub jwt_secret: String,
    pub admin_password: String,
    pub plc_rotation_key_hex: Option<String>,
    pub data_directory: PathBuf,
    pub db_path: PathBuf,
    pub blobstore_disk_location: Option<PathBuf>,
    pub blob_upload_limit: u64,
    pub did_plc_url: Option<String>,
    pub bsky_app_view_url: Option<String>,
    pub bsky_app_view_did: Option<Did>,
    pub report_service_url: Option<String>,
    pub report_service_did: Option<Did>,
    pub crawlers: Vec<String>,
    pub invite_required: bool,
    pub available_user_domains: Vec<String>,
    pub dev_mode: bool,
    pub outbox_max_buffer_size: usize,
    /// Optional `did#serviceId` -> endpoint URL overrides for local service proxying and tests.
    pub local_service_endpoints: BTreeMap<String, String>,
}

impl PdsConfig {
    /// Loads configuration from standard `PDS_*` process environment variables.
    pub fn from_env() -> PdsResult<Self> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Loads configuration from a custom environment variable lookup closure.
    pub fn from_lookup<F>(lookup: F) -> PdsResult<Self>
    where
        F: Fn(&str) -> Option<String>,
    {
        let dev_mode = parse_bool(lookup("PDS_DEV_MODE").as_deref(), false);

        let hostname = lookup("PDS_HOSTNAME")
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .or_else(|| dev_mode.then(|| "localhost".to_owned()))
            .ok_or_else(|| PdsError::InvalidRequest("PDS_HOSTNAME is required".to_owned()))?;

        if !dev_mode && hostname.parse::<IpAddr>().is_ok() {
            return Err(PdsError::InvalidRequest(
                "PDS_HOSTNAME must be a DNS hostname, not a bare IP address".to_owned(),
            ));
        }

        let port = match lookup("PDS_PORT") {
            Some(raw) if !raw.trim().is_empty() => raw.trim().parse::<u16>().map_err(|e| {
                PdsError::InvalidRequest(format!("invalid PDS_PORT '{raw}': {e}"))
            })?,
            _ => DEFAULT_PDS_PORT,
        };

        let service_did_str = lookup("PDS_SERVICE_DID")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("did:web:{hostname}"));
        let service_did = Did::parse(&service_did_str)?;

        let public_url = lookup("PDS_PUBLIC_URL")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                if dev_mode {
                    format!("http://{hostname}:{port}")
                } else {
                    format!("https://{hostname}")
                }
            });

        let jwt_secret = lookup("PDS_JWT_SECRET")
            .filter(|s| !s.trim().is_empty())
            .or_else(|| dev_mode.then(|| "dev-pds-jwt-secret-change-in-production".to_owned()))
            .ok_or_else(|| PdsError::InvalidRequest("PDS_JWT_SECRET is required".to_owned()))?;

        let admin_password = lookup("PDS_ADMIN_PASSWORD")
            .filter(|s| !s.trim().is_empty())
            .or_else(|| dev_mode.then(|| "dev-pds-admin-password".to_owned()))
            .ok_or_else(|| {
                PdsError::InvalidRequest("PDS_ADMIN_PASSWORD is required".to_owned())
            })?;

        let plc_rotation_key_hex = lookup("PDS_PLC_ROTATION_KEY_K256_PRIVATE_KEY_HEX")
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());

        let data_directory = lookup("PDS_DATA_DIRECTORY")
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("./pds-data"));

        let db_path = lookup("PDS_DB_PATH")
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| data_directory.join("pds.sqlite"));

        let blobstore_disk_location = lookup("PDS_BLOBSTORE_DISK_LOCATION")
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);

        let blob_upload_limit = match lookup("PDS_BLOB_UPLOAD_LIMIT") {
            Some(raw) if !raw.trim().is_empty() => raw.trim().parse::<u64>().map_err(|e| {
                PdsError::InvalidRequest(format!("invalid PDS_BLOB_UPLOAD_LIMIT '{raw}': {e}"))
            })?,
            _ => DEFAULT_BLOB_UPLOAD_LIMIT,
        };

        let did_plc_url = lookup("PDS_DID_PLC_URL").filter(|s| !s.trim().is_empty());
        let bsky_app_view_url = lookup("PDS_BSKY_APP_VIEW_URL").filter(|s| !s.trim().is_empty());
        let bsky_app_view_did = match lookup("PDS_BSKY_APP_VIEW_DID") {
            Some(raw) if !raw.trim().is_empty() => Some(Did::parse(raw.trim())?),
            _ => None,
        };
        let report_service_url = lookup("PDS_REPORT_SERVICE_URL").filter(|s| !s.trim().is_empty());
        let report_service_did = match lookup("PDS_REPORT_SERVICE_DID") {
            Some(raw) if !raw.trim().is_empty() => Some(Did::parse(raw.trim())?),
            _ => None,
        };

        let crawlers = parse_csv(lookup("PDS_CRAWLERS").as_deref());
        let invite_required = parse_bool(lookup("PDS_INVITE_REQUIRED").as_deref(), false);

        let available_user_domains = {
            let parsed = parse_csv(lookup("PDS_AVAILABLE_USER_DOMAINS").as_deref());
            if parsed.is_empty() {
                vec![format!(".{hostname}")]
            } else {
                parsed
            }
        };

        let outbox_max_buffer_size = match lookup("PDS_OUTBOX_MAX_BUFFER_SIZE") {
            Some(raw) if !raw.trim().is_empty() => {
                let parsed = raw.trim().parse::<usize>().map_err(|e| {
                    PdsError::InvalidRequest(format!(
                        "invalid PDS_OUTBOX_MAX_BUFFER_SIZE '{raw}': {e}"
                    ))
                })?;
                parsed.max(1)
            }
            _ => DEFAULT_OUTBOX_MAX_BUFFER_SIZE,
        };

        Ok(Self {
            hostname,
            port,
            service_did,
            public_url,
            jwt_secret,
            admin_password,
            plc_rotation_key_hex,
            data_directory,
            db_path,
            blobstore_disk_location,
            blob_upload_limit,
            did_plc_url,
            bsky_app_view_url,
            bsky_app_view_did,
            report_service_url,
            report_service_did,
            crawlers,
            invite_required,
            available_user_domains,
            dev_mode,
            outbox_max_buffer_size,
            local_service_endpoints: BTreeMap::new(),
        })
    }

    /// Creates a deterministic local test configuration rooted in `dir`.
    pub fn for_testing(dir: &Path, hostname: &str) -> Self {
        let host = hostname.trim().to_ascii_lowercase();
        let service_did = match Did::parse(&format!("did:web:{host}")) {
            Ok(did) => did,
            Err(_) => match Did::parse("did:web:localhost") {
                Ok(fallback) => fallback,
                Err(_) => unreachable!("did:web:localhost is statically valid"),
            },
        };
        Self {
            hostname: host.clone(),
            port: 0,
            service_did,
            public_url: format!("http://{host}"),
            jwt_secret: "test-pds-jwt-secret-0123456789abcdef".to_owned(),
            admin_password: "test-admin-password".to_owned(),
            plc_rotation_key_hex: None,
            data_directory: dir.to_path_buf(),
            db_path: dir.join("pds.sqlite"),
            blobstore_disk_location: Some(dir.join("blocks")),
            blob_upload_limit: DEFAULT_BLOB_UPLOAD_LIMIT,
            did_plc_url: None,
            bsky_app_view_url: None,
            bsky_app_view_did: None,
            report_service_url: None,
            report_service_did: None,
            crawlers: Vec::new(),
            invite_required: false,
            available_user_domains: vec![format!(".{host}")],
            dev_mode: true,
            outbox_max_buffer_size: DEFAULT_OUTBOX_MAX_BUFFER_SIZE,
            local_service_endpoints: BTreeMap::new(),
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

fn parse_csv(raw: Option<&str>) -> Vec<String> {
    raw.unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}
