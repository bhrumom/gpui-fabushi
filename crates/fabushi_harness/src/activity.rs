//! Persistent per-bot activity journal (`BotActivityStore`) backed by `FabushiStateDb` schema v9.
//!
//! Records structured execution telemetry (tool calls, workflows, routines, memory writes,
//! skill invocations, human checkpoints, and chat turns) strictly partitioned by `bot_id`
//! with bounded per-bot retention (latest 200 events per bot).

use std::sync::Arc;

use chrono::Utc;
use rusqlite::{Row, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::activity_topics::{
    BotActivityTopicRecord, BotActivityTopicThread, MAX_TOPIC_SUMMARY_CHARS, MAX_TOPIC_TITLE_CHARS,
    UpsertBotActivityTopicInput, merge_explicit_and_legacy_topics,
};
use crate::storage::{FabushiStateDb, StorageError};

const MAX_TITLE_CHARS: usize = 200;
const MAX_DETAIL_CHARS: usize = 512;
const MAX_EVENTS_PER_BOT: i64 = 200;
const MAX_TOPICS_PER_BOT: i64 = 80;

const ACTIVITY_SCHEMA_V9_SQL: &str = "
CREATE TABLE IF NOT EXISTS bot_activity_events (
    event_id TEXT PRIMARY KEY,
    bot_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    detail TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'completed',
    source_ref TEXT,
    created_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_bot_activity_bot_time
    ON bot_activity_events(bot_id, created_at_ms DESC);
";

const ACTIVITY_SCHEMA_V11_TOPICS_SQL: &str = "
CREATE TABLE IF NOT EXISTS bot_activity_topics (
    topic_id TEXT PRIMARY KEY,
    bot_id TEXT NOT NULL,
    kind TEXT NOT NULL DEFAULT 'chat',
    title TEXT NOT NULL,
    summary TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'running',
    is_scheduled INTEGER NOT NULL DEFAULT 0,
    source_ref TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_bot_activity_topics_bot_time
    ON bot_activity_topics(bot_id, updated_at_ms DESC);
";

const ACTIVITY_SCHEMA_V11_EVENTS_INDEX_SQL: &str = "
CREATE INDEX IF NOT EXISTS idx_bot_activity_events_topic
    ON bot_activity_events(bot_id, topic_id, created_at_ms ASC);
";

/// Idempotent SQLite schema v9 migration creating `bot_activity_events` and its per-bot time index.
pub(crate) fn migrate_v9(tx: &Transaction<'_>) -> Result<(), StorageError> {
    tx.execute_batch(ACTIVITY_SCHEMA_V9_SQL)?;
    Ok(())
}

/// Idempotent SQLite schema v11 migration adding `bot_activity_topics` and nullable `topic_id`
/// on `bot_activity_events` for two-level summarized topics -> chronological step flows.
pub(crate) fn migrate_v11(tx: &Transaction<'_>) -> Result<(), StorageError> {
    tx.execute_batch(ACTIVITY_SCHEMA_V9_SQL)?;
    tx.execute_batch(ACTIVITY_SCHEMA_V11_TOPICS_SQL)?;

    let mut has_topic_id = false;
    {
        let mut stmt = tx.prepare("PRAGMA table_info(bot_activity_events)")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let col_name: String = row.get(1)?;
            if col_name.eq_ignore_ascii_case("topic_id") {
                has_topic_id = true;
                break;
            }
        }
    }
    if !has_topic_id {
        tx.execute("ALTER TABLE bot_activity_events ADD COLUMN topic_id TEXT", [])?;
    }
    tx.execute_batch(ACTIVITY_SCHEMA_V11_EVENTS_INDEX_SQL)?;
    Ok(())
}

/// High-level category of a recorded per-bot activity event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotActivityKind {
    Tool,
    Workflow,
    Routine,
    Memory,
    Skill,
    Checkpoint,
    Chat,
}

impl BotActivityKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tool => "tool",
            Self::Workflow => "workflow",
            Self::Routine => "routine",
            Self::Memory => "memory",
            Self::Skill => "skill",
            Self::Checkpoint => "checkpoint",
            Self::Chat => "chat",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "tool" => Self::Tool,
            "workflow" => Self::Workflow,
            "routine" => Self::Routine,
            "memory" => Self::Memory,
            "skill" => Self::Skill,
            "checkpoint" => Self::Checkpoint,
            "chat" => Self::Chat,
            _ => Self::Tool,
        }
    }
}

/// Execution status of a recorded per-bot activity event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotActivityStatus {
    Completed,
    Failed,
    Running,
    Paused,
}

impl BotActivityStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Running => "running",
            Self::Paused => "paused",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "running" => Self::Running,
            "paused" => Self::Paused,
            _ => Self::Completed,
        }
    }
}

/// Persisted per-bot activity event row stored in `bot_activity_events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotActivityRecord {
    pub event_id: String,
    pub bot_id: String,
    pub kind: BotActivityKind,
    pub title: String,
    pub detail: String,
    pub status: BotActivityStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_id: Option<String>,
    pub created_at_ms: i64,
}

/// Input payload for [`BotActivityStore::record`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordBotActivityInput {
    pub bot_id: String,
    pub kind: BotActivityKind,
    pub title: String,
    #[serde(default)]
    pub detail: String,
    pub status: BotActivityStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at_ms: Option<i64>,
}

/// Persistent SQLite store for per-bot activity topics & step events with bounded per-bot retention.
#[derive(Clone)]
pub struct BotActivityStore {
    pub(crate) db: Arc<FabushiStateDb>,
}

impl BotActivityStore {
    pub fn new(db: Arc<FabushiStateDb>) -> Self {
        Self { db }
    }

    /// Creates or updates a summarized activity topic for `input.bot_id` and retains only the latest
    /// `MAX_TOPICS_PER_BOT` topics for that bot inside a single `IMMEDIATE` transaction.
    pub fn upsert_topic(
        &self,
        input: UpsertBotActivityTopicInput,
    ) -> Result<BotActivityTopicRecord, StorageError> {
        let bot_id = input.bot_id.trim().to_string();
        if bot_id.is_empty() {
            return Err(StorageError::OperationFailed(
                "bot_id must be non-empty".to_string(),
            ));
        }
        let topic_id = input.topic_id.trim().to_string();
        if topic_id.is_empty() {
            return Err(StorageError::OperationFailed(
                "topic_id must be non-empty".to_string(),
            ));
        }

        let now_ms = Utc::now().timestamp_millis();
        let updated_at_ms = match (input.created_at_ms, input.updated_at_ms) {
            (Some(c), Some(u)) => u.max(c),
            (Some(c), None) => now_ms.max(c),
            (None, Some(u)) => u,
            (None, None) => now_ms,
        };
        let created_at_ms = input.created_at_ms.unwrap_or(updated_at_ms);
        let record = BotActivityTopicRecord {
            topic_id,
            bot_id,
            kind: input.kind,
            title: trim_and_cap(&input.title, MAX_TOPIC_TITLE_CHARS),
            summary: trim_and_cap(&input.summary, MAX_TOPIC_SUMMARY_CHARS),
            status: input.status,
            is_scheduled: input.is_scheduled,
            source_ref: input
                .source_ref
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            created_at_ms,
            updated_at_ms,
        };

        self.db.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            {
                let mut stmt = tx.prepare_cached(
                    "INSERT INTO bot_activity_topics (
                        topic_id, bot_id, kind, title, summary, status, is_scheduled,
                        source_ref, created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                     ON CONFLICT(topic_id) DO UPDATE SET
                        kind = excluded.kind,
                        title = CASE WHEN length(trim(excluded.title)) > 0 THEN excluded.title ELSE bot_activity_topics.title END,
                        summary = CASE WHEN length(trim(excluded.summary)) > 0 THEN excluded.summary ELSE bot_activity_topics.summary END,
                        status = excluded.status,
                        is_scheduled = CASE WHEN excluded.is_scheduled != 0 THEN 1 ELSE bot_activity_topics.is_scheduled END,
                        source_ref = COALESCE(excluded.source_ref, bot_activity_topics.source_ref),
                        updated_at_ms = MAX(bot_activity_topics.updated_at_ms, excluded.updated_at_ms)",
                )?;
                stmt.execute(params![
                    record.topic_id,
                    record.bot_id,
                    record.kind.as_str(),
                    record.title,
                    record.summary,
                    record.status.as_str(),
                    if record.is_scheduled { 1i64 } else { 0i64 },
                    record.source_ref,
                    record.created_at_ms,
                    record.updated_at_ms,
                ])?;
            }
            {
                let mut prune = tx.prepare_cached(
                    "DELETE FROM bot_activity_topics
                     WHERE bot_id = ?1
                       AND rowid NOT IN (
                           SELECT rowid FROM bot_activity_topics
                           WHERE bot_id = ?1
                           ORDER BY updated_at_ms DESC, rowid DESC
                           LIMIT ?2
                       )",
                )?;
                prune.execute(params![record.bot_id, MAX_TOPICS_PER_BOT])?;
            }
            let saved = tx.query_row(
                "SELECT topic_id, bot_id, kind, title, summary, status, is_scheduled, source_ref, created_at_ms, updated_at_ms
                 FROM bot_activity_topics
                 WHERE topic_id = ?1",
                params![record.topic_id],
                row_to_topic_record,
            )?;
            tx.commit()?;
            Ok(saved)
        })
    }

    /// Persists a normalized activity event for `input.bot_id` and retains only the latest
    /// 200 events for that bot inside a single `IMMEDIATE` transaction.
    pub fn record(&self, input: RecordBotActivityInput) -> Result<BotActivityRecord, StorageError> {
        let bot_id = input.bot_id.trim().to_string();
        if bot_id.is_empty() {
            return Err(StorageError::OperationFailed(
                "bot_id must be non-empty".to_string(),
            ));
        }

        let record = BotActivityRecord {
            event_id: format!("act_{}", Uuid::new_v4().simple()),
            bot_id,
            kind: input.kind,
            title: trim_and_cap(&input.title, MAX_TITLE_CHARS),
            detail: trim_and_cap(&input.detail, MAX_DETAIL_CHARS),
            status: input.status,
            source_ref: input
                .source_ref
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            topic_id: input
                .topic_id
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            created_at_ms: input
                .created_at_ms
                .unwrap_or_else(|| Utc::now().timestamp_millis()),
        };

        self.db.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            {
                let mut stmt = tx.prepare_cached(
                    "INSERT INTO bot_activity_events (
                        event_id, bot_id, kind, title, detail, status, source_ref, topic_id, created_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                )?;
                stmt.execute(params![
                    record.event_id,
                    record.bot_id,
                    record.kind.as_str(),
                    record.title,
                    record.detail,
                    record.status.as_str(),
                    record.source_ref,
                    record.topic_id,
                    record.created_at_ms,
                ])?;
            }
            if let Some(ref tid) = record.topic_id {
                let mut touch = tx.prepare_cached(
                    "UPDATE bot_activity_topics
                     SET updated_at_ms = MAX(updated_at_ms, ?1)
                     WHERE topic_id = ?2 AND bot_id = ?3",
                )?;
                touch.execute(params![record.created_at_ms, tid, record.bot_id])?;
            }
            {
                let mut prune = tx.prepare_cached(
                    "DELETE FROM bot_activity_events
                     WHERE bot_id = ?1
                       AND rowid NOT IN (
                           SELECT rowid FROM bot_activity_events
                           WHERE bot_id = ?1
                           ORDER BY created_at_ms DESC, rowid DESC
                           LIMIT ?2
                       )",
                )?;
                prune.execute(params![record.bot_id, MAX_EVENTS_PER_BOT])?;
            }
            tx.commit()?;
            Ok(record)
        })
    }

    /// Lists up to `limit` summarized activity topic threads (explicit v11 topics + auto-clustered
    /// legacy ungrouped events) strictly scoped to `bot_id`, sorted newest-first.
    pub fn list_topics_for_bot(
        &self,
        bot_id: &str,
        limit: usize,
        is_zh: bool,
    ) -> Result<Vec<BotActivityTopicThread>, StorageError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let bot_id = bot_id.trim();
        let topic_limit_i64 = i64::try_from(limit.max(MAX_TOPICS_PER_BOT as usize)).unwrap_or(i64::MAX);
        self.db.with_reader(|conn| {
            let explicit_topics = {
                let mut stmt = conn.prepare_cached(
                    "SELECT topic_id, bot_id, kind, title, summary, status, is_scheduled,
                            source_ref, created_at_ms, updated_at_ms
                     FROM bot_activity_topics
                     WHERE bot_id = ?1
                     ORDER BY updated_at_ms DESC, rowid DESC
                     LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![bot_id, topic_limit_i64], row_to_topic_record)?;
                rows.collect::<Result<Vec<_>, _>>()?
            };
            let all_events = {
                let mut stmt = conn.prepare_cached(
                    "SELECT event_id, bot_id, kind, title, detail, status, source_ref, topic_id, created_at_ms
                     FROM bot_activity_events
                     WHERE bot_id = ?1
                     ORDER BY created_at_ms DESC, rowid DESC
                     LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![bot_id, MAX_EVENTS_PER_BOT], row_to_record)?;
                rows.collect::<Result<Vec<_>, _>>()?
            };
            Ok(merge_explicit_and_legacy_topics(
                bot_id,
                explicit_topics,
                all_events,
                limit,
                is_zh,
            ))
        })
    }

    /// Lists up to `limit` newest raw activity events belonging strictly to `bot_id`.
    pub fn list_for_bot(
        &self,
        bot_id: &str,
        limit: usize,
    ) -> Result<Vec<BotActivityRecord>, StorageError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let bot_id = bot_id.trim();
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT event_id, bot_id, kind, title, detail, status, source_ref, topic_id, created_at_ms
                 FROM bot_activity_events
                 WHERE bot_id = ?1
                 ORDER BY created_at_ms DESC, rowid DESC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![bot_id, limit_i64], row_to_record)?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
    }

    /// Lists up to `limit` newest raw activity events across all bots.
    pub fn list_recent_all(&self, limit: usize) -> Result<Vec<BotActivityRecord>, StorageError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT event_id, bot_id, kind, title, detail, status, source_ref, topic_id, created_at_ms
                 FROM bot_activity_events
                 ORDER BY created_at_ms DESC, rowid DESC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit_i64], row_to_record)?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
    }

    /// Deletes a single topic and all its linked events strictly scoped to `bot_id`.
    pub fn delete_topic(&self, bot_id: &str, topic_id: &str) -> Result<usize, StorageError> {
        let bot_id = bot_id.trim();
        let topic_id = topic_id.trim();
        if bot_id.is_empty() || topic_id.is_empty() {
            return Ok(0);
        }
        self.db.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let del_events = tx.execute(
                "DELETE FROM bot_activity_events WHERE bot_id = ?1 AND topic_id = ?2",
                params![bot_id, topic_id],
            )?;
            let del_topics = tx.execute(
                "DELETE FROM bot_activity_topics WHERE bot_id = ?1 AND topic_id = ?2",
                params![bot_id, topic_id],
            )?;
            tx.commit()?;
            Ok(del_events + del_topics)
        })
    }

    /// Deletes specific legacy event rows strictly scoped to `bot_id`.
    pub fn delete_events_for_bot(
        &self,
        bot_id: &str,
        event_ids: &[String],
    ) -> Result<usize, StorageError> {
        let bot_id = bot_id.trim();
        if bot_id.is_empty() || event_ids.is_empty() {
            return Ok(0);
        }
        self.db.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut total = 0usize;
            {
                let mut stmt = tx.prepare_cached(
                    "DELETE FROM bot_activity_events WHERE bot_id = ?1 AND event_id = ?2",
                )?;
                for eid in event_ids {
                    let trimmed = eid.trim();
                    if !trimmed.is_empty() {
                        total += stmt.execute(params![bot_id, trimmed])?;
                    }
                }
            }
            tx.commit()?;
            Ok(total)
        })
    }

    /// Deletes all recorded activity topics and events for `bot_id` and returns deleted event count.
    pub fn clear_for_bot(&self, bot_id: &str) -> Result<usize, StorageError> {
        let bot_id = bot_id.trim();
        self.db.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let deleted = tx.execute(
                "DELETE FROM bot_activity_events WHERE bot_id = ?1",
                params![bot_id],
            )?;
            let _ = tx.execute(
                "DELETE FROM bot_activity_topics WHERE bot_id = ?1",
                params![bot_id],
            )?;
            tx.commit()?;
            Ok(deleted)
        })
    }
}

pub(crate) fn trim_and_cap(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.len() <= max_chars {
        return trimmed.to_string();
    }
    match trimmed.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => trimmed[..byte_idx].to_string(),
        None => trimmed.to_string(),
    }
}

fn row_to_record(row: &Row<'_>) -> rusqlite::Result<BotActivityRecord> {
    let kind_raw: String = row.get(2)?;
    let status_raw: String = row.get(5)?;
    Ok(BotActivityRecord {
        event_id: row.get(0)?,
        bot_id: row.get(1)?,
        kind: BotActivityKind::parse(&kind_raw),
        title: row.get(3)?,
        detail: row.get(4)?,
        status: BotActivityStatus::parse(&status_raw),
        source_ref: row.get(6)?,
        topic_id: row.get(7)?,
        created_at_ms: row.get(8)?,
    })
}

fn row_to_topic_record(row: &Row<'_>) -> rusqlite::Result<BotActivityTopicRecord> {
    let kind_raw: String = row.get(2)?;
    let status_raw: String = row.get(5)?;
    let is_scheduled_int: i64 = row.get(6)?;
    Ok(BotActivityTopicRecord {
        topic_id: row.get(0)?,
        bot_id: row.get(1)?,
        kind: BotActivityKind::parse(&kind_raw),
        title: row.get(3)?,
        summary: row.get(4)?,
        status: BotActivityStatus::parse(&status_raw),
        is_scheduled: is_scheduled_int != 0,
        source_ref: row.get(7)?,
        created_at_ms: row.get(8)?,
        updated_at_ms: row.get(9)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::CURRENT_SCHEMA_VERSION;
    use rusqlite::Connection;

    fn mk_input(
        bot_id: &str,
        kind: BotActivityKind,
        title: impl Into<String>,
        detail: impl Into<String>,
        status: BotActivityStatus,
        source_ref: Option<&str>,
        created_at_ms: Option<i64>,
    ) -> RecordBotActivityInput {
        RecordBotActivityInput {
            bot_id: bot_id.to_string(),
            kind,
            title: title.into(),
            detail: detail.into(),
            status,
            source_ref: source_ref.map(ToString::to_string),
            topic_id: None,
            created_at_ms,
        }
    }

    #[test]
    fn v9_schema_migration_creates_table_index_and_is_idempotent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("v9_upgrade.db");
        {
            let mut conn = Connection::open(&db_path).expect("open raw");
            crate::storage_pool::init_v7_schema_for_test(&mut conn).expect("init v7");
        }
        let db = Arc::new(FabushiStateDb::open(&db_path).expect("upgrade to v11"));
        assert_eq!(db.schema_version().expect("version"), CURRENT_SCHEMA_VERSION);
        assert_eq!(CURRENT_SCHEMA_VERSION, 12);

        let (has_table, has_index, has_topics): (i64, i64, i64) = db
            .with_reader(|conn| {
                let t: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'bot_activity_events'",
                    [],
                    |r| r.get(0),
                )?;
                let i: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_bot_activity_bot_time'",
                    [],
                    |r| r.get(0),
                )?;
                let tp: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'bot_activity_topics'",
                    [],
                    |r| r.get(0),
                )?;
                Ok((t, i, tp))
            })
            .expect("inspect sqlite_master");
        assert_eq!((has_table, has_index, has_topics), (1, 1, 1));

        db.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            migrate_v9(&tx)?;
            migrate_v11(&tx)?;
            tx.commit()?;
            Ok(())
        })
        .expect("idempotent migrate_v9 & migrate_v11");
    }

    #[test]
    fn records_isolate_per_bot_trim_cap_and_persist_across_reopen() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("activity_persist.db");
        let long_title = format!("  {}  ", "标".repeat(260));
        let long_detail = format!("\n{}\t", "详".repeat(600));

        let saved_alpha_id = {
            let db = Arc::new(FabushiStateDb::open(&db_path).expect("open first"));
            let store = BotActivityStore::new(db);
            assert!(store.record(mk_input("   ", BotActivityKind::Tool, "x", "", BotActivityStatus::Completed, None, Some(1_000))).is_err());

            let alpha = store
                .record(mk_input("  bot_alpha  ", BotActivityKind::Workflow, long_title, long_detail, BotActivityStatus::Completed, Some("  wf_tax_01  "), Some(2_000)))
                .expect("record alpha");
            assert!(alpha.event_id.starts_with("act_"));
            assert_eq!(alpha.bot_id, "bot_alpha");
            assert_eq!(alpha.title.chars().count(), MAX_TITLE_CHARS);
            assert_eq!(alpha.detail.chars().count(), MAX_DETAIL_CHARS);
            assert_eq!(alpha.source_ref.as_deref(), Some("wf_tax_01"));

            let beta = store
                .record(mk_input("bot_beta", BotActivityKind::Checkpoint, "Need login", "QR code required", BotActivityStatus::Paused, Some("   "), Some(3_000)))
                .expect("record beta");
            assert_eq!(beta.source_ref, None);
            assert_eq!(beta.status, BotActivityStatus::Paused);
            alpha.event_id
        };

        let store = BotActivityStore::new(Arc::new(FabushiStateDb::open(&db_path).expect("reopen")));
        let alpha_rows = store.list_for_bot("bot_alpha", 10).expect("list alpha");
        assert_eq!(alpha_rows.len(), 1);
        assert_eq!(alpha_rows[0].event_id, saved_alpha_id);
        assert_eq!(alpha_rows[0].kind, BotActivityKind::Workflow);

        let beta_rows = store.list_for_bot("bot_beta", 10).expect("list beta");
        assert_eq!(beta_rows.len(), 1);
        assert_eq!(beta_rows[0].bot_id, "bot_beta");
        assert_eq!(beta_rows[0].kind, BotActivityKind::Checkpoint);

        let all_rows = store.list_recent_all(10).expect("list all");
        assert_eq!(all_rows.len(), 2);
        assert_eq!((all_rows[0].bot_id.as_str(), all_rows[1].bot_id.as_str()), ("bot_beta", "bot_alpha"));

        assert_eq!(store.clear_for_bot("bot_alpha").expect("clear alpha"), 1);
        assert!(store.list_for_bot("bot_alpha", 10).expect("empty").is_empty());
        assert_eq!(store.list_for_bot("bot_beta", 10).expect("kept").len(), 1);
    }

    #[test]
    fn retains_latest_200_events_per_bot_in_newest_first_order() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Arc::new(FabushiStateDb::open(dir.path().join("retention.db")).expect("open"));
        let store = BotActivityStore::new(db);

        for i in 0..5i64 {
            store
                .record(mk_input("bot_other", BotActivityKind::Memory, format!("other-{i}"), "", BotActivityStatus::Completed, None, Some(1_000 + i)))
                .expect("seed other bot");
        }
        for i in 0..225i64 {
            let ts = if i >= 220 { 50_000 } else { 10_000 + i };
            let status = if i % 10 == 0 { BotActivityStatus::Failed } else { BotActivityStatus::Completed };
            store
                .record(mk_input("bot_busy", BotActivityKind::Tool, format!("evt-{i:03}"), format!("step {i}"), status, None, Some(ts)))
                .expect("record busy");
        }

        let busy = store.list_for_bot("bot_busy", 300).expect("list busy");
        assert_eq!(busy.len(), 200, "retention cap must keep exactly 200 events");
        assert_eq!((busy[0].title.as_str(), busy[1].title.as_str(), busy[4].title.as_str(), busy[5].title.as_str(), busy[199].title.as_str()), ("evt-224", "evt-223", "evt-220", "evt-219", "evt-025"));

        let other = store.list_for_bot("bot_other", 20).expect("list other");
        assert_eq!(other.len(), 5);
        assert_eq!(other[0].title, "other-4");

        for kind in [BotActivityKind::Tool, BotActivityKind::Workflow, BotActivityKind::Routine, BotActivityKind::Memory, BotActivityKind::Skill, BotActivityKind::Checkpoint, BotActivityKind::Chat] {
            assert_eq!(BotActivityKind::parse(kind.as_str()), kind);
            assert_eq!(serde_json::to_string(&kind).expect("ser kind"), format!("\"{}\"", kind.as_str()));
        }
        for status in [BotActivityStatus::Completed, BotActivityStatus::Failed, BotActivityStatus::Running, BotActivityStatus::Paused] {
            assert_eq!(BotActivityStatus::parse(status.as_str()), status);
            assert_eq!(serde_json::to_string(&status).expect("ser status"), format!("\"{}\"", status.as_str()));
        }
    }
}
