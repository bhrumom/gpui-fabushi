//! SQLite-backed durable workflow KV & run checkpoint persistence over [`FabushiStateDb`].

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use chrono::Utc;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde_json::Value;

use crate::storage::{FabushiStateDb, StorageError};
use crate::workflows::model::{WorkflowRunState, WorkflowRunStatus};

const KV_PREFIX: &str = "wf:kv:";
const RUN_PREFIX: &str = "wf:run:";

/// Outcome of attempting to atomically claim a paused workflow run for resumption.
pub(crate) enum ResumeClaimFailure {
    NotFound,
    WorkflowMismatch { expected: String, actual: String },
    NotResumable(WorkflowRunStatus),
    OutOfBounds { index: usize, node_count: usize },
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

    /// Persists a durable run checkpoint atomically into `FabushiStateDb`.
    pub fn save_run(&self, state: &WorkflowRunState) -> Result<(), StorageError> {
        let key = format!("{RUN_PREFIX}{}", state.run_id);
        let encoded = serde_json::to_string(state)?;
        self.db.kv_set(&key, &encoded)
    }

    /// Loads a previously checkpointed run by `run_id`.
    pub fn load_run(&self, run_id: &str) -> Result<Option<WorkflowRunState>, StorageError> {
        let key = format!("{RUN_PREFIX}{run_id}");
        match self.db.kv_get(&key)? {
            Some(raw) => Ok(Some(serde_json::from_str(&raw)?)),
            None => Ok(None),
        }
    }

    /// Atomically verifies and claims a paused workflow run for resumption inside a single
    /// SQLite `IMMEDIATE` transaction, preventing duplicate side effects when concurrent callers
    /// race `resume()` on the same `run_id`.
    pub(crate) fn claim_paused_run_for_resume(
        &self,
        expected_workflow_id: &str,
        run_id: &str,
        node_ids: &[String],
        resume_payload: Value,
        now_ms: i64,
    ) -> Result<Result<(WorkflowRunState, usize), ResumeClaimFailure>, StorageError> {
        let key = format!("{RUN_PREFIX}{run_id}");
        let now_iso = Utc::now().to_rfc3339();

        self.db.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let raw_opt: Option<String> = {
                let mut stmt =
                    tx.prepare_cached("SELECT value_json FROM kv_state WHERE key = ?1")?;
                stmt.query_row(params![key], |row| row.get::<_, String>(0))
                    .optional()?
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
            if !matches!(
                state.status,
                WorkflowRunStatus::PausedForApproval
                    | WorkflowRunStatus::PausedForTakeover
                    | WorkflowRunStatus::PausedForSleep
                    | WorkflowRunStatus::PausedForEvent
            ) {
                return Ok(Err(ResumeClaimFailure::NotResumable(state.status)));
            }
            let Some(paused_node_id) = node_ids.get(state.next_node_index) else {
                return Ok(Err(ResumeClaimFailure::OutOfBounds {
                    index: state.next_node_index,
                    node_count: node_ids.len(),
                }));
            };

            let replayed = state.step_outputs.len();
            state
                .step_outputs
                .insert(paused_node_id.clone(), resume_payload);
            state.next_node_index += 1;
            state.status = WorkflowRunStatus::Running;
            state.pending_takeover = None;
            state.pending_approval_reason = None;
            state.pending_event_key = None;
            state.resume_after_ms = None;
            state.updated_at_ms = now_ms;

            let encoded = serde_json::to_string(&state)?;
            {
                let mut stmt = tx.prepare_cached(
                    "UPDATE kv_state SET value_json = ?2, updated_at = ?3 WHERE key = ?1",
                )?;
                stmt.execute(params![key, encoded, now_iso])?;
            }
            tx.commit()?;
            Ok(Ok((state, replayed)))
        })
    }
}
