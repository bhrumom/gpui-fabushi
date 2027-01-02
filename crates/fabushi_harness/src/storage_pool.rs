//! Concurrent read-only SQLite WAL reader pool and exact UTF-8 prefix range-scan helper
//! for [`crate::storage::FabushiStateDb`].

use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use rusqlite::{Connection, OpenFlags, TransactionBehavior};

use crate::storage::{CURRENT_SCHEMA_VERSION, StorageError};

struct SchemaMigration {
    version: u32,
    sql: &'static str,
}

const MIGRATIONS: &[SchemaMigration] = &[
    SchemaMigration {
        version: 1,
        sql: "
            CREATE TABLE IF NOT EXISTS harness_tasks (
                task_id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                status TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                recovery_note TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_harness_tasks_status
                ON harness_tasks(status);
            CREATE INDEX IF NOT EXISTS idx_harness_tasks_session
                ON harness_tasks(session_id);

            CREATE TABLE IF NOT EXISTS idempotency_receipts (
                caller_scope TEXT NOT NULL,
                request_id TEXT NOT NULL,
                status TEXT NOT NULL,
                response_json TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (caller_scope, request_id)
            );
            CREATE INDEX IF NOT EXISTS idx_idempotency_status
                ON idempotency_receipts(status);

            CREATE TABLE IF NOT EXISTS kv_state (
                key TEXT PRIMARY KEY,
                value_json TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
        ",
    },
    SchemaMigration {
        version: 2,
        sql: "
            CREATE TABLE IF NOT EXISTS scheduled_jobs (
                job_id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                schedule_json TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                enabled INTEGER NOT NULL DEFAULT 1,
                next_run_at_ms INTEGER,
                lease_owner TEXT,
                lease_until_ms INTEGER,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_scheduled_jobs_next_run
                ON scheduled_jobs(enabled, next_run_at_ms);

            CREATE TABLE IF NOT EXISTS job_runs (
                run_id TEXT PRIMARY KEY,
                job_id TEXT NOT NULL,
                status TEXT NOT NULL,
                started_at_ms INTEGER NOT NULL,
                finished_at_ms INTEGER,
                error TEXT,
                output_json TEXT,
                FOREIGN KEY(job_id) REFERENCES scheduled_jobs(job_id) ON DELETE CASCADE
            );
            CREATE INDEX IF NOT EXISTS idx_job_runs_status
                ON job_runs(status);
            CREATE INDEX IF NOT EXISTS idx_job_runs_job_id
                ON job_runs(job_id);
        ",
    },
    SchemaMigration {
        version: 3,
        sql: "
            ALTER TABLE scheduled_jobs
                ADD COLUMN misfire_policy_json TEXT NOT NULL DEFAULT '{\"kind\":\"run_once_on_wake\"}';

            ALTER TABLE job_runs
                ADD COLUMN dry_run INTEGER NOT NULL DEFAULT 0;

            ALTER TABLE job_runs
                ADD COLUMN trigger_source TEXT NOT NULL DEFAULT 'schedule';

            CREATE TABLE IF NOT EXISTS workflows (
                workflow_id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                owner_bot_id TEXT,
                owner_user_id TEXT,
                execution_mode TEXT NOT NULL DEFAULT 'zero_token_workflow',
                workflow_json TEXT NOT NULL,
                schedule_json TEXT,
                misfire_policy_json TEXT NOT NULL DEFAULT '{\"kind\":\"run_once_on_wake\"}',
                enabled INTEGER NOT NULL DEFAULT 1,
                version INTEGER NOT NULL DEFAULT 1,
                created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL,
                last_run_id TEXT,
                last_run_status TEXT,
                last_run_at_ms INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_workflows_owner_bot
                ON workflows(owner_bot_id, enabled);
            CREATE INDEX IF NOT EXISTS idx_workflows_owner_user
                ON workflows(owner_user_id, enabled);

            CREATE TABLE IF NOT EXISTS workflow_runs (
                run_id TEXT PRIMARY KEY,
                workflow_id TEXT NOT NULL,
                status TEXT NOT NULL,
                trigger_source TEXT NOT NULL DEFAULT 'manual',
                dry_run INTEGER NOT NULL DEFAULT 0,
                started_at_ms INTEGER NOT NULL,
                finished_at_ms INTEGER,
                updated_at_ms INTEGER NOT NULL,
                resume_after_ms INTEGER,
                llm_tokens_used INTEGER NOT NULL DEFAULT 0,
                state_json TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_workflow_runs_wf
                ON workflow_runs(workflow_id, started_at_ms DESC);
            CREATE INDEX IF NOT EXISTS idx_workflow_runs_status
                ON workflow_runs(status, resume_after_ms);
        ",
    },
];

const MIGRATION_V5_SUBMISSION_DRAFTS_SQL: &str = "
    CREATE TABLE IF NOT EXISTS fabushi_app_submission_drafts (
        draft_id TEXT PRIMARY KEY,
        app_id TEXT NOT NULL,
        slug TEXT NOT NULL,
        distribution_kind TEXT NOT NULL,
        source_track TEXT NOT NULL,
        status TEXT NOT NULL,
        content_sha256 TEXT,
        payload_json TEXT NOT NULL,
        created_at_ms INTEGER NOT NULL,
        updated_at_ms INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_fabushi_submission_drafts_app
        ON fabushi_app_submission_drafts(app_id, updated_at_ms DESC);
    CREATE INDEX IF NOT EXISTS idx_fabushi_submission_drafts_status
        ON fabushi_app_submission_drafts(status, updated_at_ms DESC);
";

pub(crate) fn configure_connection(conn: &Connection) -> Result<(), StorageError> {
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "busy_timeout", 5_000i64)?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    conn.pragma_update(None, "cache_size", -32_768i64)?;
    conn.pragma_update(None, "mmap_size", 268_435_456i64)?;
    Ok(())
}

pub(crate) fn run_migrations(conn: &mut Connection) -> Result<(), StorageError> {
    let current: u32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if current > CURRENT_SCHEMA_VERSION {
        return Err(StorageError::UnsupportedFutureVersion {
            found: current,
            supported: CURRENT_SCHEMA_VERSION,
        });
    }

    for migration in MIGRATIONS {
        if migration.version > current {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute_batch(migration.sql)?;
            tx.pragma_update(None, "user_version", migration.version)?;
            tx.commit()?;
        }
    }
    if current < 4 {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        crate::feed::schema::migrate_v4(&tx)?;
        tx.pragma_update(None, "user_version", 4u32)?;
        tx.commit()?;
    }
    if current < 5 {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(MIGRATION_V5_SUBMISSION_DRAFTS_SQL)?;
        tx.pragma_update(None, "user_version", 5u32)?;
        tx.commit()?;
    }
    if current < 6 {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        crate::feed::schema::migrate_v6(&tx)?;
        tx.pragma_update(None, "user_version", 6u32)?;
        tx.commit()?;
    }
    if current < 7 {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        crate::feed::schema::migrate_v7(&tx)?;
        tx.pragma_update(None, "user_version", 7u32)?;
        tx.commit()?;
    }
    if current < 8 {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        crate::feed::moments_schema::migrate_v8(&tx)?;
        tx.pragma_update(None, "user_version", 8u32)?;
        tx.commit()?;
    }
    if current < 9 {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        crate::activity::migrate_v9(&tx)?;
        tx.pragma_update(None, "user_version", 9u32)?;
        tx.commit()?;
    }
    if current < 10 {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        crate::feed::reco_store::migrate_v10(&tx)?;
        tx.pragma_update(None, "user_version", 10u32)?;
        tx.commit()?;
    }
    if current < 11 {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        crate::activity::migrate_v11(&tx)?;
        tx.pragma_update(None, "user_version", 11u32)?;
        tx.commit()?;
    }
    if current < 12 {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        crate::proactive::schema::migrate_v12(&tx)?;
        tx.pragma_update(None, "user_version", 12u32)?;
        tx.commit()?;
    }
    crate::proactive::schema::recover_stale_evaluating_on_conn(
        conn,
        chrono::Utc::now().timestamp_millis(),
    )?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn seed_v5_schema_for_test(conn: &mut Connection) -> Result<(), StorageError> {
    configure_connection(conn)?;
    for migration in MIGRATIONS {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(migration.sql)?;
        tx.pragma_update(None, "user_version", migration.version)?;
        tx.commit()?;
    }
    {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        crate::feed::schema::migrate_v4(&tx)?;
        tx.pragma_update(None, "user_version", 4u32)?;
        tx.commit()?;
    }
    {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(MIGRATION_V5_SUBMISSION_DRAFTS_SQL)?;
        tx.pragma_update(None, "user_version", 5u32)?;
        tx.commit()?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn init_v6_schema_for_test(conn: &mut Connection) -> Result<(), StorageError> {
    seed_v5_schema_for_test(conn)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    crate::feed::schema::migrate_v6(&tx)?;
    tx.pragma_update(None, "user_version", 6u32)?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn init_v7_schema_for_test(conn: &mut Connection) -> Result<(), StorageError> {
    init_v6_schema_for_test(conn)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    crate::feed::schema::migrate_v7(&tx)?;
    tx.pragma_update(None, "user_version", 7u32)?;
    tx.commit()?;
    Ok(())
}

/// Maximum idle read-only WAL connections retained per [`WalReaderPool`].
pub(crate) const MAX_WAL_READERS: usize = 4;

/// Bounded pool of read-only SQLite WAL connections enabling concurrent reads alongside
/// the single serialized writer connection.
pub(crate) struct WalReaderPool {
    path: PathBuf,
    in_memory: bool,
    idle: Mutex<Vec<Connection>>,
}

impl WalReaderPool {
    pub(crate) fn new(path: PathBuf) -> Self {
        let in_memory = path.as_os_str() == ":memory:"
            || path
                .to_str()
                .is_some_and(|s| s.starts_with("file::memory:"));
        Self {
            path,
            in_memory,
            idle: Mutex::new(Vec::with_capacity(MAX_WAL_READERS)),
        }
    }

    pub(crate) fn is_in_memory(&self) -> bool {
        self.in_memory
    }

    /// Borrows a read-only WAL connection from the pool (or opens a fresh one if empty)
    /// and returns it when the closure completes.
    pub(crate) fn with_reader<T, E, F>(&self, f: F) -> Result<T, E>
    where
        E: From<rusqlite::Error>,
        F: FnOnce(&Connection) -> Result<T, E>,
    {
        let conn = match self.idle.lock().pop() {
            Some(c) => c,
            None => open_readonly_wal_conn(&self.path)?,
        };
        let res = f(&conn);
        let mut idle = self.idle.lock();
        if idle.len() < MAX_WAL_READERS {
            idle.push(conn);
        }
        res
    }
}

fn open_readonly_wal_conn(path: &Path) -> Result<Connection, rusqlite::Error> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)?;
    conn.pragma_update(None, "query_only", "ON")?;
    conn.pragma_update(None, "busy_timeout", 5_000i64)?;
    conn.pragma_update(None, "cache_size", -8_000i64)?;
    Ok(conn)
}

const KV_UPSERT_CHUNK_ROWS: usize = 64;

const KV_SINGLE_UPSERT_SQL: &str = "INSERT INTO kv_state (key, value_json, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET
               value_json = excluded.value_json,
               updated_at = excluded.updated_at";

fn build_kv_batch_upsert_sql(rows: usize) -> String {
    let mut sql = String::with_capacity(128 + rows * 18);
    sql.push_str("INSERT INTO kv_state (key, value_json, updated_at) VALUES ");
    for i in 0..rows {
        if i > 0 {
            sql.push(',');
        }
        let key_param = 2 * i + 2;
        let val_param = key_param + 1;
        let _ = std::fmt::Write::write_fmt(&mut sql, format_args!("(?{key_param},?{val_param},?1)"));
    }
    sql.push_str(
        " ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
    );
    sql
}

fn kv_batch_upsert_chunk_sql() -> &'static str {
    static SQL: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SQL.get_or_init(|| build_kv_batch_upsert_sql(KV_UPSERT_CHUNK_ROWS))
        .as_str()
}

pub(crate) fn kv_set_batch_on_conn(
    conn: &mut Connection,
    entries: &[(&str, &str)],
    now: &str,
) -> Result<(), StorageError> {
    if entries.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    {
        let mut chunks = entries.chunks_exact(KV_UPSERT_CHUNK_ROWS);
        if chunks.len() > 0 {
            let mut chunk_stmt = tx.prepare_cached(kv_batch_upsert_chunk_sql())?;
            chunk_stmt.raw_bind_parameter(1, now)?;
            for chunk in &mut chunks {
                for (i, &(key, value_json)) in chunk.iter().enumerate() {
                    let base = 2 * i + 2;
                    chunk_stmt.raw_bind_parameter(base, key)?;
                    chunk_stmt.raw_bind_parameter(base + 1, value_json)?;
                }
                chunk_stmt.raw_execute()?;
            }
        }
        let remainder = chunks.remainder();
        if !remainder.is_empty() {
            let mut single_stmt = tx.prepare_cached(KV_SINGLE_UPSERT_SQL)?;
            single_stmt.raw_bind_parameter(3, now)?;
            for &(key, value_json) in remainder {
                single_stmt.raw_bind_parameter(1, key)?;
                single_stmt.raw_bind_parameter(2, value_json)?;
                single_stmt.raw_execute()?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

pub(crate) fn kv_delete_batch_on_conn(
    conn: &mut Connection,
    keys: &[&str],
) -> Result<usize, StorageError> {
    if keys.is_empty() {
        return Ok(0);
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut deleted = 0usize;
    {
        let mut stmt = tx.prepare_cached("DELETE FROM kv_state WHERE key = ?1")?;
        for &key in keys {
            deleted += stmt.execute(rusqlite::params![key])?;
        }
    }
    tx.commit()?;
    Ok(deleted)
}

pub(crate) fn kv_list_keys_prefix_on_conn(
    conn: &Connection,
    prefix: &str,
) -> Result<Vec<String>, StorageError> {
    let upper = prefix_range_upper_bound(prefix);
    let mut out = Vec::new();
    if let Some(ref upper_bound) = upper {
        let mut stmt = conn.prepare_cached(
            "SELECT key FROM kv_state WHERE key >= ?1 AND key < ?2 ORDER BY key ASC",
        )?;
        let rows = stmt.query_map(rusqlite::params![prefix, upper_bound], |row| {
            row.get::<_, String>(0)
        })?;
        for row in rows {
            out.push(row?);
        }
    } else {
        let mut stmt =
            conn.prepare_cached("SELECT key FROM kv_state WHERE key >= ?1 ORDER BY key ASC")?;
        let rows = stmt.query_map(rusqlite::params![prefix], |row| row.get::<_, String>(0))?;
        for row in rows {
            out.push(row?);
        }
    }
    Ok(out)
}

/// Computes the exact exclusive UTF-8 lexicographic upper bound for `WHERE key >= ?1 AND key < ?2`.
///
/// Because UTF-8 byte order (SQLite `BINARY` collation) is strictly order-preserving with Unicode
/// scalar values, incrementing the last scalar value `< char::MAX` yields the tightest valid UTF-8
/// string strictly greater than every string having `prefix` as a prefix.
pub(crate) fn prefix_range_upper_bound(prefix: &str) -> Option<String> {
    if prefix.is_empty() {
        return None;
    }
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        if let Some(next) = next_unicode_scalar(last) {
            chars.push(next);
            return Some(chars.into_iter().collect());
        }
    }
    None
}

fn next_unicode_scalar(c: char) -> Option<char> {
    let code = c as u32;
    let next = if code == 0xD7FF {
        0xE000
    } else {
        code.checked_add(1)?
    };
    char::from_u32(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_upper_bound_is_exact_for_ascii_wildcards_and_cjk() {
        assert_eq!(prefix_range_upper_bound(""), None);
        assert_eq!(
            prefix_range_upper_bound("memory:fact:").as_deref(),
            Some("memory:fact;")
        );
        // Underscore and percent are treated as literal bytes, not SQL LIKE wildcards.
        let ub = prefix_range_upper_bound("sess_1%").expect("upper");
        assert!("sess_1%abc".as_bytes() >= "sess_1%".as_bytes());
        assert!("sess_1%abc".as_bytes() < ub.as_bytes());
        assert!("sessX1Y".as_bytes() < "sess_1%".as_bytes());
        // CJK prefix produces valid UTF-8 upper bound.
        let cjk_ub = prefix_range_upper_bound("记忆").expect("cjk upper");
        assert!("记忆测试".as_bytes() >= "记忆".as_bytes());
        assert!("记忆测试".as_bytes() < cjk_ub.as_bytes());
    }

    #[test]
    fn kv_set_batch_multi_row_upsert_preserves_last_write_wins_and_tail() {
        let mut conn = Connection::open_in_memory().expect("in-memory sqlite");
        run_migrations(&mut conn).expect("migrations");

        // Pre-seed an existing key to verify ON CONFLICT DO UPDATE updates both value & timestamp.
        kv_set_batch_on_conn(&mut conn, &[("preexisting", "\"v0\"")], "2026-01-01T00:00:00Z")
            .expect("seed");

        // Build 145 entries (2 full 64-row chunks + 17-row tail) with duplicate keys:
        // - adjacent & non-adjacent duplicates inside chunk 0
        // - duplicate spanning chunk 0 -> chunk 1
        // - duplicate spanning chunk 0 -> remainder tail
        let mut owned: Vec<(String, String)> = (0..145)
            .map(|i| (format!("k:{i:04}"), format!("\"init_{i}\"")))
            .collect();
        owned[0] = ("dup_same_chunk".to_string(), "\"first\"".to_string());
        owned[1] = ("dup_same_chunk".to_string(), "\"second\"".to_string());
        owned[42] = ("dup_same_chunk".to_string(), "\"third_wins\"".to_string());
        owned[10] = ("dup_cross_chunk".to_string(), "\"chunk0\"".to_string());
        owned[90] = ("dup_cross_chunk".to_string(), "\"chunk1_wins\"".to_string());
        owned[20] = ("dup_to_tail".to_string(), "\"chunk0_val\"".to_string());
        owned[140] = ("dup_to_tail".to_string(), "\"tail_wins\"".to_string());
        owned[63] = ("preexisting".to_string(), "\"v1_updated\"".to_string());

        let refs: Vec<(&str, &str)> = owned.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        kv_set_batch_on_conn(&mut conn, &refs, "2026-06-01T12:00:00Z").expect("batch upsert");

        let read = |c: &Connection, k: &str| -> (String, String) {
            c.query_row(
                "SELECT value_json, updated_at FROM kv_state WHERE key = ?1",
                rusqlite::params![k],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .expect("row must exist")
        };

        assert_eq!(
            read(&conn, "dup_same_chunk"),
            ("\"third_wins\"".to_string(), "2026-06-01T12:00:00Z".to_string())
        );
        assert_eq!(
            read(&conn, "dup_cross_chunk"),
            ("\"chunk1_wins\"".to_string(), "2026-06-01T12:00:00Z".to_string())
        );
        assert_eq!(
            read(&conn, "dup_to_tail"),
            ("\"tail_wins\"".to_string(), "2026-06-01T12:00:00Z".to_string())
        );
        assert_eq!(
            read(&conn, "preexisting"),
            ("\"v1_updated\"".to_string(), "2026-06-01T12:00:00Z".to_string())
        );
        assert_eq!(
            read(&conn, "k:0144"),
            ("\"init_144\"".to_string(), "2026-06-01T12:00:00Z".to_string())
        );

        // Subsequent call with a fresh timestamp must re-bind `now` cleanly on cached statements.
        kv_set_batch_on_conn(&mut conn, &refs[..KV_UPSERT_CHUNK_ROWS], "2026-06-02T00:00:00Z")
            .expect("second batch upsert");
        assert_eq!(
            read(&conn, "preexisting"),
            ("\"v1_updated\"".to_string(), "2026-06-02T00:00:00Z".to_string())
        );
    }

    #[test]
    fn v4_feed_database_upgrades_cleanly_to_v5_submission_drafts() {
        let mut conn = Connection::open_in_memory().expect("in-memory sqlite");
        for migration in MIGRATIONS {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .expect("tx");
            tx.execute_batch(migration.sql).expect("migrate");
            tx.pragma_update(None, "user_version", migration.version)
                .expect("user_version");
            tx.commit().expect("commit");
        }
        {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .expect("tx v4");
            crate::feed::schema::migrate_v4(&tx).expect("migrate_v4");
            tx.pragma_update(None, "user_version", 4u32)
                .expect("set v4");
            tx.commit().expect("commit v4");
        }

        let has_drafts_before: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'fabushi_app_submission_drafts'",
                [],
                |row| row.get(0),
            )
            .expect("query before");
        assert_eq!(has_drafts_before, 0);

        run_migrations(&mut conn).expect("upgrade v4 -> latest");
        let version: u32 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("version");
        assert_eq!(version, CURRENT_SCHEMA_VERSION);

        let has_drafts_after: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'fabushi_app_submission_drafts'",
                [],
                |row| row.get(0),
            )
            .expect("query after");
        assert_eq!(has_drafts_after, 1);

        let has_v6_cols: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('feed_posts')
                 WHERE name IN ('author_bot_id', 'author_agent_id', 'author_handle', 'author_avatar_shape', 'author_avatar_color', 'author_avatar_url', 'is_bookmarked', 'is_reposted', 'like_count', 'reply_count', 'repost_count')",
                [],
                |row| row.get(0),
            )
            .expect("query feed_posts v6 cols");
        assert_eq!(has_v6_cols, 11);

        let has_v7_cols: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('feed_posts')
                 WHERE name IN ('signal_kind', 'severity', 'icon_kind', 'attachment_cards_json', 'source_origin', 'dedup_key', 'dismissed', 'target_chat_hint')",
                [],
                |row| row.get(0),
            )
            .expect("query feed_posts v7 cols");
        assert_eq!(has_v7_cols, 8);

        let has_v8_cols: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('feed_posts')
                 WHERE name IN ('author_id', 'author_kind', 'media_json', 'tags_json', 'moment_origin')",
                [],
                |row| row.get(0),
            )
            .expect("query feed_posts v8 cols");
        assert_eq!(has_v8_cols, 5);

        let has_moments_likes: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'feed_post_likes'",
                [],
                |row| row.get(0),
            )
            .expect("query likes table");
        assert_eq!(has_moments_likes, 1);
    }

    #[test]
    fn v6_and_v7_feed_databases_upgrade_cleanly_to_v8_and_fresh_v8_init_works() {
        let mut conn_v6 = Connection::open_in_memory().expect("in-memory v6 sqlite");
        init_v6_schema_for_test(&mut conn_v6).expect("init v6");
        let v6_ver: u32 = conn_v6
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("v6 version");
        assert_eq!(v6_ver, 6);
        run_migrations(&mut conn_v6).expect("upgrade v6 -> latest");
        let v6_after: u32 = conn_v6
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("latest version from v6");
        assert_eq!(v6_after, CURRENT_SCHEMA_VERSION);
        let v6_cols: i64 = conn_v6
            .query_row("SELECT COUNT(*) FROM pragma_table_info('feed_posts')", [], |r| r.get(0))
            .expect("v6->latest col count");
        assert_eq!(v6_cols, 44);

        let mut conn_v7 = Connection::open_in_memory().expect("in-memory v7 sqlite");
        init_v7_schema_for_test(&mut conn_v7).expect("init v7");
        let v7_ver: u32 = conn_v7
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("v7 version");
        assert_eq!(v7_ver, 7);
        let v7_cols_before: i64 = conn_v7
            .query_row("SELECT COUNT(*) FROM pragma_table_info('feed_posts')", [], |r| r.get(0))
            .expect("v7 col count");
        assert_eq!(v7_cols_before, 39);

        run_migrations(&mut conn_v7).expect("upgrade v7 -> latest");
        let after_ver: u32 = conn_v7
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("latest version");
        assert_eq!(after_ver, CURRENT_SCHEMA_VERSION);

        for col in [
            "author_bot_id",
            "author_agent_id",
            "author_handle",
            "is_bookmarked",
            "is_reposted",
            "like_count",
            "reply_count",
            "repost_count",
            "signal_kind",
            "severity",
            "icon_kind",
            "attachment_cards_json",
            "source_origin",
            "dedup_key",
            "dismissed",
            "target_chat_hint",
            "author_id",
            "author_kind",
            "media_json",
            "tags_json",
            "moment_origin",
        ] {
            let present: i64 = conn_v7
                .query_row(
                    "SELECT COUNT(*) FROM pragma_table_info('feed_posts') WHERE name = ?1",
                    rusqlite::params![col],
                    |row| row.get(0),
                )
                .expect("query feed_posts col");
            assert_eq!(present, 1, "expected feed_posts.{col} after v7 -> v10");
        }
        for table in [
            "feed_post_likes",
            "feed_post_comments",
            "feed_profiles",
            "bot_activity_events",
            "user_interest_profile",
            "user_interest_topics",
            "user_interest_authors",
            "user_content_signals",
            "autonomous_publish_audit",
        ] {
            let present: i64 = conn_v7
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    rusqlite::params![table],
                    |row| row.get(0),
                )
                .expect("query v10 table");
            assert_eq!(present, 1, "expected table {table} after v7 -> v10");
        }

        // Fresh in-memory database initializes directly to CURRENT_SCHEMA_VERSION with all 44 columns, Moments, activity & reco tables.
        let mut fresh = Connection::open_in_memory().expect("fresh sqlite");
        run_migrations(&mut fresh).expect("fresh schema init");
        let fresh_ver: u32 = fresh
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("fresh version");
        assert_eq!(fresh_ver, CURRENT_SCHEMA_VERSION);
        let col_count: i64 = fresh
            .query_row("SELECT COUNT(*) FROM pragma_table_info('feed_posts')", [], |r| r.get(0))
            .expect("col count");
        assert_eq!(col_count, 44);
    }
}
