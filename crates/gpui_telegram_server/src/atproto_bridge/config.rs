//! Unified ATProto/Bluesky stack configuration builder for `gpui_telegram_server`.
//!
//! Resolves sibling SQLite WAL paths, durable secrets/keys in `server_kv("atproto", ...)`,
//! hostname/DID/public URL normalization, and per-service configs across PDS, Relay,
//! AppView, FeedGen, and Ozone.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use atproto_core::crypto::{KeyCurve, SigningKey};
use atproto_core::syntax::Did;
use atproto_pds::{DEFAULT_BLOB_UPLOAD_LIMIT, DEFAULT_OUTBOX_MAX_BUFFER_SIZE, PdsConfig};
use atproto_relay::{
    DEFAULT_JETSTREAM_MAX_BUFFER_SIZE, DEFAULT_OUTBOX_MAX_BUFFER_SIZE as RELAY_OUTBOX_SIZE,
    DEFAULT_PLC_URL, HostRateLimits, RelayConfig, extract_url_host_authority,
};
use bsky_appview::AppViewConfig;
use bsky_feedgen::FeedGenConfig;
use bsky_ozone::{
    DEFAULT_BACKFILL_WINDOW_SEQ, DEFAULT_OUTBOX_BUFFER_SIZE, OzoneConfig,
};
use chrono::Utc;

use crate::config::ServerConfig;
use crate::db::ServerDatabase;

/// Materialized configuration bundle for all 5 embedded ATProto/Bluesky crates.
pub struct AtprotoBridgeConfigs {
    pub service_did: Did,
    pub pds_hostname: String,
    pub public_url: String,
    pub relay_origin_host: String,
    pub dev_mode: bool,
    pub jwt_secret: String,
    pub admin_password: String,
    pub pds: PdsConfig,
    pub relay: RelayConfig,
    pub appview: AppViewConfig,
    pub feedgen: FeedGenConfig,
    pub ozone: OzoneConfig,
    pub temp_dir: Option<Arc<tempfile::TempDir>>,
}

impl AtprotoBridgeConfigs {
    /// Builds deterministic, restart-stable configs for PDS, Relay, AppView, FeedGen, and Ozone.
    pub fn build(server_cfg: &ServerConfig, db: &ServerDatabase) -> Result<Self, String> {
        let is_offline_test = env_non_empty("GPUI_OFFLINE_TEST").as_deref() == Some("1");
        let pds_dev_env = env_non_empty("PDS_DEV_MODE").as_deref() == Some("1");
        let dev_mode = server_cfg.is_in_memory()
            || is_offline_test
            || pds_dev_env
            || server_cfg.host == "127.0.0.1";

        let (data_root, temp_dir) = resolve_data_root(server_cfg)?;
        std::fs::create_dir_all(&data_root).map_err(|e| {
            format!(
                "Failed to create ATProto data directory '{}': {e}",
                data_root.display()
            )
        })?;

        let pds_hostname = resolve_pds_hostname(server_cfg, is_offline_test);
        let service_did_raw = env_non_empty("PDS_SERVICE_DID")
            .unwrap_or_else(|| format!("did:web:{pds_hostname}"));
        let service_did = Did::parse(&service_did_raw)
            .map_err(|e| format!("Invalid PDS service DID '{service_did_raw}': {e}"))?;

        let public_url = resolve_public_url(server_cfg, is_offline_test);
        let relay_origin_host =
            extract_url_host_authority(&public_url).unwrap_or_else(|| pds_hostname.clone());

        let available_user_domains = resolve_available_user_domains(&pds_hostname);

        let now_secs = Utc::now().timestamp();
        let jwt_secret = env_non_empty("PDS_JWT_SECRET").unwrap_or_else(|| {
            let candidate = random_hex(32);
            db.get_or_init_server_kv("atproto", "jwt_secret", &candidate, now_secs)
                .unwrap_or(candidate)
        });

        let admin_password = env_non_empty("PDS_ADMIN_PASSWORD")
            .or_else(|| env_non_empty("OZONE_ADMIN_PASSWORD"))
            .or_else(|| env_non_empty("RELAY_ADMIN_PASSWORD"))
            .or_else(|| env_non_empty("BLUESKY_ADMIN_PASSWORD"))
            .unwrap_or_else(|| {
                let candidate = random_hex(24);
                db.get_or_init_server_kv("atproto", "admin_password", &candidate, now_secs)
                    .unwrap_or(candidate)
            });

        let appview_signing_key = load_or_init_k256_key(
            db,
            "APPVIEW_SIGNING_KEY_HEX",
            "appview_signing_key_hex",
            now_secs,
        )?;
        let ozone_atproto_key = SigningKey::from_bytes(
            appview_signing_key.curve(),
            &appview_signing_key.to_bytes(),
        )
        .map_err(|e| format!("Failed to clone AppView signing key: {e}"))?;
        let ozone_label_signing_key = load_or_init_k256_key(
            db,
            "OZONE_LABEL_SIGNING_KEY_HEX",
            "ozone_label_signing_key_hex",
            now_secs,
        )?;

        let invite_required = env_non_empty("PDS_INVITE_REQUIRED")
            .as_deref()
            .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"));

        let pds = PdsConfig {
            hostname: pds_hostname.clone(),
            port: server_cfg.port,
            service_did: service_did.clone(),
            public_url: public_url.clone(),
            jwt_secret: jwt_secret.clone(),
            admin_password: admin_password.clone(),
            plc_rotation_key_hex: env_non_empty("PDS_PLC_ROTATION_KEY_K256_PRIVATE_KEY_HEX"),
            data_directory: data_root.clone(),
            db_path: data_root.join("pds.sqlite"),
            blobstore_disk_location: Some(data_root.join("blobs")),
            blob_upload_limit: DEFAULT_BLOB_UPLOAD_LIMIT,
            did_plc_url: env_non_empty("PDS_DID_PLC_URL"),
            bsky_app_view_url: Some(public_url.clone()),
            bsky_app_view_did: Some(service_did.clone()),
            report_service_url: Some(public_url.clone()),
            report_service_did: Some(service_did.clone()),
            crawlers: parse_csv_env("PDS_CRAWLERS"),
            invite_required,
            available_user_domains,
            dev_mode,
            outbox_max_buffer_size: DEFAULT_OUTBOX_MAX_BUFFER_SIZE,
            local_service_endpoints: BTreeMap::new(),
        };

        let relay = RelayConfig {
            hostname: pds_hostname.clone(),
            port: server_cfg.port,
            admin_password: admin_password.clone(),
            db_path: data_root.join("relay.sqlite"),
            plc_url: env_non_empty("RELAY_PLC_URL").unwrap_or_else(|| DEFAULT_PLC_URL.to_owned()),
            dev_mode,
            outbox_max_buffer_size: RELAY_OUTBOX_SIZE,
            jetstream_max_buffer_size: DEFAULT_JETSTREAM_MAX_BUFFER_SIZE,
            zstd_dictionary: None,
            baseline_limits: HostRateLimits::baseline(),
            trusted_limits: HostRateLimits::trusted(),
            enforce_pds_host_match: true,
        };

        let search_index_dir = if server_cfg.is_in_memory() {
            None
        } else {
            Some(data_root.join("appview.tantivy"))
        };

        let appview = AppViewConfig {
            service_did: service_did.clone(),
            service_url: public_url.clone(),
            db_path: data_root.join("appview.sqlite"),
            search_index_dir,
            signing_key: appview_signing_key,
            default_labeler_did: Some(service_did.clone()),
            default_labeler_redact: true,
            pds_base_url: Some(public_url.clone()),
            jwt_secret: Some(jwt_secret.as_bytes().to_vec()),
        };

        let feedgen = FeedGenConfig {
            service_did: service_did.clone(),
            publisher_did: service_did.clone(),
            service_url: public_url.clone(),
            db_path: data_root.join("feedgen.sqlite"),
            jwt_secret: Some(jwt_secret.as_bytes().to_vec()),
            allow_dev_access_jwt: true,
            privacy_policy_url: None,
            terms_of_service_url: None,
        };

        let ozone = OzoneConfig {
            service_did: service_did.clone(),
            service_url: public_url.clone(),
            db_path: data_root.join("ozone.sqlite"),
            label_signing_key: ozone_label_signing_key,
            atproto_signing_key: Some(ozone_atproto_key),
            admin_did: service_did.clone(),
            admin_password: admin_password.clone(),
            appview_url: Some(public_url.clone()),
            pds_url: Some(public_url.clone()),
            verifier_did: Some(service_did.clone()),
            backfill_window_seq: DEFAULT_BACKFILL_WINDOW_SEQ,
            outbox_buffer_size: DEFAULT_OUTBOX_BUFFER_SIZE,
            jwt_secret: Some(jwt_secret.as_bytes().to_vec()),
        };

        Ok(Self {
            service_did,
            pds_hostname,
            public_url,
            relay_origin_host,
            dev_mode,
            jwt_secret,
            admin_password,
            pds,
            relay,
            appview,
            feedgen,
            ozone,
            temp_dir,
        })
    }
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn parse_csv_env(key: &str) -> Vec<String> {
    env_non_empty(key)
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn resolve_data_root(
    server_cfg: &ServerConfig,
) -> Result<(PathBuf, Option<Arc<tempfile::TempDir>>), String> {
    if let Some(dir) = env_non_empty("ATPROTO_DATA_DIR") {
        return Ok((PathBuf::from(dir), None));
    }
    if !server_cfg.is_in_memory() {
        let db_path = PathBuf::from(server_cfg.resolve_db_path());
        let parent = db_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        return Ok((parent.join("bluesky"), None));
    }
    let td = tempfile::Builder::new()
        .prefix("gpui_atproto_inmem_")
        .tempdir()
        .map_err(|e| format!("Failed to create ephemeral ATProto tempdir: {e}"))?;
    let root = td.path().join("bluesky");
    Ok((root, Some(Arc::new(td))))
}

fn resolve_pds_hostname(server_cfg: &ServerConfig, is_offline_test: bool) -> String {
    if let Some(h) = env_non_empty("PDS_HOSTNAME") {
        let lower = h.trim_end_matches('.').to_ascii_lowercase();
        if !lower.is_empty() && lower.parse::<IpAddr>().is_err() {
            return lower;
        }
    }
    if server_cfg.is_in_memory() || is_offline_test {
        return "localhost".to_owned();
    }
    if let Ok(parsed) = url::Url::parse(server_cfg.normalized_public_base_url())
        && let Some(host) = parsed.host_str()
    {
        let lower = host.trim_end_matches('.').to_ascii_lowercase();
        if !lower.is_empty() && lower.parse::<IpAddr>().is_err() {
            return lower;
        }
    }
    "localhost".to_owned()
}

fn resolve_public_url(server_cfg: &ServerConfig, is_offline_test: bool) -> String {
    if let Some(url) = env_non_empty("PDS_PUBLIC_URL") {
        return url.trim_end_matches('/').to_owned();
    }
    if server_cfg.is_in_memory() || is_offline_test {
        return format!("http://{}:{}", server_cfg.host, server_cfg.port);
    }
    server_cfg
        .normalized_public_base_url()
        .trim_end_matches('/')
        .to_owned()
}

fn resolve_available_user_domains(pds_hostname: &str) -> Vec<String> {
    let from_env = parse_csv_env("PDS_AVAILABLE_USER_DOMAINS");
    if !from_env.is_empty() {
        return from_env;
    }
    let mut domains = Vec::with_capacity(3);
    for candidate in [
        format!(".{pds_hostname}"),
        ".bsky.social".to_owned(),
        ".fabushi.local".to_owned(),
    ] {
        if !domains
            .iter()
            .any(|existing: &String| existing.eq_ignore_ascii_case(&candidate))
        {
            domains.push(candidate);
        }
    }
    domains
}

fn load_or_init_k256_key(
    db: &ServerDatabase,
    env_key: &str,
    kv_key: &str,
    now_secs: i64,
) -> Result<SigningKey, String> {
    if let Some(hex_raw) = env_non_empty(env_key) {
        let bytes = decode_hex_32(&hex_raw)
            .ok_or_else(|| format!("{env_key} must be 64 hex characters (32 bytes)"))?;
        return SigningKey::from_bytes(KeyCurve::K256, &bytes)
            .map_err(|e| format!("Invalid K-256 key in {env_key}: {e}"));
    }

    let fresh = SigningKey::generate(KeyCurve::K256)
        .map_err(|e| format!("Failed to generate K-256 signing key for {kv_key}: {e}"))?;
    let fresh_hex = encode_hex(&fresh.to_bytes());
    if let Ok(stored_hex) = db.get_or_init_server_kv("atproto", kv_key, &fresh_hex, now_secs)
        && let Some(bytes) = decode_hex_32(&stored_hex)
        && let Ok(key) = SigningKey::from_bytes(KeyCurve::K256, &bytes)
    {
        return Ok(key);
    }
    Ok(fresh)
}

fn random_hex(num_bytes: usize) -> String {
    let mut buf = vec![0u8; num_bytes];
    if getrandom::getrandom(&mut buf).is_err() {
        let u1 = uuid::Uuid::new_v4();
        let u2 = uuid::Uuid::new_v4();
        for (idx, b) in buf.iter_mut().enumerate() {
            *b = if idx < 16 {
                u1.as_bytes()[idx]
            } else {
                u2.as_bytes()[idx % 16]
            };
        }
    }
    encode_hex(&buf)
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn decode_hex_32(hex_str: &str) -> Option<[u8; 32]> {
    let trimmed = hex_str.trim();
    if trimmed.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (idx, pair) in trimmed.as_bytes().chunks_exact(2).enumerate() {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out[idx] = ((hi << 4) | lo) as u8;
    }
    Some(out)
}
