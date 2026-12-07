//! SQLite persistence for the Fabushi Installable Mini-App (`.fapp`) ecosystem:
//! - `fapp_packages`: signed `.fapp` archive blobs & catalog metadata
//! - `fapp_user_installed` / `fapp_user_installed_meta`: cross-device desired-state sync
//! - `fapp_user_sync_kv` / `fapp_user_sync_meta`: per-user per-app `storage.sync` LWW KV
//!   with 1:1 CloudStorage quotas (1024 active keys, 128B key, 4096B value, 5 MiB total)

use std::sync::OnceLock;

use chrono::{DateTime, Utc};
use fabushi_harness::apps::{
    FappVerificationPolicy, SYNC_STORAGE_MAX_KEY_BYTES, SYNC_STORAGE_MAX_KEYS,
    SYNC_STORAGE_MAX_TOTAL_BYTES, SYNC_STORAGE_MAX_VALUE_BYTES, SemVer, inspect_and_verify_fapp,
    is_valid_app_id, verifying_key_from_hex,
};
use fabushi_miniapp::flagship_fapp::{
    FLAGSHIP_APP_ID, FLAGSHIP_APP_VERSION, FLAGSHIP_BUILTIN_KEY_ID,
};
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::miniapp_package_contracts::{
    AppSyncDeltaBatch, AppSyncEntry, AppTrustTier, FabushiAppManifestV1,
    InstalledAppDesiredState, InstalledAppsStateResponse, UpsertInstalledAppsRequest,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use thiserror::Error;

use crate::db::ServerDatabase;

/// Maximum desired-state entries accepted in a single `PUT /api/v1/fabushi/apps/installed` call.
pub const MAX_DESIRED_STATE_APPS_PER_REQUEST: usize = 256;
/// Maximum `storage.sync` entries accepted in a single `POST /api/v1/fabushi/apps/{app_id}/sync` call.
pub const MAX_SYNC_ENTRIES_PER_BATCH: usize = 2048;
/// Maximum total rows (active keys + tombstones) retained per `(user_id, app_id)` in `fapp_user_sync_kv`.
pub const SYNC_STORAGE_MAX_TOTAL_ROWS: usize = SYNC_STORAGE_MAX_KEYS * 4;
/// Deterministic RFC3339 seed timestamp (`2026-12-06T00:00:00Z`) for the built-in flagship `.fapp`.
pub const FLAGSHIP_SEED_PUBLISHED_AT_MS: i64 = 1_796_515_200_000;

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
}

/// Package catalog metadata paired with the raw `.fapp` archive bytes.
#[derive(Debug, Clone)]
pub struct FappPackageBlob {
    pub meta: FappPackageMeta,
    pub package_bytes: Vec<u8>,
}

/// Verified package payload ready to insert into `fapp_packages`.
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

pub(crate) fn ms_to_rfc3339(ts_ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ts_ms)
        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
        .to_rfc3339()
}

fn row_to_package_meta(row: &rusqlite::Row<'_>) -> rusqlite::Result<FappPackageMeta> {
    let tier_str: String = row.get(6)?;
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
        published_at_ms: row.get(11)?,
        install_count: row.get::<_, i64>(12)?.max(0) as u64,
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
            return Ok(updated);
        }

        let inserted = self
            .pool
            .with_conn(|conn| {
                let rows = conn
                    .execute(
                        "INSERT OR IGNORE INTO fapp_packages (
                            app_id, version, slug, title, description, category, trust_tier,
                            sha256, size_bytes, manifest_json, package_bytes,
                            publisher_user_id, published_at_ms, install_count
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0, ?12, 0)",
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
                        ],
                    )
                    .map_err(|e| {
                        gpui_telegram_core::error::TelegramError::Database(e.to_string())
                    })?;
                Ok(rows > 0)
            })
            .map_err(|e| FappStoreError::Database(e.to_string()))?;
        Ok(inserted)
    }

    /// Persists a verified `.fapp` archive blob and metadata into `fapp_packages`.
    /// Enforces publisher ownership for existing `app_id`s and rejects duplicate `(app_id, version)`.
    pub fn insert_fapp_package(
        &self,
        input: &NewFappPackage<'_>,
        caller_is_admin: bool,
    ) -> Result<FappPackageMeta, FappStoreError> {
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
                    publisher_user_id, published_at_ms, install_count
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 0)",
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
            });
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Lists all stored `.fapp` package metadata rows (excluding binary blobs).
    pub fn list_fapp_packages_meta(&self) -> Result<Vec<FappPackageMeta>, FappStoreError> {
        self.pool
            .with_reader(|conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT app_id, version, slug, title, description, category, trust_tier,
                                sha256, size_bytes, manifest_json, publisher_user_id,
                                published_at_ms, install_count
                         FROM fapp_packages
                         ORDER BY app_id ASC, published_at_ms DESC",
                    )
                    .map_err(|e| {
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

    /// Lists all published versions' metadata for a single `app_id`.
    pub fn list_fapp_package_versions_meta(
        &self,
        app_id: &str,
    ) -> Result<Vec<FappPackageMeta>, FappStoreError> {
        self.pool
            .with_reader(|conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT app_id, version, slug, title, description, category, trust_tier,
                                sha256, size_bytes, manifest_json, publisher_user_id,
                                published_at_ms, install_count
                         FROM fapp_packages
                         WHERE app_id = ?1
                         ORDER BY published_at_ms DESC",
                    )
                    .map_err(|e| {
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

    /// Fetches a specific `(app_id, version)` `.fapp` archive blob and metadata.
    pub fn get_fapp_package_blob(
        &self,
        app_id: &str,
        version: &str,
    ) -> Result<Option<FappPackageBlob>, FappStoreError> {
        self.pool
            .with_reader(|conn| {
                let row = conn
                    .query_row(
                        "SELECT app_id, version, slug, title, description, category, trust_tier,
                                sha256, size_bytes, manifest_json, publisher_user_id,
                                published_at_ms, install_count, package_bytes
                         FROM fapp_packages
                         WHERE app_id = ?1 AND version = ?2",
                        params![app_id, version],
                        |r| {
                            let meta = row_to_package_meta(r)?;
                            let package_bytes: Vec<u8> = r.get(13)?;
                            Ok(FappPackageBlob { meta, package_bytes })
                        },
                    )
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
