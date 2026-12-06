//! SQLite-backed durable workflow KV & run checkpoint persistence over [`FabushiStateDb`].

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use chrono::Utc;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::storage::{FabushiStateDb, StorageError};
use crate::workflows::model::{ResumeDecision, WorkflowRunState, WorkflowRunStatus};

const KV_PREFIX: &str = "wf:kv:";
const RUN_PREFIX: &str = "wf:run:";

/// Outcome of attempting to atomically claim a paused workflow run for resumption.
pub(crate) enum ResumeClaimFailure {
    NotFound,
    WorkflowMismatch { expected: String, actual: String },
    NotResumable(WorkflowRunStatus),
    OutOfBounds { index: usize, node_count: usize },
}

/// Result of claiming a paused run with a [`ResumeDecision`].
pub(crate) enum ResumeClaimOutcome {
    /// Run transitioned to `Running` and should continue executing from `state.next_node_index`.
    Continue {
        state: WorkflowRunState,
        replayed: usize,
    },
    /// Run was explicitly rejected by the user and finalized as `Failed`.
    Rejected {
        state: WorkflowRunState,
        replayed: usize,
    },
}

/// Summary of startup crash recovery for workflow runs in `workflow_runs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowBootRecoveryReport {
    pub recovered_run_ids: Vec<String>,
    pub paused_sleep_runs: Vec<(String, String, i64)>,
}

/// Durable persistence layer for workflow-scoped KV state (cross-run deduplication, cursors)
/// and per-run execution checkpoints (crash recovery + pause/resume for Sleep/Approval/Takeover).
#[derive(Clone)]
pub struct WorkflowStateStore {
    db: Arc<FabushiStateDb>,
}

impl WorkflowStateStore {
    pub fn new(db: Arc<FabushiStateDb>) -> Self {
        Self { db }
    }

    /// Reads a single JSON value from the workflow's isolated KV namespace.
    pub fn kv_get(&self, workflow_id: &str, key: &str) -> Result<Option<Value>, StorageError> {
        let full_key = format!("{KV_PREFIX}{workflow_id}:{key}");
        match self.db.kv_get(&full_key)? {
            Some(raw) => Ok(Some(serde_json::from_str(&raw)?)),
            None => Ok(None),
        }
    }

    /// Writes a JSON value into the workflow's isolated KV namespace.
    pub fn kv_set(&self, workflow_id: &str, key: &str, value: &Value) -> Result<(), StorageError> {
        let full_key = format!("{KV_PREFIX}{workflow_id}:{key}");
        let encoded = serde_json::to_string(value)?;
        self.db.kv_set(&full_key, &encoded)
    }

    /// Atomically deduplicates `candidate_ids` against the workflow's persisted seen-set inside a
    /// single SQLite `IMMEDIATE` transaction, eliminating concurrent read-modify-write races and
    /// refusing corrupt persisted state instead of silently wiping dedupe history.
    ///
    /// Returns `(unseen_indices, updated_seen_json)`.
    pub fn kv_dedupe_atomic(
        &self,
        workflow_id: &str,
        state_key: &str,
        candidate_ids: &[String],
        max_seen: usize,
    ) -> Result<(Vec<usize>, Value), StorageError> {
        if max_seen == 0 {
            return Err(StorageError::OperationFailed(
                "KvDedupe `max_seen` must be greater than zero".to_string(),
            ));
        }
        let full_key = format!("{KV_PREFIX}{workflow_id}:{state_key}");
        let now = Utc::now().to_rfc3339();

        self.db.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let existing_raw: Option<String> = {
                let mut stmt =
                    tx.prepare_cached("SELECT value_json FROM kv_state WHERE key = ?1")?;
                stmt.query_row(params![full_key], |row| row.get::<_, String>(0))
                    .optional()?
            };

            let mut seen_list: Vec<String> = match existing_raw {
                Some(raw) => serde_json::from_str(&raw).map_err(|e| {
                    StorageError::OperationFailed(format!(
                        "corrupt KvDedupe state at `{state_key}` (refusing silent reset): {e}"
                    ))
                })?,
                None => Vec::new(),
            };
            let mut seen_set: HashSet<String> = seen_list.iter().cloned().collect();

            let mut unseen_indices = Vec::new();
            for (idx, id) in candidate_ids.iter().enumerate() {
                if seen_set.insert(id.clone()) {
                    seen_list.push(id.clone());
                    unseen_indices.push(idx);
                }
            }
            if seen_list.len() > max_seen {
                let drop_count = seen_list.len() - max_seen;
                seen_list.drain(0..drop_count);
            }

            let seen_json = serde_json::to_value(&seen_list)?;
            let encoded = serde_json::to_string(&seen_json)?;
            {
                let mut stmt = tx.prepare_cached(
                    "INSERT INTO kv_state (key, value_json, updated_at)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(key) DO UPDATE SET
                       value_json = excluded.value_json,
                       updated_at = excluded.updated_at",
                )?;
                stmt.execute(params![full_key, encoded, now])?;
            }
            tx.commit()?;
            Ok((unseen_indices, seen_json))
        })
    }

    /// Loads all KV entries belonging to `workflow_id` for `$kv.<key>` expression evaluation.
    /// Fails loudly if any persisted KV row contains corrupt JSON.
    pub fn kv_snapshot(&self, workflow_id: &str) -> Result<BTreeMap<String, Value>, StorageError> {
        let prefix = format!("{KV_PREFIX}{workflow_id}:");
        let rows = self.db.kv_list_prefix(&prefix)?;
        let mut out = BTreeMap::new();
        for (full_key, raw) in rows {
            if let Some(short_key) = full_key.strip_prefix(&prefix) {
                let val = serde_json::from_str::<Value>(&raw)?;
                out.insert(short_key.to_string(), val);
            }
        }
        Ok(out)
    }

    /// Persists a durable run checkpoint atomically into `workflow_runs` (and `kv_state` mirror).
    pub fn save_run(&self, state: &WorkflowRunState) -> Result<(), StorageError> {
        let encoded = serde_json::to_string(state)?;
        let kv_key = format!("{RUN_PREFIX}{}", state.run_id);
        let now_iso = Utc::now().to_rfc3339();
        let dry_int: i64 = if state.dry_run { 1 } else { 0 };
        let tokens_i64 = i64::try_from(state.llm_tokens_used).unwrap_or(i64::MAX);
        let started = if state.started_at_ms > 0 {
            state.started_at_ms
        } else {
            state.updated_at_ms
        };

        self.db.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            {
                let mut stmt = tx.prepare_cached(
                    "INSERT INTO workflow_runs (
                        run_id, workflow_id, status, trigger_source, dry_run,
                        started_at_ms, finished_at_ms, updated_at_ms, resume_after_ms,
                        llm_tokens_used, state_json
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                     ON CONFLICT(run_id) DO UPDATE SET
                        status = excluded.status,
                        finished_at_ms = excluded.finished_at_ms,
                        updated_at_ms = excluded.updated_at_ms,
                        resume_after_ms = excluded.resume_after_ms,
                        llm_tokens_used = excluded.llm_tokens_used,
                        state_json = excluded.state_json",
                )?;
                stmt.execute(params![
                    state.run_id,
                    state.workflow_id,
                    state.status.as_str(),
                    state.trigger_source,
                    dry_int,
                    started,
                    state.finished_at_ms,
                    state.updated_at_ms,
                    state.resume_after_ms,
                    tokens_i64,
                    encoded,
                ])?;
            }
            {
                let mut kv_stmt = tx.prepare_cached(
                    "INSERT INTO kv_state (key, value_json, updated_at)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(key) DO UPDATE SET
                        value_json = excluded.value_json,
                        updated_at = excluded.updated_at",
                )?;
                kv_stmt.execute(params![kv_key, encoded, now_iso])?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    /// Loads a previously checkpointed run by `run_id` (checking `workflow_runs`, then legacy `kv_state`).
    pub fn load_run(&self, run_id: &str) -> Result<Option<WorkflowRunState>, StorageError> {
        let from_table: Option<String> = self.db.with_reader(|conn| {
            let mut stmt =
                conn.prepare_cached("SELECT state_json FROM workflow_runs WHERE run_id = ?1")?;
            let row = stmt
                .query_row(params![run_id], |r| r.get::<_, String>(0))
                .optional()?;
            Ok(row)
        })?;
        if let Some(raw) = from_table {
            return Ok(Some(serde_json::from_str(&raw)?));
        }

        let key = format!("{RUN_PREFIX}{run_id}");
        match self.db.kv_get(&key)? {
            Some(raw) => Ok(Some(serde_json::from_str(&raw)?)),
            None => Ok(None),
        }
    }

    /// Lists recorded workflow runs newest first, optionally filtered by `workflow_id`.
    pub fn list_runs(
        &self,
        workflow_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<WorkflowRunState>, StorageError> {
        let sql_limit = i64::try_from(limit.max(1)).unwrap_or(i64::MAX);
        let raw_list = self.db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT state_json FROM workflow_runs
                 WHERE (?1 IS NULL OR workflow_id = ?1)
                 ORDER BY started_at_ms DESC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![workflow_id, sql_limit], |r| {
                r.get::<_, String>(0)
            })?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item?);
            }
            Ok(out)
        })?;
        let mut runs = Vec::with_capacity(raw_list.len());
        for raw in raw_list {
            runs.push(serde_json::from_str(&raw)?);
        }
        Ok(runs)
    }

    /// Recovers stale `Running` workflow runs left behind by a crash (`InterruptedRecovered`)
    /// and collects all `PausedForSleep` runs with `resume_after_ms` so the scheduler can re-arm them.
    pub fn recover_interrupted_runs(
        &self,
        now_ms: i64,
    ) -> Result<WorkflowBootRecoveryReport, StorageError> {
        let now_iso = Utc::now().to_rfc3339();
        self.db.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut stale_rows: Vec<(String, String)> = Vec::new();
            {
                let mut stmt = tx.prepare_cached(
                    "SELECT run_id, state_json FROM workflow_runs WHERE status = 'running'",
                )?;
                let mapped = stmt.query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?;
                for item in mapped {
                    stale_rows.push(item?);
                }
            }

            let mut recovered_run_ids = Vec::with_capacity(stale_rows.len());
            for (run_id, raw) in stale_rows {
                if let Ok(mut state) = serde_json::from_str::<WorkflowRunState>(&raw) {
                    state.status = WorkflowRunStatus::InterruptedRecovered;
                    state.last_error = Some(
                        state
                            .last_error
                            .unwrap_or_else(|| "interrupted before completion; recovered on boot".to_string()),
                    );
                    state.finished_at_ms = Some(now_ms);
                    state.updated_at_ms = now_ms;
                    let updated_json = serde_json::to_string(&state)?;
                    let kv_key = format!("{RUN_PREFIX}{run_id}");
                    tx.execute(
                        "UPDATE workflow_runs
                         SET status = 'interrupted_recovered', finished_at_ms = ?2, updated_at_ms = ?2, state_json = ?3
                         WHERE run_id = ?1",
                        params![run_id, now_ms, updated_json],
                    )?;
                    tx.execute(
                        "UPDATE kv_state SET value_json = ?2, updated_at = ?3 WHERE key = ?1",
                        params![kv_key, updated_json, now_iso],
                    )?;
                    recovered_run_ids.push(run_id);
                }
            }

            let mut paused_sleep_runs = Vec::new();
            {
                let mut stmt = tx.prepare_cached(
                    "SELECT run_id, workflow_id, resume_after_ms
                     FROM workflow_runs
                     WHERE status = 'paused_for_sleep' AND resume_after_ms IS NOT NULL",
                )?;
                let mapped = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                })?;
                for item in mapped {
                    paused_sleep_runs.push(item?);
                }
            }

            tx.commit()?;
            Ok(WorkflowBootRecoveryReport {
                recovered_run_ids,
                paused_sleep_runs,
            })
        })
    }

    /// Atomically verifies and claims a paused workflow run for resumption inside a single
    /// SQLite `IMMEDIATE` transaction, preventing duplicate side effects under concurrent callers.
    pub(crate) fn claim_paused_run_for_resume_decision(
        &self,
        expected_workflow_id: &str,
        run_id: &str,
        node_ids: &[String],
        decision: ResumeDecision,
        now_ms: i64,
    ) -> Result<Result<ResumeClaimOutcome, ResumeClaimFailure>, StorageError> {
        let kv_key = format!("{RUN_PREFIX}{run_id}");
        let now_iso = Utc::now().to_rfc3339();

        self.db.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let raw_opt: Option<String> = {
                let mut stmt = tx
                    .prepare_cached("SELECT state_json FROM workflow_runs WHERE run_id = ?1")?;
                stmt.query_row(params![run_id], |row| row.get::<_, String>(0))
                    .optional()?
            };
            let raw_opt = match raw_opt {
                Some(raw) => Some(raw),
                None => {
                    let mut stmt =
                        tx.prepare_cached("SELECT value_json FROM kv_state WHERE key = ?1")?;
                    stmt.query_row(params![kv_key], |row| row.get::<_, String>(0))
                        .optional()?
                }
            };
            let Some(raw) = raw_opt else {
                return Ok(Err(ResumeClaimFailure::NotFound));
            };
            let mut state: WorkflowRunState = serde_json::from_str(&raw)?;
            if state.workflow_id != expected_workflow_id {
                return Ok(Err(ResumeClaimFailure::WorkflowMismatch {
                    expected: expected_workflow_id.to_string(),
                    actual: state.workflow_id,
                }));
            }
            if !state.status.is_paused() {
                return Ok(Err(ResumeClaimFailure::NotResumable(state.status)));
            }
            let Some(paused_node_id) = node_ids.get(state.next_node_index) else {
                return Ok(Err(ResumeClaimFailure::OutOfBounds {
                    index: state.next_node_index,
                    node_count: node_ids.len(),
                }));
            };

            let replayed = state.step_outputs.len();
            let outcome = match decision {
                ResumeDecision::Reject { reason } => {
                    let msg = reason
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| "rejected by user at human checkpoint".to_string());
                    state.status = WorkflowRunStatus::Failed;
                    state.last_error = Some(msg);
                    state.pending_takeover = None;
                    state.pending_approval_reason = None;
                    state.pending_event_key = None;
                    state.resume_after_ms = None;
                    state.resume_browser_step_index = None;
                    state.finished_at_ms = Some(now_ms);
                    state.updated_at_ms = now_ms;
                    ResumeClaimOutcome::Rejected {
                        state: state.clone(),
                        replayed,
                    }
                }
                ResumeDecision::TakeoverCompleted {
                    payload,
                    resume_step_index,
                } => {
                    if let Some(step_idx) = resume_step_index {
                        // Re-enter the same browser node starting from `step_idx`.
                        state.resume_browser_step_index = Some(step_idx);
                    } else {
                        state
                            .step_outputs
                            .insert(paused_node_id.clone(), payload);
                        state.next_node_index += 1;
                        state.resume_browser_step_index = None;
                    }
                    state.status = WorkflowRunStatus::Running;
                    state.pending_takeover = None;
                    state.pending_approval_reason = None;
                    state.pending_event_key = None;
                    state.resume_after_ms = None;
                    state.updated_at_ms = now_ms;
                    ResumeClaimOutcome::Continue {
                        state: state.clone(),
                        replayed,
                    }
                }
                ResumeDecision::Approve { payload }
                | ResumeDecision::EventReceived { payload } => {
                    state
                        .step_outputs
                        .insert(paused_node_id.clone(), payload);
                    state.next_node_index += 1;
                    state.resume_browser_step_index = None;
                    state.status = WorkflowRunStatus::Running;
                    state.pending_takeover = None;
                    state.pending_approval_reason = None;
                    state.pending_event_key = None;
                    state.resume_after_ms = None;
                    state.updated_at_ms = now_ms;
                    ResumeClaimOutcome::Continue {
                        state: state.clone(),
                        replayed,
                    }
                }
                ResumeDecision::SleepElapsed => {
                    state
                        .step_outputs
                        .insert(paused_node_id.clone(), json!({ "sleep_elapsed": true }));
                    state.next_node_index += 1;
                    state.resume_browser_step_index = None;
                    state.status = WorkflowRunStatus::Running;
                    state.pending_takeover = None;
                    state.pending_approval_reason = None;
                    state.pending_event_key = None;
                    state.resume_after_ms = None;
                    state.updated_at_ms = now_ms;
                    ResumeClaimOutcome::Continue {
                        state: state.clone(),
                        replayed,
                    }
                }
            };

            let encoded = serde_json::to_string(&state)?;
            let dry_int: i64 = if state.dry_run { 1 } else { 0 };
            let tokens_i64 = i64::try_from(state.llm_tokens_used).unwrap_or(i64::MAX);
            let started = if state.started_at_ms > 0 {
                state.started_at_ms
            } else {
                state.updated_at_ms
            };
            {
                let mut stmt = tx.prepare_cached(
                    "INSERT INTO workflow_runs (
                        run_id, workflow_id, status, trigger_source, dry_run,
                        started_at_ms, finished_at_ms, updated_at_ms, resume_after_ms,
                        llm_tokens_used, state_json
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                     ON CONFLICT(run_id) DO UPDATE SET
                        status = excluded.status,
                        finished_at_ms = excluded.finished_at_ms,
                        updated_at_ms = excluded.updated_at_ms,
                        resume_after_ms = excluded.resume_after_ms,
                        llm_tokens_used = excluded.llm_tokens_used,
                        state_json = excluded.state_json",
                )?;
                stmt.execute(params![
                    state.run_id,
                    state.workflow_id,
                    state.status.as_str(),
                    state.trigger_source,
                    dry_int,
                    started,
                    state.finished_at_ms,
                    state.updated_at_ms,
                    state.resume_after_ms,
                    tokens_i64,
                    encoded,
                ])?;
            }
            {
                let mut kv_stmt = tx.prepare_cached(
                    "INSERT INTO kv_state (key, value_json, updated_at)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(key) DO UPDATE SET
                        value_json = excluded.value_json,
                        updated_at = excluded.updated_at",
                )?;
                kv_stmt.execute(params![kv_key, encoded, now_iso])?;
            }
            tx.commit()?;
            Ok(Ok(outcome))
        })
    }
}
