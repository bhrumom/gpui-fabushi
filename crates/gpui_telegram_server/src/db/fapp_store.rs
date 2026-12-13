//! SQLite persistence for the Fabushi Installable Mini-App (`.fapp`) ecosystem:
//! - `fapp_packages`: signed `.fapp` archive blobs & catalog metadata
//! - `fapp_user_installed` / `fapp_user_installed_meta`: cross-device desired-state sync
//! - `fapp_user_sync_kv` / `fapp_user_sync_meta`: per-user per-app `storage.sync` LWW KV
//!   with 1:1 CloudStorage quotas (1024 active keys, 128B key, 4096B value, 5 MiB total)

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{DateTime, Utc};
use fabushi_harness::apps::{
    FappVerificationPolicy, MANIFEST_PATH, MAX_FAPP_COMPRESSED_BYTES, ModeratorDecisionAction,
    SIGNATURE_PATH, SYNC_STORAGE_MAX_KEY_BYTES, SYNC_STORAGE_MAX_KEYS,
    SYNC_STORAGE_MAX_TOTAL_BYTES, SYNC_STORAGE_MAX_VALUE_BYTES, SemVer, can_transition_app_status,
    extract_single_zip_entry_bounded, inspect_and_verify_fapp, is_valid_app_id,
    is_valid_canonical_app_status, normalize_miniapp_category, sha256_hex, verifying_key_from_hex,
};
pub use fabushi_harness::apps::{
    APP_STATUS_CHANGES_REQUESTED, APP_STATUS_DRAFT, APP_STATUS_PENDING_ADMIN_REVIEW,
    APP_STATUS_PENDING_DOMAIN_VERIFICATION, APP_STATUS_PUBLISHED, APP_STATUS_QUARANTINED,
    APP_STATUS_REJECTED, APP_STATUS_REVOKED, APP_STATUS_SUSPENDED, APP_STATUS_UNPUBLISHED,
};
use fabushi_miniapp::flagship_fapp::{
    FLAGSHIP_APP_ID, FLAGSHIP_APP_VERSION, FLAGSHIP_BUILTIN_KEY_ID,
};
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::miniapp_package_contracts::{
    AppDistributionKind, AppSourceTrack, AppSyncDeltaBatch, AppSyncEntry, AppTrustTier,
    FabushiAppManifestV1, InstalledAppDesiredState, InstalledAppsStateResponse,
    UpsertInstalledAppsRequest,
};
use gpui_telegram_proto::miniapp_submission_contracts::{
    AdminReviewDecisionResponse, AdminReviewQueueItemDto, LocalAiReviewAttestationDto,
    MyAppSubmissionItemDto,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use thiserror::Error;
use uuid::Uuid;

use crate::db::ServerDatabase;
use crate::db::fapp_domain_verify_store::{
    NewModerationAuditEntry, insert_moderation_audit_on_conn,
};

/// Maximum desired-state entries accepted in a single `PUT /api/v1/fabushi/apps/installed` call.
pub const MAX_DESIRED_STATE_APPS_PER_REQUEST: usize = 256;
/// Maximum `storage.sync` entries accepted in a single `POST /api/v1/fabushi/apps/{app_id}/sync` call.
pub const MAX_SYNC_ENTRIES_PER_BATCH: usize = 2048;
/// Maximum total rows (active keys + tombstones) retained per `(user_id, app_id)` in `fapp_user_sync_kv`.
pub const SYNC_STORAGE_MAX_TOTAL_ROWS: usize = SYNC_STORAGE_MAX_KEYS * 4;
/// Deterministic RFC3339 seed timestamp (`2026-12-06T00:00:00Z`) for the built-in flagship `.fapp`.
pub const FLAGSHIP_SEED_PUBLISHED_AT_MS: i64 = 1_796_515_200_000;

/// Daily per-user submission quotas (non-admins; admins are exempt).
pub const MAX_DAILY_NEW_APP_SUBMISSIONS: u32 = 5;
pub const MAX_DAILY_UPDATE_SUBMISSIONS: u32 = 20;

/// Number of distinct reporters required to automatically quarantine an app.
pub const AUTO_QUARANTINE_REPORT_THRESHOLD: u32 = 5;

/// Additive SQLite migration v54 creating `.fapp` package, desired-state, and sync KV tables.
pub const MIGRATION_V54_FAPP_APPS: &str = r#"
CREATE TABLE IF NOT EXISTS fapp_packages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    app_id TEXT NOT NULL,
    version TEXT NOT NULL,
    slug TEXT NOT NULL,
    title TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    category TEXT NOT NULL DEFAULT 'productivity',
    trust_tier TEXT NOT NULL DEFAULT 'community',
    sha256 TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    manifest_json TEXT NOT NULL,
    package_bytes BLOB NOT NULL,
    publisher_user_id INTEGER NOT NULL DEFAULT 0,
    published_at_ms INTEGER NOT NULL,
    install_count INTEGER NOT NULL DEFAULT 0,
    UNIQUE (app_id, version)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_fapp_packages_app_published
    ON fapp_packages(app_id, published_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_fapp_packages_slug
    ON fapp_packages(slug);
CREATE INDEX IF NOT EXISTS idx_fapp_packages_category
    ON fapp_packages(category);

CREATE TABLE IF NOT EXISTS fapp_user_installed (
    user_id INTEGER NOT NULL,
    app_id TEXT NOT NULL,
    pinned_version TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    auto_update INTEGER NOT NULL DEFAULT 1,
    pinned_nav_rail INTEGER NOT NULL DEFAULT 0,
    granted_capabilities_json TEXT NOT NULL DEFAULT '[]',
    granted_hosts_json TEXT NOT NULL DEFAULT '[]',
    trust_tier TEXT NOT NULL DEFAULT 'localDev',
    quarantined INTEGER NOT NULL DEFAULT 0,
    deleted INTEGER NOT NULL DEFAULT 0,
    revision INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (user_id, app_id)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_fapp_user_installed_user_rev
    ON fapp_user_installed(user_id, revision DESC);

CREATE TABLE IF NOT EXISTS fapp_user_installed_meta (
    user_id INTEGER PRIMARY KEY,
    revision INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE TABLE IF NOT EXISTS fapp_user_sync_kv (
    user_id INTEGER NOT NULL,
    app_id TEXT NOT NULL,
    key TEXT NOT NULL,
    value TEXT,
    deleted INTEGER NOT NULL DEFAULT 0,
    revision INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    device_id TEXT NOT NULL,
    PRIMARY KEY (user_id, app_id, key)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_fapp_user_sync_kv_rev
    ON fapp_user_sync_kv(user_id, app_id, revision ASC);

CREATE TABLE IF NOT EXISTS fapp_user_sync_meta (
    user_id INTEGER NOT NULL,
    app_id TEXT NOT NULL,
    head_revision INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (user_id, app_id)
) STRICT;
"#;

/// Additive SQLite migration v59 extending `fapp_packages` for dual-track (`hostedUrl` + `fappBundle`)
/// submissions and adding immutable review audit and abuse report tables.
pub const MIGRATION_V59_FAPP_STORE_SUBMISSIONS: &str = r#"
ALTER TABLE fapp_packages ADD COLUMN distribution_kind TEXT NOT NULL DEFAULT 'fappBundle';
ALTER TABLE fapp_packages ADD COLUMN launch_url TEXT;
ALTER TABLE fapp_packages ADD COLUMN canonical_origin TEXT;
ALTER TABLE fapp_packages ADD COLUMN status TEXT NOT NULL DEFAULT 'published';
ALTER TABLE fapp_packages ADD COLUMN source_track TEXT NOT NULL DEFAULT 'sdkUploaded';
ALTER TABLE fapp_packages ADD COLUMN review_attestation_json TEXT;
ALTER TABLE fapp_packages ADD COLUMN review_score INTEGER;
ALTER TABLE fapp_packages ADD COLUMN rubric_version TEXT;
ALTER TABLE fapp_packages ADD COLUMN updated_at TEXT NOT NULL DEFAULT '';

CREATE INDEX IF NOT EXISTS idx_fapp_packages_status_dist
    ON fapp_packages(status, distribution_kind);
CREATE INDEX IF NOT EXISTS idx_fapp_packages_canonical_origin
    ON fapp_packages(canonical_origin);
CREATE INDEX IF NOT EXISTS idx_fapp_packages_publisher_user
    ON fapp_packages(publisher_user_id);

CREATE TABLE IF NOT EXISTS fapp_review_audits (
    audit_id TEXT PRIMARY KEY,
    app_id TEXT NOT NULL,
    version TEXT NOT NULL,
    publisher_user_id INTEGER NOT NULL,
    distribution_kind TEXT NOT NULL,
    content_sha256 TEXT NOT NULL,
    rubric_version TEXT NOT NULL,
    rubric_prompt_sha256 TEXT NOT NULL,
    provider_name TEXT NOT NULL,
    model_id TEXT NOT NULL,
    overall_score INTEGER NOT NULL,
    decision TEXT NOT NULL,
    verdict_json TEXT NOT NULL,
    attestation_json TEXT NOT NULL,
    server_outcome TEXT NOT NULL,
    created_at TEXT NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_fapp_review_audits_app
    ON fapp_review_audits(app_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_fapp_review_audits_publisher
    ON fapp_review_audits(publisher_user_id, created_at DESC);

CREATE TABLE IF NOT EXISTS fapp_abuse_reports (
    report_id TEXT PRIMARY KEY,
    app_id TEXT NOT NULL,
    reporter_user_id INTEGER NOT NULL,
    reason TEXT NOT NULL,
    detail TEXT,
    created_at TEXT NOT NULL,
    UNIQUE (app_id, reporter_user_id)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_fapp_abuse_reports_app
    ON fapp_abuse_reports(app_id, created_at DESC);
"#;

const FAPP_PACKAGE_META_COLS: &str = "app_id, version, slug, title, description, category, trust_tier, \
    sha256, size_bytes, manifest_json, publisher_user_id, published_at_ms, install_count, \
    distribution_kind, launch_url, canonical_origin, status, source_track, \
    review_attestation_json, review_score, rubric_version, updated_at, \
    domain_verified, verified_domain_host, domain_verified_at, domain_verification_method, \
    reverify_due_at, review_notes, review_reason_codes_json, reviewed_by_user_id, reviewed_at, \
    visibility, moderation_status, moderation_summary, moderation_model, moderation_sha256";

/// Structured storage error returned by `.fapp` persistence operations.
#[derive(Debug, Error)]
pub enum FappStoreError {
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    #[error("forbidden: {0}")]
    Forbidden(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("unprocessable: {0}")]
    Unprocessable(String),
    #[error("storage quota exceeded: {0}")]
    QuotaExceeded(String),
    #[error("database error: {0}")]
    Database(String),
}

impl From<rusqlite::Error> for FappStoreError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Database(err.to_string())
    }
}

/// Package catalog metadata row (without the binary archive blob).
#[derive(Debug, Clone)]
pub struct FappPackageMeta {
    pub app_id: String,
    pub version: String,
    pub slug: String,
    pub title: String,
    pub description: String,
    pub category: String,
    pub trust_tier: AppTrustTier,
    pub sha256: String,
    pub size_bytes: u64,
    pub manifest_json: String,
    pub publisher_user_id: i64,
    pub published_at_ms: i64,
    pub install_count: u64,
    pub distribution_kind: AppDistributionKind,
    pub launch_url: Option<String>,
    pub canonical_origin: Option<String>,
    pub status: String,
    pub source_track: AppSourceTrack,
    pub review_attestation_json: Option<String>,
    pub review_score: Option<u8>,
    pub rubric_version: Option<String>,
    pub updated_at: String,
    pub domain_verified: bool,
    pub verified_domain_host: Option<String>,
    pub domain_verified_at: Option<String>,
    pub domain_verification_method: Option<String>,
    pub reverify_due_at: Option<String>,
    pub review_notes: Option<String>,
    pub review_reason_codes: Vec<String>,
    pub reviewed_by_user_id: Option<i64>,
    pub reviewed_at: Option<String>,
    pub visibility: gpui_telegram_proto::ContentVisibility,
    pub moderation_status: Option<String>,
    pub moderation_summary: Option<String>,
    pub moderation_model: Option<String>,
    pub moderation_sha256: Option<String>,
}

/// Package catalog metadata paired with the raw `.fapp` archive bytes.
#[derive(Debug, Clone)]
pub struct FappPackageBlob {
    pub meta: FappPackageMeta,
    pub package_bytes: Vec<u8>,
}

/// Verified package payload ready to insert into `fapp_packages` (legacy `/packages` route).
pub struct NewFappPackage<'a> {
    pub app_id: &'a str,
    pub version: &'a str,
    pub slug: &'a str,
    pub title: &'a str,
    pub description: &'a str,
    pub category: &'a str,
    pub trust_tier: AppTrustTier,
    pub sha256: &'a str,
    pub manifest_json: &'a str,
    pub package_bytes: &'a [u8],
    pub publisher_user_id: i64,
    pub published_at_ms: i64,
}

/// Verified dual-track (`fappBundle` or `hostedUrl`) store submission payload ready to upsert.
pub struct NewStoreSubmission<'a> {
    pub app_id: &'a str,
    pub version: &'a str,
    pub slug: &'a str,
    pub title: &'a str,
    pub description: &'a str,
    pub category: &'a str,
    pub trust_tier: AppTrustTier,
    pub sha256: &'a str,
    pub manifest_json: &'a str,
    pub package_bytes: &'a [u8],
    pub publisher_user_id: i64,
    pub published_at_ms: i64,
    pub distribution_kind: AppDistributionKind,
    pub launch_url: Option<&'a str>,
    pub canonical_origin: Option<&'a str>,
    pub status: &'a str,
    pub source_track: AppSourceTrack,
    pub review_attestation_json: &'a str,
    pub review_score: u8,
    pub rubric_version: &'a str,
    pub updated_at: &'a str,
    pub domain_verified: bool,
    pub verified_domain_host: Option<&'a str>,
    pub domain_verified_at: Option<&'a str>,
    pub domain_verification_method: Option<&'a str>,
    pub reverify_due_at: Option<&'a str>,
    pub visibility: gpui_telegram_proto::ContentVisibility,
    pub moderation_status: &'a str,
    pub moderation_summary: Option<&'a str>,
    pub moderation_model: Option<&'a str>,
    pub moderation_sha256: Option<&'a str>,
}

/// Immutable server-verified AI review audit row stored in `fapp_review_audits`.
pub struct NewReviewAudit<'a> {
    pub app_id: &'a str,
    pub version: &'a str,
    pub publisher_user_id: i64,
    pub distribution_kind: AppDistributionKind,
    pub content_sha256: &'a str,
    pub rubric_version: &'a str,
    pub rubric_prompt_sha256: &'a str,
    pub provider_name: &'a str,
    pub model_id: &'a str,
    pub overall_score: u8,
    pub decision: &'a str,
    pub verdict_json: &'a str,
    pub attestation_json: &'a str,
    pub server_outcome: &'a str,
    pub created_at: &'a str,
}

/// Rolling-window submission counts for daily per-user quota enforcement.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UserSubmissionCounts {
    pub new_apps: u32,
    pub updates: u32,
    pub total: u32,
}

/// Outcome of recording an abuse report in `fapp_abuse_reports`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AbuseReportOutcome {
    pub report_count: u32,
    pub quarantined: bool,
    pub already_reported: bool,
}

/// Summary report returned by [`ServerDatabase::seed_market_plugins_dir_if_absent`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeedMarketPluginsReport {
    pub dir: String,
    pub scanned: usize,
    pub inserted: usize,
    pub updated: usize,
    pub skipped: usize,
    pub failed: Vec<String>,
}

/// Resolves the directory containing pre-packaged Fabushi Plugin Market `.fapp` bundles.
///
/// Precedence:
/// 1. `FABUSHI_MARKET_PLUGINS_DIR` env var (always honored when set, including in-memory test mode)
/// 2. `/opt/fabushi/market_plugins` (Cloud VM deployment path)
/// 3. `./assets/market_plugins` (workspace / source checkout)
/// 4. `<exe_dir>/market_plugins` and `<exe_dir>/assets/market_plugins`
///
/// In in-memory mode (`in_memory == true`), automatic fallback probing is skipped unless
/// `FABUSHI_MARKET_PLUGINS_DIR` is explicitly configured so ephemeral unit tests remain fast
/// and deterministic.
pub fn resolve_market_plugins_dir(in_memory: bool) -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("FABUSHI_MARKET_PLUGINS_DIR") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_dir() {
                return Some(p);
            }
        }
    }
    if in_memory {
        return None;
    }
    let mut candidates = vec![
        PathBuf::from("/opt/fabushi/market_plugins"),
        PathBuf::from("assets/market_plugins"),
    ];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            candidates.push(exe_dir.join("market_plugins"));
            candidates.push(exe_dir.join("assets").join("market_plugins"));
        }
    }
    candidates.into_iter().find(|p| p.is_dir())
}

static FAPP_CATALOG_MUTATION_EPOCH: AtomicU64 = AtomicU64::new(1);

/// Returns a monotonic mutation epoch bumped whenever `.fapp` catalog rows change.
pub fn fapp_catalog_mutation_epoch() -> u64 {
    FAPP_CATALOG_MUTATION_EPOCH.load(Ordering::Acquire)
}

/// Bumps the `.fapp` catalog mutation epoch to invalidate cached catalog snapshots.
pub fn bump_fapp_catalog_mutation_epoch() {
    FAPP_CATALOG_MUTATION_EPOCH.fetch_add(1, Ordering::AcqRel);
}

fn flagship_seeded_paths() -> &'static parking_lot::Mutex<HashSet<PathBuf>> {
    static SEEDED: OnceLock<parking_lot::Mutex<HashSet<PathBuf>>> = OnceLock::new();
    SEEDED.get_or_init(|| parking_lot::Mutex::new(HashSet::new()))
}

fn extract_archive_signature_key_id(bytes: &[u8]) -> Option<String> {
    let sig_bytes = extract_single_zip_entry_bounded(bytes, SIGNATURE_PATH, 16 * 1024)?;
    let val: serde_json::Value = serde_json::from_slice(&sig_bytes).ok()?;
    val.get("keyId")
        .or_else(|| val.get("key_id"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn peek_archive_app_id_version(bytes: &[u8]) -> Option<(String, String)> {
    let manifest_bytes = extract_single_zip_entry_bounded(bytes, MANIFEST_PATH, 256 * 1024)?;
    let val: serde_json::Value = serde_json::from_slice(&manifest_bytes).ok()?;
    let app_id = val.get("id").and_then(serde_json::Value::as_str)?.trim();
    let version = val.get("version").and_then(serde_json::Value::as_str)?.trim();
    if app_id.is_empty() || version.is_empty() {
        return None;
    }
    Some((app_id.to_string(), version.to_string()))
}

struct CachedFlagshipSeed {
    manifest: FabushiAppManifestV1,
    manifest_json: String,
    sha256: String,
    package_bytes: Vec<u8>,
}

fn cached_flagship_seed() -> Result<&'static CachedFlagshipSeed, FappStoreError> {
    static SEED: OnceLock<Result<CachedFlagshipSeed, String>> = OnceLock::new();
    let res = SEED.get_or_init(|| {
        let package_bytes = fabushi_miniapp::build_flagship_fapp_bytes()
            .map_err(|e| format!("failed to build flagship .fapp bytes: {e}"))?;
        let pub_hex = fabushi_miniapp::flagship_builtin_public_key_hex();
        let vk = verifying_key_from_hex(&pub_hex)
            .map_err(|e| format!("invalid flagship builtin verifying key: {e}"))?;
        let policy = FappVerificationPolicy::default()
            .with_trusted_key(FLAGSHIP_BUILTIN_KEY_ID, vk);
        let verified = inspect_and_verify_fapp(&package_bytes, &policy)
            .map_err(|e| format!("flagship .fapp failed verification: {e}"))?;
        let manifest_json = serde_json::to_string(&verified.manifest)
            .map_err(|e| format!("failed to serialize flagship manifest: {e}"))?;
        let manifest: FabushiAppManifestV1 = serde_json::from_str(&manifest_json)
            .map_err(|e| format!("failed to decode flagship proto manifest: {e}"))?;
        Ok(CachedFlagshipSeed {
            manifest,
            manifest_json,
            sha256: verified.package_sha256,
            package_bytes,
        })
    });
    res.as_ref()
        .map_err(|msg| FappStoreError::Database(msg.clone()))
}

pub(crate) fn parse_trust_tier(raw: &str) -> AppTrustTier {
    match raw.trim().to_ascii_lowercase().as_str() {
        "official" => AppTrustTier::Official,
        "verified" => AppTrustTier::Verified,
        "community" => AppTrustTier::Community,
        _ => AppTrustTier::LocalDev,
    }
}

pub(crate) fn parse_distribution_kind(raw: &str) -> AppDistributionKind {
    match raw.trim().to_ascii_lowercase().as_str() {
        "hostedurl" | "hosted_url" | "hosted-url" => AppDistributionKind::HostedUrl,
        _ => AppDistributionKind::FappBundle,
    }
}

pub(crate) fn parse_source_track(raw: &str) -> AppSourceTrack {
    match raw.trim().to_ascii_lowercase().as_str() {
        "thirdpartyurl" | "third_party_url" | "third-party-url" => AppSourceTrack::ThirdPartyUrl,
        "botcocreated" | "bot_co_created" | "bot-co-created" => AppSourceTrack::BotCoCreated,
        _ => AppSourceTrack::SdkUploaded,
    }
}

pub(crate) fn ms_to_rfc3339(ts_ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ts_ms)
        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
        .to_rfc3339()
}

fn is_valid_app_status(status: &str) -> bool {
    is_valid_canonical_app_status(status)
}

fn row_to_package_meta(row: &rusqlite::Row<'_>) -> rusqlite::Result<FappPackageMeta> {
    let tier_str: String = row.get(6)?;
    let published_at_ms: i64 = row.get(11)?;
    let dist_str: String = row.get(13)?;
    let source_track_str: String = row.get(17)?;
    let score_opt: Option<i64> = row.get(19)?;
    let updated_raw: String = row.get(21)?;
    let updated_at = if updated_raw.trim().is_empty() {
        ms_to_rfc3339(published_at_ms)
    } else {
        updated_raw
    };
    let domain_verified_i: i64 = row.get(22)?;
    let reason_codes_raw: String = row.get(28)?;
    let review_reason_codes: Vec<String> =
        serde_json::from_str(&reason_codes_raw).unwrap_or_default();
    let vis_raw: String = row.get(31)?;
    Ok(FappPackageMeta {
        app_id: row.get(0)?,
        version: row.get(1)?,
        slug: row.get(2)?,
        title: row.get(3)?,
        description: row.get(4)?,
        category: row.get(5)?,
        trust_tier: parse_trust_tier(&tier_str),
        sha256: row.get(7)?,
        size_bytes: row.get::<_, i64>(8)?.max(0) as u64,
        manifest_json: row.get(9)?,
        publisher_user_id: row.get(10)?,
        published_at_ms,
        install_count: row.get::<_, i64>(12)?.max(0) as u64,
        distribution_kind: parse_distribution_kind(&dist_str),
        launch_url: row.get(14)?,
        canonical_origin: row.get(15)?,
        status: row.get(16)?,
        source_track: parse_source_track(&source_track_str),
        review_attestation_json: row.get(18)?,
        review_score: score_opt.map(|s| s.clamp(0, 100) as u8),
        rubric_version: row.get(20)?,
        updated_at,
        domain_verified: domain_verified_i != 0,
        verified_domain_host: row.get(23)?,
        domain_verified_at: row.get(24)?,
        domain_verification_method: row.get(25)?,
        reverify_due_at: row.get(26)?,
        review_notes: row.get(27)?,
        review_reason_codes,
        reviewed_by_user_id: row.get(29)?,
        reviewed_at: row.get(30)?,
        visibility: gpui_telegram_proto::ContentVisibility::parse(&vis_raw)
            .unwrap_or(gpui_telegram_proto::ContentVisibility::Public),
        moderation_status: row.get(32)?,
        moderation_summary: row.get(33)?,
        moderation_model: row.get(34)?,
        moderation_sha256: row.get(35)?,
    })
}

fn read_installed_state_conn(
    conn: &Connection,
    user_id: UserId,
) -> Result<InstalledAppsStateResponse, FappStoreError> {
    let meta: Option<(i64, i64)> = conn
        .query_row(
            "SELECT revision, updated_at_ms FROM fapp_user_installed_meta WHERE user_id = ?1",
            params![user_id.0 as i64],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (rev, updated_ms) = meta.unwrap_or((0, 0));

    let mut stmt = conn.prepare(
        "SELECT app_id, pinned_version, enabled, pinned_nav_rail, granted_capabilities_json,
                trust_tier, updated_at_ms, deleted
         FROM fapp_user_installed
         WHERE user_id = ?1
         ORDER BY app_id ASC",
    )?;
    let apps = stmt
        .query_map(params![user_id.0 as i64], |row| {
            let caps_json: String = row.get(4)?;
            let tier_str: String = row.get(5)?;
            let granted_capabilities: Vec<String> =
                serde_json::from_str(&caps_json).unwrap_or_default();
            Ok(InstalledAppDesiredState {
                app_id: row.get(0)?,
                version: row.get(1)?,
                enabled: row.get::<_, i64>(2)? != 0,
                pinned_nav_rail: row.get::<_, i64>(3)? != 0,
                granted_capabilities,
                trust_tier: parse_trust_tier(&tier_str),
                updated_at_ms: row.get(6)?,
                deleted: row.get::<_, i64>(7)? != 0,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(InstalledAppsStateResponse {
        revision: rev.max(0) as u64,
        updated_at: ms_to_rfc3339(updated_ms),
        apps,
    })
}

fn clamp_rev_i64(rev: u64) -> i64 {
    i64::try_from(rev).unwrap_or(i64::MAX)
}

fn read_sync_deltas_conn(
    conn: &Connection,
    user_id: UserId,
    app_id: &str,
    since_rev: u64,
) -> Result<AppSyncDeltaBatch, FappStoreError> {
    let head_revision: u64 = conn
        .query_row(
            "SELECT head_revision FROM fapp_user_sync_meta WHERE user_id = ?1 AND app_id = ?2",
            params![user_id.0 as i64, app_id],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
        .unwrap_or(0)
        .max(0) as u64;

    let mut stmt = conn.prepare(
        "SELECT key, value, deleted, revision, updated_at_ms, device_id
         FROM fapp_user_sync_kv
         WHERE user_id = ?1 AND app_id = ?2 AND revision > ?3
         ORDER BY revision ASC, key ASC",
    )?;
    let entries = stmt
        .query_map(
            params![user_id.0 as i64, app_id, clamp_rev_i64(since_rev)],
            |row| {
                Ok(AppSyncEntry {
                    key: row.get(0)?,
                    value: row.get(1)?,
                    deleted: row.get::<_, i64>(2)? != 0,
                    revision: row.get::<_, i64>(3)?.max(0) as u64,
                    updated_at_ms: row.get(4)?,
                    device_id: row.get(5)?,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(AppSyncDeltaBatch {
        app_id: app_id.to_string(),
        base_revision: since_rev,
        head_revision,
        entries,
    })
}

fn enforce_sync_quota_conn(
    conn: &Connection,
    user_id: UserId,
    app_id: &str,
) -> Result<(), FappStoreError> {
    let (active_keys, total_bytes): (i64, i64) = conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(LENGTH(CAST(key AS BLOB)) + LENGTH(CAST(COALESCE(value, '') AS BLOB))), 0)
         FROM fapp_user_sync_kv
         WHERE user_id = ?1 AND app_id = ?2 AND deleted = 0",
        params![user_id.0 as i64, app_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if active_keys.max(0) as usize > SYNC_STORAGE_MAX_KEYS {
        return Err(FappStoreError::QuotaExceeded(format!(
            "active key count {active_keys} exceeds CloudStorage limit of {SYNC_STORAGE_MAX_KEYS}"
        )));
    }
    if total_bytes.max(0) as usize > SYNC_STORAGE_MAX_TOTAL_BYTES {
        return Err(FappStoreError::QuotaExceeded(format!(
            "total sync storage {total_bytes} bytes exceeds limit of {SYNC_STORAGE_MAX_TOTAL_BYTES} bytes"
        )));
    }

    // Bound total rows (active + tombstones) to stop unbounded tombstone flooding.
    let total_rows: i64 = conn.query_row(
        "SELECT COUNT(*) FROM fapp_user_sync_kv WHERE user_id = ?1 AND app_id = ?2",
        params![user_id.0 as i64, app_id],
        |row| row.get(0),
    )?;
    if total_rows.max(0) as usize > SYNC_STORAGE_MAX_TOTAL_ROWS {
        let excess = (total_rows.max(0) as usize) - SYNC_STORAGE_MAX_TOTAL_ROWS;
        conn.execute(
            "DELETE FROM fapp_user_sync_kv
             WHERE user_id = ?1 AND app_id = ?2 AND deleted = 1
               AND key IN (
                   SELECT key FROM fapp_user_sync_kv
                   WHERE user_id = ?1 AND app_id = ?2 AND deleted = 1
                   ORDER BY revision ASC, updated_at_ms ASC, key ASC
                   LIMIT ?3
               )",
            params![user_id.0 as i64, app_id, clamp_rev_i64(excess as u64)],
        )?;
        let remaining_rows: i64 = conn.query_row(
            "SELECT COUNT(*) FROM fapp_user_sync_kv WHERE user_id = ?1 AND app_id = ?2",
            params![user_id.0 as i64, app_id],
            |row| row.get(0),
        )?;
        if remaining_rows.max(0) as usize > SYNC_STORAGE_MAX_TOTAL_ROWS {
            return Err(FappStoreError::QuotaExceeded(format!(
                "total sync row count {remaining_rows} exceeds limit of {SYNC_STORAGE_MAX_TOTAL_ROWS}"
            )));
        }
    }
    Ok(())
}

impl ServerDatabase {
    /// Deterministically seeds the official flagship `.fapp` (`com.fabushi.global-dharma` v1.4.0)
    /// into `fapp_packages` if absent, and refreshes built-in seeded (`publisher_user_id = 0`)
    /// rows when the embedded flagship package digest changes.
    pub fn seed_flagship_fapp_if_absent(&self) -> Result<bool, FappStoreError> {
        if let Some(db_path) = self.pool.path()
            && flagship_seeded_paths().lock().contains(db_path)
        {
            return Ok(false);
        }
        let seed = cached_flagship_seed()?;
        let existing: Option<(String, i64)> = self
            .pool
            .with_reader(|conn| {
                conn.query_row(
                    "SELECT sha256, publisher_user_id FROM fapp_packages WHERE app_id = ?1 AND version = ?2",
                    params![FLAGSHIP_APP_ID, FLAGSHIP_APP_VERSION],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
                )
                .optional()
                .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))
            })
            .map_err(|e| FappStoreError::Database(e.to_string()))?;

        if let Some((existing_sha, publisher_uid)) = existing {
            if existing_sha == seed.sha256 || publisher_uid != 0 {
                if let Some(db_path) = self.pool.path() {
                    flagship_seeded_paths().lock().insert(db_path.to_path_buf());
                }
                return Ok(false);
            }
            let updated = self
                .pool
                .with_conn(|conn| {
                    let rows = conn
                        .execute(
                            "UPDATE fapp_packages
                             SET sha256 = ?1, size_bytes = ?2, manifest_json = ?3, package_bytes = ?4
                             WHERE app_id = ?5 AND version = ?6 AND publisher_user_id = 0",
                            params![
                                &seed.sha256,
                                seed.package_bytes.len() as i64,
                                &seed.manifest_json,
                                seed.package_bytes.as_slice(),
                                FLAGSHIP_APP_ID,
                                FLAGSHIP_APP_VERSION,
                            ],
                        )
                        .map_err(|e| {
                            gpui_telegram_core::error::TelegramError::Database(e.to_string())
                        })?;
                    Ok(rows > 0)
                })
                .map_err(|e| FappStoreError::Database(e.to_string()))?;
            if let Some(db_path) = self.pool.path() {
                flagship_seeded_paths().lock().insert(db_path.to_path_buf());
            }
            if updated {
                bump_fapp_catalog_mutation_epoch();
            }
            return Ok(updated);
        }

        let updated_at = ms_to_rfc3339(FLAGSHIP_SEED_PUBLISHED_AT_MS);
        let inserted = self
            .pool
            .with_conn(|conn| {
                let rows = conn
                    .execute(
                        "INSERT OR IGNORE INTO fapp_packages (
                            app_id, version, slug, title, description, category, trust_tier,
                            sha256, size_bytes, manifest_json, package_bytes,
                            publisher_user_id, published_at_ms, install_count,
                            distribution_kind, status, source_track, updated_at
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0, ?12, 0, 'fappBundle', 'published', 'sdkUploaded', ?13)",
                        params![
                            &seed.manifest.id,
                            &seed.manifest.version,
                            &seed.manifest.slug,
                            &seed.manifest.name,
                            &seed.manifest.description,
                            &seed.manifest.category,
                            seed.manifest.trust_tier.as_str(),
                            &seed.sha256,
                            seed.package_bytes.len() as i64,
                            &seed.manifest_json,
                            seed.package_bytes.as_slice(),
                            FLAGSHIP_SEED_PUBLISHED_AT_MS,
                            &updated_at,
                        ],
                    )
                    .map_err(|e| {
                        gpui_telegram_core::error::TelegramError::Database(e.to_string())
                    })?;
                Ok(rows > 0)
            })
            .map_err(|e| FappStoreError::Database(e.to_string()))?;
        if let Some(db_path) = self.pool.path() {
            flagship_seeded_paths().lock().insert(db_path.to_path_buf());
        }
        if inserted {
            bump_fapp_catalog_mutation_epoch();
        }
        Ok(inserted)
    }

    /// Idempotently seeds all verified `.fapp`/`.zip` plugin packages from `dir` (driven by
    /// `dir/catalog.json` when present, or sorted `*.fapp`/`*.zip` scan otherwise) into
    /// `fapp_packages` with `publisher_user_id = 0`, `status = 'published'`, `visibility = 'public'`,
    /// and `moderation_status = 'approved'`, refreshing seeded rows whenever their SHA-256 changes.
    pub fn seed_market_plugins_dir_if_absent(
        &self,
        dir: &Path,
    ) -> Result<SeedMarketPluginsReport, String> {
        let mut report = SeedMarketPluginsReport {
            dir: dir.display().to_string(),
            ..SeedMarketPluginsReport::default()
        };
        if !dir.is_dir() {
            return Ok(report);
        }

        #[derive(Debug, serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct MarketCatalogEntry {
            file: String,
            #[serde(default, alias = "featured_rank")]
            featured_rank: Option<u32>,
        }

        #[derive(Debug, Default, serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct MarketCatalogFile {
            #[serde(default, alias = "signing_public_key_hex", alias = "publicKeyHex")]
            signing_public_key_hex: Option<String>,
            #[serde(default, alias = "signing_key_id", alias = "keyId")]
            signing_key_id: Option<String>,
            #[serde(default)]
            packages: Vec<MarketCatalogEntry>,
        }

        let catalog_path = dir.join("catalog.json");
        let parsed_catalog = if catalog_path.is_file() {
            let raw = std::fs::read_to_string(&catalog_path)
                .map_err(|e| format!("failed reading {}: {e}", catalog_path.display()))?;
            Some(
                serde_json::from_str::<MarketCatalogFile>(&raw)
                    .map_err(|e| format!("invalid {}: {e}", catalog_path.display()))?,
            )
        } else {
            None
        };

        let catalog_vk = parsed_catalog
            .as_ref()
            .and_then(|c| c.signing_public_key_hex.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|hex_key| verifying_key_from_hex(hex_key).ok());
        let catalog_key_id = parsed_catalog
            .as_ref()
            .and_then(|c| c.signing_key_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let mut candidates: Vec<(PathBuf, Option<u32>)> = Vec::new();
        if let Some(ref cat) = parsed_catalog {
            if !cat.packages.is_empty() {
                for (idx, entry) in cat.packages.iter().enumerate() {
                    let rel = entry.file.trim();
                    if rel.is_empty()
                        || rel.starts_with('/')
                        || rel.contains('\\')
                        || rel.contains("..")
                    {
                        report
                            .failed
                            .push(format!("rejected unsafe catalog entry file path `{rel}`"));
                        continue;
                    }
                    candidates.push((
                        dir.join(rel),
                        entry.featured_rank.or(Some((idx + 1) as u32)),
                    ));
                }
            }
        }
        if candidates.is_empty() {
            let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
                .map_err(|e| format!("failed reading dir {}: {e}", dir.display()))?
                .filter_map(|e| e.ok().map(|de| de.path()))
                .filter(|p| {
                    p.is_file()
                        && p.extension()
                            .and_then(|ext| ext.to_str())
                            .is_some_and(|ext| {
                                ext.eq_ignore_ascii_case("fapp")
                                    || ext.eq_ignore_ascii_case("zip")
                            })
                })
                .collect();
            entries.sort();
            for (idx, p) in entries.into_iter().enumerate() {
                candidates.push((p, Some((idx + 1) as u32)));
            }
        }

        let flagship_vk = verifying_key_from_hex(&fabushi_miniapp::flagship_builtin_public_key_hex()).ok();
        let env_trusted_keys: Vec<(String, _)> = std::env::var("FABUSHI_APP_TRUSTED_KEYS")
            .ok()
            .map(|raw| {
                raw.split(',')
                    .filter_map(|pair| {
                        let (kid, pub_hex) = pair.trim().split_once('=')?;
                        let kid = kid.trim();
                        if kid.is_empty() {
                            return None;
                        }
                        verifying_key_from_hex(pub_hex)
                            .ok()
                            .map(|vk| (kid.to_string(), vk))
                    })
                    .collect()
            })
            .unwrap_or_default();

        for (pkg_path, featured_rank) in candidates {
            report.scanned += 1;
            let meta = match std::fs::symlink_metadata(&pkg_path) {
                Ok(m) => m,
                Err(err) => {
                    report
                        .failed
                        .push(format!("{}: {err}", pkg_path.display()));
                    continue;
                }
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                report.failed.push(format!(
                    "{}: skipped non-regular file or symlink",
                    pkg_path.display()
                ));
                continue;
            }
            if meta.len() as usize > MAX_FAPP_COMPRESSED_BYTES {
                report.failed.push(format!(
                    "{}: exceeds MAX_FAPP_COMPRESSED_BYTES ({})",
                    pkg_path.display(),
                    MAX_FAPP_COMPRESSED_BYTES
                ));
                continue;
            }
            let package_bytes = match std::fs::read(&pkg_path) {
                Ok(b) => b,
                Err(err) => {
                    report
                        .failed
                        .push(format!("{}: read failed: {err}", pkg_path.display()));
                    continue;
                }
            };

            let file_sha256 = sha256_hex(&package_bytes);
            if let Some((peek_app_id, peek_version)) = peek_archive_app_id_version(&package_bytes) {
                let already_seeded: Option<(String, i64)> = self
                    .pool
                    .with_reader(|conn| {
                        conn.query_row(
                            "SELECT sha256, publisher_user_id FROM fapp_packages WHERE app_id = ?1 AND version = ?2",
                            params![&peek_app_id, &peek_version],
                            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
                        )
                        .optional()
                        .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))
                    })
                    .ok()
                    .flatten();
                if let Some((existing_sha, publisher_uid)) = already_seeded
                    && (existing_sha == file_sha256 || publisher_uid != 0)
                {
                    report.skipped += 1;
                    continue;
                }
            }

            let mut policy = FappVerificationPolicy::default()
                .allow_local_dev(false)
                .allow_self_signed_community(true);
            if let Some(vk) = flagship_vk {
                policy
                    .trusted_public_keys
                    .insert(FLAGSHIP_BUILTIN_KEY_ID.to_string(), vk);
            }
            for (kid, vk) in &env_trusted_keys {
                policy.trusted_public_keys.insert(kid.clone(), *vk);
            }
            if let Some(vk) = catalog_vk {
                if let Some(ref kid) = catalog_key_id {
                    policy.trusted_public_keys.insert(kid.clone(), vk);
                }
                if let Some(sig_kid) = extract_archive_signature_key_id(&package_bytes) {
                    policy.trusted_public_keys.insert(sig_kid, vk);
                }
                policy
                    .trusted_public_keys
                    .insert("fabushi-showcase-v1".to_string(), vk);
            }

            let verified = match inspect_and_verify_fapp(&package_bytes, &policy) {
                Ok(v) => v,
                Err(err) => {
                    report.failed.push(format!(
                        "{}: verification failed: {err}",
                        pkg_path.display()
                    ));
                    continue;
                }
            };

            let app_id = verified.manifest.id.clone();
            let version = verified.manifest.version.clone();
            let slug = verified.manifest.slug.clone();
            let title = verified.manifest.name.clone();
            let description = verified.manifest.description.clone();
            let category = normalize_miniapp_category(&verified.manifest.category);
            let trust_tier_str = verified.manifest.trust_tier.as_str().to_string();
            let sha256 = verified.package_sha256.clone();
            let manifest_json = match serde_json::to_string(&verified.manifest) {
                Ok(j) => j,
                Err(err) => {
                    report.failed.push(format!(
                        "{}: serialize manifest failed: {err}",
                        pkg_path.display()
                    ));
                    continue;
                }
            };

            let existing: Option<(String, i64)> = match self.pool.with_reader(|conn| {
                conn.query_row(
                    "SELECT sha256, publisher_user_id FROM fapp_packages WHERE app_id = ?1 AND version = ?2",
                    params![&app_id, &version],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
                )
                .optional()
                .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))
            }) {
                Ok(ex) => ex,
                Err(err) => {
                    report
                        .failed
                        .push(format!("{app_id}@{version}: query failed: {err}"));
                    continue;
                }
            };

            let rank_offset = 10_000_i64.saturating_sub(featured_rank.unwrap_or(9_999) as i64);
            let published_at_ms = FLAGSHIP_SEED_PUBLISHED_AT_MS + rank_offset * 1_000;
            let updated_at = ms_to_rfc3339(published_at_ms);

            if let Some((existing_sha, publisher_uid)) = existing {
                if existing_sha == sha256 || publisher_uid != 0 {
                    report.skipped += 1;
                    continue;
                }
                match self.pool.with_conn(|conn| {
                    let rows = conn
                        .execute(
                            "UPDATE fapp_packages
                             SET slug = ?1, title = ?2, description = ?3, category = ?4,
                                 trust_tier = ?5, sha256 = ?6, size_bytes = ?7,
                                 manifest_json = ?8, package_bytes = ?9,
                                 status = 'published', visibility = 'public',
                                 moderation_status = 'approved', updated_at = ?10
                             WHERE app_id = ?11 AND version = ?12 AND publisher_user_id = 0",
                            params![
                                &slug,
                                &title,
                                &description,
                                &category,
                                &trust_tier_str,
                                &sha256,
                                package_bytes.len() as i64,
                                &manifest_json,
                                package_bytes.as_slice(),
                                &updated_at,
                                &app_id,
                                &version,
                            ],
                        )
                        .map_err(|e| {
                            gpui_telegram_core::error::TelegramError::Database(e.to_string())
                        })?;
                    Ok(rows > 0)
                }) {
                    Ok(true) => report.updated += 1,
                    Ok(false) => report.skipped += 1,
                    Err(err) => report
                        .failed
                        .push(format!("{app_id}@{version}: update failed: {err}")),
                }
            } else {
                match self.pool.with_conn(|conn| {
                    let rows = conn
                        .execute(
                            "INSERT OR IGNORE INTO fapp_packages (
                                app_id, version, slug, title, description, category, trust_tier,
                                sha256, size_bytes, manifest_json, package_bytes,
                                publisher_user_id, published_at_ms, install_count,
                                distribution_kind, status, source_track, updated_at,
                                visibility, moderation_status
                             ) VALUES (
                                ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                                ?8, ?9, ?10, ?11,
                                0, ?12, 0,
                                'fappBundle', 'published', 'sdkUploaded', ?13,
                                'public', 'approved'
                             )",
                            params![
                                &app_id,
                                &version,
                                &slug,
                                &title,
                                &description,
                                &category,
                                &trust_tier_str,
                                &sha256,
                                package_bytes.len() as i64,
                                &manifest_json,
                                package_bytes.as_slice(),
                                published_at_ms,
                                &updated_at,
                            ],
                        )
                        .map_err(|e| {
                            gpui_telegram_core::error::TelegramError::Database(e.to_string())
                        })?;
                    Ok(rows > 0)
                }) {
                    Ok(true) => report.inserted += 1,
                    Ok(false) => report.skipped += 1,
                    Err(err) => report
                        .failed
                        .push(format!("{app_id}@{version}: insert failed: {err}")),
                }
            }
        }

        if report.inserted > 0 || report.updated > 0 {
            bump_fapp_catalog_mutation_epoch();
        }
        Ok(report)
    }

    /// Persists a verified `.fapp` archive blob and metadata into `fapp_packages` with `published`
    /// status (kept for legacy DB seeding/test helpers; HTTP `/packages` route calls
    /// [`Self::insert_fapp_package_with_status`] to enforce human review for non-admins).
    pub fn insert_fapp_package(
        &self,
        input: &NewFappPackage<'_>,
        caller_is_admin: bool,
    ) -> Result<FappPackageMeta, FappStoreError> {
        self.insert_fapp_package_with_status(input, caller_is_admin, APP_STATUS_PUBLISHED)
    }

    /// Persists a verified `.fapp` archive blob and metadata into `fapp_packages` with an explicit
    /// initial lifecycle status (`published` for admins, `pending_admin_review` for non-admins).
    pub fn insert_fapp_package_with_status(
        &self,
        input: &NewFappPackage<'_>,
        caller_is_admin: bool,
        initial_status: &str,
    ) -> Result<FappPackageMeta, FappStoreError> {
        if !is_valid_app_status(initial_status) {
            return Err(FappStoreError::InvalidArgument(format!(
                "invalid initial app status `{initial_status}`"
            )));
        }
        let mut outcome: Result<FappPackageMeta, FappStoreError> =
            Err(FappStoreError::Database("transaction did not run".into()));
        let updated_at = ms_to_rfc3339(input.published_at_ms);
        let db_res = self.pool.with_conn(|conn| {
            let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                Ok(tx) => tx,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            let existing_owner: Option<i64> = match tx
                .query_row(
                    "SELECT publisher_user_id FROM fapp_packages
                     WHERE app_id = ?1
                     ORDER BY published_at_ms ASC, id ASC
                     LIMIT 1",
                    params![input.app_id],
                    |row| row.get(0),
                )
                .optional()
            {
                Ok(v) => v,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            if let Some(owner_uid) = existing_owner {
                if owner_uid != input.publisher_user_id && !caller_is_admin {
                    outcome = Err(FappStoreError::Forbidden(format!(
                        "app `{}` is already owned by another publisher",
                        input.app_id
                    )));
                    return Ok(());
                }
                let is_revoked: bool = match tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM fapp_packages WHERE app_id = ?1 AND status = 'revoked')",
                    params![input.app_id],
                    |row| row.get::<_, i64>(0),
                ) {
                    Ok(v) => v != 0,
                    Err(e) => {
                        outcome = Err(FappStoreError::from(e));
                        return Ok(());
                    }
                };
                if is_revoked {
                    outcome = Err(FappStoreError::Forbidden(format!(
                        "app `{}` has been permanently revoked and cannot accept new packages",
                        input.app_id
                    )));
                    return Ok(());
                }
                let is_blocked: bool = match tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM fapp_packages WHERE app_id = ?1 AND status IN ('quarantined', 'suspended'))",
                    params![input.app_id],
                    |row| row.get::<_, i64>(0),
                ) {
                    Ok(v) => v != 0,
                    Err(e) => {
                        outcome = Err(FappStoreError::from(e));
                        return Ok(());
                    }
                };
                if is_blocked && !caller_is_admin {
                    outcome = Err(FappStoreError::Forbidden(format!(
                        "app `{}` is quarantined or suspended and requires administrator review",
                        input.app_id
                    )));
                    return Ok(());
                }
            }

            let dup: bool = match tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM fapp_packages WHERE app_id = ?1 AND version = ?2)",
                params![input.app_id, input.version],
                |row| row.get::<_, i64>(0),
            ) {
                Ok(v) => v != 0,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            if dup {
                outcome = Err(FappStoreError::Conflict(format!(
                    "package `{}@{}` already exists",
                    input.app_id, input.version
                )));
                return Ok(());
            }

            let size_bytes = input.package_bytes.len() as u64;
            if let Err(e) = tx.execute(
                "INSERT INTO fapp_packages (
                    app_id, version, slug, title, description, category, trust_tier,
                    sha256, size_bytes, manifest_json, package_bytes,
                    publisher_user_id, published_at_ms, install_count,
                    distribution_kind, status, source_track, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 0, 'fappBundle', ?14, 'sdkUploaded', ?15)",
                params![
                    input.app_id,
                    input.version,
                    input.slug,
                    input.title,
                    input.description,
                    input.category,
                    input.trust_tier.as_str(),
                    input.sha256,
                    size_bytes as i64,
                    input.manifest_json,
                    input.package_bytes,
                    input.publisher_user_id,
                    input.published_at_ms,
                    initial_status,
                    &updated_at,
                ],
            ) {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }

            if let Err(e) = tx.commit() {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }
            outcome = Ok(FappPackageMeta {
                app_id: input.app_id.to_string(),
                version: input.version.to_string(),
                slug: input.slug.to_string(),
                title: input.title.to_string(),
                description: input.description.to_string(),
                category: input.category.to_string(),
                trust_tier: input.trust_tier,
                sha256: input.sha256.to_string(),
                size_bytes,
                manifest_json: input.manifest_json.to_string(),
                publisher_user_id: input.publisher_user_id,
                published_at_ms: input.published_at_ms,
                install_count: 0,
                distribution_kind: AppDistributionKind::FappBundle,
                launch_url: None,
                canonical_origin: None,
                status: initial_status.to_string(),
                source_track: AppSourceTrack::SdkUploaded,
                review_attestation_json: None,
                review_score: None,
                rubric_version: None,
                updated_at: updated_at.clone(),
                domain_verified: false,
                verified_domain_host: None,
                domain_verified_at: None,
                domain_verification_method: None,
                reverify_due_at: None,
                review_notes: None,
                review_reason_codes: Vec::new(),
                reviewed_by_user_id: None,
                reviewed_at: None,
                visibility: gpui_telegram_proto::ContentVisibility::Public,
                moderation_status: Some("approved".to_string()),
                moderation_summary: None,
                moderation_model: None,
                moderation_sha256: None,
            });
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Atomically upserts a server-verified dual-track (`fappBundle` or `hostedUrl`) store
    /// submission into `fapp_packages`, enforcing ownership, quarantine/revocation protection,
    /// immutable published `.fapp` version safety, and Track A canonical-origin deduplication.
    pub fn upsert_submission_package(
        &self,
        input: &NewStoreSubmission<'_>,
        caller_is_admin: bool,
    ) -> Result<FappPackageMeta, FappStoreError> {
        if !is_valid_app_status(input.status) {
            return Err(FappStoreError::InvalidArgument(format!(
                "invalid app status `{}`",
                input.status
            )));
        }
        if input.distribution_kind == AppDistributionKind::FappBundle && input.package_bytes.is_empty()
        {
            return Err(FappStoreError::InvalidArgument(
                "fappBundle submission must include non-empty package_bytes".to_string(),
            ));
        }
        let normalized_origin = input
            .canonical_origin
            .map(|o| o.trim().to_ascii_lowercase())
            .filter(|o| !o.is_empty());
        if input.distribution_kind == AppDistributionKind::HostedUrl
            && (input.launch_url.map(str::trim).unwrap_or("").is_empty()
                || normalized_origin.is_none())
        {
            return Err(FappStoreError::InvalidArgument(
                "hostedUrl submission must include launch_url and canonical_origin".to_string(),
            ));
        }

        let mut outcome: Result<FappPackageMeta, FappStoreError> =
            Err(FappStoreError::Database("transaction did not run".into()));
        let db_res = self.pool.with_conn(|conn| {
            let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                Ok(tx) => tx,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };

            // 1. Track A canonical-origin deduplication inside the write transaction.
            if input.distribution_kind == AppDistributionKind::HostedUrl {
                if let Some(ref origin) = normalized_origin {
                    let origin_conflict: Option<(String, i64)> = match tx
                        .query_row(
                            "SELECT app_id, publisher_user_id FROM fapp_packages
                             WHERE distribution_kind = 'hostedUrl'
                               AND LOWER(canonical_origin) = LOWER(?1)
                               AND status IN ('published', 'pending_admin_review')
                               AND visibility != 'private'
                             ORDER BY published_at_ms DESC
                             LIMIT 1",
                            params![origin],
                            |row| Ok((row.get(0)?, row.get(1)?)),
                        )
                        .optional()
                    {
                        Ok(v) => v,
                        Err(e) => {
                            outcome = Err(FappStoreError::from(e));
                            return Ok(());
                        }
                    };
                    if let Some((existing_app_id, existing_owner)) = origin_conflict {
                        if existing_app_id != input.app_id {
                            outcome = Err(FappStoreError::Conflict(format!(
                                "origin `{origin}` is already listed under app `{existing_app_id}`"
                            )));
                            return Ok(());
                        }
                        if existing_owner != input.publisher_user_id && !caller_is_admin {
                            outcome = Err(FappStoreError::Conflict(format!(
                                "origin `{origin}` is already listed by another publisher"
                            )));
                            return Ok(());
                        }
                    }
                }
            }

            // 2. Ownership, quarantine & permanent revocation check for existing app_id rows.
            let existing_owner: Option<i64> = match tx
                .query_row(
                    "SELECT publisher_user_id FROM fapp_packages
                     WHERE app_id = ?1
                     ORDER BY published_at_ms ASC, id ASC
                     LIMIT 1",
                    params![input.app_id],
                    |row| row.get(0),
                )
                .optional()
            {
                Ok(v) => v,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            if let Some(owner_uid) = existing_owner {
                if owner_uid != input.publisher_user_id && !caller_is_admin {
                    outcome = Err(FappStoreError::Forbidden(format!(
                        "app `{}` is already owned by another publisher",
                        input.app_id
                    )));
                    return Ok(());
                }
                let is_revoked: bool = match tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM fapp_packages WHERE app_id = ?1 AND status = 'revoked')",
                    params![input.app_id],
                    |row| row.get::<_, i64>(0),
                ) {
                    Ok(v) => v != 0,
                    Err(e) => {
                        outcome = Err(FappStoreError::from(e));
                        return Ok(());
                    }
                };
                if is_revoked {
                    outcome = Err(FappStoreError::Forbidden(format!(
                        "app `{}` has been permanently revoked and cannot be resubmitted",
                        input.app_id
                    )));
                    return Ok(());
                }
                let is_quarantined: bool = match tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM fapp_packages WHERE app_id = ?1 AND status = 'quarantined')",
                    params![input.app_id],
                    |row| row.get::<_, i64>(0),
                ) {
                    Ok(v) => v != 0,
                    Err(e) => {
                        outcome = Err(FappStoreError::from(e));
                        return Ok(());
                    }
                };
                if is_quarantined && !caller_is_admin {
                    outcome = Err(FappStoreError::Forbidden(format!(
                        "app `{}` is quarantined and requires administrator review",
                        input.app_id
                    )));
                    return Ok(());
                }
            }

            // 3. Preserve immutability of already-published .fapp binary versions.
            let existing_version: Option<(String, String, i64)> = match tx
                .query_row(
                    "SELECT status, sha256, install_count FROM fapp_packages
                     WHERE app_id = ?1 AND version = ?2",
                    params![input.app_id, input.version],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()
            {
                Ok(v) => v,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            let preserved_installs = existing_version
                .as_ref()
                .map(|(_, _, cnt)| (*cnt).max(0) as u64)
                .unwrap_or(0);
            if let Some((cur_status, cur_sha, _)) = existing_version {
                if input.distribution_kind == AppDistributionKind::FappBundle
                    && cur_status == APP_STATUS_PUBLISHED
                    && !cur_sha.eq_ignore_ascii_case(input.sha256)
                {
                    outcome = Err(FappStoreError::Conflict(format!(
                        "published package `{}@{}` is immutable; bump the SemVer version to submit an update",
                        input.app_id, input.version
                    )));
                    return Ok(());
                }
            }

            let size_bytes = input.package_bytes.len() as u64;
            if let Err(e) = tx.execute(
                "INSERT INTO fapp_packages (
                    app_id, version, slug, title, description, category, trust_tier,
                    sha256, size_bytes, manifest_json, package_bytes,
                    publisher_user_id, published_at_ms, install_count,
                    distribution_kind, launch_url, canonical_origin, status, source_track,
                    review_attestation_json, review_score, rubric_version, updated_at,
                    domain_verified, verified_domain_host, domain_verified_at,
                    domain_verification_method, reverify_due_at,
                    review_notes, review_reason_codes_json, reviewed_by_user_id, reviewed_at,
                    visibility, moderation_status, moderation_summary, moderation_model, moderation_sha256
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 0, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, NULL, '[]', NULL, NULL, ?28, ?29, ?30, ?31, ?32)
                 ON CONFLICT(app_id, version) DO UPDATE SET
                    slug = excluded.slug,
                    title = excluded.title,
                    description = excluded.description,
                    category = excluded.category,
                    trust_tier = excluded.trust_tier,
                    sha256 = excluded.sha256,
                    size_bytes = excluded.size_bytes,
                    manifest_json = excluded.manifest_json,
                    package_bytes = excluded.package_bytes,
                    distribution_kind = excluded.distribution_kind,
                    launch_url = excluded.launch_url,
                    canonical_origin = excluded.canonical_origin,
                    status = excluded.status,
                    source_track = excluded.source_track,
                    review_attestation_json = excluded.review_attestation_json,
                    review_score = excluded.review_score,
                    rubric_version = excluded.rubric_version,
                    updated_at = excluded.updated_at,
                    domain_verified = excluded.domain_verified,
                    verified_domain_host = excluded.verified_domain_host,
                    domain_verified_at = excluded.domain_verified_at,
                    domain_verification_method = excluded.domain_verification_method,
                    reverify_due_at = excluded.reverify_due_at,
                    review_notes = NULL,
                    review_reason_codes_json = '[]',
                    reviewed_by_user_id = NULL,
                    reviewed_at = NULL,
                    visibility = excluded.visibility,
                    moderation_status = excluded.moderation_status,
                    moderation_summary = excluded.moderation_summary,
                    moderation_model = excluded.moderation_model,
                    moderation_sha256 = excluded.moderation_sha256",
                params![
                    input.app_id,
                    input.version,
                    input.slug,
                    input.title,
                    input.description,
                    input.category,
                    input.trust_tier.as_str(),
                    input.sha256,
                    size_bytes as i64,
                    input.manifest_json,
                    input.package_bytes,
                    input.publisher_user_id,
                    input.published_at_ms,
                    input.distribution_kind.as_str(),
                    input.launch_url,
                    normalized_origin.as_deref(),
                    input.status,
                    input.source_track.as_str(),
                    input.review_attestation_json,
                    i64::from(input.review_score),
                    input.rubric_version,
                    input.updated_at,
                    i64::from(input.domain_verified),
                    input.verified_domain_host,
                    input.domain_verified_at,
                    input.domain_verification_method,
                    input.reverify_due_at,
                    input.visibility.as_str(),
                    input.moderation_status,
                    input.moderation_summary,
                    input.moderation_model,
                    input.moderation_sha256,
                ],
            ) {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }

            if let Err(e) = tx.commit() {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }
            outcome = Ok(FappPackageMeta {
                app_id: input.app_id.to_string(),
                version: input.version.to_string(),
                slug: input.slug.to_string(),
                title: input.title.to_string(),
                description: input.description.to_string(),
                category: input.category.to_string(),
                trust_tier: input.trust_tier,
                sha256: input.sha256.to_string(),
                size_bytes,
                manifest_json: input.manifest_json.to_string(),
                publisher_user_id: input.publisher_user_id,
                published_at_ms: input.published_at_ms,
                install_count: preserved_installs,
                distribution_kind: input.distribution_kind,
                launch_url: input.launch_url.map(str::to_string),
                canonical_origin: normalized_origin,
                status: input.status.to_string(),
                source_track: input.source_track,
                review_attestation_json: Some(input.review_attestation_json.to_string()),
                review_score: Some(input.review_score),
                rubric_version: Some(input.rubric_version.to_string()),
                updated_at: input.updated_at.to_string(),
                domain_verified: input.domain_verified,
                verified_domain_host: input.verified_domain_host.map(str::to_string),
                domain_verified_at: input.domain_verified_at.map(str::to_string),
                domain_verification_method: input.domain_verification_method.map(str::to_string),
                reverify_due_at: input.reverify_due_at.map(str::to_string),
                review_notes: None,
                review_reason_codes: Vec::new(),
                reviewed_by_user_id: None,
                reviewed_at: None,
                visibility: input.visibility,
                moderation_status: Some(input.moderation_status.to_string()),
                moderation_summary: input.moderation_summary.map(str::to_string),
                moderation_model: input.moderation_model.map(str::to_string),
                moderation_sha256: input.moderation_sha256.map(str::to_string),
            });
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Lists all stored `.fapp` / `hostedUrl` package metadata rows (excluding binary blobs).
    pub fn list_fapp_packages_meta(&self) -> Result<Vec<FappPackageMeta>, FappStoreError> {
        let sql = format!(
            "SELECT {FAPP_PACKAGE_META_COLS} FROM fapp_packages ORDER BY app_id ASC, published_at_ms DESC"
        );
        self.pool
            .with_reader(|conn| {
                let mut stmt = conn.prepare(&sql).map_err(|e| {
                    gpui_telegram_core::error::TelegramError::Database(e.to_string())
                })?;
                let rows = stmt
                    .query_map([], row_to_package_meta)
                    .map_err(|e| {
                        gpui_telegram_core::error::TelegramError::Database(e.to_string())
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|e| {
                        gpui_telegram_core::error::TelegramError::Database(e.to_string())
                    })?;
                Ok(rows)
            })
            .map_err(|e| FappStoreError::Database(e.to_string()))
    }

    /// Lists published catalog package metadata rows (`status = 'published'`, `visibility != 'private'`),
    /// optionally filtered by `distribution_kind`.
    pub fn list_published_fapp_packages_meta(
        &self,
        distribution_kind: Option<AppDistributionKind>,
    ) -> Result<Vec<FappPackageMeta>, FappStoreError> {
        self.pool
            .with_reader(|conn| {
                let rows = match distribution_kind {
                    Some(kind) => {
                        let sql = format!(
                            "SELECT {FAPP_PACKAGE_META_COLS} FROM fapp_packages \
                             WHERE status = 'published' AND visibility != 'private' \
                               AND moderation_status != 'taken_down' AND distribution_kind = ?1 \
                             ORDER BY app_id ASC, published_at_ms DESC"
                        );
                        let mut stmt = conn.prepare(&sql).map_err(|e| {
                            gpui_telegram_core::error::TelegramError::Database(e.to_string())
                        })?;
                        let collected = stmt
                            .query_map(params![kind.as_str()], row_to_package_meta)
                            .map_err(|e| {
                                gpui_telegram_core::error::TelegramError::Database(e.to_string())
                            })?
                            .collect::<std::result::Result<Vec<_>, _>>()
                            .map_err(|e| {
                                gpui_telegram_core::error::TelegramError::Database(e.to_string())
                            })?;
                        collected
                    }
                    None => {
                        let sql = format!(
                            "SELECT {FAPP_PACKAGE_META_COLS} FROM fapp_packages \
                             WHERE status = 'published' AND visibility != 'private' \
                               AND moderation_status != 'taken_down' \
                             ORDER BY app_id ASC, published_at_ms DESC"
                        );
                        let mut stmt = conn.prepare(&sql).map_err(|e| {
                            gpui_telegram_core::error::TelegramError::Database(e.to_string())
                        })?;
                        let collected = stmt
                            .query_map([], row_to_package_meta)
                            .map_err(|e| {
                                gpui_telegram_core::error::TelegramError::Database(e.to_string())
                            })?
                            .collect::<std::result::Result<Vec<_>, _>>()
                            .map_err(|e| {
                                gpui_telegram_core::error::TelegramError::Database(e.to_string())
                            })?;
                        collected
                    }
                };
                Ok(rows)
            })
            .map_err(|e| FappStoreError::Database(e.to_string()))
    }

    /// Lists all versions' metadata for a single `app_id`.
    pub fn list_fapp_package_versions_meta(
        &self,
        app_id: &str,
    ) -> Result<Vec<FappPackageMeta>, FappStoreError> {
        let sql = format!(
            "SELECT {FAPP_PACKAGE_META_COLS} FROM fapp_packages \
             WHERE app_id = ?1 ORDER BY published_at_ms DESC"
        );
        self.pool
            .with_reader(|conn| {
                let mut stmt = conn.prepare(&sql).map_err(|e| {
                    gpui_telegram_core::error::TelegramError::Database(e.to_string())
                })?;
                let rows = stmt
                    .query_map(params![app_id], row_to_package_meta)
                    .map_err(|e| {
                        gpui_telegram_core::error::TelegramError::Database(e.to_string())
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|e| {
                        gpui_telegram_core::error::TelegramError::Database(e.to_string())
                    })?;
                Ok(rows)
            })
            .map_err(|e| FappStoreError::Database(e.to_string()))
    }

    /// Looks up an active (`published` or `pending_admin_review`) Track A `hostedUrl` app matching
    /// `canonical_origin` (case-insensitive) for duplicate-origin prevention.
    pub fn find_published_hosted_app_by_origin(
        &self,
        canonical_origin: &str,
    ) -> Result<Option<FappPackageMeta>, FappStoreError> {
        let origin = canonical_origin.trim();
        if origin.is_empty() {
            return Ok(None);
        }
        let sql = format!(
            "SELECT {FAPP_PACKAGE_META_COLS} FROM fapp_packages \
             WHERE distribution_kind = 'hostedUrl' \
               AND LOWER(canonical_origin) = LOWER(?1) \
               AND status IN ('published', 'pending_admin_review') \
               AND visibility != 'private' \
             ORDER BY published_at_ms DESC LIMIT 1"
        );
        self.pool
            .with_reader(|conn| {
                conn.query_row(&sql, params![origin], row_to_package_meta)
                    .optional()
                    .map_err(|e| {
                        gpui_telegram_core::error::TelegramError::Database(e.to_string())
                    })
            })
            .map_err(|e| FappStoreError::Database(e.to_string()))
    }

    /// Returns `true` if any version row exists for `app_id`.
    pub fn fapp_app_exists(&self, app_id: &str) -> Result<bool, FappStoreError> {
        let exists = self
            .pool
            .with_reader(|conn| {
                conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM fapp_packages WHERE app_id = ?1)",
                    params![app_id],
                    |row| row.get::<_, i64>(0),
                )
                .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))
            })
            .map_err(|e| FappStoreError::Database(e.to_string()))?;
        Ok(exists != 0)
    }

    /// Counts accepted submissions by `user_id` since `since_rfc3339` for daily rate limiting
    /// (`MAX_DAILY_NEW_APP_SUBMISSIONS` new apps/day, `MAX_DAILY_UPDATE_SUBMISSIONS` updates/day).
    pub fn count_user_submissions_since(
        &self,
        user_id: i64,
        since_rfc3339: &str,
    ) -> Result<UserSubmissionCounts, FappStoreError> {
        let since_ms = DateTime::parse_from_rfc3339(since_rfc3339)
            .map(|dt| dt.timestamp_millis())
            .map_err(|e| {
                FappStoreError::InvalidArgument(format!("invalid since_rfc3339 timestamp: {e}"))
            })?;
        self.pool
            .with_reader(|conn| {
                let total: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM fapp_review_audits
                         WHERE publisher_user_id = ?1
                           AND created_at >= ?2
                           AND server_outcome IN ('published', 'pending_admin_review')",
                        params![user_id, since_rfc3339],
                        |row| row.get(0),
                    )
                    .map_err(|e| {
                        gpui_telegram_core::error::TelegramError::Database(e.to_string())
                    })?;
                let new_apps: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM (
                             SELECT app_id, MIN(published_at_ms) AS first_ms
                             FROM fapp_packages
                             WHERE publisher_user_id = ?1
                             GROUP BY app_id
                             HAVING first_ms >= ?2
                         )",
                        params![user_id, since_ms],
                        |row| row.get(0),
                    )
                    .map_err(|e| {
                        gpui_telegram_core::error::TelegramError::Database(e.to_string())
                    })?;
                let total_u = total.max(0) as u32;
                let new_u = new_apps.max(0) as u32;
                let updates_u = total_u.saturating_sub(new_u);
                Ok(UserSubmissionCounts {
                    new_apps: new_u,
                    updates: updates_u,
                    total: total_u,
                })
            })
            .map_err(|e| FappStoreError::Database(e.to_string()))
    }

    /// Lists all store submissions owned by `user_id` (grouped by `app_id`, latest version first).
    pub fn list_submissions_by_publisher(
        &self,
        user_id: i64,
    ) -> Result<Vec<MyAppSubmissionItemDto>, FappStoreError> {
        let sql = format!(
            "SELECT {FAPP_PACKAGE_META_COLS} FROM fapp_packages \
             WHERE publisher_user_id = ?1 ORDER BY published_at_ms DESC, id DESC"
        );
        let rows = self
            .pool
            .with_reader(|conn| {
                let mut stmt = conn.prepare(&sql).map_err(|e| {
                    gpui_telegram_core::error::TelegramError::Database(e.to_string())
                })?;
                let collected = stmt
                    .query_map(params![user_id], row_to_package_meta)
                    .map_err(|e| {
                        gpui_telegram_core::error::TelegramError::Database(e.to_string())
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|e| {
                        gpui_telegram_core::error::TelegramError::Database(e.to_string())
                    })?;
                Ok(collected)
            })
            .map_err(|e| FappStoreError::Database(e.to_string()))?;

        let repo_meta_map = self.get_app_repo_catalog_metadata_map().unwrap_or_default();
        let draft_repos = self.list_owned_draft_repos(user_id).unwrap_or_default();

        let mut grouped: BTreeMap<String, Vec<FappPackageMeta>> = BTreeMap::new();
        for row in rows {
            grouped.entry(row.app_id.clone()).or_default().push(row);
        }

        let mut items = Vec::with_capacity(grouped.len() + draft_repos.len());
        for (_, mut versions) in grouped {
            versions.sort_by(|a, b| {
                let va = SemVer::parse(&a.version);
                let vb = SemVer::parse(&b.version);
                vb.cmp(&va)
                    .then_with(|| b.published_at_ms.cmp(&a.published_at_ms))
                    .then_with(|| b.version.cmp(&a.version))
            });
            let total_installs: u64 = versions
                .iter()
                .fold(0u64, |acc, v| acc.saturating_add(v.install_count));
            let earliest_ms = versions
                .iter()
                .map(|v| v.published_at_ms)
                .min()
                .unwrap_or(0);
            let latest = &versions[0];
            let manifest_opt =
                serde_json::from_str::<FabushiAppManifestV1>(&latest.manifest_json).ok();
            let icon_url = manifest_opt
                .as_ref()
                .and_then(|m| m.hosted_web.as_ref())
                .and_then(|hw| hw.icon_url.clone());
            let parsed_att = latest
                .review_attestation_json
                .as_deref()
                .and_then(|raw| serde_json::from_str::<LocalAiReviewAttestationDto>(raw).ok());
            let review_summary = parsed_att
                .as_ref()
                .map(|att| att.verdict.summary.clone())
                .filter(|s| !s.trim().is_empty());
            let ai_advisory_verdict = parsed_att.as_ref().map(|att| {
                serde_json::to_value(att.verdict.decision)
                    .ok()
                    .and_then(|v| v.as_str().map(ToString::to_string))
                    .unwrap_or_else(|| "unknown".to_string())
            });

            let published_versions: Vec<&str> = versions
                .iter()
                .filter(|v| v.status == APP_STATUS_PUBLISHED)
                .map(|v| v.version.as_str())
                .collect();
            let repo_meta = repo_meta_map.get(&latest.app_id);
            let active_stable_version = repo_meta
                .and_then(|m| m.active_stable_version.clone())
                .filter(|sv| published_versions.contains(&sv.as_str()))
                .or_else(|| published_versions.first().map(|s| (*s).to_string()));
            let active_beta_version = repo_meta
                .and_then(|m| m.active_beta_version.clone())
                .filter(|bv| published_versions.contains(&bv.as_str()));
            let head_rev_id = repo_meta.and_then(|m| m.head_rev_id.clone());
            let repository_url = repo_meta
                .and_then(|m| m.repository_url.clone())
                .or_else(|| {
                    manifest_opt
                        .as_ref()
                        .and_then(|m| m.listing.as_ref())
                        .and_then(|l| l.repository_url.clone())
                });
            let allow_remix = match repo_meta {
                Some(m) if m.has_repo_row => m.allow_remix,
                _ => manifest_opt
                    .as_ref()
                    .and_then(|m| m.listing.as_ref())
                    .is_some_and(|l| l.allow_remix),
            };
            let version_list: Vec<String> = versions.iter().map(|v| v.version.clone()).collect();

            items.push(MyAppSubmissionItemDto {
                app_id: latest.app_id.clone(),
                slug: latest.slug.clone(),
                name: latest.title.clone(),
                description: latest.description.clone(),
                version: latest.version.clone(),
                category: latest.category.clone(),
                distribution_kind: latest.distribution_kind,
                trust_tier: latest.trust_tier,
                status: latest.status.clone(),
                launch_url: latest.launch_url.clone(),
                icon_url,
                review_score: latest.review_score,
                rubric_version: latest.rubric_version.clone(),
                review_summary: review_summary.clone(),
                install_count: total_installs,
                created_at: ms_to_rfc3339(earliest_ms),
                updated_at: latest.updated_at.clone(),
                active_stable_version,
                active_beta_version,
                head_rev_id,
                repository_url,
                allow_remix,
                versions: version_list,
                domain_verified: latest.domain_verified,
                verified_domain: latest.verified_domain_host.clone(),
                domain_verification_method: latest.domain_verification_method.clone(),
                domain_verified_at: latest.domain_verified_at.clone(),
                review_notes: latest.review_notes.clone(),
                review_reason_codes: latest.review_reason_codes.clone(),
                reviewed_by_user_id: latest.reviewed_by_user_id,
                reviewed_at: latest.reviewed_at.clone(),
                ai_advisory_score: latest.review_score,
                ai_advisory_verdict,
                ai_advisory_summary: review_summary,
                visibility: latest.visibility,
                moderation_status: latest.moderation_status.clone(),
                moderation_summary: latest.moderation_summary.clone(),
            });
        }

        for draft in draft_repos {
            let m = draft.manifest.as_ref();
            items.push(MyAppSubmissionItemDto {
                app_id: draft.app_id.clone(),
                slug: draft.slug.clone(),
                name: m
                    .map(|man| man.name.clone())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| draft.slug.clone()),
                description: m.map(|man| man.description.clone()).unwrap_or_default(),
                version: m
                    .map(|man| man.version.clone())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "0.1.0".to_string()),
                category: m
                    .map(|man| man.category.clone())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "productivity".to_string()),
                distribution_kind: AppDistributionKind::FappBundle,
                trust_tier: AppTrustTier::LocalDev,
                status: APP_STATUS_DRAFT.to_string(),
                launch_url: None,
                icon_url: None,
                review_score: None,
                rubric_version: None,
                review_summary: None,
                install_count: 0,
                created_at: ms_to_rfc3339(draft.created_at_ms),
                updated_at: ms_to_rfc3339(draft.updated_at_ms),
                active_stable_version: None,
                active_beta_version: None,
                head_rev_id: draft.head_rev_id,
                repository_url: draft.repository_url,
                allow_remix: draft.allow_remix,
                versions: Vec::new(),
                ..MyAppSubmissionItemDto::default()
            });
        }

        items.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.app_id.cmp(&b.app_id))
        });
        Ok(items)
    }

    /// Lists store submissions for the moderator review queue, joining publisher profiles,
    /// verified domain proof snapshots, advisory AI screening metadata, and abuse report counts.
    pub fn list_admin_review_queue(
        &self,
        status_filter: Option<&str>,
    ) -> Result<Vec<AdminReviewQueueItemDto>, FappStoreError> {
        let all_rows = self.list_fapp_packages_meta()?;
        let normalized_filter = status_filter
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(APP_STATUS_PENDING_ADMIN_REVIEW);
        let include_all = normalized_filter.eq_ignore_ascii_case("all");

        let mut grouped: BTreeMap<String, Vec<FappPackageMeta>> = BTreeMap::new();
        for row in all_rows {
            grouped.entry(row.app_id.clone()).or_default().push(row);
        }

        let publisher_ids: Vec<i64> = grouped
            .values()
            .filter_map(|v| v.first().map(|m| m.publisher_user_id))
            .collect();
        let profiles = self.lookup_publisher_profiles(&publisher_ids);

        let report_counts: HashMap<String, u32> = self
            .pool
            .with_reader(|conn| {
                let mut stmt = conn
                    .prepare("SELECT app_id, COUNT(*) FROM fapp_abuse_reports GROUP BY app_id")
                    .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
                let pairs = stmt
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?.max(0) as u32)))
                    .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
                Ok(pairs.into_iter().collect())
            })
            .unwrap_or_default();

        let mut items = Vec::new();
        for (_, mut versions) in grouped {
            versions.sort_by(|a, b| {
                let va = SemVer::parse(&a.version);
                let vb = SemVer::parse(&b.version);
                vb.cmp(&va)
                    .then_with(|| b.published_at_ms.cmp(&a.published_at_ms))
                    .then_with(|| b.version.cmp(&a.version))
            });
            let latest = &versions[0];
            if !include_all && !latest.status.eq_ignore_ascii_case(normalized_filter) {
                continue;
            }
            let (publisher_username, publisher_display_name) = profiles
                .get(&latest.publisher_user_id)
                .cloned()
                .unwrap_or((None, None));
            let proof_snapshot_json = latest
                .verified_domain_host
                .as_deref()
                .and_then(|host| self.get_verified_domain_by_host(host).ok().flatten())
                .map(|vd| vd.proof_snapshot_json);
            let parsed_att = latest
                .review_attestation_json
                .as_deref()
                .and_then(|raw| serde_json::from_str::<LocalAiReviewAttestationDto>(raw).ok());
            let ai_advisory_summary = parsed_att
                .as_ref()
                .map(|att| att.verdict.summary.clone())
                .filter(|s| !s.trim().is_empty());
            let ai_advisory_verdict = parsed_att.as_ref().map(|att| {
                serde_json::to_value(att.verdict.decision)
                    .ok()
                    .and_then(|v| v.as_str().map(ToString::to_string))
                    .unwrap_or_else(|| "unknown".to_string())
            });

            items.push(AdminReviewQueueItemDto {
                app_id: latest.app_id.clone(),
                slug: latest.slug.clone(),
                name: latest.title.clone(),
                version: latest.version.clone(),
                description: latest.description.clone(),
                category: latest.category.clone(),
                distribution_kind: latest.distribution_kind,
                trust_tier: latest.trust_tier,
                status: latest.status.clone(),
                publisher_user_id: latest.publisher_user_id,
                publisher_username,
                publisher_display_name,
                launch_url: latest.launch_url.clone(),
                canonical_origin: latest.canonical_origin.clone(),
                domain_verified: latest.domain_verified,
                verified_domain: latest.verified_domain_host.clone(),
                domain_verification_method: latest.domain_verification_method.clone(),
                domain_verified_at: latest.domain_verified_at.clone(),
                proof_snapshot_json,
                ai_advisory_score: latest.review_score,
                ai_advisory_verdict,
                ai_advisory_summary,
                review_notes: latest.review_notes.clone(),
                review_reason_codes: latest.review_reason_codes.clone(),
                report_count: report_counts.get(&latest.app_id).copied().unwrap_or(0),
                submitted_at: ms_to_rfc3339(latest.published_at_ms),
                updated_at: latest.updated_at.clone(),
            });
        }
        items.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.app_id.cmp(&b.app_id))
        });
        Ok(items)
    }

    /// Atomically applies a moderator decision (`approve`, `request_changes`, `reject`, `suspend`,
    /// `revoke`) enforcing the canonical FSM and recording an immutable audit entry.
    pub fn apply_admin_review_decision(
        &self,
        app_id: &str,
        version_opt: Option<&str>,
        reviewer_user_id: i64,
        action: ModeratorDecisionAction,
        reason_codes: &[String],
        notes: Option<&str>,
    ) -> Result<AdminReviewDecisionResponse, FappStoreError> {
        if !is_valid_app_id(app_id) {
            return Err(FappStoreError::InvalidArgument(format!(
                "invalid appId `{app_id}`"
            )));
        }
        let target_status = action.target_status();
        let clean_notes = notes
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(2000).collect::<String>());
        let clean_codes: Vec<String> = reason_codes
            .iter()
            .map(|c| c.trim().to_ascii_lowercase())
            .filter(|c| !c.is_empty())
            .take(16)
            .collect();
        let reason_codes_json =
            serde_json::to_string(&clean_codes).unwrap_or_else(|_| "[]".to_string());
        let now_rfc3339 = Utc::now().to_rfc3339();
        let select_sql = format!(
            "SELECT {FAPP_PACKAGE_META_COLS} FROM fapp_packages \
             WHERE app_id = ?1 ORDER BY published_at_ms DESC, id DESC"
        );

        let mut outcome: Result<AdminReviewDecisionResponse, FappStoreError> =
            Err(FappStoreError::Database("transaction did not run".into()));
        let db_res = self.pool.with_conn(|conn| {
            let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                Ok(tx) => tx,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            let mut versions: Vec<FappPackageMeta> = {
                let mut stmt = match tx.prepare(&select_sql) {
                    Ok(s) => s,
                    Err(e) => {
                        outcome = Err(FappStoreError::from(e));
                        return Ok(());
                    }
                };
                match stmt
                    .query_map(params![app_id], row_to_package_meta)
                    .and_then(|iter| iter.collect::<rusqlite::Result<Vec<_>>>())
                {
                    Ok(v) => v,
                    Err(e) => {
                        outcome = Err(FappStoreError::from(e));
                        return Ok(());
                    }
                }
            };
            if versions.is_empty() {
                outcome = Err(FappStoreError::NotFound(format!(
                    "app `{app_id}` was not found"
                )));
                return Ok(());
            }
            versions.sort_by(|a, b| {
                let va = SemVer::parse(&a.version);
                let vb = SemVer::parse(&b.version);
                vb.cmp(&va)
                    .then_with(|| b.published_at_ms.cmp(&a.published_at_ms))
                    .then_with(|| b.version.cmp(&a.version))
            });
            let target = if let Some(want_ver) = version_opt.map(str::trim).filter(|s| !s.is_empty()) {
                match versions.iter().find(|v| v.version == want_ver) {
                    Some(v) => v.clone(),
                    None => {
                        outcome = Err(FappStoreError::NotFound(format!(
                            "app `{app_id}@{want_ver}` was not found"
                        )));
                        return Ok(());
                    }
                }
            } else {
                versions[0].clone()
            };

            let prev_status = target.status.clone();
            if prev_status == APP_STATUS_REVOKED {
                outcome = Err(FappStoreError::Conflict(format!(
                    "app `{app_id}` is permanently revoked and cannot transition to `{target_status}`"
                )));
                return Ok(());
            }
            if prev_status != target_status && !can_transition_app_status(&prev_status, target_status) {
                outcome = Err(FappStoreError::Conflict(format!(
                    "invalid moderation transition `{prev_status}` -> `{target_status}` for `{app_id}`"
                )));
                return Ok(());
            }

            if target_status == APP_STATUS_PUBLISHED
                && target.distribution_kind == AppDistributionKind::HostedUrl
            {
                if let Some(ref origin) = target.canonical_origin {
                    let clash: Option<String> = match tx
                        .query_row(
                            "SELECT app_id FROM fapp_packages
                             WHERE distribution_kind = 'hostedUrl'
                               AND LOWER(canonical_origin) = LOWER(?1)
                               AND status = 'published'
                               AND app_id != ?2
                             LIMIT 1",
                            params![origin, app_id],
                            |r| r.get(0),
                        )
                        .optional()
                    {
                        Ok(v) => v,
                        Err(e) => {
                            outcome = Err(FappStoreError::from(e));
                            return Ok(());
                        }
                    };
                    if let Some(other_app) = clash {
                        outcome = Err(FappStoreError::Conflict(format!(
                            "origin `{origin}` is already published under `{other_app}`"
                        )));
                        return Ok(());
                    }
                }
            }

            let update_res = if version_opt.is_some()
                && !matches!(
                    action,
                    ModeratorDecisionAction::Suspend | ModeratorDecisionAction::Revoke
                ) {
                tx.execute(
                    "UPDATE fapp_packages
                     SET status = ?1,
                         review_notes = ?2,
                         review_reason_codes_json = ?3,
                         reviewed_by_user_id = ?4,
                         reviewed_at = ?5,
                         updated_at = ?5
                     WHERE app_id = ?6 AND version = ?7",
                    params![
                        target_status,
                        clean_notes.as_deref(),
                        &reason_codes_json,
                        reviewer_user_id,
                        &now_rfc3339,
                        app_id,
                        &target.version,
                    ],
                )
            } else {
                tx.execute(
                    "UPDATE fapp_packages
                     SET status = ?1,
                         review_notes = ?2,
                         review_reason_codes_json = ?3,
                         reviewed_by_user_id = ?4,
                         reviewed_at = ?5,
                         updated_at = ?5
                     WHERE app_id = ?6",
                    params![
                        target_status,
                        clean_notes.as_deref(),
                        &reason_codes_json,
                        reviewer_user_id,
                        &now_rfc3339,
                        app_id,
                    ],
                )
            };
            if let Err(e) = update_res {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }

            if action == ModeratorDecisionAction::Approve {
                let target_channel: String = tx
                    .query_row(
                        "SELECT details_json FROM fapp_moderation_audit_log
                         WHERE app_id = ?1 AND version = ?2 AND action = 'submit'
                         ORDER BY id DESC LIMIT 1",
                        params![app_id, &target.version],
                        |r| r.get::<_, Option<String>>(0),
                    )
                    .optional()
                    .ok()
                    .flatten()
                    .flatten()
                    .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
                    .and_then(|v| {
                        v.get("targetChannel")
                            .and_then(|c| c.as_str())
                            .map(|s| s.to_ascii_lowercase())
                    })
                    .filter(|c| c == "beta" || c == "stable")
                    .unwrap_or_else(|| "stable".to_string());
                let now_ms = Utc::now().timestamp_millis();
                let ch_reason = format!(
                    "Approved v{} for {} channel by moderator {}",
                    target.version, target_channel, reviewer_user_id
                );
                let _ = tx.execute(
                    "INSERT INTO miniapp_channel_pointers (
                        app_id, channel, version, updated_by_user_id, reason, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(app_id, channel) DO UPDATE SET
                        version = excluded.version,
                        updated_by_user_id = excluded.updated_by_user_id,
                        reason = excluded.reason,
                        updated_at_ms = excluded.updated_at_ms",
                    params![
                        app_id,
                        &target_channel,
                        &target.version,
                        reviewer_user_id,
                        &ch_reason,
                        now_ms,
                    ],
                );
            }

            let self_reviewed = reviewer_user_id == target.publisher_user_id;
            let details = serde_json::json!({
                "decision": action.as_str(),
                "selfReviewed": self_reviewed,
                "publisherUserId": target.publisher_user_id,
                "version": target.version,
            })
            .to_string();
            let audit_id = match insert_moderation_audit_on_conn(
                &tx,
                &NewModerationAuditEntry {
                    app_id,
                    version: Some(&target.version),
                    normalized_host: target.verified_domain_host.as_deref(),
                    actor_user_id: reviewer_user_id,
                    actor_role: "admin",
                    action: action.as_str(),
                    from_status: Some(&prev_status),
                    to_status: Some(target_status),
                    reason_codes: &clean_codes,
                    notes: clean_notes.as_deref(),
                    details_json: Some(&details),
                    created_at: &now_rfc3339,
                },
            ) {
                Ok(id) => id,
                Err(e) => {
                    outcome = Err(e);
                    return Ok(());
                }
            };
            if let Err(e) = tx.commit() {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }
            outcome = Ok(AdminReviewDecisionResponse {
                app_id: app_id.to_string(),
                version: target.version.clone(),
                previous_status: prev_status,
                status: target_status.to_string(),
                reviewed_by_user_id: reviewer_user_id,
                reviewed_at: now_rfc3339.clone(),
                audit_id,
                message: format!("App `{app_id}@{}` transitioned to `{target_status}`", target.version),
            });
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Updates the status of all versions of `app_id`, enforcing publisher ownership / admin
    /// authorization, canonical FSM transitions, and republish prior-approval invariants.
    pub fn set_app_status(
        &self,
        app_id: &str,
        actor_user_id: i64,
        is_admin: bool,
        target_status: &str,
    ) -> Result<FappPackageMeta, FappStoreError> {
        if !is_valid_app_id(app_id) {
            return Err(FappStoreError::InvalidArgument(format!(
                "invalid appId `{app_id}`"
            )));
        }
        if !is_valid_app_status(target_status) {
            return Err(FappStoreError::InvalidArgument(format!(
                "invalid status `{target_status}`"
            )));
        }

        let now_rfc3339 = Utc::now().to_rfc3339();
        let select_sql = format!(
            "SELECT {FAPP_PACKAGE_META_COLS} FROM fapp_packages \
             WHERE app_id = ?1 ORDER BY published_at_ms DESC, id DESC"
        );
        let mut outcome: Result<FappPackageMeta, FappStoreError> =
            Err(FappStoreError::Database("transaction did not run".into()));
        let db_res = self.pool.with_conn(|conn| {
            let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                Ok(tx) => tx,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };

            let mut versions: Vec<FappPackageMeta> = {
                let mut stmt = match tx.prepare(&select_sql) {
                    Ok(s) => s,
                    Err(e) => {
                        outcome = Err(FappStoreError::from(e));
                        return Ok(());
                    }
                };
                match stmt
                    .query_map(params![app_id], row_to_package_meta)
                    .and_then(|iter| iter.collect::<rusqlite::Result<Vec<_>>>())
                {
                    Ok(v) => v,
                    Err(e) => {
                        outcome = Err(FappStoreError::from(e));
                        return Ok(());
                    }
                }
            };
            if versions.is_empty() {
                outcome = Err(FappStoreError::NotFound(format!(
                    "app `{app_id}` was not found"
                )));
                return Ok(());
            }
            versions.sort_by(|a, b| {
                let va = SemVer::parse(&a.version);
                let vb = SemVer::parse(&b.version);
                vb.cmp(&va)
                    .then_with(|| b.published_at_ms.cmp(&a.published_at_ms))
                    .then_with(|| b.version.cmp(&a.version))
            });

            let owner_uid = versions
                .iter()
                .min_by_key(|v| v.published_at_ms)
                .map(|v| v.publisher_user_id)
                .unwrap_or(0);
            if owner_uid != actor_user_id && !is_admin {
                outcome = Err(FappStoreError::Forbidden(format!(
                    "only the publisher or an administrator may change status of `{app_id}`"
                )));
                return Ok(());
            }

            let any_revoked = versions.iter().any(|v| v.status == APP_STATUS_REVOKED);
            if any_revoked {
                outcome = Err(FappStoreError::Forbidden(format!(
                    "app `{app_id}` is permanently revoked and cannot change status"
                )));
                return Ok(());
            }

            let any_quarantined_or_suspended = versions
                .iter()
                .any(|v| matches!(v.status.as_str(), APP_STATUS_QUARANTINED | APP_STATUS_SUSPENDED));
            if any_quarantined_or_suspended && !is_admin {
                outcome = Err(FappStoreError::Forbidden(format!(
                    "app `{app_id}` is quarantined or suspended and requires administrator review"
                )));
                return Ok(());
            }
            let latest = &versions[0];
            if latest.status != target_status && !can_transition_app_status(&latest.status, target_status) {
                outcome = Err(FappStoreError::Conflict(format!(
                    "invalid status transition `{}` -> `{target_status}` for `{app_id}`",
                    latest.status
                )));
                return Ok(());
            }
            if target_status == APP_STATUS_PUBLISHED && !is_admin {
                if matches!(
                    latest.status.as_str(),
                    APP_STATUS_PENDING_ADMIN_REVIEW
                        | APP_STATUS_CHANGES_REQUESTED
                        | APP_STATUS_REJECTED
                        | APP_STATUS_DRAFT
                        | APP_STATUS_PENDING_DOMAIN_VERIFICATION
                ) {
                    outcome = Err(FappStoreError::Forbidden(format!(
                        "app `{app_id}` is `{}` and requires administrator approval before publishing",
                        latest.status
                    )));
                    return Ok(());
                }
                let has_approved_audit: bool = match tx.query_row(
                    "SELECT EXISTS(
                         SELECT 1 FROM fapp_review_audits
                         WHERE app_id = ?1
                           AND version = ?2
                           AND decision = 'approve'
                           AND server_outcome = 'published'
                     ) OR EXISTS(
                         SELECT 1 FROM fapp_moderation_audit_log
                         WHERE app_id = ?1
                           AND version = ?2
                           AND action = 'approve'
                           AND to_status = 'published'
                     )",
                    params![app_id, &latest.version],
                    |row| row.get::<_, i64>(0),
                ) {
                    Ok(v) => v != 0,
                    Err(e) => {
                        outcome = Err(FappStoreError::from(e));
                        return Ok(());
                    }
                };
                if !has_approved_audit {
                    outcome = Err(FappStoreError::Forbidden(format!(
                        "app `{}@{}` has no prior moderator approval and cannot be self-published",
                        app_id, latest.version
                    )));
                    return Ok(());
                }
            }

            if target_status == APP_STATUS_PUBLISHED
                && latest.distribution_kind == AppDistributionKind::HostedUrl
            {
                if let Some(ref origin) = latest.canonical_origin {
                    let clash: Option<String> = match tx
                        .query_row(
                            "SELECT app_id FROM fapp_packages
                             WHERE distribution_kind = 'hostedUrl'
                               AND LOWER(canonical_origin) = LOWER(?1)
                               AND status IN ('published', 'pending_admin_review')
                               AND visibility != 'private'
                               AND app_id != ?2
                             LIMIT 1",
                            params![origin, app_id],
                            |row| row.get(0),
                        )
                        .optional()
                    {
                        Ok(v) => v,
                        Err(e) => {
                            outcome = Err(FappStoreError::from(e));
                            return Ok(());
                        }
                    };
                    if let Some(other_app) = clash {
                        outcome = Err(FappStoreError::Conflict(format!(
                            "origin `{origin}` is currently published under `{other_app}`"
                        )));
                        return Ok(());
                    }
                }
            }

            if target_status == APP_STATUS_PUBLISHED && !is_admin {
                if let Err(e) = tx.execute(
                    "UPDATE fapp_packages
                     SET status = ?1, updated_at = ?2
                     WHERE app_id = ?3
                       AND (
                           EXISTS (
                               SELECT 1 FROM fapp_review_audits a
                               WHERE a.app_id = fapp_packages.app_id
                                 AND a.version = fapp_packages.version
                                 AND a.decision = 'approve'
                                 AND a.server_outcome = 'published'
                           ) OR EXISTS (
                               SELECT 1 FROM fapp_moderation_audit_log m
                               WHERE m.app_id = fapp_packages.app_id
                                 AND m.version = fapp_packages.version
                                 AND m.action = 'approve'
                                 AND m.to_status = 'published'
                           )
                       )",
                    params![target_status, &now_rfc3339, app_id],
                ) {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            } else if let Err(e) = tx.execute(
                "UPDATE fapp_packages SET status = ?1, updated_at = ?2 WHERE app_id = ?3",
                params![target_status, &now_rfc3339, app_id],
            ) {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }

            let action_name = if target_status == APP_STATUS_UNPUBLISHED {
                "unpublish"
            } else if target_status == APP_STATUS_PUBLISHED {
                if is_admin { "approve" } else { "republish" }
            } else {
                "status_change"
            };
            let _ = insert_moderation_audit_on_conn(
                &tx,
                &NewModerationAuditEntry {
                    app_id,
                    version: Some(&latest.version),
                    normalized_host: latest.verified_domain_host.as_deref(),
                    actor_user_id,
                    actor_role: if is_admin { "admin" } else { "publisher" },
                    action: action_name,
                    from_status: Some(&latest.status),
                    to_status: Some(target_status),
                    reason_codes: &[],
                    notes: None,
                    details_json: None,
                    created_at: &now_rfc3339,
                },
            );

            if let Err(e) = tx.commit() {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }

            let mut updated = latest.clone();
            updated.status = target_status.to_string();
            updated.updated_at = now_rfc3339.clone();
            outcome = Ok(updated);
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Inserts an immutable server-verified review audit record into `fapp_review_audits`.
    pub fn insert_review_audit(
        &self,
        audit: &NewReviewAudit<'_>,
    ) -> Result<String, FappStoreError> {
        let audit_id = Uuid::new_v4().to_string();
        self.pool
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO fapp_review_audits (
                        audit_id, app_id, version, publisher_user_id, distribution_kind,
                        content_sha256, rubric_version, rubric_prompt_sha256,
                        provider_name, model_id, overall_score, decision,
                        verdict_json, attestation_json, server_outcome, created_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
                    params![
                        &audit_id,
                        audit.app_id,
                        audit.version,
                        audit.publisher_user_id,
                        audit.distribution_kind.as_str(),
                        audit.content_sha256,
                        audit.rubric_version,
                        audit.rubric_prompt_sha256,
                        audit.provider_name,
                        audit.model_id,
                        i64::from(audit.overall_score),
                        audit.decision,
                        audit.verdict_json,
                        audit.attestation_json,
                        audit.server_outcome,
                        audit.created_at,
                    ],
                )
                .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
                Ok(())
            })
            .map_err(|e| FappStoreError::Database(e.to_string()))?;
        Ok(audit_id)
    }

    /// Records a unique per-user abuse report in `fapp_abuse_reports` and automatically
    /// quarantines `app_id` once distinct reporters reach `AUTO_QUARANTINE_REPORT_THRESHOLD` (5).
    pub fn insert_abuse_report(
        &self,
        app_id: &str,
        reporter_user_id: i64,
        reason: &str,
        detail: Option<&str>,
    ) -> Result<AbuseReportOutcome, FappStoreError> {
        if !is_valid_app_id(app_id) {
            return Err(FappStoreError::InvalidArgument(format!(
                "invalid appId `{app_id}`"
            )));
        }
        let reason_trimmed = reason.trim();
        if reason_trimmed.is_empty()
            || reason_trimmed.len() > 128
            || reason_trimmed.chars().any(char::is_control)
        {
            return Err(FappStoreError::InvalidArgument(
                "report reason must be 1..=128 non-control characters".to_string(),
            ));
        }
        let clean_detail = detail
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(2000).collect::<String>());

        let now_rfc3339 = Utc::now().to_rfc3339();
        let report_id = Uuid::new_v4().to_string();
        let mut outcome: Result<AbuseReportOutcome, FappStoreError> =
            Err(FappStoreError::Database("transaction did not run".into()));
        let db_res = self.pool.with_conn(|conn| {
            let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                Ok(tx) => tx,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };

            let app_exists: bool = match tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM fapp_packages WHERE app_id = ?1)",
                params![app_id],
                |row| row.get::<_, i64>(0),
            ) {
                Ok(v) => v != 0,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            if !app_exists {
                outcome = Err(FappStoreError::NotFound(format!(
                    "app `{app_id}` was not found"
                )));
                return Ok(());
            }

            let already_reported: bool = match tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM fapp_abuse_reports WHERE app_id = ?1 AND reporter_user_id = ?2)",
                params![app_id, reporter_user_id],
                |row| row.get::<_, i64>(0),
            ) {
                Ok(v) => v != 0,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };

            if let Err(e) = tx.execute(
                "INSERT INTO fapp_abuse_reports (
                    report_id, app_id, reporter_user_id, reason, detail, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(app_id, reporter_user_id) DO UPDATE SET
                    reason = excluded.reason,
                    detail = excluded.detail,
                    created_at = excluded.created_at",
                params![
                    &report_id,
                    app_id,
                    reporter_user_id,
                    reason_trimmed,
                    clean_detail.as_deref(),
                    &now_rfc3339,
                ],
            ) {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }

            let report_count: u32 = match tx.query_row(
                "SELECT COUNT(DISTINCT reporter_user_id) FROM fapp_abuse_reports WHERE app_id = ?1",
                params![app_id],
                |row| row.get::<_, i64>(0),
            ) {
                Ok(v) => v.max(0) as u32,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };

            let mut quarantined: bool = match tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM fapp_packages WHERE app_id = ?1 AND status = 'quarantined')",
                params![app_id],
                |row| row.get::<_, i64>(0),
            ) {
                Ok(v) => v != 0,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };

            if report_count >= AUTO_QUARANTINE_REPORT_THRESHOLD && !quarantined {
                if let Err(e) = tx.execute(
                    "UPDATE fapp_packages SET status = 'quarantined', updated_at = ?1 WHERE app_id = ?2",
                    params![&now_rfc3339, app_id],
                ) {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
                quarantined = true;
            }

            if let Err(e) = tx.commit() {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }

            outcome = Ok(AbuseReportOutcome {
                report_count,
                quarantined,
                already_reported,
            });
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Fetches metadata only (excluding binary `package_bytes` BLOB) for `(app_id, version)`.
    pub fn get_fapp_package_meta(
        &self,
        app_id: &str,
        version: &str,
    ) -> Result<Option<FappPackageMeta>, FappStoreError> {
        let sql = format!(
            "SELECT {FAPP_PACKAGE_META_COLS} FROM fapp_packages \
             WHERE app_id = ?1 AND version = ?2"
        );
        self.pool
            .with_reader(|conn| {
                let row = conn
                    .query_row(&sql, params![app_id, version], row_to_package_meta)
                    .optional()
                    .map_err(|e| {
                        gpui_telegram_core::error::TelegramError::Database(e.to_string())
                    })?;
                Ok(row)
            })
            .map_err(|e| FappStoreError::Database(e.to_string()))
    }

    /// Computes a lightweight database state fingerprint across `fapp_packages`, `miniapp_repos`,
    /// and `miniapp_channel_pointers` in a single read checkout for sound server-side catalog caching.
    pub fn get_fapp_catalog_state_fingerprint(&self) -> Result<String, FappStoreError> {
        let epoch = fapp_catalog_mutation_epoch();
        self.pool
            .with_reader(|conn| {
                let pkg_fp: String = conn
                    .query_row(
                        "SELECT COUNT(*) || ':' || COALESCE(SUM(install_count), 0) || ':' \
                         || COALESCE(MAX(published_at_ms), 0) || ':' || COALESCE(MAX(updated_at), '') \
                         || ':' || COALESCE(SUM(CASE WHEN status = 'published' THEN 1 ELSE 0 END), 0) \
                         || ':' || COALESCE(SUM(CASE WHEN visibility = 'private' THEN 1 ELSE 0 END), 0) \
                         || ':' || COALESCE(SUM(CASE WHEN domain_verified != 0 THEN 1 ELSE 0 END), 0) \
                         || ':' || COALESCE(SUM(CASE WHEN moderation_status = 'taken_down' THEN 1 ELSE 0 END), 0) \
                         || ':' || COALESCE(SUM(COALESCE(review_score, 0)), 0) \
                         || ':' || COALESCE(GROUP_CONCAT(app_id || '@' || version || ':' || sha256 || ':' || status || ':' || visibility || ':' || COALESCE(moderation_status, '') || ':' || COALESCE(verified_domain_host, ''), '|'), '') \
                         FROM fapp_packages",
                        [],
                        |r| r.get::<_, String>(0),
                    )
                    .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
                let repo_fp: String = conn
                    .query_row(
                        "SELECT COALESCE(GROUP_CONCAT(app_id || ':' || COALESCE(repository_url, '') || ':' || allow_remix, '|'), '') \
                         FROM miniapp_repos",
                        [],
                        |r| r.get::<_, String>(0),
                    )
                    .unwrap_or_default();
                let chan_fp: String = conn
                    .query_row(
                        "SELECT COALESCE(GROUP_CONCAT(app_id || ':' || channel || ':' || version, '|'), '') \
                         FROM miniapp_channel_pointers",
                        [],
                        |r| r.get::<_, String>(0),
                    )
                    .unwrap_or_default();
                let combined = format!("{epoch}\n{pkg_fp}\n{repo_fp}\n{chan_fp}");
                Ok(sha256_hex(combined.as_bytes()))
            })
            .map_err(|e| FappStoreError::Database(e.to_string()))
    }

    /// Fetches a specific `(app_id, version)` `.fapp` archive blob and metadata.
    pub fn get_fapp_package_blob(
        &self,
        app_id: &str,
        version: &str,
    ) -> Result<Option<FappPackageBlob>, FappStoreError> {
        let sql = format!(
            "SELECT {FAPP_PACKAGE_META_COLS}, package_bytes FROM fapp_packages \
             WHERE app_id = ?1 AND version = ?2"
        );
        self.pool
            .with_reader(|conn| {
                let row = conn
                    .query_row(&sql, params![app_id, version], |r| {
                        let meta = row_to_package_meta(r)?;
                        let package_bytes: Vec<u8> = r.get(36)?;
                        Ok(FappPackageBlob { meta, package_bytes })
                    })
                    .optional()
                    .map_err(|e| {
                        gpui_telegram_core::error::TelegramError::Database(e.to_string())
                    })?;
                Ok(row)
            })
            .map_err(|e| FappStoreError::Database(e.to_string()))
    }

    /// Returns the authenticated user's cross-device desired installed-apps state.
    pub fn get_fapp_user_installed(
        &self,
        user_id: UserId,
    ) -> Result<InstalledAppsStateResponse, FappStoreError> {
        let mut outcome: Result<InstalledAppsStateResponse, FappStoreError> =
            Err(FappStoreError::Database("query did not run".into()));
        let db_res = self.pool.with_reader(|conn| {
            outcome = read_installed_state_conn(conn, user_id);
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Atomically merges desired-state entries for `user_id` with monotonic revision tracking.
    pub fn upsert_fapp_user_installed(
        &self,
        user_id: UserId,
        req: &UpsertInstalledAppsRequest,
    ) -> Result<InstalledAppsStateResponse, FappStoreError> {
        if req.apps.len() > MAX_DESIRED_STATE_APPS_PER_REQUEST {
            return Err(FappStoreError::InvalidArgument(format!(
                "too many apps in desired-state update ({} > {MAX_DESIRED_STATE_APPS_PER_REQUEST})",
                req.apps.len()
            )));
        }
        for app in &req.apps {
            if !is_valid_app_id(&app.app_id) {
                return Err(FappStoreError::InvalidArgument(format!(
                    "invalid appId `{}`",
                    app.app_id
                )));
            }
            if app.version.len() > 128 || app.version.chars().any(char::is_control) {
                return Err(FappStoreError::InvalidArgument(format!(
                    "invalid version length or control characters for app `{}`",
                    app.app_id
                )));
            }
            if !app.deleted && !app.version.trim().is_empty() && SemVer::parse(&app.version).is_none()
            {
                return Err(FappStoreError::InvalidArgument(format!(
                    "invalid SemVer `{}` for app `{}`",
                    app.version, app.app_id
                )));
            }
            if app.granted_capabilities.len() > 64 {
                return Err(FappStoreError::InvalidArgument(format!(
                    "too many granted capabilities for `{}`",
                    app.app_id
                )));
            }
            for cap in &app.granted_capabilities {
                if cap.trim().is_empty() || cap.len() > 128 || cap.chars().any(char::is_control) {
                    return Err(FappStoreError::InvalidArgument(format!(
                        "invalid granted capability entry for `{}`",
                        app.app_id
                    )));
                }
            }
        }

        let now_ms = Utc::now().timestamp_millis();
        let mut outcome: Result<InstalledAppsStateResponse, FappStoreError> =
            Err(FappStoreError::Database("transaction did not run".into()));
        let db_res = self.pool.with_conn(|conn| {
            let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                Ok(tx) => tx,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            let cur_rev: u64 = match tx
                .query_row(
                    "SELECT revision FROM fapp_user_installed_meta WHERE user_id = ?1",
                    params![user_id.0 as i64],
                    |row| row.get::<_, i64>(0),
                )
                .optional()
            {
                Ok(v) => v.unwrap_or(0).max(0) as u64,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };

            let new_rev = cur_rev.saturating_add(1);
            for item in &req.apps {
                let item_ts = if item.updated_at_ms > 0 {
                    item.updated_at_ms
                } else {
                    now_ms
                };
                let existing: Option<(i64, bool)> = match tx
                    .query_row(
                        "SELECT updated_at_ms, deleted FROM fapp_user_installed
                         WHERE user_id = ?1 AND app_id = ?2",
                        params![user_id.0 as i64, &item.app_id],
                        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)? != 0)),
                    )
                    .optional()
                {
                    Ok(v) => v,
                    Err(e) => {
                        outcome = Err(FappStoreError::from(e));
                        return Ok(());
                    }
                };

                let should_apply = match existing {
                    None => true,
                    Some((prev_ts, _)) => {
                        item_ts > prev_ts
                            || (item_ts == prev_ts && (req.base_revision >= cur_rev || item.deleted))
                    }
                };
                if !should_apply {
                    continue;
                }

                let was_active = existing.is_some_and(|(_, prev_del)| !prev_del);
                let caps_json = match serde_json::to_string(&item.granted_capabilities) {
                    Ok(j) => j,
                    Err(e) => {
                        outcome = Err(FappStoreError::InvalidArgument(e.to_string()));
                        return Ok(());
                    }
                };
                if let Err(e) = tx.execute(
                    "INSERT INTO fapp_user_installed (
                        user_id, app_id, pinned_version, enabled, auto_update, pinned_nav_rail,
                        granted_capabilities_json, granted_hosts_json, trust_tier,
                        quarantined, deleted, revision, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6, '[]', ?7, 0, ?8, ?9, ?10)
                     ON CONFLICT(user_id, app_id) DO UPDATE SET
                        pinned_version = excluded.pinned_version,
                        enabled = excluded.enabled,
                        pinned_nav_rail = excluded.pinned_nav_rail,
                        granted_capabilities_json = excluded.granted_capabilities_json,
                        trust_tier = excluded.trust_tier,
                        deleted = excluded.deleted,
                        revision = excluded.revision,
                        updated_at_ms = excluded.updated_at_ms",
                    params![
                        user_id.0 as i64,
                        &item.app_id,
                        &item.version,
                        i64::from(item.enabled && !item.deleted),
                        i64::from(item.pinned_nav_rail && !item.deleted),
                        caps_json,
                        item.trust_tier.as_str(),
                        i64::from(item.deleted),
                        clamp_rev_i64(new_rev),
                        item_ts,
                    ],
                ) {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }

                if !was_active && !item.deleted && !item.version.trim().is_empty() {
                    let _ = tx.execute(
                        "UPDATE fapp_packages SET install_count = install_count + 1
                         WHERE app_id = ?1 AND version = ?2",
                        params![&item.app_id, &item.version],
                    );
                }
            }

            if let Err(e) = tx.execute(
                "INSERT INTO fapp_user_installed_meta (user_id, revision, updated_at_ms)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(user_id) DO UPDATE SET
                    revision = excluded.revision,
                    updated_at_ms = excluded.updated_at_ms",
                params![user_id.0 as i64, clamp_rev_i64(new_rev), now_ms],
            ) {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }

            let state_resp = match read_installed_state_conn(&tx, user_id) {
                Ok(s) => s,
                Err(e) => {
                    outcome = Err(e);
                    return Ok(());
                }
            };
            if let Err(e) = tx.commit() {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }
            outcome = Ok(state_resp);
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Tombstones `app_id` in `user_id`'s desired installed-apps state and advances revision.
    pub fn delete_fapp_user_installed(
        &self,
        user_id: UserId,
        app_id: &str,
    ) -> Result<InstalledAppsStateResponse, FappStoreError> {
        if !is_valid_app_id(app_id) {
            return Err(FappStoreError::InvalidArgument(format!(
                "invalid appId `{app_id}`"
            )));
        }
        let now_ms = Utc::now().timestamp_millis();
        let mut outcome: Result<InstalledAppsStateResponse, FappStoreError> =
            Err(FappStoreError::Database("transaction did not run".into()));
        let db_res = self.pool.with_conn(|conn| {
            let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                Ok(tx) => tx,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            let cur_rev: u64 = match tx
                .query_row(
                    "SELECT revision FROM fapp_user_installed_meta WHERE user_id = ?1",
                    params![user_id.0 as i64],
                    |row| row.get::<_, i64>(0),
                )
                .optional()
            {
                Ok(v) => v.unwrap_or(0).max(0) as u64,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            let new_rev = cur_rev.saturating_add(1);

            let existing: Option<(String, i64, String)> = match tx
                .query_row(
                    "SELECT pinned_version, updated_at_ms, trust_tier
                     FROM fapp_user_installed WHERE user_id = ?1 AND app_id = ?2",
                    params![user_id.0 as i64, app_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()
            {
                Ok(v) => v,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            let (pinned_version, tombstone_ts, trust_tier) = match existing {
                Some((ver, prev_ts, tier)) => (ver, now_ms.max(prev_ts.saturating_add(1)), tier),
                None => (String::new(), now_ms, AppTrustTier::LocalDev.as_str().to_string()),
            };

            if let Err(e) = tx.execute(
                "INSERT INTO fapp_user_installed (
                    user_id, app_id, pinned_version, enabled, auto_update, pinned_nav_rail,
                    granted_capabilities_json, granted_hosts_json, trust_tier,
                    quarantined, deleted, revision, updated_at_ms
                 ) VALUES (?1, ?2, ?3, 0, 1, 0, '[]', '[]', ?4, 0, 1, ?5, ?6)
                 ON CONFLICT(user_id, app_id) DO UPDATE SET
                    enabled = 0,
                    pinned_nav_rail = 0,
                    deleted = 1,
                    revision = excluded.revision,
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    user_id.0 as i64,
                    app_id,
                    pinned_version,
                    trust_tier,
                    clamp_rev_i64(new_rev),
                    tombstone_ts,
                ],
            ) {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }

            if let Err(e) = tx.execute(
                "INSERT INTO fapp_user_installed_meta (user_id, revision, updated_at_ms)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(user_id) DO UPDATE SET
                    revision = excluded.revision,
                    updated_at_ms = excluded.updated_at_ms",
                params![user_id.0 as i64, clamp_rev_i64(new_rev), now_ms],
            ) {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }

            let state_resp = match read_installed_state_conn(&tx, user_id) {
                Ok(s) => s,
                Err(e) => {
                    outcome = Err(e);
                    return Ok(());
                }
            };
            if let Err(e) = tx.commit() {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }
            outcome = Ok(state_resp);
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Exports `storage.sync` LWW deltas strictly scoped to `(user_id, app_id)` with `revision > since_rev`.
    pub fn pull_fapp_sync_deltas(
        &self,
        user_id: UserId,
        app_id: &str,
        since_rev: u64,
    ) -> Result<AppSyncDeltaBatch, FappStoreError> {
        if !is_valid_app_id(app_id) {
            return Err(FappStoreError::InvalidArgument(format!(
                "invalid appId `{app_id}`"
            )));
        }
        let mut outcome: Result<AppSyncDeltaBatch, FappStoreError> =
            Err(FappStoreError::Database("query did not run".into()));
        let db_res = self.pool.with_reader(|conn| {
            outcome = read_sync_deltas_conn(conn, user_id, app_id, since_rev);
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Atomically LWW-merges an incoming `storage.sync` delta batch for `(user_id, app_id)`
    /// enforcing 1:1 CloudStorage quotas (1024 active keys, 128B key, 4096B val, 5 MiB total)
    /// and deterministic conflict resolution by `(updated_at_ms, device_id, key, deleted)`.
    pub fn push_fapp_sync_deltas(
        &self,
        user_id: UserId,
        app_id: &str,
        default_device_id: &str,
        batch: &AppSyncDeltaBatch,
    ) -> Result<AppSyncDeltaBatch, FappStoreError> {
        if !is_valid_app_id(app_id) {
            return Err(FappStoreError::InvalidArgument(format!(
                "invalid appId `{app_id}`"
            )));
        }
        if !batch.app_id.trim().is_empty() && batch.app_id != app_id {
            return Err(FappStoreError::InvalidArgument(format!(
                "sync batch appId `{}` does not match route appId `{app_id}`",
                batch.app_id
            )));
        }
        if batch.entries.len() > MAX_SYNC_ENTRIES_PER_BATCH {
            return Err(FappStoreError::QuotaExceeded(format!(
                "sync batch entry count {} exceeds limit {MAX_SYNC_ENTRIES_PER_BATCH}",
                batch.entries.len()
            )));
        }

        let fallback_device = if default_device_id.trim().is_empty() {
            "unknown-device"
        } else {
            default_device_id.trim()
        };

        let mut normalized: Vec<AppSyncEntry> = Vec::with_capacity(batch.entries.len());
        for entry in &batch.entries {
            if entry.key.is_empty() || entry.key.contains('\0') {
                return Err(FappStoreError::InvalidArgument(
                    "sync storage key cannot be empty or contain NUL bytes".to_string(),
                ));
            }
            if entry.key.len() > SYNC_STORAGE_MAX_KEY_BYTES {
                return Err(FappStoreError::QuotaExceeded(format!(
                    "key `{}` exceeds {} byte limit",
                    entry.key, SYNC_STORAGE_MAX_KEY_BYTES
                )));
            }
            if !entry.deleted {
                let val_len = entry.value.as_deref().map_or(0, str::len);
                if val_len > SYNC_STORAGE_MAX_VALUE_BYTES {
                    return Err(FappStoreError::QuotaExceeded(format!(
                        "value for key `{}` ({val_len} bytes) exceeds {} byte limit",
                        entry.key, SYNC_STORAGE_MAX_VALUE_BYTES
                    )));
                }
            }
            let dev_raw = if entry.device_id.trim().is_empty() {
                fallback_device
            } else {
                entry.device_id.trim()
            };
            let device_id: String = dev_raw.chars().take(128).collect();
            normalized.push(AppSyncEntry {
                key: entry.key.clone(),
                value: if entry.deleted {
                    None
                } else {
                    Some(entry.value.clone().unwrap_or_default())
                },
                deleted: entry.deleted,
                revision: entry.revision,
                updated_at_ms: entry.updated_at_ms,
                device_id,
            });
        }

        // Deterministic sort so multiple entries for the same key converge cleanly to the LWW winner.
        normalized.sort_by(|a, b| {
            (a.updated_at_ms, a.device_id.as_str(), a.key.as_str(), a.deleted).cmp(&(
                b.updated_at_ms,
                b.device_id.as_str(),
                b.key.as_str(),
                b.deleted,
            ))
        });

        let mut outcome: Result<AppSyncDeltaBatch, FappStoreError> =
            Err(FappStoreError::Database("transaction did not run".into()));
        let db_res = self.pool.with_conn(|conn| {
            let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                Ok(tx) => tx,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            let mut head_rev: u64 = match tx
                .query_row(
                    "SELECT head_revision FROM fapp_user_sync_meta
                     WHERE user_id = ?1 AND app_id = ?2",
                    params![user_id.0 as i64, app_id],
                    |row| row.get::<_, i64>(0),
                )
                .optional()
            {
                Ok(v) => v.unwrap_or(0).max(0) as u64,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };

            for incoming in &normalized {
                let existing: Option<(i64, String, bool)> = match tx
                    .query_row(
                        "SELECT updated_at_ms, device_id, deleted
                         FROM fapp_user_sync_kv
                         WHERE user_id = ?1 AND app_id = ?2 AND key = ?3",
                        params![user_id.0 as i64, app_id, &incoming.key],
                        |row| {
                            Ok((
                                row.get::<_, i64>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, i64>(2)? != 0,
                            ))
                        },
                    )
                    .optional()
                {
                    Ok(v) => v,
                    Err(e) => {
                        outcome = Err(FappStoreError::from(e));
                        return Ok(());
                    }
                };

                let incoming_wins = match existing {
                    None => true,
                    Some((local_ts, local_dev, local_del)) => (
                        incoming.updated_at_ms,
                        incoming.device_id.as_str(),
                        incoming.key.as_str(),
                        incoming.deleted,
                    ) > (
                        local_ts,
                        local_dev.as_str(),
                        incoming.key.as_str(),
                        local_del,
                    ),
                };

                if incoming_wins {
                    head_rev = head_rev.saturating_add(1);
                    if let Err(e) = tx.execute(
                        "INSERT INTO fapp_user_sync_kv (
                            user_id, app_id, key, value, deleted, revision, updated_at_ms, device_id
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                         ON CONFLICT(user_id, app_id, key) DO UPDATE SET
                            value = excluded.value,
                            deleted = excluded.deleted,
                            revision = excluded.revision,
                            updated_at_ms = excluded.updated_at_ms,
                            device_id = excluded.device_id",
                        params![
                            user_id.0 as i64,
                            app_id,
                            &incoming.key,
                            incoming.value.as_deref(),
                            i64::from(incoming.deleted),
                            clamp_rev_i64(head_rev),
                            incoming.updated_at_ms,
                            &incoming.device_id,
                        ],
                    ) {
                        outcome = Err(FappStoreError::from(e));
                        return Ok(());
                    }
                }
            }

            if let Err(e) = enforce_sync_quota_conn(&tx, user_id, app_id) {
                outcome = Err(e);
                return Ok(());
            }

            if let Err(e) = tx.execute(
                "INSERT INTO fapp_user_sync_meta (user_id, app_id, head_revision)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(user_id, app_id) DO UPDATE SET
                    head_revision = excluded.head_revision",
                params![user_id.0 as i64, app_id, clamp_rev_i64(head_rev)],
            ) {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }

            let delta = match read_sync_deltas_conn(&tx, user_id, app_id, batch.base_revision) {
                Ok(d) => d,
                Err(e) => {
                    outcome = Err(e);
                    return Ok(());
                }
            };
            if let Err(e) = tx.commit() {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }
            outcome = Ok(delta);
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }
}
