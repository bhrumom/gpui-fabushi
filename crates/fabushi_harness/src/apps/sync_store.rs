//! Local-First SQLite storage (`storage.local` + `storage.sync`) and cross-device
//! desired-state & LWW delta-sync store for installed `.fapp` Mini-Apps.
//!
//! Enforces:
//! - Strict per-`app_id` namespace isolation (cross-app read/write impossible).
//! - 1:1 Telegram CloudStorage quotas on `storage.sync` (1024 keys, 128B key, 4096B value, 5 MiB total).
//! - Monotonic per-app revision clock + delete tombstones + deterministic LWW conflict resolution.
//! - SQLite WAL mode with `0600` owner-only file permissions via `atomic_io::harden_sqlite_permissions`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::Utc;
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::manifest::AppTrustTier;
use crate::atomic_io::harden_sqlite_permissions;

/// 1:1 CloudStorage quotas for `storage.sync`.
pub const SYNC_STORAGE_MAX_KEYS: usize = 1024;
pub const SYNC_STORAGE_MAX_KEY_BYTES: usize = 128;
pub const SYNC_STORAGE_MAX_VALUE_BYTES: usize = 4096;
pub const SYNC_STORAGE_MAX_TOTAL_BYTES: usize = 5 * 1024 * 1024;

/// Bounded quotas for device-only `storage.local`.
pub const LOCAL_STORAGE_MAX_KEYS: usize = 4096;
pub const LOCAL_STORAGE_MAX_KEY_BYTES: usize = 128;
pub const LOCAL_STORAGE_MAX_VALUE_BYTES: usize = 65_536;
pub const LOCAL_STORAGE_MAX_TOTAL_BYTES: usize = 16 * 1024 * 1024;

/// Errors returned by [`AppStorageStore`].
#[derive(Debug, Error)]
pub enum SyncStoreError {
    #[error("invalid storage key `{key}`: {reason}")]
    InvalidKey { key: String, reason: String },
    #[error("storage quota exceeded for `{app_id}` ({namespace}): {reason}")]
    QuotaExceeded {
        app_id: String,
        namespace: &'static str,
        reason: String,
    },
    #[error("sync batch appId `{got}` does not match target `{expected}`")]
    AppIdMismatch { expected: String, got: String },
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("failed to create storage directory `{path}`: {reason}")]
    CreateDir { path: PathBuf, reason: String },
    #[error("failed to harden 0600 permissions on `{path}`: {reason}")]
    PermissionHardening { path: PathBuf, reason: String },
    #[error("JSON serialization error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// Storage namespace selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageNamespace {
    Local,
    Sync,
}

impl StorageNamespace {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "storage.local",
            Self::Sync => "storage.sync",
        }
    }
}

/// Single LWW key/value (or tombstone) entry in `storage.sync`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSyncEntry {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default)]
    pub deleted: bool,
    pub revision: u64,
    pub updated_at_ms: i64,
    pub device_id: String,
}

/// Incremental `storage.sync` delta batch exchanged across devices/server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppSyncDeltaBatch {
    pub app_id: String,
    pub base_revision: u64,
    pub head_revision: u64,
    #[serde(default)]
    pub entries: Vec<AppSyncEntry>,
}

/// Outcome summary returned after merging an incoming [`AppSyncDeltaBatch`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SyncMergeReport {
    pub app_id: String,
    pub applied_entries: usize,
    pub skipped_stale_entries: usize,
    pub new_head_revision: u64,
}

/// Cross-device desired-state record for an installed `.fapp`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledAppDesiredState {
    pub app_id: String,
    pub version: String,
    pub enabled: bool,
    pub pinned_nav_rail: bool,
    #[serde(default)]
    pub granted_capabilities: Vec<String>,
    #[serde(default)]
    pub trust_tier: AppTrustTier,
    pub updated_at_ms: i64,
    #[serde(default)]
    pub deleted: bool,
}

/// Thread-safe Local-First SQLite KV + LWW sync store partitioned strictly by `app_id`.
pub struct AppStorageStore {
    path: PathBuf,
    device_id: String,
    conn: Mutex<Connection>,
}

impl AppStorageStore {
    /// Opens (or initializes) a WAL SQLite app storage database with `0600` permissions.
    pub fn open(
        path: impl Into<PathBuf>,
        device_id: impl Into<String>,
    ) -> Result<Self, SyncStoreError> {
        let path = path.into();
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| SyncStoreError::CreateDir {
                path: parent.to_path_buf(),
                reason: e.to_string(),
            })?;
        }
        let conn = Connection::open(&path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "busy_timeout", 5_000i64)?;
        init_schema(&conn)?;
        harden_sqlite_permissions(&path).map_err(|reason| SyncStoreError::PermissionHardening {
            path: path.clone(),
            reason,
        })?;
        let dev = device_id.into();
        Ok(Self {
            path,
            device_id: if dev.trim().is_empty() {
                "local-device".to_string()
            } else {
                dev
            },
            conn: Mutex::new(conn),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    /// Reads the requested keys from `storage.local` or `storage.sync` scoped strictly to `app_id`.
    pub fn get_items(
        &self,
        app_id: &str,
        namespace: StorageNamespace,
        keys: &[String],
    ) -> Result<BTreeMap<String, String>, SyncStoreError> {
        let conn = self.conn.lock();
        let mut out = BTreeMap::new();
        for key in keys {
            validate_key(key, namespace)?;
            let val: Option<String> = match namespace {
                StorageNamespace::Local => conn
                    .query_row(
                        "SELECT value FROM app_kv_local WHERE app_id = ?1 AND key = ?2",
                        params![app_id, key],
                        |row| row.get(0),
                    )
                    .optional()?,
                StorageNamespace::Sync => conn
                    .query_row(
                        "SELECT value FROM app_kv_sync WHERE app_id = ?1 AND key = ?2 AND deleted = 0",
                        params![app_id, key],
                        |row| row.get(0),
                    )
                    .optional()?
                    .flatten(),
            };
            if let Some(v) = val {
                out.insert(key.clone(), v);
            }
        }
        Ok(out)
    }

    /// Writes key/value pairs into `storage.local` or `storage.sync` enforcing strict per-app quotas.
    pub fn set_items(
        &self,
        app_id: &str,
        namespace: StorageNamespace,
        items: &BTreeMap<String, String>,
    ) -> Result<u64, SyncStoreError> {
        let now_ms = Utc::now().timestamp_millis();
        self.set_items_at(app_id, namespace, items, now_ms)
    }

    /// Deterministic-timestamp variant of [`Self::set_items`] for reproducible sync ordering & tests.
    pub fn set_items_at(
        &self,
        app_id: &str,
        namespace: StorageNamespace,
        items: &BTreeMap<String, String>,
        now_ms: i64,
    ) -> Result<u64, SyncStoreError> {
        for (k, v) in items {
            validate_key(k, namespace)?;
            validate_value(app_id, v, namespace)?;
        }
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut head_rev = current_head_revision(&tx, app_id)?;

        match namespace {
            StorageNamespace::Local => {
                for (k, v) in items {
                    tx.execute(
                        "INSERT INTO app_kv_local(app_id, key, value, updated_at_ms)
                         VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT(app_id, key) DO UPDATE SET
                             value = excluded.value,
                             updated_at_ms = excluded.updated_at_ms",
                        params![app_id, k, v, now_ms],
                    )?;
                }
                enforce_table_quota(&tx, app_id, StorageNamespace::Local)?;
            }
            StorageNamespace::Sync => {
                for (k, v) in items {
                    head_rev = head_rev.saturating_add(1);
                    tx.execute(
                        "INSERT INTO app_kv_sync(app_id, key, value, deleted, revision, updated_at_ms, device_id)
                         VALUES (?1, ?2, ?3, 0, ?4, ?5, ?6)
                         ON CONFLICT(app_id, key) DO UPDATE SET
                             value = excluded.value,
                             deleted = 0,
                             revision = excluded.revision,
                             updated_at_ms = excluded.updated_at_ms,
                             device_id = excluded.device_id",
                        params![app_id, k, v, head_rev as i64, now_ms, &self.device_id],
                    )?;
                }
                enforce_table_quota(&tx, app_id, StorageNamespace::Sync)?;
                set_head_revision(&tx, app_id, head_rev)?;
            }
        }
        tx.commit()?;
        Ok(head_rev)
    }

    /// Removes keys (hard delete for `storage.local`; revisioned tombstone for `storage.sync`).
    pub fn remove_items(
        &self,
        app_id: &str,
        namespace: StorageNamespace,
        keys: &[String],
    ) -> Result<u64, SyncStoreError> {
        let now_ms = Utc::now().timestamp_millis();
        self.remove_items_at(app_id, namespace, keys, now_ms)
    }

    pub fn remove_items_at(
        &self,
        app_id: &str,
        namespace: StorageNamespace,
        keys: &[String],
        now_ms: i64,
    ) -> Result<u64, SyncStoreError> {
        for k in keys {
            validate_key(k, namespace)?;
        }
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut head_rev = current_head_revision(&tx, app_id)?;

        match namespace {
            StorageNamespace::Local => {
                for k in keys {
                    tx.execute(
                        "DELETE FROM app_kv_local WHERE app_id = ?1 AND key = ?2",
                        params![app_id, k],
                    )?;
                }
            }
            StorageNamespace::Sync => {
                for k in keys {
                    head_rev = head_rev.saturating_add(1);
                    tx.execute(
                        "INSERT INTO app_kv_sync(app_id, key, value, deleted, revision, updated_at_ms, device_id)
                         VALUES (?1, ?2, NULL, 1, ?3, ?4, ?5)
                         ON CONFLICT(app_id, key) DO UPDATE SET
                             value = NULL,
                             deleted = 1,
                             revision = excluded.revision,
                             updated_at_ms = excluded.updated_at_ms,
                             device_id = excluded.device_id",
                        params![app_id, k, head_rev as i64, now_ms, &self.device_id],
                    )?;
                }
                set_head_revision(&tx, app_id, head_rev)?;
            }
        }
        tx.commit()?;
        Ok(head_rev)
    }

    /// Lists all active (non-deleted) keys in `namespace` for `app_id`.
    pub fn list_keys(
        &self,
        app_id: &str,
        namespace: StorageNamespace,
    ) -> Result<Vec<String>, SyncStoreError> {
        let conn = self.conn.lock();
        let sql = match namespace {
            StorageNamespace::Local => {
                "SELECT key FROM app_kv_local WHERE app_id = ?1 ORDER BY key ASC"
            }
            StorageNamespace::Sync => {
                "SELECT key FROM app_kv_sync WHERE app_id = ?1 AND deleted = 0 ORDER BY key ASC"
            }
        };
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt
            .query_map(params![app_id], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Exports all `storage.sync` mutations (including tombstones) with `revision > since_rev`.
    pub fn export_sync_deltas(
        &self,
        app_id: &str,
        since_rev: u64,
    ) -> Result<AppSyncDeltaBatch, SyncStoreError> {
        let conn = self.conn.lock();
        let head_revision = current_head_revision(&conn, app_id)?;
        let mut stmt = conn.prepare(
            "SELECT key, value, deleted, revision, updated_at_ms, device_id
             FROM app_kv_sync
             WHERE app_id = ?1 AND revision > ?2
             ORDER BY revision ASC, key ASC",
        )?;
        let entries = stmt
            .query_map(params![app_id, since_rev as i64], |row| {
                Ok(AppSyncEntry {
                    key: row.get(0)?,
                    value: row.get(1)?,
                    deleted: row.get::<_, i64>(2)? != 0,
                    revision: row.get::<_, i64>(3)?.max(0) as u64,
                    updated_at_ms: row.get(4)?,
                    device_id: row.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(AppSyncDeltaBatch {
            app_id: app_id.to_string(),
            base_revision: since_rev,
            head_revision,
            entries,
        })
    }

    /// Deterministically LWW-merges an incoming [`AppSyncDeltaBatch`] into `app_id`'s `storage.sync`.
    pub fn merge_sync_deltas(
        &self,
        app_id: &str,
        batch: &AppSyncDeltaBatch,
    ) -> Result<SyncMergeReport, SyncStoreError> {
        if batch.app_id != app_id {
            return Err(SyncStoreError::AppIdMismatch {
                expected: app_id.to_string(),
                got: batch.app_id.clone(),
            });
        }
        for entry in &batch.entries {
            validate_key(&entry.key, StorageNamespace::Sync)?;
            if !entry.deleted {
                if let Some(val) = &entry.value {
                    validate_value(app_id, val, StorageNamespace::Sync)?;
                }
            }
        }

        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut head_rev = current_head_revision(&tx, app_id)?;
        let mut applied = 0usize;
        let mut skipped = 0usize;

        for incoming in &batch.entries {
            let existing: Option<(i64, String, bool)> = tx
                .query_row(
                    "SELECT updated_at_ms, device_id, deleted
                     FROM app_kv_sync WHERE app_id = ?1 AND key = ?2",
                    params![app_id, &incoming.key],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, i64>(2)? != 0,
                        ))
                    },
                )
                .optional()?;

            let incoming_wins = match existing {
                None => true,
                Some((local_ts, local_dev, local_del)) => {
                    (incoming.updated_at_ms, incoming.device_id.as_str(), incoming.deleted)
                        > (local_ts, local_dev.as_str(), local_del)
                }
            };

            if incoming_wins {
                head_rev = head_rev.max(incoming.revision).saturating_add(1);
                let val_opt = if incoming.deleted {
                    None
                } else {
                    incoming.value.as_deref()
                };
                tx.execute(
                    "INSERT INTO app_kv_sync(app_id, key, value, deleted, revision, updated_at_ms, device_id)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT(app_id, key) DO UPDATE SET
                         value = excluded.value,
                         deleted = excluded.deleted,
                         revision = excluded.revision,
                         updated_at_ms = excluded.updated_at_ms,
                         device_id = excluded.device_id",
                    params![
                        app_id,
                        &incoming.key,
                        val_opt,
                        i64::from(incoming.deleted),
                        head_rev as i64,
                        incoming.updated_at_ms,
                        &incoming.device_id
                    ],
                )?;
                applied += 1;
            } else {
                skipped += 1;
            }
        }

        enforce_table_quota(&tx, app_id, StorageNamespace::Sync)?;
        set_head_revision(&tx, app_id, head_rev)?;
        tx.commit()?;

        Ok(SyncMergeReport {
            app_id: app_id.to_string(),
            applied_entries: applied,
            skipped_stale_entries: skipped,
            new_head_revision: head_rev,
        })
    }

    /// Upserts a cross-device desired-state entry and advances the desired-state revision.
    pub fn upsert_desired_state(
        &self,
        state: &InstalledAppDesiredState,
    ) -> Result<u64, SyncStoreError> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let caps_json = serde_json::to_string(&state.granted_capabilities)?;
        tx.execute(
            "INSERT INTO installed_apps_desired_state
             (app_id, version, enabled, pinned_nav_rail, granted_capabilities_json, trust_tier, updated_at_ms, deleted)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(app_id) DO UPDATE SET
                 version = excluded.version,
                 enabled = excluded.enabled,
                 pinned_nav_rail = excluded.pinned_nav_rail,
                 granted_capabilities_json = excluded.granted_capabilities_json,
                 trust_tier = excluded.trust_tier,
                 updated_at_ms = excluded.updated_at_ms,
                 deleted = excluded.deleted",
            params![
                &state.app_id,
                &state.version,
                i64::from(state.enabled),
                i64::from(state.pinned_nav_rail),
                caps_json,
                state.trust_tier.as_str(),
                state.updated_at_ms,
                i64::from(state.deleted),
            ],
        )?;
        let rev = bump_desired_state_rev(&tx)?;
        tx.commit()?;
        Ok(rev)
    }

    /// Lists all persisted cross-device desired-state records.
    pub fn list_desired_states(&self) -> Result<(u64, Vec<InstalledAppDesiredState>), SyncStoreError> {
        let conn = self.conn.lock();
        let rev: u64 = conn
            .query_row(
                "SELECT revision FROM desired_state_meta WHERE id = 1",
                [],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .unwrap_or(0)
            .max(0) as u64;
        let mut stmt = conn.prepare(
            "SELECT app_id, version, enabled, pinned_nav_rail, granted_capabilities_json, trust_tier, updated_at_ms, deleted
             FROM installed_apps_desired_state
             ORDER BY app_id ASC",
        )?;
        let rows = stmt
            .query_map([], |row| {
                let caps_str: String = row.get(4)?;
                let tier_str: String = row.get(5)?;
                let caps: Vec<String> = serde_json::from_str(&caps_str).unwrap_or_default();
                let trust_tier = match tier_str.as_str() {
                    "official" => AppTrustTier::Official,
                    "verified" => AppTrustTier::Verified,
                    "community" => AppTrustTier::Community,
                    _ => AppTrustTier::LocalDev,
                };
                Ok(InstalledAppDesiredState {
                    app_id: row.get(0)?,
                    version: row.get(1)?,
                    enabled: row.get::<_, i64>(2)? != 0,
                    pinned_nav_rail: row.get::<_, i64>(3)? != 0,
                    granted_capabilities: caps,
                    trust_tier,
                    updated_at_ms: row.get(6)?,
                    deleted: row.get::<_, i64>(7)? != 0,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok((rev, rows))
    }

    /// Deletes all `storage.local`, `storage.sync`, and revision metadata for `app_id`.
    pub fn purge_app_data(&self, app_id: &str) -> Result<(), SyncStoreError> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM app_kv_local WHERE app_id = ?1", params![app_id])?;
        tx.execute("DELETE FROM app_kv_sync WHERE app_id = ?1", params![app_id])?;
        tx.execute("DELETE FROM app_sync_meta WHERE app_id = ?1", params![app_id])?;
        tx.commit()?;
        Ok(())
    }
}

fn init_schema(conn: &Connection) -> Result<(), SyncStoreError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS app_kv_local (
             app_id TEXT NOT NULL,
             key TEXT NOT NULL,
             value TEXT NOT NULL,
             updated_at_ms INTEGER NOT NULL,
             PRIMARY KEY (app_id, key)
         );
         CREATE TABLE IF NOT EXISTS app_kv_sync (
             app_id TEXT NOT NULL,
             key TEXT NOT NULL,
             value TEXT,
             deleted INTEGER NOT NULL DEFAULT 0,
             revision INTEGER NOT NULL,
             updated_at_ms INTEGER NOT NULL,
             device_id TEXT NOT NULL,
             PRIMARY KEY (app_id, key)
         );
         CREATE INDEX IF NOT EXISTS idx_app_kv_sync_rev
             ON app_kv_sync(app_id, revision);
         CREATE TABLE IF NOT EXISTS app_sync_meta (
             app_id TEXT PRIMARY KEY,
             head_revision INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS installed_apps_desired_state (
             app_id TEXT PRIMARY KEY,
             version TEXT NOT NULL,
             enabled INTEGER NOT NULL DEFAULT 1,
             pinned_nav_rail INTEGER NOT NULL DEFAULT 0,
             granted_capabilities_json TEXT NOT NULL DEFAULT '[]',
             trust_tier TEXT NOT NULL DEFAULT 'localDev',
             updated_at_ms INTEGER NOT NULL,
             deleted INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS desired_state_meta (
             id INTEGER PRIMARY KEY CHECK (id = 1),
             revision INTEGER NOT NULL DEFAULT 0,
             updated_at TEXT NOT NULL
         );",
    )?;
    Ok(())
}

fn current_head_revision(conn: &Connection, app_id: &str) -> Result<u64, SyncStoreError> {
    let rev: Option<i64> = conn
        .query_row(
            "SELECT head_revision FROM app_sync_meta WHERE app_id = ?1",
            params![app_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(rev.unwrap_or(0).max(0) as u64)
}

fn set_head_revision(conn: &Connection, app_id: &str, rev: u64) -> Result<(), SyncStoreError> {
    conn.execute(
        "INSERT INTO app_sync_meta(app_id, head_revision) VALUES (?1, ?2)
         ON CONFLICT(app_id) DO UPDATE SET head_revision = excluded.head_revision",
        params![app_id, rev as i64],
    )?;
    Ok(())
}

fn bump_desired_state_rev(conn: &Connection) -> Result<u64, SyncStoreError> {
    let cur: i64 = conn
        .query_row(
            "SELECT revision FROM desired_state_meta WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(0);
    let next = cur.saturating_add(1);
    let now = Utc::now().to_rfc3339();
    conn.execute(
        "INSERT INTO desired_state_meta(id, revision, updated_at) VALUES (1, ?1, ?2)
         ON CONFLICT(id) DO UPDATE SET revision = excluded.revision, updated_at = excluded.updated_at",
        params![next, now],
    )?;
    Ok(next as u64)
}

fn validate_key(key: &str, namespace: StorageNamespace) -> Result<(), SyncStoreError> {
    let max_bytes = match namespace {
        StorageNamespace::Local => LOCAL_STORAGE_MAX_KEY_BYTES,
        StorageNamespace::Sync => SYNC_STORAGE_MAX_KEY_BYTES,
    };
    if key.is_empty() || key.len() > max_bytes || key.contains('\0') {
        return Err(SyncStoreError::InvalidKey {
            key: key.to_string(),
            reason: format!("key must be 1..={max_bytes} non-NUL bytes"),
        });
    }
    Ok(())
}

fn validate_value(
    app_id: &str,
    value: &str,
    namespace: StorageNamespace,
) -> Result<(), SyncStoreError> {
    let max_val = match namespace {
        StorageNamespace::Local => LOCAL_STORAGE_MAX_VALUE_BYTES,
        StorageNamespace::Sync => SYNC_STORAGE_MAX_VALUE_BYTES,
    };
    if value.len() > max_val {
        return Err(SyncStoreError::QuotaExceeded {
            app_id: app_id.to_string(),
            namespace: namespace.as_str(),
            reason: format!("value size {} exceeds limit {} bytes", value.len(), max_val),
        });
    }
    Ok(())
}

fn enforce_table_quota(
    conn: &Connection,
    app_id: &str,
    namespace: StorageNamespace,
) -> Result<(), SyncStoreError> {
    let (sql, max_keys, max_total) = match namespace {
        StorageNamespace::Local => (
            "SELECT COUNT(*), COALESCE(SUM(LENGTH(CAST(key AS BLOB)) + LENGTH(CAST(value AS BLOB))), 0)
             FROM app_kv_local WHERE app_id = ?1",
            LOCAL_STORAGE_MAX_KEYS,
            LOCAL_STORAGE_MAX_TOTAL_BYTES,
        ),
        StorageNamespace::Sync => (
            "SELECT COUNT(*), COALESCE(SUM(LENGTH(CAST(key AS BLOB)) + LENGTH(CAST(COALESCE(value, '') AS BLOB))), 0)
             FROM app_kv_sync WHERE app_id = ?1 AND deleted = 0",
            SYNC_STORAGE_MAX_KEYS,
            SYNC_STORAGE_MAX_TOTAL_BYTES,
        ),
    };
    let (count, total_bytes): (i64, i64) =
        conn.query_row(sql, params![app_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
    if count as usize > max_keys {
        return Err(SyncStoreError::QuotaExceeded {
            app_id: app_id.to_string(),
            namespace: namespace.as_str(),
            reason: format!("key count {count} exceeds max {max_keys}"),
        });
    }
    if total_bytes as usize > max_total {
        return Err(SyncStoreError::QuotaExceeded {
            app_id: app_id.to_string(),
            namespace: namespace.as_str(),
            reason: format!("total bytes {total_bytes} exceeds max {max_total}"),
        });
    }
    Ok(())
}
