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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_plugin_app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_plugin_automation_id: Option<String>,
    #[serde(default)]
    pub has_plugin_ui: bool,
}

/// Persistent SQLite catalog managing versioned [`WorkflowRecord`] definitions.
#[derive(Clone)]
pub struct WorkflowRegistry {
    db: Arc<FabushiStateDb>,
    schema_ready: Arc<AtomicBool>,
}

impl WorkflowRegistry {
    pub fn new(db: Arc<FabushiStateDb>) -> Self {
        let ready = match ensure_workflow_columns(&db) {
            Ok(()) => true,
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "failed eager workflow schema column check; will retry on first registry op"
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
        ensure_workflow_columns(&self.db)?;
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
        let has_ui_int: i64 = if record.has_plugin_ui { 1 } else { 0 };
        let version_i64 = i64::try_from(record.version).unwrap_or(1);
        let last_status = record.last_run_status.map(|s| s.as_str().to_string());

        self.db.with_conn_mut(|conn| {
            conn.execute(
                "INSERT INTO workflows (
                    workflow_id, name, description, owner_bot_id, owner_user_id,
                    execution_mode, workflow_json, schedule_json, misfire_policy_json,
                    enabled, version, created_at_ms, updated_at_ms,
                    last_run_id, last_run_status, last_run_at_ms,
                    target_chat_id, deliver_to_chat,
                    source_plugin_app_id, source_plugin_automation_id, has_plugin_ui
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                    ?17, ?18, ?19, ?20, ?21
                 )",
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
                    record.source_plugin_app_id,
                    record.source_plugin_automation_id,
                    has_ui_int,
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
        let has_ui_int: i64 = if record.has_plugin_ui { 1 } else { 0 };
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
                    deliver_to_chat = ?17,
                    source_plugin_app_id = ?18,
                    source_plugin_automation_id = ?19,
                    has_plugin_ui = ?20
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
                    record.source_plugin_app_id,
                    record.source_plugin_automation_id,
                    has_ui_int,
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
                        target_chat_id, deliver_to_chat,
                        source_plugin_app_id, source_plugin_automation_id, has_plugin_ui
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
                        target_chat_id, deliver_to_chat,
                        source_plugin_app_id, source_plugin_automation_id, has_plugin_ui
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

    /// Lists all workflow records registered by a given installed plugin `app_id`.
    pub fn list_by_plugin_app_id(
        &self,
        plugin_app_id: &str,
    ) -> Result<Vec<WorkflowRecord>, StorageError> {
        self.ensure_schema()?;
        let raw_rows = self.db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT workflow_id, name, description, owner_bot_id, owner_user_id,
                        execution_mode, workflow_json, schedule_json, misfire_policy_json,
                        enabled, version, created_at_ms, updated_at_ms,
                        last_run_id, last_run_status, last_run_at_ms,
                        target_chat_id, deliver_to_chat,
                        source_plugin_app_id, source_plugin_automation_id, has_plugin_ui
                 FROM workflows
                 WHERE source_plugin_app_id = ?1
                 ORDER BY updated_at_ms DESC",
            )?;
            let mapped = stmt.query_map(params![plugin_app_id], extract_raw_workflow_row)?;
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

/// Idempotently adds backward-compatible chat-delivery and plugin-ownership columns to existing
/// `workflows` tables without altering `PRAGMA user_version` or breaking older DB files.
fn ensure_workflow_columns(db: &FabushiStateDb) -> Result<(), StorageError> {
    db.with_conn_mut(|conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut has_target_chat_id = false;
        let mut has_deliver_to_chat = false;
        let mut has_source_plugin_app_id = false;
        let mut has_source_plugin_automation_id = false;
        let mut has_plugin_ui = false;
        {
            let mut stmt = tx.prepare("PRAGMA table_info(workflows)")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
            for col in rows {
                match col?.as_str() {
                    "target_chat_id" => has_target_chat_id = true,
                    "deliver_to_chat" => has_deliver_to_chat = true,
                    "source_plugin_app_id" => has_source_plugin_app_id = true,
                    "source_plugin_automation_id" => has_source_plugin_automation_id = true,
                    "has_plugin_ui" => has_plugin_ui = true,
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
        if !has_source_plugin_app_id {
            tx.execute(
                "ALTER TABLE workflows ADD COLUMN source_plugin_app_id TEXT",
                [],
            )?;
        }
        if !has_source_plugin_automation_id {
            tx.execute(
                "ALTER TABLE workflows ADD COLUMN source_plugin_automation_id TEXT",
                [],
            )?;
        }
        if !has_plugin_ui {
            tx.execute(
                "ALTER TABLE workflows ADD COLUMN has_plugin_ui INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        tx.execute(
            "CREATE INDEX IF NOT EXISTS idx_workflows_plugin_app ON workflows(source_plugin_app_id)",
            [],
        )?;
        tx.commit()?;
        Ok(())
    })
}

struct RawWorkflowRow {
    workflow_id: String,
    name: String,
    description: String,
    owner_bot_id: Option<String>,
    owner_user_id: Option<String>,
    mode_raw: String,
    workflow_json: String,
    schedule_json: Option<String>,
    misfire_json: String,
    enabled_int: i64,
    version_i64: i64,
    created_at_ms: i64,
    updated_at_ms: i64,
    last_run_id: Option<String>,
    last_run_status_raw: Option<String>,
    last_run_at_ms: Option<i64>,
    target_chat_id: Option<i64>,
    deliver_to_chat_int: i64,
    source_plugin_app_id: Option<String>,
    source_plugin_automation_id: Option<String>,
    has_plugin_ui_int: i64,
}

fn extract_raw_workflow_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawWorkflowRow> {
    Ok(RawWorkflowRow {
        workflow_id: r.get(0)?,
        name: r.get(1)?,
        description: r.get(2)?,
        owner_bot_id: r.get(3)?,
        owner_user_id: r.get(4)?,
        mode_raw: r.get(5)?,
        workflow_json: r.get(6)?,
        schedule_json: r.get(7)?,
        misfire_json: r.get(8)?,
        enabled_int: r.get(9)?,
        version_i64: r.get(10)?,
        created_at_ms: r.get(11)?,
        updated_at_ms: r.get(12)?,
        last_run_id: r.get(13)?,
        last_run_status_raw: r.get(14)?,
        last_run_at_ms: r.get(15)?,
        target_chat_id: r.get(16)?,
        deliver_to_chat_int: r.get(17)?,
        source_plugin_app_id: r.get(18)?,
        source_plugin_automation_id: r.get(19)?,
        has_plugin_ui_int: r.get(20)?,
    })
}

fn decode_workflow_row(raw: RawWorkflowRow) -> Result<WorkflowRecord, StorageError> {
    let mode = WorkflowExecutionMode::parse(&raw.mode_raw).unwrap_or_default();
    let workflow: DurableWorkflow = serde_json::from_str(&raw.workflow_json)?;
    let schedule: Option<ScheduleSpec> = raw
        .schedule_json
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?;
    let misfire_policy: MisfirePolicy =
        serde_json::from_str(&raw.misfire_json).unwrap_or_default();
    let last_run_status = raw
        .last_run_status_raw
        .as_deref()
        .map(WorkflowRunStatus::parse);

    Ok(WorkflowRecord {
        workflow_id: raw.workflow_id,
        name: raw.name,
        description: raw.description,
        owner_bot_id: raw.owner_bot_id,
        owner_user_id: raw.owner_user_id,
        target_chat_id: raw.target_chat_id,
        deliver_to_chat: raw.deliver_to_chat_int != 0,
        mode,
        workflow,
        schedule,
        misfire_policy,
        enabled: raw.enabled_int != 0,
        version: u64::try_from(raw.version_i64.max(1)).unwrap_or(1),
        created_at_ms: raw.created_at_ms,
        updated_at_ms: raw.updated_at_ms,
        last_run_id: raw.last_run_id,
        last_run_status,
        last_run_at_ms: raw.last_run_at_ms,
        source_plugin_app_id: raw.source_plugin_app_id,
        source_plugin_automation_id: raw.source_plugin_automation_id,
        has_plugin_ui: raw.has_plugin_ui_int != 0,
    })
}
