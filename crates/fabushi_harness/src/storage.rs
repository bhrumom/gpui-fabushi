//! Unified Fabushi state database (`FabushiStateDb`).
//!
//! Guarantees:
//! - SQLite WAL mode with `foreign_keys = ON` and `busy_timeout = 5000`.
//! - Strict `0600` owner-only file permissions enforced via `opencode_core::enforce_owner_only_0600`
//!   on both the primary DB file and WAL/SHM sidecars.
//! - Versioned, transactional `PRAGMA user_version` migrations.
//! - Automatic startup crash recovery for stale `in_progress` tasks and `in_flight` receipts.
//! - TOCTOU-free transactional idempotency (`execute_idempotent_tx`) plus gated external-side-effect
//!   idempotency (`execute_idempotent_gated`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::atomic_io::harden_sqlite_permissions;
pub use crate::atomic_io::write_file_atomic;
use crate::storage_pool::{
    WalReaderPool, configure_connection, kv_delete_batch_on_conn, kv_list_keys_prefix_on_conn,
    kv_set_batch_on_conn, prefix_range_upper_bound, run_migrations,
};

/// Current schema version tracked via SQLite `PRAGMA user_version`.
pub const CURRENT_SCHEMA_VERSION: u32 = 11;

/// Errors produced by [`FabushiStateDb`].
#[derive(Debug, Error)]
pub enum StorageError {
    #[error("failed to create database parent directory `{path}`: {reason}")]
    CreateDir { path: PathBuf, reason: String },
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("failed to enforce 0600 permissions on `{path}`: {reason}")]
    PermissionHardening { path: PathBuf, reason: String },
    #[error("database schema version {found} is newer than supported version {supported}")]
    UnsupportedFutureVersion { found: u32, supported: u32 },
    #[error("JSON serialization/deserialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("idempotent operation failed: {0}")]
    OperationFailed(String),
    #[error("invalid key: caller_scope and request_id must be non-empty")]
    InvalidIdempotencyKey,
}

/// Lifecycle state of a durable harness task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
    InterruptedRecovered,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::InterruptedRecovered => "interrupted_recovered",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "pending" => Self::Pending,
            "in_progress" => Self::InProgress,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "interrupted_recovered" => Self::InterruptedRecovered,
            _ => Self::Failed,
        }
    }
}

/// Persisted task record stored in `harness_tasks`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRecord {
    pub task_id: String,
    pub session_id: String,
    pub status: TaskStatus,
    pub payload_json: String,
    pub recovery_note: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Summary of crash recovery executed during database startup.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrashRecoveryReport {
    pub recovered_task_ids: Vec<String>,
    pub cleared_in_flight_receipts: usize,
    pub recovered_job_runs: usize,
    pub released_job_leases: usize,
}

/// Result of an idempotent execution showing whether the operation ran or replayed a committed receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdempotentOutcome<T> {
    Executed(T),
    Replayed(T),
}

impl<T> IdempotentOutcome<T> {
    pub fn into_inner(self) -> T {
        match self {
            Self::Executed(v) | Self::Replayed(v) => v,
        }
    }

    pub fn is_replayed(&self) -> bool {
        matches!(self, Self::Replayed(_))
    }
}

/// Unified WAL SQLite state store with 0600 permissions, versioned migrations, crash recovery,
/// concurrent read-only WAL reader pool, and atomic idempotency.
pub struct FabushiStateDb {
    path: PathBuf,
    conn: Mutex<Connection>,
    reader_pool: WalReaderPool,
    key_gates: Mutex<HashMap<(String, String), Arc<Mutex<()>>>>,
    startup_recovery: CrashRecoveryReport,
}

impl FabushiStateDb {
    /// Opens (or initializes) `fabushi_state.db`, applies versioned migrations, hardens file
    /// permissions to `0600` (including `-wal`/`-shm` sidecars), and recovers crashed rows.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, StorageError> {
        let (db, _) = Self::open_with_recovery(path)?;
        Ok(db)
    }

    /// Opens the database and returns both the handle and the startup [`CrashRecoveryReport`].
    pub fn open_with_recovery(
        path: impl Into<PathBuf>,
    ) -> Result<(Self, CrashRecoveryReport), StorageError> {
        let path = path.into();
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| StorageError::CreateDir {
                path: parent.to_path_buf(),
                reason: e.to_string(),
            })?;
        }

        let mut conn = Connection::open(&path)?;
        configure_connection(&conn)?;
        run_migrations(&mut conn)?;
        harden_permissions(&path)?;
        let report = recover_crashed_rows(&mut conn)?;
        harden_permissions(&path)?;

        let reader_pool = WalReaderPool::new(path.clone());
        let db = Self {
            path,
            conn: Mutex::new(conn),
            reader_pool,
            key_gates: Mutex::new(HashMap::new()),
            startup_recovery: report.clone(),
        };
        Ok((db, report))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn startup_recovery(&self) -> &CrashRecoveryReport {
        &self.startup_recovery
    }

    pub fn schema_version(&self) -> Result<u32, StorageError> {
        self.with_reader(|conn| {
            let version: u32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
            Ok(version)
        })
    }

    pub fn journal_mode(&self) -> Result<String, StorageError> {
        self.with_reader(|conn| {
            let mode: String = conn.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
            Ok(mode)
        })
    }

    /// Explicitly runs crash recovery for any stale `in_progress` tasks and `in_flight` receipts.
    pub fn recover_in_progress_tasks(&self) -> Result<CrashRecoveryReport, StorageError> {
        let mut conn = self.conn.lock();
        recover_crashed_rows(&mut conn)
    }

    /// Inserts or updates a task record.
    pub fn upsert_task(
        &self,
        task_id: &str,
        session_id: &str,
        status: TaskStatus,
        payload_json: &str,
    ) -> Result<(), StorageError> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock();
        let mut stmt = conn.prepare_cached(
            "INSERT INTO harness_tasks (task_id, session_id, status, payload_json, recovery_note, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?5)
             ON CONFLICT(task_id) DO UPDATE SET
               session_id = excluded.session_id,
               status = excluded.status,
               payload_json = excluded.payload_json,
               updated_at = excluded.updated_at",
        )?;
        stmt.execute(params![
            task_id,
            session_id,
            status.as_str(),
            payload_json,
            now
        ])?;
        Ok(())
    }

    /// Fetches a task record by ID using the concurrent read-only WAL reader pool.
    pub fn get_task(&self, task_id: &str) -> Result<Option<TaskRecord>, StorageError> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT task_id, session_id, status, payload_json, recovery_note, created_at, updated_at
                 FROM harness_tasks WHERE task_id = ?1",
            )?;
            let row = stmt
                .query_row(params![task_id], |r| {
                    let status_raw: String = r.get(2)?;
                    Ok(TaskRecord {
                        task_id: r.get(0)?,
                        session_id: r.get(1)?,
                        status: TaskStatus::parse(&status_raw),
                        payload_json: r.get(3)?,
                        recovery_note: r.get(4)?,
                        created_at: r.get(5)?,
                        updated_at: r.get(6)?,
                    })
                })
                .optional()?;
            Ok(row)
        })
    }

    /// Executes `op(&tx)` and commits its idempotency receipt inside a single SQLite `IMMEDIATE`
    /// transaction, completely eliminating check-then-act TOCTOU races.
    pub fn execute_idempotent_tx<T, F>(
        &self,
        caller_scope: &str,
        request_id: &str,
        op: F,
    ) -> Result<IdempotentOutcome<T>, StorageError>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce(&Transaction<'_>) -> Result<T, String>,
    {
        let scope = caller_scope.trim();
        let req_id = request_id.trim();
        if scope.is_empty() || req_id.is_empty() {
            return Err(StorageError::InvalidIdempotencyKey);
        }

        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let cached_opt = {
            let mut stmt = tx.prepare_cached(
                "SELECT response_json FROM idempotency_receipts
                 WHERE caller_scope = ?1 AND request_id = ?2 AND status = 'committed'",
            )?;
            stmt.query_row(params![scope, req_id], |row| {
                row.get::<_, Option<String>>(0)
            })
            .optional()?
            .flatten()
        };
        if let Some(cached_json) = cached_opt {
            let value: T = serde_json::from_str(&cached_json)?;
            return Ok(IdempotentOutcome::Replayed(value));
        }

        let result = op(&tx).map_err(StorageError::OperationFailed)?;
        let encoded = serde_json::to_string(&result)?;
        let now = Utc::now().to_rfc3339();
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO idempotency_receipts (caller_scope, request_id, status, response_json, created_at, updated_at)
                 VALUES (?1, ?2, 'committed', ?3, ?4, ?4)
                 ON CONFLICT(caller_scope, request_id) DO UPDATE SET
                   status = 'committed',
                   response_json = excluded.response_json,
                   updated_at = excluded.updated_at",
            )?;
            stmt.execute(params![scope, req_id, encoded, now])?;
        }
        tx.commit()?;
        Ok(IdempotentOutcome::Executed(result))
    }

    /// Executes an external side-effecting closure guarded by a per-key gate and a durable
    /// `in_flight` reservation row, evicting idle per-key gates automatically on completion.
    pub fn execute_idempotent_gated<T, F>(
        &self,
        caller_scope: &str,
        request_id: &str,
        op: F,
    ) -> Result<IdempotentOutcome<T>, StorageError>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Result<T, String>,
    {
        let scope = caller_scope.trim();
        let req_id = request_id.trim();
        if scope.is_empty() || req_id.is_empty() {
            return Err(StorageError::InvalidIdempotencyKey);
        }

        let gate_key = (scope.to_string(), req_id.to_string());
        // Declared BEFORE `_key_guard` so `_key_guard` drops first, then `_evict` prunes idle gates.
        struct KeyGateEvict<'a> {
            gates: &'a Mutex<HashMap<(String, String), Arc<Mutex<()>>>>,
            key: (String, String),
            gate: Arc<Mutex<()>>,
        }
        impl Drop for KeyGateEvict<'_> {
            fn drop(&mut self) {
                let mut map = self.gates.lock();
                if map
                    .get(&self.key)
                    .is_some_and(|arc| Arc::ptr_eq(arc, &self.gate) && Arc::strong_count(arc) == 2)
                {
                    map.remove(&self.key);
                }
            }
        }
        let _evict = KeyGateEvict {
            gates: &self.key_gates,
            gate: self.gate_for(&gate_key),
            key: gate_key,
        };
        let _key_guard = _evict.gate.lock();

        // Phase 1: check committed receipt or atomically reserve `in_flight` slot.
        {
            let mut conn = self.conn.lock();
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let cached_opt = {
                let mut stmt = tx.prepare_cached(
                    "SELECT response_json FROM idempotency_receipts
                     WHERE caller_scope = ?1 AND request_id = ?2 AND status = 'committed'",
                )?;
                stmt.query_row(params![scope, req_id], |row| {
                    row.get::<_, Option<String>>(0)
                })
                .optional()?
                .flatten()
            };
            if let Some(cached_json) = cached_opt {
                let value: T = serde_json::from_str(&cached_json)?;
                return Ok(IdempotentOutcome::Replayed(value));
            }
            let now = Utc::now().to_rfc3339();
            {
                let mut stmt = tx.prepare_cached(
                    "INSERT INTO idempotency_receipts (caller_scope, request_id, status, response_json, created_at, updated_at)
                     VALUES (?1, ?2, 'in_flight', NULL, ?3, ?3)
                     ON CONFLICT(caller_scope, request_id) DO UPDATE SET
                       status = 'in_flight',
                       updated_at = excluded.updated_at",
                )?;
                stmt.execute(params![scope, req_id, now])?;
            }
            tx.commit()?;
        }

        // Phase 2: execute external operation while key gate serializes same-key callers.
        match op() {
            Ok(result) => {
                let encoded = serde_json::to_string(&result)?;
                let now = Utc::now().to_rfc3339();
                let mut conn = self.conn.lock();
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                {
                    let mut stmt = tx.prepare_cached(
                        "UPDATE idempotency_receipts
                         SET status = 'committed', response_json = ?3, updated_at = ?4
                         WHERE caller_scope = ?1 AND request_id = ?2",
                    )?;
                    stmt.execute(params![scope, req_id, encoded, now])?;
                }
                tx.commit()?;
                Ok(IdempotentOutcome::Executed(result))
            }
            Err(err) => {
                let conn = self.conn.lock();
                if let Ok(mut stmt) = conn.prepare_cached(
                    "DELETE FROM idempotency_receipts
                     WHERE caller_scope = ?1 AND request_id = ?2 AND status = 'in_flight'",
                ) {
                    let _ = stmt.execute(params![scope, req_id]);
                }
                Err(StorageError::OperationFailed(err))
            }
        }
    }

    /// Stores a JSON value in `kv_state`.
    pub fn kv_set(&self, key: &str, value_json: &str) -> Result<(), StorageError> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock();
        let mut stmt = conn.prepare_cached(
            "INSERT INTO kv_state (key, value_json, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET
               value_json = excluded.value_json,
               updated_at = excluded.updated_at",
        )?;
        stmt.execute(params![key, value_json, now])?;
        Ok(())
    }

    /// Reads a JSON value from `kv_state` using the concurrent WAL reader pool.
    pub fn kv_get(&self, key: &str) -> Result<Option<String>, StorageError> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare_cached("SELECT value_json FROM kv_state WHERE key = ?1")?;
            let value = stmt
                .query_row(params![key], |row| row.get::<_, String>(0))
                .optional()?;
            Ok(value)
        })
    }

    /// Deletes a key from `kv_state`.
    pub fn kv_delete(&self, key: &str) -> Result<bool, StorageError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare_cached("DELETE FROM kv_state WHERE key = ?1")?;
        let affected = stmt.execute(params![key])?;
        Ok(affected > 0)
    }

    /// Lists all `(key, value_json)` rows whose key starts with `prefix` via an exact
    /// B-tree primary-key range scan (`key >= ?1 AND key < ?2`), immune to SQL `LIKE` wildcards.
    pub fn kv_list_prefix(&self, prefix: &str) -> Result<Vec<(String, String)>, StorageError> {
        let upper = prefix_range_upper_bound(prefix);
        self.with_reader(|conn| {
            let mut out = Vec::new();
            if let Some(ref upper_bound) = upper {
                let mut stmt = conn.prepare_cached(
                    "SELECT key, value_json FROM kv_state WHERE key >= ?1 AND key < ?2 ORDER BY key ASC",
                )?;
                let rows = stmt.query_map(params![prefix, upper_bound], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?;
                for row in rows {
                    out.push(row?);
                }
            } else {
                let mut stmt = conn.prepare_cached(
                    "SELECT key, value_json FROM kv_state WHERE key >= ?1 ORDER BY key ASC",
                )?;
                let rows = stmt.query_map(params![prefix], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?;
                for row in rows {
                    out.push(row?);
                }
            }
            Ok(out)
        })
    }

    /// Stores multiple `(key, value_json)` pairs in `kv_state` inside a single atomic transaction.
    pub fn kv_set_batch(&self, entries: &[(&str, &str)]) -> Result<(), StorageError> {
        let now = Utc::now().to_rfc3339();
        let mut conn = self.conn.lock();
        kv_set_batch_on_conn(&mut conn, entries, &now)
    }

    /// Deletes multiple keys from `kv_state` inside a single atomic transaction.
    pub fn kv_delete_batch(&self, keys: &[&str]) -> Result<usize, StorageError> {
        let mut conn = self.conn.lock();
        kv_delete_batch_on_conn(&mut conn, keys)
    }

    /// Lists only keys starting with `prefix` via a covering B-tree primary-key range scan
    /// (avoids reading `value_json` payload pages).
    pub fn kv_list_keys_prefix(&self, prefix: &str) -> Result<Vec<String>, StorageError> {
        self.with_reader(|conn| kv_list_keys_prefix_on_conn(conn, prefix))
    }

    /// Runs a read-only closure on the concurrent WAL reader pool (falling back to the writer
    /// connection for `:memory:` databases).
    pub(crate) fn with_reader<T, F>(&self, f: F) -> Result<T, StorageError>
    where
        F: FnOnce(&Connection) -> Result<T, StorageError>,
    {
        if self.reader_pool.is_in_memory() {
            let conn = self.conn.lock();
            return f(&conn);
        }
        self.reader_pool.with_reader(f)
    }

    /// Runs a closure with exclusive mutable access to the underlying WAL SQLite connection.
    pub(crate) fn with_conn_mut<T, F>(&self, f: F) -> Result<T, StorageError>
    where
        F: FnOnce(&mut Connection) -> Result<T, StorageError>,
    {
        let mut conn = self.conn.lock();
        f(&mut conn)
    }

    fn gate_for(&self, key: &(String, String)) -> Arc<Mutex<()>> {
        let mut gates = self.key_gates.lock();
        Arc::clone(
            gates
                .entry(key.clone())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }
}

fn recover_crashed_rows(conn: &mut Connection) -> Result<CrashRecoveryReport, StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut recovered_task_ids = Vec::new();
    {
        let mut stmt =
            tx.prepare("SELECT task_id FROM harness_tasks WHERE status = 'in_progress'")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for id in rows {
            recovered_task_ids.push(id?);
        }
    }

    let now = Utc::now().to_rfc3339();
    if !recovered_task_ids.is_empty() {
        tx.execute(
            "UPDATE harness_tasks
             SET status = 'interrupted_recovered',
                 recovery_note = 'recovered on startup after unclean shutdown',
                 updated_at = ?1
             WHERE status = 'in_progress'",
            params![now],
        )?;
    }

    let cleared_in_flight_receipts = tx.execute(
        "DELETE FROM idempotency_receipts WHERE status = 'in_flight'",
        [],
    )?;

    let now_ms = Utc::now().timestamp_millis();
    let recovered_job_runs = tx.execute(
        "UPDATE job_runs
         SET status = 'interrupted_recovered',
             finished_at_ms = ?1,
             error = COALESCE(error, 'recovered on startup after unclean shutdown')
         WHERE status = 'running'",
        params![now_ms],
    )?;

    let released_job_leases = tx.execute(
        "UPDATE scheduled_jobs
         SET lease_owner = NULL, lease_until_ms = NULL, updated_at = ?1
         WHERE lease_owner IS NOT NULL",
        params![now],
    )?;

    tx.commit()?;
    Ok(CrashRecoveryReport {
        recovered_task_ids,
        cleared_in_flight_receipts,
        recovered_job_runs,
        released_job_leases,
    })
}

fn harden_permissions(db_path: &Path) -> Result<(), StorageError> {
    harden_sqlite_permissions(db_path).map_err(|reason| StorageError::PermissionHardening {
        path: db_path.to_path_buf(),
        reason,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn opens_with_wal_versioned_schema_and_0600_permissions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("fabushi_state.db");
        let db = FabushiStateDb::open(&db_path).expect("open db");

        assert_eq!(
            db.schema_version().expect("version"),
            CURRENT_SCHEMA_VERSION
        );
        assert_eq!(
            db.journal_mode().expect("journal").to_ascii_lowercase(),
            "wal"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&db_path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "db file mode must be 0600");
        }
    }

    #[test]
    fn startup_recovers_crashed_in_progress_tasks_and_in_flight_receipts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("crash.db");

        {
            let db = FabushiStateDb::open(&db_path).expect("open first");
            db.upsert_task("task-1", "sess-a", TaskStatus::InProgress, "{}")
                .expect("insert in_progress");
            db.upsert_task("task-2", "sess-a", TaskStatus::Completed, "{}")
                .expect("insert completed");
            let conn = db.conn.lock();
            conn.execute(
                "INSERT INTO idempotency_receipts (caller_scope, request_id, status, response_json, created_at, updated_at)
                 VALUES ('bot-1', 'req-crashed', 'in_flight', NULL, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                [],
            )
            .expect("seed in_flight");
        }

        let (reopened, report) =
            FabushiStateDb::open_with_recovery(&db_path).expect("reopen with recovery");
        assert_eq!(report.recovered_task_ids, vec!["task-1".to_string()]);
        assert_eq!(report.cleared_in_flight_receipts, 1);

        let t1 = reopened
            .get_task("task-1")
            .expect("get t1")
            .expect("exists");
        assert_eq!(t1.status, TaskStatus::InterruptedRecovered);
        assert!(t1.recovery_note.is_some());

        let t2 = reopened
            .get_task("task-2")
            .expect("get t2")
            .expect("exists");
        assert_eq!(t2.status, TaskStatus::Completed);
    }

    #[test]
    fn execute_idempotent_tx_and_gated_prevent_toctou_under_concurrency() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Arc::new(FabushiStateDb::open(dir.path().join("idemp.db")).expect("open"));

        // 1. Transactional atomic idempotency under 12 concurrent threads.
        let tx_runs = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(Barrier::new(12));
        let mut handles = Vec::new();
        for _ in 0..12 {
            let db_c = Arc::clone(&db);
            let runs_c = Arc::clone(&tx_runs);
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                b.wait();
                db_c.execute_idempotent_tx("caller-1", "req-tx-1", |tx| {
                    let count = runs_c.fetch_add(1, Ordering::SeqCst) + 1;
                    tx.execute(
                        "INSERT INTO kv_state (key, value_json, updated_at) VALUES ('counter', ?1, 'now')",
                        params![count.to_string()],
                    )
                    .map_err(|e| e.to_string())?;
                    Ok(format!("receipt-{count}"))
                })
                .expect("tx idempotent")
            }));
        }

        let mut executed = 0usize;
        let mut replayed = 0usize;
        for h in handles {
            match h.join().expect("join") {
                IdempotentOutcome::Executed(v) => {
                    assert_eq!(v, "receipt-1");
                    executed += 1;
                }
                IdempotentOutcome::Replayed(v) => {
                    assert_eq!(v, "receipt-1");
                    replayed += 1;
                }
            }
        }
        assert_eq!(tx_runs.load(Ordering::SeqCst), 1);
        assert_eq!(executed, 1);
        assert_eq!(replayed, 11);

        // 2. Failed op rolls back and can succeed on retry.
        let fail = db.execute_idempotent_tx::<String, _>("caller-1", "req-retry", |tx| {
            tx.execute(
                "INSERT INTO kv_state (key, value_json, updated_at) VALUES ('rolled_back', '1', 'now')",
                [],
            )
            .map_err(|e| e.to_string())?;
            Err("transient failure".to_string())
        });
        assert!(fail.is_err());
        let ok = db
            .execute_idempotent_tx(
                "caller-1",
                "req-retry",
                |_| Ok("ok-after-retry".to_string()),
            )
            .expect("retry succeeds");
        assert_eq!(
            ok,
            IdempotentOutcome::Executed("ok-after-retry".to_string())
        );

        // 3. Gated external op also executes strictly once across 8 concurrent threads.
        let gated_runs = Arc::new(AtomicUsize::new(0));
        let b2 = Arc::new(Barrier::new(8));
        let mut h2 = Vec::new();
        for _ in 0..8 {
            let db_c = Arc::clone(&db);
            let runs_c = Arc::clone(&gated_runs);
            let b = Arc::clone(&b2);
            h2.push(std::thread::spawn(move || {
                b.wait();
                db_c.execute_idempotent_gated("caller-2", "req-gated-1", || {
                    std::thread::sleep(std::time::Duration::from_millis(15));
                    let n = runs_c.fetch_add(1, Ordering::SeqCst) + 1;
                    Ok(n)
                })
                .expect("gated")
            }));
        }
        let values: Vec<usize> = h2
            .into_iter()
            .map(|h| h.join().expect("join").into_inner())
            .collect();
        assert_eq!(gated_runs.load(Ordering::SeqCst), 1);
        assert!(values.iter().all(|&v| v == 1));
    }
}
