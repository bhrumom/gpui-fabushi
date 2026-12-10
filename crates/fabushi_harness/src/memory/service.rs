//! 3-Tier Fabushi Memory Service (`FabushiMemoryService`).
//!
//! Integrates:
//! - L1 frozen working memory (`MEMORY.md` + `USER.md`) with atomic rename writes & caps.
//! - L2 FTS5 + CJK bigram memory search (`fabushi_search_cache.db`) & 14-day Re-Add Guard
//!   persisted inside [`FabushiStateDb`].
//! - L3 cross-session transcript FTS5 search (`transcript_fts`).

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{Duration as ChronoDuration, Utc};
use parking_lot::Mutex;
use rusqlite::{Connection, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

use super::fts::{
    build_fts5_query, delete_facts_from_fts_batch, index_fact_into_fts, index_fact_into_fts_tx,
    open_search_cache_conn, upsert_transcript_turn_fts,
};
use crate::atomic_io::write_file_atomic;
use crate::storage::{FabushiStateDb, StorageError};

pub const DEFAULT_L1_MEMORY_MAX_LINES: usize = 200;
pub const DEFAULT_L1_MEMORY_MAX_BYTES: usize = 12 * 1024;
pub const DEFAULT_L1_USER_MAX_LINES: usize = 120;
pub const DEFAULT_L1_USER_MAX_BYTES: usize = 8 * 1024;
pub const READD_GUARD_DAYS: i64 = 14;

const KV_FACT_PREFIX: &str = "memory:fact:";
const KV_HASH_INDEX_PREFIX: &str = "memory:hash:";
const KV_TOMBSTONE_PREFIX: &str = "memory:readd_guard:";
const MEMORY_FILENAME: &str = "MEMORY.md";
const USER_FILENAME: &str = "USER.md";

/// Errors produced by [`FabushiMemoryService`].
#[derive(Debug, Error)]
pub enum MemoryError {
    #[error("L1 `{file}` exceeds limit ({reason})")]
    L1LimitExceeded { file: &'static str, reason: String },
    #[error("memory content cannot be empty")]
    EmptyContent,
    #[error("state database error: {0}")]
    Storage(#[from] StorageError),
    #[error("search cache SQLite error: {0}")]
    SearchCacheSqlite(#[from] rusqlite::Error),
    #[error("failed to enforce 0600 permissions on search cache: {0}")]
    PermissionHardening(String),
    #[error("JSON serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("filesystem I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Hard caps governing L1 `MEMORY.md` and `USER.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct L1MemoryLimits {
    pub memory_max_lines: usize,
    pub memory_max_bytes: usize,
    pub user_max_lines: usize,
    pub user_max_bytes: usize,
}

impl Default for L1MemoryLimits {
    fn default() -> Self {
        Self {
            memory_max_lines: DEFAULT_L1_MEMORY_MAX_LINES,
            memory_max_bytes: DEFAULT_L1_MEMORY_MAX_BYTES,
            user_max_lines: DEFAULT_L1_USER_MAX_LINES,
            user_max_bytes: DEFAULT_L1_USER_MAX_BYTES,
        }
    }
}

/// Immutable per-session snapshot of L1 `MEMORY.md` and `USER.md` protecting prompt cache prefixes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrozenWorkingMemory {
    pub memory_md: String,
    pub user_md: String,
    pub combined_sha256: String,
    pub captured_at: String,
}

/// Durable L2 memory fact persisted in [`FabushiStateDb`] (source of truth for search cache rebuilds).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StoredMemoryFact {
    fact_id: String,
    scope: String,
    content: String,
    normalized_sha256: String,
    tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ReaddTombstone {
    fact_preview: String,
    forgotten_at_ms: i64,
    expires_at_ms: i64,
}

/// Outcome of attempting to add a new L2 memory fact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryAddOutcome {
    Added {
        fact_id: String,
    },
    BlockedByReaddGuard {
        fact_preview: String,
        forgotten_at_ms: i64,
        expires_at_ms: i64,
    },
}

/// Ranked L2 memory search hit from `fabushi_search_cache.db`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemorySearchHit {
    pub fact_id: String,
    pub scope: String,
    pub content: String,
    pub tags: Vec<String>,
    pub score: f64,
}

/// Ranked L3 cross-session transcript search hit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptSearchHit {
    pub session_id: String,
    pub turn_index: i64,
    pub role: String,
    pub content: String,
    pub timestamp_ms: i64,
    pub score: f64,
}

/// Unified 3-Tier memory service backed by L1 markdown files, [`FabushiStateDb`], and
/// rebuildable `fabushi_search_cache.db` (FTS5 + CJK bigram).
pub struct FabushiMemoryService {
    l1_dir: PathBuf,
    limits: L1MemoryLimits,
    state_db: Arc<FabushiStateDb>,
    search_cache_path: PathBuf,
    search_conn: Mutex<Connection>,
    l1_lock: Mutex<()>,
}

impl FabushiMemoryService {
    /// Opens the 3-tier memory service using `l1_dir` (for `MEMORY.md`/`USER.md`),
    /// shared `state_db`, and a separate rebuildable `search_cache_path` (`fabushi_search_cache.db`).
    pub fn open(
        l1_dir: impl Into<PathBuf>,
        state_db: Arc<FabushiStateDb>,
        search_cache_path: impl Into<PathBuf>,
        limits: L1MemoryLimits,
    ) -> Result<Self, MemoryError> {
        let l1_dir = l1_dir.into();
        let search_cache_path = search_cache_path.into();
        fs::create_dir_all(&l1_dir)?;
        if let Some(parent) = search_cache_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)?;
        }

        let conn = open_search_cache_conn(&search_cache_path)?;
        Ok(Self {
            l1_dir,
            limits,
            state_db,
            search_cache_path,
            search_conn: Mutex::new(conn),
            l1_lock: Mutex::new(()),
        })
    }

    pub fn l1_memory_path(&self) -> PathBuf {
        self.l1_dir.join(MEMORY_FILENAME)
    }

    pub fn l1_user_path(&self) -> PathBuf {
        self.l1_dir.join(USER_FILENAME)
    }

    pub(crate) fn state_db(&self) -> &Arc<FabushiStateDb> {
        &self.state_db
    }

    /// Atomically updates L1 `MEMORY.md` after enforcing line & byte caps.
    pub fn write_l1_memory(&self, content: &str) -> Result<(), MemoryError> {
        validate_l1_budget(
            MEMORY_FILENAME,
            content,
            self.limits.memory_max_lines,
            self.limits.memory_max_bytes,
        )?;
        let _guard = self.l1_lock.lock();
        write_file_atomic(&self.l1_memory_path(), content.as_bytes(), true)?;
        Ok(())
    }

    /// Atomically updates L1 `USER.md` after enforcing line & byte caps.
    pub fn write_l1_user(&self, content: &str) -> Result<(), MemoryError> {
        validate_l1_budget(
            USER_FILENAME,
            content,
            self.limits.user_max_lines,
            self.limits.user_max_bytes,
        )?;
        let _guard = self.l1_lock.lock();
        write_file_atomic(&self.l1_user_path(), content.as_bytes(), true)?;
        Ok(())
    }

    /// Captures a frozen L1 snapshot (`MEMORY.md` + `USER.md` + combined SHA-256) at session start.
    pub fn capture_frozen_snapshot(&self) -> Result<FrozenWorkingMemory, MemoryError> {
        let _guard = self.l1_lock.lock();
        let memory_md = fs::read_to_string(self.l1_memory_path()).unwrap_or_default();
        let user_md = fs::read_to_string(self.l1_user_path()).unwrap_or_default();
        let mut hasher = Sha256::new();
        hasher.update(memory_md.as_bytes());
        hasher.update(b"\n---USER---\n");
        hasher.update(user_md.as_bytes());
        Ok(FrozenWorkingMemory {
            memory_md,
            user_md,
            combined_sha256: hex::encode(hasher.finalize()),
            captured_at: Utc::now().to_rfc3339(),
        })
    }

    /// Adds a durable L2 memory fact, enforcing the 14-day Re-Add Guard unless `user_override` is true.
    pub fn add_memory_fact(
        &self,
        scope: &str,
        content: &str,
        tags: Vec<String>,
        user_override: bool,
    ) -> Result<MemoryAddOutcome, MemoryError> {
        self.add_memory_fact_at(
            scope,
            content,
            tags,
            user_override,
            Utc::now().timestamp_millis(),
        )
    }

    /// Timestamp-explicit variant of [`Self::add_memory_fact`] for deterministic expiration checks.
    pub fn add_memory_fact_at(
        &self,
        scope: &str,
        content: &str,
        tags: Vec<String>,
        user_override: bool,
        now_ms: i64,
    ) -> Result<MemoryAddOutcome, MemoryError> {
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return Err(MemoryError::EmptyContent);
        }
        let norm_hash = normalized_fact_hash(trimmed);
        let tombstone_key = format!("{KV_TOMBSTONE_PREFIX}{norm_hash}");

        if !user_override {
            if let Some(raw_tombstone) = self.state_db.kv_get(&tombstone_key)? {
                if let Ok(tomb) = serde_json::from_str::<ReaddTombstone>(&raw_tombstone) {
                    if now_ms < tomb.expires_at_ms {
                        return Ok(MemoryAddOutcome::BlockedByReaddGuard {
                            fact_preview: tomb.fact_preview,
                            forgotten_at_ms: tomb.forgotten_at_ms,
                            expires_at_ms: tomb.expires_at_ms,
                        });
                    }
                }
            }
        } else {
            let _ = self.state_db.kv_delete(&tombstone_key);
        }

        let fact_id = format!("mem_{}", Uuid::new_v4().simple());
        let record = StoredMemoryFact {
            fact_id: fact_id.clone(),
            scope: scope.trim().to_string(),
            content: trimmed.to_string(),
            normalized_sha256: norm_hash.clone(),
            tags,
        };
        let key = format!("{KV_FACT_PREFIX}{fact_id}");
        let hash_idx_key = format!("{KV_HASH_INDEX_PREFIX}{norm_hash}:{fact_id}");
        let record_json = serde_json::to_string(&record)?;
        let fact_id_json = serde_json::to_string(&fact_id)?;
        self.state_db
            .kv_set_batch(&[(&key, &record_json), (&hash_idx_key, &fact_id_json)])?;

        let mut conn = self.search_conn.lock();
        index_fact_into_fts_tx(
            &mut conn,
            &record.fact_id,
            &record.scope,
            &record.content,
            &record.tags,
            true,
        )?;
        Ok(MemoryAddOutcome::Added { fact_id })
    }

    /// Explicitly forgets matching L2 memory facts and installs a 14-day Re-Add Guard tombstone.
    pub fn forget_memory_fact(&self, fact_text: &str) -> Result<usize, MemoryError> {
        self.forget_memory_fact_at(fact_text, Utc::now().timestamp_millis())
    }

    /// Timestamp-explicit variant of [`Self::forget_memory_fact`].
    pub fn forget_memory_fact_at(
        &self,
        fact_text: &str,
        now_ms: i64,
    ) -> Result<usize, MemoryError> {
        let trimmed = fact_text.trim();
        if trimmed.is_empty() {
            return Err(MemoryError::EmptyContent);
        }
        let norm_hash = normalized_fact_hash(trimmed);
        let expires_at_ms = now_ms + ChronoDuration::days(READD_GUARD_DAYS).num_milliseconds();
        let tombstone = ReaddTombstone {
            fact_preview: trimmed.chars().take(120).collect(),
            forgotten_at_ms: now_ms,
            expires_at_ms,
        };
        let tombstone_key = format!("{KV_TOMBSTONE_PREFIX}{norm_hash}");
        let tombstone_json = serde_json::to_string(&tombstone)?;
        let now_rfc3339 = Utc::now().to_rfc3339();

        // O(log N + K) lookup via secondary B-tree prefix index instead of scanning all KV facts.
        let hash_prefix = format!("{KV_HASH_INDEX_PREFIX}{norm_hash}:");
        let indexed = self.state_db.kv_list_prefix(&hash_prefix)?;

        // Commit tombstone + all secondary-index and fact deletions in a single SQLite transaction.
        let mut matched_fact_ids = Vec::with_capacity(indexed.len());
        self.state_db.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            {
                let mut set_stmt = tx.prepare_cached(
                    "INSERT INTO kv_state (key, value_json, updated_at)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(key) DO UPDATE SET
                       value_json = excluded.value_json,
                       updated_at = excluded.updated_at",
                )?;
                set_stmt.execute(params![&tombstone_key, &tombstone_json, &now_rfc3339])?;
            }
            if !indexed.is_empty() {
                let mut del_stmt = tx.prepare_cached("DELETE FROM kv_state WHERE key = ?1")?;
                for (idx_key, raw_id) in &indexed {
                    let fact_id = serde_json::from_str::<String>(raw_id).unwrap_or_else(|_| {
                        idx_key
                            .strip_prefix(&hash_prefix)
                            .unwrap_or_default()
                            .to_string()
                    });
                    del_stmt.execute(params![idx_key])?;
                    if !fact_id.is_empty() {
                        let fact_key = format!("{KV_FACT_PREFIX}{fact_id}");
                        if del_stmt.execute(params![&fact_key])? > 0 {
                            matched_fact_ids.push(fact_id);
                        }
                    }
                }
            }
            tx.commit()?;
            Ok(())
        })?;

        // Release state_db before acquiring search_conn (strictly non-nested lock ordering).
        let removed = matched_fact_ids.len();
        if !matched_fact_ids.is_empty() {
            let mut conn = self.search_conn.lock();
            delete_facts_from_fts_batch(&mut conn, &matched_fact_ids)?;
        }
        Ok(removed)
    }

    /// Searches L2 memory facts using SQLite FTS5 + CJK bigram tokenization.
    pub fn search_memory(
        &self,
        query: &str,
        scope_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MemorySearchHit>, MemoryError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let fts_query = build_fts5_query(query);
        if fts_query.is_empty() {
            return Ok(Vec::new());
        }

        let conn = self.search_conn.lock();
        let mut out = Vec::new();
        if let Some(scope) = scope_filter.map(str::trim).filter(|s| !s.is_empty()) {
            let mut stmt = conn.prepare_cached(
                "SELECT fact_id, scope, content, tags_json, -bm25(memory_fts) AS rank
                 FROM memory_fts
                 WHERE memory_fts MATCH ?1 AND scope = ?2
                 ORDER BY rank DESC
                 LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![fts_query, scope, limit as i64], |r| {
                let tags_raw: String = r.get(3)?;
                let tags: Vec<String> = serde_json::from_str(&tags_raw).unwrap_or_default();
                Ok(MemorySearchHit {
                    fact_id: r.get(0)?,
                    scope: r.get(1)?,
                    content: r.get(2)?,
                    tags,
                    score: r.get(4)?,
                })
            })?;
            for row in rows {
                out.push(row?);
            }
        } else {
            let mut stmt = conn.prepare_cached(
                "SELECT fact_id, scope, content, tags_json, -bm25(memory_fts) AS rank
                 FROM memory_fts
                 WHERE memory_fts MATCH ?1
                 ORDER BY rank DESC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![fts_query, limit as i64], |r| {
                let tags_raw: String = r.get(3)?;
                let tags: Vec<String> = serde_json::from_str(&tags_raw).unwrap_or_default();
                Ok(MemorySearchHit {
                    fact_id: r.get(0)?,
                    scope: r.get(1)?,
                    content: r.get(2)?,
                    tags,
                    score: r.get(4)?,
                })
            })?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }

    /// Rebuilds the disposable `fabushi_search_cache.db` cleanly in `O(N)` from durable
    /// [`FabushiStateDb`] facts.
    pub fn rebuild_search_cache(&self) -> Result<usize, MemoryError> {
        let facts = self.state_db.kv_list_prefix(KV_FACT_PREFIX)?;
        let existing_hashes: HashSet<String> = self
            .state_db
            .kv_list_keys_prefix(KV_HASH_INDEX_PREFIX)?
            .into_iter()
            .collect();

        let mut parsed_facts = Vec::with_capacity(facts.len());
        let mut missing_hash_entries: Vec<(String, String)> = Vec::new();
        for (_, raw) in facts {
            if let Ok(rec) = serde_json::from_str::<StoredMemoryFact>(&raw) {
                let hash_idx_key = format!(
                    "{KV_HASH_INDEX_PREFIX}{}:{}",
                    rec.normalized_sha256, rec.fact_id
                );
                if !existing_hashes.contains(&hash_idx_key) {
                    missing_hash_entries.push((hash_idx_key, serde_json::to_string(&rec.fact_id)?));
                }
                parsed_facts.push(rec);
            }
        }
        if !missing_hash_entries.is_empty() {
            let refs: Vec<(&str, &str)> = missing_hash_entries
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            self.state_db.kv_set_batch(&refs)?;
        }

        let mut conn_guard = self.search_conn.lock();
        let mut fresh = open_search_cache_conn(&self.search_cache_path)?;
        let tx = fresh.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM memory_fts", [])?;
        tx.execute("DELETE FROM memory_fact_rowids", [])?;
        let mut rebuilt = 0usize;
        for rec in &parsed_facts {
            index_fact_into_fts(&tx, &rec.fact_id, &rec.scope, &rec.content, &rec.tags, true)?;
            rebuilt += 1;
        }
        tx.commit()?;
        *conn_guard = fresh;
        Ok(rebuilt)
    }

    /// Indexes a single conversation turn into L3 cross-session transcript search in `O(log N)`.
    pub fn index_transcript_turn(
        &self,
        session_id: &str,
        turn_index: i64,
        role: &str,
        content: &str,
        timestamp_ms: i64,
    ) -> Result<(), MemoryError> {
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let mut conn = self.search_conn.lock();
        upsert_transcript_turn_fts(
            &mut conn,
            session_id,
            turn_index,
            role,
            trimmed,
            timestamp_ms,
        )
    }

    /// Searches L3 cross-session transcripts using FTS5 + CJK bigrams, optionally excluding a session.
    pub fn search_transcripts(
        &self,
        query: &str,
        exclude_session_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<TranscriptSearchHit>, MemoryError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let fts_query = build_fts5_query(query);
        if fts_query.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.search_conn.lock();
        let mut out = Vec::new();
        if let Some(excluded) = exclude_session_id.map(str::trim).filter(|s| !s.is_empty()) {
            let mut stmt = conn.prepare_cached(
                "SELECT session_id, turn_index, role, content, timestamp_ms, -bm25(transcript_fts) AS rank
                 FROM transcript_fts
                 WHERE transcript_fts MATCH ?1 AND session_id != ?2
                 ORDER BY rank DESC
                 LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![fts_query, excluded, limit as i64], |r| {
                Ok(TranscriptSearchHit {
                    session_id: r.get(0)?,
                    turn_index: r.get(1)?,
                    role: r.get(2)?,
                    content: r.get(3)?,
                    timestamp_ms: r.get(4)?,
                    score: r.get(5)?,
                })
            })?;
            for row in rows {
                out.push(row?);
            }
        } else {
            let mut stmt = conn.prepare_cached(
                "SELECT session_id, turn_index, role, content, timestamp_ms, -bm25(transcript_fts) AS rank
                 FROM transcript_fts
                 WHERE transcript_fts MATCH ?1
                 ORDER BY rank DESC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![fts_query, limit as i64], |r| {
                Ok(TranscriptSearchHit {
                    session_id: r.get(0)?,
                    turn_index: r.get(1)?,
                    role: r.get(2)?,
                    content: r.get(3)?,
                    timestamp_ms: r.get(4)?,
                    score: r.get(5)?,
                })
            })?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }
}

fn validate_l1_budget(
    file: &'static str,
    content: &str,
    max_lines: usize,
    max_bytes: usize,
) -> Result<(), MemoryError> {
    let line_count = content.lines().count();
    if line_count > max_lines {
        return Err(MemoryError::L1LimitExceeded {
            file,
            reason: format!("{line_count} lines exceeds cap of {max_lines}"),
        });
    }
    if content.len() > max_bytes {
        return Err(MemoryError::L1LimitExceeded {
            file,
            reason: format!("{} bytes exceeds cap of {max_bytes}", content.len()),
        });
    }
    Ok(())
}

fn normalized_fact_hash(raw: &str) -> String {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 256];
    let mut len = 0usize;
    let mut first_word = true;

    for word in raw.split_whitespace() {
        if !first_word {
            if len == buf.len() {
                hasher.update(&buf[..len]);
                len = 0;
            }
            buf[len] = b' ';
            len += 1;
        }
        first_word = false;
        for &b in word.as_bytes() {
            if len == buf.len() {
                hasher.update(&buf[..len]);
                len = 0;
            }
            buf[len] = b.to_ascii_lowercase();
            len += 1;
        }
    }
    if len > 0 {
        hasher.update(&buf[..len]);
    }
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l1_caps_and_frozen_snapshot_preserve_session_prefix() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = Arc::new(FabushiStateDb::open(dir.path().join("state.db")).expect("state db"));
        let svc = FabushiMemoryService::open(
            dir.path().join("l1"),
            state,
            dir.path().join("search_cache.db"),
            L1MemoryLimits {
                memory_max_lines: 5,
                memory_max_bytes: 512,
                user_max_lines: 3,
                user_max_bytes: 256,
            },
        )
        .expect("open memory");

        assert!(svc.write_l1_memory("1\n2\n3\n4\n5\n6").is_err());
        svc.write_l1_memory("Project uses Fabushi Harness.")
            .expect("write mem");
        svc.write_l1_user("User prefers Chinese responses.")
            .expect("write user");

        let frozen = svc.capture_frozen_snapshot().expect("snapshot");
        svc.write_l1_memory("Mutated mid-turn content.")
            .expect("mutate");
        // Frozen snapshot remains unchanged for prompt cache stability.
        assert_eq!(frozen.memory_md, "Project uses Fabushi Harness.");
        let next = svc.capture_frozen_snapshot().expect("next snapshot");
        assert_ne!(frozen.combined_sha256, next.combined_sha256);
    }

    #[test]
    fn l2_fts5_cjk_search_readd_guard_and_cache_rebuild_work_end_to_end() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = Arc::new(FabushiStateDb::open(dir.path().join("state.db")).expect("state db"));
        let svc = FabushiMemoryService::open(
            dir.path().join("l1"),
            state,
            dir.path().join("search_cache.db"),
            L1MemoryLimits::default(),
        )
        .expect("open memory");

        let t0 = 1_700_000_000_000i64;
        let added = svc
            .add_memory_fact_at(
                "workspace",
                "生产部署必须先运行数据库迁移检查",
                vec!["deploy".into(), "sqlite".into()],
                false,
                t0,
            )
            .expect("add fact");
        assert!(matches!(added, MemoryAddOutcome::Added { .. }));

        let hits = svc
            .search_memory("数据库迁移", Some("workspace"), 5)
            .expect("cjk search");
        assert_eq!(hits.len(), 1);
        assert!(hits[0].content.contains("数据库迁移"));

        // Corrupt/wipe FTS table and verify rebuild_search_cache restores from FabushiStateDb.
        svc.search_conn
            .lock()
            .execute("DELETE FROM memory_fts", [])
            .expect("wipe fts");
        assert!(
            svc.search_memory("数据库迁移", None, 5)
                .expect("empty")
                .is_empty()
        );
        assert_eq!(svc.rebuild_search_cache().expect("rebuild"), 1);
        assert_eq!(
            svc.search_memory("数据库迁移", None, 5)
                .expect("restored")
                .len(),
            1
        );

        // Forget installs 14-day Re-Add Guard blocking silent re-addition within 14 days.
        assert_eq!(
            svc.forget_memory_fact_at("生产部署必须先运行数据库迁移检查", t0 + 1_000)
                .expect("forget"),
            1
        );
        let blocked = svc
            .add_memory_fact_at(
                "workspace",
                "  生产部署必须先运行数据库迁移检查  ",
                vec![],
                false,
                t0 + ChronoDuration::days(5).num_milliseconds(),
            )
            .expect("blocked check");
        assert!(matches!(
            blocked,
            MemoryAddOutcome::BlockedByReaddGuard { .. }
        ));

        // After 14 days (or with explicit user_override) re-add is permitted.
        let allowed_after = svc
            .add_memory_fact_at(
                "workspace",
                "生产部署必须先运行数据库迁移检查",
                vec![],
                false,
                t0 + ChronoDuration::days(15).num_milliseconds(),
            )
            .expect("allowed after 14d");
        assert!(matches!(allowed_after, MemoryAddOutcome::Added { .. }));
    }

    #[test]
    fn l3_cross_session_transcript_search_finds_prior_sessions_and_excludes_current() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = Arc::new(FabushiStateDb::open(dir.path().join("state.db")).expect("state db"));
        let svc = FabushiMemoryService::open(
            dir.path().join("l1"),
            state,
            dir.path().join("search_cache.db"),
            L1MemoryLimits::default(),
        )
        .expect("open memory");

        svc.index_transcript_turn(
            "sess-old",
            1,
            "user",
            "如何排查 Seatbelt 沙盒写权限拒绝",
            100,
        )
        .expect("index old");
        svc.index_transcript_turn("sess-cur", 1, "user", "Seatbelt 沙盒当前会话讨论", 200)
            .expect("index cur");

        let hits = svc
            .search_transcripts("Seatbelt 沙盒", Some("sess-cur"), 5)
            .expect("search transcripts");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session_id, "sess-old");
    }
}
