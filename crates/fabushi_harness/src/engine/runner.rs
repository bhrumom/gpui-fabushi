//! Unified Fabushi Agent Engine (`FabushiAgentEngine`) coordinating `opencode_core`
//! state machines, progressive two-tier `FabushiToolCatalog`, isolated `WorkspaceLease`
//! execution, and generation-fenced DAG multi-agent orchestration.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};
use thiserror::Error;
use tokio::task::JoinSet;

use crate::engine::dag::{
    AgentMailbox, DagError, DagExecutionPlan, DagTaskNode, DagTaskSpec, DagTaskStatus,
    MailboxMessage, MailboxMessageKind,
};
use crate::runtime_core::{
    Attempt, Delivery, HarnessTurnFence, LineReveal, LineRevealConfig, QueueEffect, QueueEvent,
    QueueMachine, QueuedPrompt, RunSignals, SessionRunState, StepTiming, Ticket,
    TurnTpsCalculator,
};
use crate::security::approval::{ApprovalCheckResult, ApprovalLedger, sanitize_tool_arguments};
use crate::security::capability::{
    CapabilityError, CapabilityToken, SubagentCapabilityRequest,
};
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
    async fn execute(&self, session_id: &str, tool_name: &str, args: Value) -> Result<Value, String>;
}

/// Outcome of dispatching a tool call (either a progressive meta-tool or a concrete tool).
#[derive(Debug, Clone, PartialEq)]
pub struct ToolDispatchOutcome {
    pub tool_name: String,
    pub result: Value,
    pub stripped_trust_fields: Vec<String>,
    pub hydrated_tool: Option<String>,
}

/// Per-session runtime state integrating `opencode_core` primitives and hydrated progressive tools.
pub struct SessionTurnContext {
    pub fence: HarnessTurnFence,
    pub queue: QueueMachine,
    pub reveal: LineReveal,
    pub step_timings: Vec<StepTiming>,
    pub active_scenes: HashSet<String>,
    pub hydrated_tools: HashSet<String>,
}

impl SessionTurnContext {
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            fence: HarnessTurnFence::new(session_id),
            queue: QueueMachine::new(),
            reveal: LineReveal::new(LineRevealConfig::default()),
            step_timings: Vec::new(),
            active_scenes: HashSet::new(),
            hydrated_tools: HashSet::new(),
        }
    }

    /// Enqueues a user prompt into `opencode_core::QueueMachine` and returns emitted effects.
    pub fn enqueue_prompt(
        &mut self,
        prompt_id: impl Into<String>,
        text: impl Into<String>,
        delivery: Delivery,
        now_ms: u64,
    ) -> Vec<QueueEffect> {
        let prompt = QueuedPrompt {
            id: prompt_id.into(),
            text: text.into(),
            delivery,
            agent: None,
            model: None,
            enqueued_at_ms: now_ms,
        };
        self.queue.step(QueueEvent::Enqueue { prompt, now_ms })
    }

    /// Marks the latest queue mutation attempt as succeeded.
    pub fn confirm_queue_mutation(&mut self, attempt: Attempt) -> Vec<QueueEffect> {
        self.queue.step(QueueEvent::MutationSucceeded { attempt })
    }

    /// Feeds a streamed assistant text delta into `LineReveal` and returns the safe visible slice.
    pub fn push_stream_delta(&mut self, delta: &str, dt_ms: f32) -> &str {
        self.reveal.push_delta(delta, Some(dt_ms));
        self.reveal.tick(dt_ms)
    }

    /// Computes accurate weighted tokens/sec across completed steps via `TurnTpsCalculator`.
    pub fn compute_turn_tps(&self) -> Option<f64> {
        TurnTpsCalculator::compute(&self.step_timings)
    }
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

/// Unified Fabushi Agent Engine coordinating sessions, progressive tool discovery,
/// security approvals, and isolated DAG multi-agent runs.
pub struct FabushiAgentEngine {
    catalog: Mutex<FabushiToolCatalog>,
    approvals: Arc<ApprovalLedger>,
    sessions: Mutex<HashMap<String, SessionTurnContext>>,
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

    /// Executes a closure against the session's [`SessionTurnContext`], creating it if absent.
    pub fn with_session<R, F>(&self, session_id: &str, f: F) -> R
    where
        F: FnOnce(&mut SessionTurnContext) -> R,
    {
        let mut sessions = self.sessions.lock();
        let ctx = sessions
            .entry(session_id.to_string())
            .or_insert_with(|| SessionTurnContext::new(session_id));
        f(ctx)
    }

    /// Starts a fenced turn using `opencode_core::AttemptCounter` + `SessionRunState`.
    pub fn start_session_turn(&self, session_id: &str, signals: RunSignals) -> Ticket<&'static str> {
        self.with_session(session_id, |ctx| ctx.fence.start_turn(signals))
    }

    /// Stops an active turn and invalidates all outstanding tickets for `session_id`.
    pub fn stop_session_turn(&self, session_id: &str, now_ms: u64) -> bool {
        self.with_session(session_id, |ctx| ctx.fence.request_stop(now_ms))
    }

    /// Returns the authoritative [`SessionRunState`] for `session_id`.
    pub fn session_state(&self, session_id: &str) -> SessionRunState {
        self.with_session(session_id, |ctx| ctx.fence.state().clone())
    }

    /// Builds the progressive two-tier prompt payload for `session_id`, injecting full JSON
    /// schemas ONLY for core tools, active scenes, and dynamically hydrated tools.
    pub fn build_session_tool_payload(&self, session_id: &str) -> ToolPromptPayload {
        let (scenes, hydrated) = self.with_session(session_id, |ctx| {
            (
                ctx.active_scenes.iter().cloned().collect::<Vec<_>>(),
                ctx.hydrated_tools.clone(),
            )
        });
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
                let query = clean
                    .get("query")
                    .and_then(Value::as_str)
                    .ok_or_else(|| EngineError::InvalidMetaToolArgs {
                        name: META_TOOL_SEARCH.into(),
                        reason: "missing string field `query`".into(),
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
                let target_name = clean
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| EngineError::InvalidMetaToolArgs {
                        name: META_TOOL_DESCRIBE.into(),
                        reason: "missing string field `name`".into(),
                    })?;
                let detail = self
                    .catalog
                    .lock()
                    .describe(target_name)
                    .ok_or_else(|| EngineError::UnknownTool {
                        name: target_name.to_string(),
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
                let target_name = clean
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| EngineError::InvalidMetaToolArgs {
                        name: META_TOOL_CALL.into(),
                        reason: "missing string field `name`".into(),
                    })?;
                let inner_args = clean
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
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
        let exists = self.catalog.lock().resolve_call_target(target_name).is_some();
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
                let node = plan
                    .get_node(&task_id)
                    .cloned()
                    .ok_or_else(|| DagError::TaskNotFound {
                        task_id: task_id.clone(),
                    })?;

                let child_cap =
                    parent_capability.derive_child(&SubagentCapabilityRequest::default())?;

                let lease = if node.requires_write {
                    let slug = format!("{run_id}-{task_id}");
                    match WorkspaceManager::acquire_git_worktree(
                        workspace_root,
                        &self.worktrees_root,
                        &slug,
                        node.preferred_branch.as_deref(),
                        true,
                    ) {
                        Ok(wt_lease) => wt_lease,
                        Err(WorkspaceError::NotAGitRepository { .. }) => {
                            WorkspaceManager::acquire_temp_sandbox(&slug)?
                        }
                        Err(err) => return Err(EngineError::Workspace(err)),
                    }
                } else {
                    WorkspaceManager::acquire_read_only_inherit(workspace_root)?
                };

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
mod tests {
    use super::*;
    use crate::tools::catalog::{ToolDefinition, ToolExposureTier, ToolSource};
    use crate::workspace::WorkspaceLeaseKind;
    use std::process::Command;

    struct EchoToolExecutor;

    #[async_trait]
    impl ToolExecutor for EchoToolExecutor {
        async fn execute(
            &self,
            _session_id: &str,
            tool_name: &str,
            args: Value,
        ) -> Result<Value, String> {
            Ok(json!({ "executed": tool_name, "args": args }))
        }
    }

    struct DiamondDagWorker;

    #[async_trait]
    impl DagWorkerExecutor for DiamondDagWorker {
        async fn execute_node(&self, ctx: &DagWorkerContext) -> Result<Value, String> {
            if ctx.task.requires_write {
                assert!(
                    matches!(ctx.workspace_lease.kind(), WorkspaceLeaseKind::GitWorktree { .. }),
                    "write task must receive an isolated GitWorktree lease"
                );
                let marker = ctx
                    .workspace_lease
                    .working_dir()
                    .join(format!("{}.txt", ctx.task.task_id));
                std::fs::write(&marker, format!("gen={}", ctx.consumer_generation))
                    .map_err(|e| e.to_string())?;
            } else {
                assert!(
                    matches!(ctx.workspace_lease.kind(), WorkspaceLeaseKind::ReadOnlyInherit { .. }),
                    "read-only task must receive ReadOnlyInherit lease"
                );
            }
            Ok(json!({
                "task_id": ctx.task.task_id,
                "working_dir": ctx.workspace_lease.working_dir().to_string_lossy(),
                "dep_count": ctx.dependency_outputs.len(),
            }))
        }
    }

    fn init_git_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("temp repo");
        for args in [
            vec!["init"],
            vec!["config", "user.email", "engine@fabushi.local"],
            vec!["config", "user.name", "Fabushi Engine"],
        ] {
            let status = Command::new("git")
                .current_dir(dir.path())
                .args(&args)
                .status()
                .expect("git cmd");
            assert!(status.success());
        }
        std::fs::write(dir.path().join("README.md"), "# Engine Test\n").expect("write");
        assert!(Command::new("git").current_dir(dir.path()).args(["add", "."]).status().expect("add").success());
        assert!(Command::new("git").current_dir(dir.path()).args(["commit", "-m", "init"]).status().expect("commit").success());
        dir
    }

    #[tokio::test]
    async fn engine_integrates_opencode_core_and_progressive_tool_discovery() {
        let wt_dir = tempfile::tempdir().expect("wt");
        let mut catalog = FabushiToolCatalog::new();
        catalog
            .register(ToolDefinition {
                name: "sql_migrate".into(),
                short_summary: "Run database schema migration".into(),
                description: "Executes pending SQLite schema migrations safely".into(),
                parameters_schema: json!({"type": "object", "properties": {"version": {"type": "integer"}}}),
                tags: vec!["sql".into(), "database".into()],
                tier: ToolExposureTier::Deferred,
                source: ToolSource::Builtin,
                concurrency_safe: false,
            })
            .expect("register");

        let approvals = Arc::new(ApprovalLedger::new());
        let engine = FabushiAgentEngine::new(catalog, Arc::clone(&approvals), wt_dir.path());

        // 1. opencode_core Attempt + QueueMachine + LineReveal + TurnTpsCalculator integration.
        let _ticket = engine.start_session_turn("sess-1", RunSignals { thinking: true, ..Default::default() });
        let tps = engine.with_session("sess-1", |ctx| {
            let effects = ctx.enqueue_prompt("p1", "Follow up", Delivery::Queue, 1_000);
            assert!(!effects.is_empty());
            let attempt = ctx.queue.current_attempt();
            ctx.confirm_queue_mutation(attempt);
            assert_eq!(ctx.queue.items().len(), 1);

            ctx.reveal.start_message("msg-1", "", false);
            let _ = ctx.push_stream_delta("Hello **Fabushi**", 50.0);
            ctx.reveal.finish();
            assert_eq!(ctx.reveal.tick(100.0), "Hello **Fabushi**");

            ctx.step_timings.push(StepTiming {
                output_tokens: 100,
                first_token_ms: Some(1_000),
                streamed_ms: Some(3_000),
                finished: true,
            });
            ctx.compute_turn_tps()
        });
        assert!((tps.expect("tps") - 50.0).abs() < 1e-6);

        // 2. Progressive two-tier tool discovery: initially deferred, hydrated after tool_describe.
        let before = engine.build_session_tool_payload("sess-1");
        assert!(!before.direct_schemas.iter().any(|s| s.name == "sql_migrate"));

        let exec = EchoToolExecutor;
        let search_out = engine
            .dispatch_tool_call("sess-1", META_TOOL_SEARCH, &json!({"query": "database migration"}), false, &exec)
            .await
            .expect("search");
        assert_eq!(search_out.result["hits"][0]["name"], "sql_migrate");

        let desc_out = engine
            .dispatch_tool_call("sess-1", META_TOOL_DESCRIBE, &json!({"name": "sql_migrate"}), false, &exec)
            .await
            .expect("describe");
        assert_eq!(desc_out.hydrated_tool.as_deref(), Some("sql_migrate"));

        let after = engine.build_session_tool_payload("sess-1");
        assert!(after.direct_schemas.iter().any(|s| s.name == "sql_migrate"));

        // 3. tool_call requires approval when gated, then succeeds once approved.
        let call_args = json!({"name": "sql_migrate", "arguments": {"version": 2}, "approveNode": true});
        assert!(matches!(
            engine.dispatch_tool_call("sess-1", META_TOOL_CALL, &call_args, true, &exec).await,
            Err(EngineError::ApprovalRequired { .. })
        ));
        approvals.grant_once("sess-1", "sql_migrate", &json!({"version": 2}));
        let call_out = engine
            .dispatch_tool_call("sess-1", META_TOOL_CALL, &call_args, true, &exec)
            .await
            .expect("approved call");
        assert_eq!(call_out.result["executed"], "sql_migrate");
        assert_eq!(call_out.stripped_trust_fields, vec!["approveNode".to_string()]);
    }

    #[tokio::test]
    async fn diamond_dag_executes_with_isolated_git_worktrees_and_mailbox() {
        let repo = init_git_repo();
        let wt_root = tempfile::tempdir().expect("wt root");
        let engine = FabushiAgentEngine::new(
            FabushiToolCatalog::new(),
            Arc::new(ApprovalLedger::new()),
            wt_root.path(),
        );
        let root_cap = CapabilityToken::new_root(["read", "write"], 3, false, None, repo.path());

        let specs = vec![
            DagTaskSpec {
                task_id: "inspect".into(),
                title: "Read repo".into(),
                dependencies: vec![],
                requires_write: false,
                preferred_branch: None,
                payload: Value::Null,
            },
            DagTaskSpec {
                task_id: "writer-a".into(),
                title: "Edit branch A".into(),
                dependencies: vec!["inspect".into()],
                requires_write: true,
                preferred_branch: None,
                payload: Value::Null,
            },
            DagTaskSpec {
                task_id: "writer-b".into(),
                title: "Edit branch B".into(),
                dependencies: vec!["inspect".into()],
                requires_write: true,
                preferred_branch: None,
                payload: Value::Null,
            },
            DagTaskSpec {
                task_id: "verify".into(),
                title: "Verify combined".into(),
                dependencies: vec!["writer-a".into(), "writer-b".into()],
                requires_write: false,
                preferred_branch: None,
                payload: Value::Null,
            },
        ];

        let report = engine
            .run_dag("dag-diamond", specs, &root_cap, repo.path(), Arc::new(DiamondDagWorker))
            .await
            .expect("run dag");

        assert_eq!(report.node_statuses.len(), 4);
        assert!(report.node_statuses.values().all(|&s| s == DagTaskStatus::Completed));
        assert_eq!(report.node_outputs["verify"]["dep_count"], 2);
        // Parallel write tasks received distinct isolated worktree paths.
        assert_ne!(
            report.node_outputs["writer-a"]["working_dir"],
            report.node_outputs["writer-b"]["working_dir"]
        );
        assert_eq!(report.mailbox_messages.len(), 4);
    }
}
