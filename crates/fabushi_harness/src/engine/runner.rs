//! Unified Fabushi Agent Engine (`FabushiAgentEngine`) coordinating `opencode_core`
//! state machines, progressive two-tier `FabushiToolCatalog`, isolated `WorkspaceLease`
//! execution, and generation-fenced DAG multi-agent orchestration.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};
use thiserror::Error;
use tokio::task::JoinSet;

use crate::engine::dag::{
    AgentMailbox, DagError, DagExecutionPlan, DagTaskNode, DagTaskSpec, DagTaskStatus,
    MailboxMessage, MailboxMessageKind,
};
pub use crate::engine::session::SessionTurnContext;
use crate::runtime_core::{RunSignals, SessionRunState, Ticket};
use crate::security::approval::{ApprovalCheckResult, ApprovalLedger, sanitize_tool_arguments};
use crate::security::capability::{CapabilityError, CapabilityToken, SubagentCapabilityRequest};
use crate::tools::catalog::{
    FabushiToolCatalog, META_TOOL_CALL, META_TOOL_DESCRIBE, META_TOOL_SEARCH, ToolPromptPayload,
};
use crate::workspace::{WorkspaceError, WorkspaceLease, WorkspaceManager};

/// Errors produced by [`FabushiAgentEngine`].
#[derive(Debug, Error)]
pub enum EngineError {
    #[error("DAG orchestration error: {0}")]
    Dag(#[from] DagError),
    #[error("workspace isolation error: {0}")]
    Workspace(#[from] WorkspaceError),
    #[error("capability attenuation error: {0}")]
    Capability(#[from] CapabilityError),
    #[error("tool `{name}` is not registered in FabushiToolCatalog")]
    UnknownTool { name: String },
    #[error("tool `{name}` requires user approval: {reason}")]
    ApprovalRequired {
        name: String,
        args_sha256: String,
        reason: String,
    },
    #[error("tool `{name}` execution failed: {reason}")]
    ToolExecutionFailed { name: String, reason: String },
    #[error("invalid meta-tool arguments for `{name}`: {reason}")]
    InvalidMetaToolArgs { name: String, reason: String },
}

/// Async handler executing non-meta registered tools after sanitization and approval checks.
#[async_trait]
pub trait ToolExecutor: Send + Sync {
    async fn execute(
        &self,
        session_id: &str,
        tool_name: &str,
        args: Value,
    ) -> Result<Value, String>;
}

/// Outcome of dispatching a tool call (either a progressive meta-tool or a concrete tool).
#[derive(Debug, Clone, PartialEq)]
pub struct ToolDispatchOutcome {
    pub tool_name: String,
    pub result: Value,
    pub stripped_trust_fields: Vec<String>,
    pub hydrated_tool: Option<String>,
}

/// Isolated execution context handed to each real DAG worker.
pub struct DagWorkerContext {
    pub run_id: String,
    pub task: DagTaskNode,
    pub consumer_generation: u64,
    pub capability: CapabilityToken,
    pub workspace_lease: WorkspaceLease,
    pub dependency_outputs: BTreeMap<String, Value>,
}

/// Real async worker executor invoked per DAG node inside its own [`WorkspaceLease`].
#[async_trait]
pub trait DagWorkerExecutor: Send + Sync + 'static {
    async fn execute_node(&self, ctx: &DagWorkerContext) -> Result<Value, String>;
}

/// Final summary of a completed or cancelled DAG run.
#[derive(Debug, Clone)]
pub struct DagRunReport {
    pub run_id: String,
    pub consumer_generation: u64,
    pub node_statuses: BTreeMap<String, DagTaskStatus>,
    pub node_outputs: BTreeMap<String, Value>,
    pub node_errors: BTreeMap<String, String>,
    pub mailbox_messages: Vec<MailboxMessage>,
}

const MAX_TRACKED_SESSIONS: usize = 1_024;

/// Unified Fabushi Agent Engine coordinating sessions, progressive tool discovery,
/// security approvals, and isolated DAG multi-agent runs.
pub struct FabushiAgentEngine {
    catalog: Mutex<FabushiToolCatalog>,
    approvals: Arc<ApprovalLedger>,
    sessions: Mutex<HashMap<String, (u64, SessionTurnContext)>>,
    session_seq: AtomicU64,
    mailbox: Arc<AgentMailbox>,
    worktrees_root: PathBuf,
}

impl FabushiAgentEngine {
    pub fn new(
        catalog: FabushiToolCatalog,
        approvals: Arc<ApprovalLedger>,
        worktrees_root: impl Into<PathBuf>,
    ) -> Self {
        Self {
            catalog: Mutex::new(catalog),
            approvals,
            sessions: Mutex::new(HashMap::new()),
            session_seq: AtomicU64::new(1),
            mailbox: Arc::new(AgentMailbox::new()),
            worktrees_root: worktrees_root.into(),
        }
    }

    pub fn approvals(&self) -> &Arc<ApprovalLedger> {
        &self.approvals
    }

    pub fn mailbox(&self) -> &Arc<AgentMailbox> {
        &self.mailbox
    }

    /// Executes a closure against the session's [`SessionTurnContext`], creating it if absent
    /// and evicting the oldest idle session when `MAX_TRACKED_SESSIONS` is reached.
    pub fn with_session<R, F>(&self, session_id: &str, f: F) -> R
    where
        F: FnOnce(&mut SessionTurnContext) -> R,
    {
        let seq = self.session_seq.fetch_add(1, Ordering::Relaxed);
        let mut sessions = self.sessions.lock();
        if !sessions.contains_key(session_id) && sessions.len() >= MAX_TRACKED_SESSIONS {
            let victim = sessions
                .iter()
                .filter(|(_, (_, ctx))| matches!(ctx.fence.state(), SessionRunState::Idle))
                .min_by_key(|(_, (ts, _))| *ts)
                .or_else(|| sessions.iter().min_by_key(|(_, (ts, _))| *ts))
                .map(|(k, _)| k.clone());
            if let Some(k) = victim {
                sessions.remove(&k);
            }
        }
        let entry = sessions
            .entry(session_id.to_string())
            .or_insert_with(|| (seq, SessionTurnContext::new(session_id)));
        entry.0 = seq;
        f(&mut entry.1)
    }

    /// Starts a fenced turn using `opencode_core::AttemptCounter` + `SessionRunState`.
    pub fn start_session_turn(
        &self,
        session_id: &str,
        signals: RunSignals,
    ) -> Ticket<&'static str> {
        self.with_session(session_id, |ctx| ctx.fence.start_turn(signals))
    }

    /// Stops an active turn and invalidates all outstanding tickets for `session_id`.
    pub fn stop_session_turn(&self, session_id: &str, now_ms: u64) -> bool {
        self.with_session(session_id, |ctx| ctx.fence.request_stop(now_ms))
    }

    /// Returns the authoritative [`SessionRunState`] for `session_id` without mutating state.
    pub fn session_state(&self, session_id: &str) -> SessionRunState {
        self.sessions
            .lock()
            .get(session_id)
            .map(|(_, ctx)| ctx.fence.state().clone())
            .unwrap_or(SessionRunState::Idle)
    }

    /// Builds the progressive two-tier prompt payload for `session_id` without mutating state.
    pub fn build_session_tool_payload(&self, session_id: &str) -> ToolPromptPayload {
        let (scenes, hydrated) = {
            let sessions = self.sessions.lock();
            match sessions.get(session_id) {
                Some((_, ctx)) => (
                    ctx.active_scenes.iter().cloned().collect::<Vec<_>>(),
                    ctx.hydrated_tools.clone(),
                ),
                None => (Vec::new(), HashSet::new()),
            }
        };
        let scene_refs: Vec<&str> = scenes.iter().map(String::as_str).collect();
        self.catalog
            .lock()
            .build_prompt_payload(&scene_refs, &hydrated)
    }

    /// Dispatches a tool call with progressive discovery support:
    /// - `tool_search`: BM25 searches deferred catalog.
    /// - `tool_describe`: retrieves full JSON schema and hydrates the tool for subsequent turns.
    /// - `tool_call` or direct tool: sanitizes untrusted args, enforces [`ApprovalLedger`],
    ///   and invokes `executor`.
    pub async fn dispatch_tool_call(
        &self,
        session_id: &str,
        tool_name: &str,
        raw_args: &Value,
        require_approval_for_tool: bool,
        executor: &dyn ToolExecutor,
    ) -> Result<ToolDispatchOutcome, EngineError> {
        let sanitized = sanitize_tool_arguments(raw_args);
        let clean = sanitized.value;
        let stripped = sanitized.stripped_fields;

        match tool_name.trim() {
            META_TOOL_SEARCH => {
                let query = clean.get("query").and_then(Value::as_str).ok_or_else(|| {
                    EngineError::InvalidMetaToolArgs {
                        name: META_TOOL_SEARCH.into(),
                        reason: "missing string field `query`".into(),
                    }
                })?;
                let limit = clean
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map(|n| (n as usize).clamp(1, 20))
                    .unwrap_or(8);
                let hits = self.catalog.lock().search(query, limit);
                return Ok(ToolDispatchOutcome {
                    tool_name: META_TOOL_SEARCH.into(),
                    result: json!({ "hits": hits }),
                    stripped_trust_fields: stripped,
                    hydrated_tool: None,
                });
            }
            META_TOOL_DESCRIBE => {
                let target_name = clean.get("name").and_then(Value::as_str).ok_or_else(|| {
                    EngineError::InvalidMetaToolArgs {
                        name: META_TOOL_DESCRIBE.into(),
                        reason: "missing string field `name`".into(),
                    }
                })?;
                let detail = self.catalog.lock().describe(target_name).ok_or_else(|| {
                    EngineError::UnknownTool {
                        name: target_name.to_string(),
                    }
                })?;
                self.with_session(session_id, |ctx| {
                    ctx.hydrated_tools.insert(detail.name.clone());
                });
                return Ok(ToolDispatchOutcome {
                    tool_name: META_TOOL_DESCRIBE.into(),
                    result: serde_json::to_value(&detail).unwrap_or(Value::Null),
                    stripped_trust_fields: stripped,
                    hydrated_tool: Some(detail.name),
                });
            }
            META_TOOL_CALL => {
                let target_name = clean.get("name").and_then(Value::as_str).ok_or_else(|| {
                    EngineError::InvalidMetaToolArgs {
                        name: META_TOOL_CALL.into(),
                        reason: "missing string field `name`".into(),
                    }
                })?;
                let inner_args = clean.get("arguments").cloned().unwrap_or_else(|| json!({}));
                return self
                    .execute_concrete_tool(
                        session_id,
                        target_name,
                        inner_args,
                        stripped,
                        require_approval_for_tool,
                        executor,
                    )
                    .await;
            }
            other => {
                return self
                    .execute_concrete_tool(
                        session_id,
                        other,
                        clean,
                        stripped,
                        require_approval_for_tool,
                        executor,
                    )
                    .await;
            }
        }
    }

    async fn execute_concrete_tool(
        &self,
        session_id: &str,
        target_name: &str,
        clean_args: Value,
        stripped: Vec<String>,
        require_approval: bool,
        executor: &dyn ToolExecutor,
    ) -> Result<ToolDispatchOutcome, EngineError> {
        let exists = self
            .catalog
            .lock()
            .resolve_call_target(target_name)
            .is_some();
        if !exists {
            return Err(EngineError::UnknownTool {
                name: target_name.to_string(),
            });
        }

        if require_approval {
            let cmd_opt = clean_args.get("command").and_then(Value::as_str);
            match self
                .approvals
                .check_and_consume(session_id, target_name, &clean_args, cmd_opt)
            {
                ApprovalCheckResult::RequiresApproval {
                    reason,
                    args_sha256,
                } => {
                    return Err(EngineError::ApprovalRequired {
                        name: target_name.to_string(),
                        args_sha256,
                        reason,
                    });
                }
                _ => {}
            }
        }

        let result = executor
            .execute(session_id, target_name, clean_args)
            .await
            .map_err(|reason| EngineError::ToolExecutionFailed {
                name: target_name.to_string(),
                reason,
            })?;

        Ok(ToolDispatchOutcome {
            tool_name: target_name.to_string(),
            result,
            stripped_trust_fields: stripped,
            hydrated_tool: None,
        })
    }

    /// Executes a validated multi-agent DAG plan with real concurrency, monotonic capability
    /// attenuation, `consumer_generation` fencing, typed [`AgentMailbox`] updates, and
    /// isolated [`WorkspaceLease`] acquisition:
    /// - `requires_write == false` -> [`WorkspaceManager::acquire_read_only_inherit`]
    /// - `requires_write == true` -> [`WorkspaceManager::acquire_git_worktree`] (or
    ///   [`WorkspaceManager::acquire_temp_sandbox`] when `workspace_root` is not a git repo)
    pub async fn run_dag(
        &self,
        run_id: impl Into<String>,
        specs: Vec<DagTaskSpec>,
        parent_capability: &CapabilityToken,
        workspace_root: &Path,
        worker_executor: Arc<dyn DagWorkerExecutor>,
    ) -> Result<DagRunReport, EngineError> {
        let run_id = run_id.into();
        let mut plan = DagExecutionPlan::build(&run_id, specs)?;
        let generation = plan.consumer_generation();
        self.mailbox.set_run_generation(&run_id, generation);

        let mut in_flight: JoinSet<(String, u64, Result<Value, String>)> = JoinSet::new();

        loop {
            if parent_capability.is_cancelled() {
                in_flight.abort_all();
                plan.cancel_remaining();
                break;
            }

            // Spawn all currently ready DAG nodes concurrently.
            let ready = plan.ready_task_ids();
            for task_id in ready {
                let task_gen = plan.mark_running(&task_id)?;
                let node =
                    plan.get_node(&task_id)
                        .cloned()
                        .ok_or_else(|| DagError::TaskNotFound {
                            task_id: task_id.clone(),
                        })?;

                let child_cap =
                    parent_capability.derive_child(&SubagentCapabilityRequest::default())?;

                let ws_root_owned = workspace_root.to_path_buf();
                let wt_root_owned = self.worktrees_root.clone();
                let slug = format!("{run_id}-{task_id}");
                let requires_write = node.requires_write;
                let preferred_branch = node.preferred_branch.clone();
                let lease = tokio::task::spawn_blocking(
                    move || -> Result<WorkspaceLease, WorkspaceError> {
                        if requires_write {
                            match WorkspaceManager::acquire_git_worktree(
                                &ws_root_owned,
                                &wt_root_owned,
                                &slug,
                                preferred_branch.as_deref(),
                                true,
                            ) {
                                Ok(wt_lease) => Ok(wt_lease),
                                Err(WorkspaceError::NotAGitRepository { .. }) => {
                                    WorkspaceManager::acquire_temp_sandbox(&slug)
                                }
                                Err(err) => Err(err),
                            }
                        } else {
                            WorkspaceManager::acquire_read_only_inherit(&ws_root_owned)
                        }
                    },
                )
                .await
                .map_err(|e| EngineError::ToolExecutionFailed {
                    name: "workspace_lease".into(),
                    reason: format!("blocking workspace task failed: {e}"),
                })??;

                let mut dep_outputs = BTreeMap::new();
                for dep in &node.dependencies {
                    if let Some(out) = plan.get_node(dep).and_then(|d| d.output.clone()) {
                        dep_outputs.insert(dep.clone(), out);
                    }
                }

                let _ = self.mailbox.send(
                    &run_id,
                    "coordinator",
                    &task_id,
                    task_gen,
                    MailboxMessageKind::TaskAssigned,
                    json!({ "workspace": lease.working_dir().to_string_lossy() }),
                );

                let ctx = DagWorkerContext {
                    run_id: run_id.clone(),
                    task: node,
                    consumer_generation: task_gen,
                    capability: child_cap,
                    workspace_lease: lease,
                    dependency_outputs: dep_outputs,
                };
                let exec_c = Arc::clone(&worker_executor);
                in_flight.spawn(async move {
                    let res = exec_c.execute_node(&ctx).await;
                    (task_id, task_gen, res)
                });
            }

            if in_flight.is_empty() {
                // Either all done or blocked by an upstream failure.
                if plan.has_failures() {
                    plan.cancel_remaining();
                }
                break;
            }

            let joined = tokio::select! {
                _ = parent_capability.cancel_token().cancelled() => {
                    in_flight.abort_all();
                    plan.cancel_remaining();
                    break;
                }
                next = in_flight.join_next() => next,
            };

            let Some(join_res) = joined else {
                break;
            };
            match join_res {
                Ok((task_id, task_gen, Ok(output))) => {
                    plan.complete_task(&task_id, task_gen, output.clone())?;
                    let _ = self.mailbox.send(
                        &run_id,
                        &task_id,
                        "coordinator",
                        task_gen,
                        MailboxMessageKind::Completed,
                        output,
                    );
                }
                Ok((task_id, task_gen, Err(err_msg))) => {
                    plan.fail_task(&task_id, task_gen, err_msg.clone())?;
                    let _ = self.mailbox.send(
                        &run_id,
                        &task_id,
                        "coordinator",
                        task_gen,
                        MailboxMessageKind::Failed,
                        json!({ "error": err_msg }),
                    );
                }
                Err(join_err) => {
                    plan.cancel_remaining();
                    let _ = self.mailbox.send(
                        &run_id,
                        "runtime",
                        "coordinator",
                        generation,
                        MailboxMessageKind::Failed,
                        json!({ "error": join_err.to_string() }),
                    );
                    break;
                }
            }
        }

        let mut node_statuses = BTreeMap::new();
        let mut node_outputs = BTreeMap::new();
        let mut node_errors = BTreeMap::new();
        for (id, node) in plan.nodes() {
            node_statuses.insert(id.clone(), node.status);
            if let Some(out) = &node.output {
                node_outputs.insert(id.clone(), out.clone());
            }
            if let Some(err) = &node.error {
                node_errors.insert(id.clone(), err.clone());
            }
        }

        let mailbox_messages = self.mailbox.drain_inbox(&run_id, "coordinator");
        Ok(DagRunReport {
            run_id,
            consumer_generation: plan.consumer_generation(),
            node_statuses,
            node_outputs,
            node_errors,
            mailbox_messages,
        })
    }
}

#[cfg(test)]
#[path = "runner_tests.rs"]
mod tests;
