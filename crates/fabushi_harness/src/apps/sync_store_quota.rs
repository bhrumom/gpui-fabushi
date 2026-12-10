//! SQLite schema initialization, revision helpers, key/value validators, and quota
//! queries shared by [`super::sync_store::AppStorageStore`].

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};

use super::sync_store::{
    LOCAL_STORAGE_MAX_KEY_BYTES, LOCAL_STORAGE_MAX_KEYS, LOCAL_STORAGE_MAX_TOTAL_BYTES,
    LOCAL_STORAGE_MAX_VALUE_BYTES, SYNC_STORAGE_MAX_KEY_BYTES, SYNC_STORAGE_MAX_KEYS,
    SYNC_STORAGE_MAX_TOTAL_BYTES, SYNC_STORAGE_MAX_VALUE_BYTES, StorageNamespace, SyncStoreError,
};

pub(super) fn init_schema(conn: &Connection) -> Result<(), SyncStoreError> {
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

pub(super) fn current_head_revision(conn: &Connection, app_id: &str) -> Result<u64, SyncStoreError> {
    let rev: Option<i64> = conn
        .query_row(
            "SELECT head_revision FROM app_sync_meta WHERE app_id = ?1",
            params![app_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(rev.unwrap_or(0).max(0) as u64)
}

pub(super) fn set_head_revision(
    conn: &Connection,
    app_id: &str,
    rev: u64,
) -> Result<(), SyncStoreError> {
    conn.execute(
        "INSERT INTO app_sync_meta(app_id, head_revision) VALUES (?1, ?2)
         ON CONFLICT(app_id) DO UPDATE SET head_revision = excluded.head_revision",
        params![app_id, rev as i64],
    )?;
    Ok(())
}

pub(super) fn bump_desired_state_rev(conn: &Connection) -> Result<u64, SyncStoreError> {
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

pub(super) fn validate_key(key: &str, namespace: StorageNamespace) -> Result<(), SyncStoreError> {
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

pub(super) fn validate_value(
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

/// Computes authoritative `(active_row_count, total_key_plus_value_bytes)` directly from SQLite
/// to hydrate the per-`(app_id, namespace)` quota cache on first access or after eviction.
pub(super) fn query_table_quota_usage(
    conn: &Connection,
    app_id: &str,
    namespace: StorageNamespace,
) -> Result<(usize, usize), SyncStoreError> {
    let sql = match namespace {
        StorageNamespace::Local => {
            "SELECT COUNT(*), COALESCE(SUM(LENGTH(CAST(key AS BLOB)) + LENGTH(CAST(value AS BLOB))), 0)
             FROM app_kv_local WHERE app_id = ?1"
        }
        StorageNamespace::Sync => {
            "SELECT COUNT(*), COALESCE(SUM(LENGTH(CAST(key AS BLOB)) + LENGTH(CAST(COALESCE(value, '') AS BLOB))), 0)
             FROM app_kv_sync WHERE app_id = ?1 AND deleted = 0"
        }
    };
    let (count, total_bytes): (i64, i64) =
        conn.query_row(sql, params![app_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok((count.max(0) as usize, total_bytes.max(0) as usize))
}

/// Returns the byte length of the existing active value for `(app_id, key)` via primary-key
/// lookup (`None` if absent or tombstoned in `storage.sync`).
pub(super) fn existing_live_value_len(
    conn: &Connection,
    app_id: &str,
    key: &str,
    namespace: StorageNamespace,
) -> Result<Option<usize>, SyncStoreError> {
    let sql = match namespace {
        StorageNamespace::Local => {
            "SELECT LENGTH(CAST(value AS BLOB)) FROM app_kv_local WHERE app_id = ?1 AND key = ?2"
        }
        StorageNamespace::Sync => {
            "SELECT LENGTH(CAST(COALESCE(value, '') AS BLOB))
             FROM app_kv_sync WHERE app_id = ?1 AND key = ?2 AND deleted = 0"
        }
    };
    let len: Option<i64> = conn
        .query_row(sql, params![app_id, key], |row| row.get(0))
        .optional()?;
    Ok(len.map(|n| n.max(0) as usize))
}

/// Enforces exact per-namespace row-count and total-byte ceilings.
pub(super) fn check_quota_limits(
    app_id: &str,
    namespace: StorageNamespace,
    count: usize,
    total_bytes: usize,
) -> Result<(), SyncStoreError> {
    let (max_keys, max_total) = match namespace {
        StorageNamespace::Local => (LOCAL_STORAGE_MAX_KEYS, LOCAL_STORAGE_MAX_TOTAL_BYTES),
        StorageNamespace::Sync => (SYNC_STORAGE_MAX_KEYS, SYNC_STORAGE_MAX_TOTAL_BYTES),
    };
    if count > max_keys {
        return Err(SyncStoreError::QuotaExceeded {
            app_id: app_id.to_string(),
            namespace: namespace.as_str(),
            reason: format!("key count {count} exceeds max {max_keys}"),
        });
    }
    if total_bytes > max_total {
        return Err(SyncStoreError::QuotaExceeded {
            app_id: app_id.to_string(),
            namespace: namespace.as_str(),
            reason: format!("total bytes {total_bytes} exceeds max {max_total}"),
        });
    }
    Ok(())
}
