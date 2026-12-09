//! SQLite-backed durable Workflow Catalog (`WorkflowRegistry`) persisted in `FabushiStateDb`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::Utc;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::scheduler::{MisfirePolicy, ScheduleSpec};
use crate::storage::{FabushiStateDb, StorageError};
use crate::workflows::model::{DurableWorkflow, WorkflowExecutionMode, WorkflowRunStatus};

/// Persisted versioned workflow definition stored in `FabushiStateDb.workflows`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowRecord {
    pub workflow_id: String,
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_bot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_chat_id: Option<i64>,
    #[serde(default)]
    pub deliver_to_chat: bool,
    pub mode: WorkflowExecutionMode,
    pub workflow: DurableWorkflow,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<ScheduleSpec>,
    #[serde(default)]
    pub misfire_policy: MisfirePolicy,
    pub enabled: bool,
    pub version: u64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_status: Option<WorkflowRunStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at_ms: Option<i64>,
}

/// Persistent SQLite catalog managing versioned [`WorkflowRecord`] definitions.
#[derive(Clone)]
pub struct WorkflowRegistry {
    db: Arc<FabushiStateDb>,
    schema_ready: Arc<AtomicBool>,
}

impl WorkflowRegistry {
    pub fn new(db: Arc<FabushiStateDb>) -> Self {
        let ready = match ensure_workflow_delivery_columns(&db) {
            Ok(()) => true,
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "failed eager workflow delivery column check; will retry on first registry op"
                );
                false
            }
        };
        Self {
            db,
            schema_ready: Arc::new(AtomicBool::new(ready)),
        }
    }

    fn ensure_schema(&self) -> Result<(), StorageError> {
        if self.schema_ready.load(Ordering::Acquire) {
            return Ok(());
        }
        ensure_workflow_delivery_columns(&self.db)?;
        self.schema_ready.store(true, Ordering::Release);
        Ok(())
    }

    /// Inserts a new [`WorkflowRecord`] (or fails with conflict if `workflow_id` already exists).
    pub fn insert(&self, record: &WorkflowRecord) -> Result<(), StorageError> {
        self.ensure_schema()?;
        let workflow_json = serde_json::to_string(&record.workflow)?;
        let schedule_json = record
            .schedule
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let misfire_json = serde_json::to_string(&record.misfire_policy)?;
        let enabled_int: i64 = if record.enabled { 1 } else { 0 };
        let deliver_int: i64 = if record.deliver_to_chat { 1 } else { 0 };
        let version_i64 = i64::try_from(record.version).unwrap_or(1);
        let last_status = record.last_run_status.map(|s| s.as_str().to_string());

        self.db.with_conn_mut(|conn| {
            conn.execute(
                "INSERT INTO workflows (
                    workflow_id, name, description, owner_bot_id, owner_user_id,
                    execution_mode, workflow_json, schedule_json, misfire_policy_json,
                    enabled, version, created_at_ms, updated_at_ms,
                    last_run_id, last_run_status, last_run_at_ms,
                    target_chat_id, deliver_to_chat
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
                params![
                    record.workflow_id,
                    record.name,
                    record.description,
                    record.owner_bot_id,
                    record.owner_user_id,
                    record.mode.as_str(),
                    workflow_json,
                    schedule_json,
                    misfire_json,
                    enabled_int,
                    version_i64,
                    record.created_at_ms,
                    record.updated_at_ms,
                    record.last_run_id,
                    last_status,
                    record.last_run_at_ms,
                    record.target_chat_id,
                    deliver_int,
                ],
            )?;
            Ok(())
        })
    }

    /// Updates an existing [`WorkflowRecord`] atomically.
    pub fn update(&self, record: &WorkflowRecord) -> Result<bool, StorageError> {
        self.ensure_schema()?;
        let workflow_json = serde_json::to_string(&record.workflow)?;
        let schedule_json = record
            .schedule
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let misfire_json = serde_json::to_string(&record.misfire_policy)?;
        let enabled_int: i64 = if record.enabled { 1 } else { 0 };
        let deliver_int: i64 = if record.deliver_to_chat { 1 } else { 0 };
        let version_i64 = i64::try_from(record.version).unwrap_or(1);
        let last_status = record.last_run_status.map(|s| s.as_str().to_string());

        self.db.with_conn_mut(|conn| {
            let n = conn.execute(
                "UPDATE workflows SET
                    name = ?2,
                    description = ?3,
                    owner_bot_id = ?4,
                    owner_user_id = ?5,
                    execution_mode = ?6,
                    workflow_json = ?7,
                    schedule_json = ?8,
                    misfire_policy_json = ?9,
                    enabled = ?10,
                    version = ?11,
                    updated_at_ms = ?12,
                    last_run_id = ?13,
                    last_run_status = ?14,
                    last_run_at_ms = ?15,
                    target_chat_id = ?16,
                    deliver_to_chat = ?17
                 WHERE workflow_id = ?1",
                params![
                    record.workflow_id,
                    record.name,
                    record.description,
                    record.owner_bot_id,
                    record.owner_user_id,
                    record.mode.as_str(),
                    workflow_json,
                    schedule_json,
                    misfire_json,
                    enabled_int,
                    version_i64,
                    record.updated_at_ms,
                    record.last_run_id,
                    last_status,
                    record.last_run_at_ms,
                    record.target_chat_id,
                    deliver_int,
                ],
            )?;
            Ok(n > 0)
        })
    }

    pub fn get(&self, workflow_id: &str) -> Result<Option<WorkflowRecord>, StorageError> {
        self.ensure_schema()?;
        let raw_opt = self.db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT workflow_id, name, description, owner_bot_id, owner_user_id,
                        execution_mode, workflow_json, schedule_json, misfire_policy_json,
                        enabled, version, created_at_ms, updated_at_ms,
                        last_run_id, last_run_status, last_run_at_ms,
                        target_chat_id, deliver_to_chat
                 FROM workflows WHERE workflow_id = ?1",
            )?;
            let row = stmt
                .query_row(params![workflow_id], extract_raw_workflow_row)
                .optional()?;
            Ok(row)
        })?;
        match raw_opt {
            Some(raw) => Ok(Some(decode_workflow_row(raw)?)),
            None => Ok(None),
        }
    }

    pub fn list(
        &self,
        owner_bot_id: Option<&str>,
        owner_user_id: Option<&str>,
        enabled_only: bool,
    ) -> Result<Vec<WorkflowRecord>, StorageError> {
        self.ensure_schema()?;
        let raw_rows = self.db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT workflow_id, name, description, owner_bot_id, owner_user_id,
                        execution_mode, workflow_json, schedule_json, misfire_policy_json,
                        enabled, version, created_at_ms, updated_at_ms,
                        last_run_id, last_run_status, last_run_at_ms,
                        target_chat_id, deliver_to_chat
                 FROM workflows
                 WHERE (?1 IS NULL OR owner_bot_id = ?1)
                   AND (?2 IS NULL OR owner_user_id = ?2)
                   AND (?3 = 0 OR enabled = 1)
                 ORDER BY updated_at_ms DESC",
            )?;
            let enabled_flag: i64 = if enabled_only { 1 } else { 0 };
            let mapped = stmt.query_map(
                params![owner_bot_id, owner_user_id, enabled_flag],
                extract_raw_workflow_row,
            )?;
            let mut out = Vec::new();
            for item in mapped {
                out.push(item?);
            }
            Ok(out)
        })?;

        let mut records = Vec::with_capacity(raw_rows.len());
        for raw in raw_rows {
            records.push(decode_workflow_row(raw)?);
        }
        Ok(records)
    }

    pub fn set_enabled(&self, workflow_id: &str, enabled: bool) -> Result<bool, StorageError> {
        let now_ms = Utc::now().timestamp_millis();
        let enabled_int: i64 = if enabled { 1 } else { 0 };
        self.db.with_conn_mut(|conn| {
            let n = conn.execute(
                "UPDATE workflows SET enabled = ?2, updated_at_ms = ?3 WHERE workflow_id = ?1",
                params![workflow_id, enabled_int, now_ms],
            )?;
            Ok(n > 0)
        })
    }

    pub fn record_last_run(
        &self,
        workflow_id: &str,
        run_id: &str,
        status: WorkflowRunStatus,
        run_at_ms: i64,
    ) -> Result<bool, StorageError> {
        self.db.with_conn_mut(|conn| {
            let n = conn.execute(
                "UPDATE workflows
                 SET last_run_id = ?2, last_run_status = ?3, last_run_at_ms = ?4
                 WHERE workflow_id = ?1",
                params![workflow_id, run_id, status.as_str(), run_at_ms],
            )?;
            Ok(n > 0)
        })
    }

    pub fn delete(&self, workflow_id: &str) -> Result<bool, StorageError> {
        self.db.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let n = tx.execute(
                "DELETE FROM workflows WHERE workflow_id = ?1",
                params![workflow_id],
            )?;
            tx.commit()?;
            Ok(n > 0)
        })
    }
}

/// Idempotently adds backward-compatible chat-delivery columns (`target_chat_id`, `deliver_to_chat`)
/// to existing `workflows` tables without altering `PRAGMA user_version` or breaking older DB files.
fn ensure_workflow_delivery_columns(db: &FabushiStateDb) -> Result<(), StorageError> {
    db.with_conn_mut(|conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut has_target_chat_id = false;
        let mut has_deliver_to_chat = false;
        {
            let mut stmt = tx.prepare("PRAGMA table_info(workflows)")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
            for col in rows {
                match col?.as_str() {
                    "target_chat_id" => has_target_chat_id = true,
                    "deliver_to_chat" => has_deliver_to_chat = true,
                    _ => {}
                }
            }
        }
        if !has_target_chat_id {
            tx.execute("ALTER TABLE workflows ADD COLUMN target_chat_id INTEGER", [])?;
        }
        if !has_deliver_to_chat {
            tx.execute(
                "ALTER TABLE workflows ADD COLUMN deliver_to_chat INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        tx.commit()?;
        Ok(())
    })
}

type RawWorkflowRow = (
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    String,
    String,
    Option<String>,
    String,
    i64,
    i64,
    i64,
    i64,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<i64>,
    i64,
);

fn extract_raw_workflow_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawWorkflowRow> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
        r.get(7)?,
        r.get(8)?,
        r.get(9)?,
        r.get(10)?,
        r.get(11)?,
        r.get(12)?,
        r.get(13)?,
        r.get(14)?,
        r.get(15)?,
        r.get(16)?,
        r.get(17)?,
    ))
}

fn decode_workflow_row(raw: RawWorkflowRow) -> Result<WorkflowRecord, StorageError> {
    let (
        workflow_id,
        name,
        description,
        owner_bot_id,
        owner_user_id,
        mode_raw,
        workflow_json,
        schedule_json,
        misfire_json,
        enabled_int,
        version_i64,
        created_at_ms,
        updated_at_ms,
        last_run_id,
        last_run_status_raw,
        last_run_at_ms,
        target_chat_id,
        deliver_to_chat_int,
    ) = raw;
    let mode = WorkflowExecutionMode::parse(&mode_raw).unwrap_or_default();
    let workflow: DurableWorkflow = serde_json::from_str(&workflow_json)?;
    let schedule: Option<ScheduleSpec> = schedule_json
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?;
    let misfire_policy: MisfirePolicy =
        serde_json::from_str(&misfire_json).unwrap_or_default();
    let last_run_status = last_run_status_raw.as_deref().map(WorkflowRunStatus::parse);

    Ok(WorkflowRecord {
        workflow_id,
        name,
        description,
        owner_bot_id,
        owner_user_id,
        target_chat_id,
        deliver_to_chat: deliver_to_chat_int != 0,
        mode,
        workflow,
        schedule,
        misfire_policy,
        enabled: enabled_int != 0,
        version: u64::try_from(version_i64.max(1)).unwrap_or(1),
        created_at_ms,
        updated_at_ms,
        last_run_id,
        last_run_status,
        last_run_at_ms,
    })
}
