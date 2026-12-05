//! Zero-Token Durable Workflow Execution Runtime (`DurableWorkflowEngine`).
//!
//! Architecture (Plan B):
//! - Runs `Trigger`, `Run` (ToolCall/MCP, HttpFetch, Transform, KvGet/KvSet/KvDedupe,
//!   ForEach, BrowserScript, Sleep, WaitEvent), and `Approval` with **0 LLM tokens**.
//! - Persists every completed node output to `FabushiStateDb` so runs survive restarts
//!   and resume cleanly after `Approval`, `Sleep`, `WaitEvent`, or mobile `HumanCheckpoint`.
//! - Supports optional `AiStep` nodes and **Zero-Token First, AI-on-Failure** self-healing
//!   proposals gated behind explicit approval.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use serde_json::{Map, Value, json};
use thiserror::Error;
use uuid::Uuid;

use crate::engine::runner::ToolExecutor;
use crate::storage::{FabushiStateDb, StorageError};
use crate::workflows::browser_bridge::{
    BrowserRouteError, ExecutionSurface, WorkflowBrowserBackend,
};
use crate::workflows::durable::{ResumeClaimFailure, WorkflowStateStore};
use crate::workflows::expr::{
    EvalContext, eval_predicate, redact_secrets_in_str, redact_secrets_in_value, resolve_template,
};
use crate::workflows::model::{
    DurableWorkflow, FlowNode, FlowNodeKind, SelfHealPatchProposal, TakeoverRequest,
    WorkflowRunReport, WorkflowRunState, WorkflowRunStatus,
};
use crate::workflows::ops::OpOutcome;

/// Errors produced by [`DurableWorkflowEngine`].
#[derive(Debug, Error)]
pub enum WorkflowEngineError {
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
    #[error("workflow run `{run_id}` not found")]
    RunNotFound { run_id: String },
    #[error("workflow run `{run_id}` belongs to workflow `{actual_workflow_id}`, not `{expected_workflow_id}`")]
    WorkflowMismatch {
        run_id: String,
        expected_workflow_id: String,
        actual_workflow_id: String,
    },
    #[error("workflow run `{run_id}` has invalid resume state: {reason}")]
    InvalidResumeState { run_id: String, reason: String },
    #[error("workflow run `{run_id}` is in terminal state `{status:?}` and cannot be resumed")]
    RunNotResumable {
        run_id: String,
        status: WorkflowRunStatus,
    },
    #[error("browser routing error: {0}")]
    BrowserRoute(#[from] BrowserRouteError),
    #[error("node `{node_id}` failed: {reason}")]
    NodeExecutionFailed { node_id: String, reason: String },
}

/// Pluggable HTTP client for `RunOp::HttpFetch` (production wires `SafeHttpClient`).
#[async_trait]
pub trait WorkflowHttpClient: Send + Sync {
    async fn fetch(
        &self,
        method: &str,
        url: &str,
        headers: &BTreeMap<String, String>,
        body: Option<&Value>,
    ) -> Result<Value, String>;
}

/// Pluggable secret lookup for `{{ $secrets.<key> }}` (production wires `SecretStore`).
pub trait WorkflowSecretResolver: Send + Sync {
    fn get_secret(&self, key: &str) -> Option<String>;
}

/// Output returned by an optional [`WorkflowAiDriver`] for `FlowNodeKind::AiStep`.
#[derive(Debug, Clone)]
pub struct AiStepOutcome {
    pub output: Value,
    pub tokens_used: u64,
}

/// Pluggable AI driver used ONLY for explicit `AiStep` nodes and `SelfHealPolicy` proposals.
#[async_trait]
pub trait WorkflowAiDriver: Send + Sync {
    async fn run_ai_step(
        &self,
        prompt: &str,
        model: Option<&str>,
        max_tokens: Option<u32>,
    ) -> Result<AiStepOutcome, String>;

    async fn propose_self_heal_patch(
        &self,
        workflow: &DurableWorkflow,
        failed_node: &FlowNode,
        error_summary: &str,
    ) -> Result<SelfHealPatchProposal, String>;
}

/// Zero-token durable workflow orchestrator integrating `FabushiStateDb`, `ToolExecutor` (MCP),
/// HTTP, cross-device `WorkflowBrowserBackend`, and optional AI self-healing.
pub struct DurableWorkflowEngine {
    pub(crate) store: WorkflowStateStore,
    pub(crate) tool_executor: Option<Arc<dyn ToolExecutor>>,
    pub(crate) http_client: Option<Arc<dyn WorkflowHttpClient>>,
    pub(crate) browser_backend: Option<Arc<dyn WorkflowBrowserBackend>>,
    secret_resolver: Option<Arc<dyn WorkflowSecretResolver>>,
    ai_driver: Option<Arc<dyn WorkflowAiDriver>>,
    pub(crate) has_remote_daemon: bool,
}

impl DurableWorkflowEngine {
    pub fn new(db: Arc<FabushiStateDb>) -> Self {
        Self {
            store: WorkflowStateStore::new(db),
            tool_executor: None,
            http_client: None,
            browser_backend: None,
            secret_resolver: None,
            ai_driver: None,
            has_remote_daemon: false,
        }
    }

    pub fn with_tool_executor(mut self, exec: Arc<dyn ToolExecutor>) -> Self {
        self.tool_executor = Some(exec);
        self
    }

    pub fn with_http_client(mut self, client: Arc<dyn WorkflowHttpClient>) -> Self {
        self.http_client = Some(client);
        self
    }

    pub fn with_browser_backend(mut self, backend: Arc<dyn WorkflowBrowserBackend>) -> Self {
        self.browser_backend = Some(backend);
        self
    }

    pub fn with_secret_resolver(mut self, resolver: Arc<dyn WorkflowSecretResolver>) -> Self {
        self.secret_resolver = Some(resolver);
        self
    }

    pub fn with_ai_driver(mut self, driver: Arc<dyn WorkflowAiDriver>) -> Self {
        self.ai_driver = Some(driver);
        self
    }

    pub fn with_remote_daemon_available(mut self, available: bool) -> Self {
        self.has_remote_daemon = available;
        self
    }

    pub fn state_store(&self) -> &WorkflowStateStore {
        &self.store
    }

    /// Starts a fresh durable workflow run on the specified [`ExecutionSurface`].
    pub async fn run(
        &self,
        workflow: &DurableWorkflow,
        trigger_payload: Value,
        surface: ExecutionSurface,
    ) -> Result<WorkflowRunReport, WorkflowEngineError> {
        let state = WorkflowRunState {
            run_id: format!("wfr_{}", Uuid::new_v4().simple()),
            workflow_id: workflow.workflow_id.clone(),
            status: WorkflowRunStatus::Running,
            trigger_payload,
            next_node_index: 0,
            step_outputs: BTreeMap::new(),
            skipped_nodes: Vec::new(),
            llm_tokens_used: 0,
            pending_takeover: None,
            pending_approval_reason: None,
            pending_event_key: None,
            resume_after_ms: None,
            last_error: None,
            self_heal_proposal: None,
            updated_at_ms: Utc::now().timestamp_millis(),
        };
        self.store.save_run(&state)?;
        self.execute_from_state(workflow, state, 0, surface).await
    }

    /// Atomically claims and resumes a paused durable workflow run (after `Approval`,
    /// `HumanCheckpoint` takeover, `Sleep`, or `WaitEvent`) without re-executing checkpointed
    /// nodes and without permitting duplicate execution under concurrent `resume()` calls.
    pub async fn resume(
        &self,
        workflow: &DurableWorkflow,
        run_id: &str,
        resume_payload: Value,
        surface: ExecutionSurface,
    ) -> Result<WorkflowRunReport, WorkflowEngineError> {
        let node_ids: Vec<String> = workflow.nodes.iter().map(|n| n.id.clone()).collect();
        let now_ms = Utc::now().timestamp_millis();
        let (state, replayed) = match self.store.claim_paused_run_for_resume(
            &workflow.workflow_id,
            run_id,
            &node_ids,
            resume_payload,
            now_ms,
        )? {
            Ok(claimed) => claimed,
            Err(ResumeClaimFailure::NotFound) => {
                return Err(WorkflowEngineError::RunNotFound {
                    run_id: run_id.to_string(),
                });
            }
            Err(ResumeClaimFailure::WorkflowMismatch { expected, actual }) => {
                return Err(WorkflowEngineError::WorkflowMismatch {
                    run_id: run_id.to_string(),
                    expected_workflow_id: expected,
                    actual_workflow_id: actual,
                });
            }
            Err(ResumeClaimFailure::NotResumable(status)) => {
                return Err(WorkflowEngineError::RunNotResumable {
                    run_id: run_id.to_string(),
                    status,
                });
            }
            Err(ResumeClaimFailure::OutOfBounds { index, node_count }) => {
                return Err(WorkflowEngineError::InvalidResumeState {
                    run_id: run_id.to_string(),
                    reason: format!(
                        "checkpoint node index {index} out of bounds for workflow with {node_count} nodes"
                    ),
                });
            }
        };

        self.execute_from_state(workflow, state, replayed, surface)
            .await
    }

    async fn execute_from_state(
        &self,
        workflow: &DurableWorkflow,
        mut state: WorkflowRunState,
        replayed_from_checkpoint: usize,
        surface: ExecutionSurface,
    ) -> Result<WorkflowRunReport, WorkflowEngineError> {
        let mut steps_executed = 0usize;
        let secret_fn = |key: &str| -> Option<String> {
            self.secret_resolver
                .as_ref()
                .and_then(|r| r.get_secret(key))
        };

        while state.next_node_index < workflow.nodes.len() {
            let node = &workflow.nodes[state.next_node_index];
            let kv_snap = self.store.kv_snapshot(&workflow.workflow_id)?;

            // Evaluate optional zero-token `when` guard predicate.
            if let Some(ref pred) = node.when {
                let empty_locals = BTreeMap::new();
                let ctx = EvalContext {
                    trigger: &state.trigger_payload,
                    steps: &state.step_outputs,
                    locals: &empty_locals,
                    kv: &kv_snap,
                    item: None,
                    secret_resolver: &secret_fn,
                };
                if !eval_predicate(pred, &ctx) {
                    state.skipped_nodes.push(node.id.clone());
                    state.next_node_index += 1;
                    state.updated_at_ms = Utc::now().timestamp_millis();
                    self.store.save_run(&state)?;
                    continue;
                }
            }

            let mut touched_secrets: Vec<String> = Vec::new();
            let step_outcome = self
                .execute_node(
                    workflow,
                    &state,
                    node,
                    &kv_snap,
                    surface,
                    &secret_fn,
                    &mut touched_secrets,
                )
                .await;

            match step_outcome {
                Ok(NodeOutcome::Completed { output, tokens_used }) => {
                    let safe_output = redact_secrets_in_value(&output, &touched_secrets);
                    state.step_outputs.insert(node.id.clone(), safe_output);
                    state.llm_tokens_used = state.llm_tokens_used.saturating_add(tokens_used);
                    state.next_node_index += 1;
                    state.updated_at_ms = Utc::now().timestamp_millis();
                    steps_executed += 1;
                    self.store.save_run(&state)?;
                }
                Ok(NodeOutcome::PauseApproval { reason }) => {
                    state.status = WorkflowRunStatus::PausedForApproval;
                    state.pending_approval_reason =
                        Some(redact_secrets_in_str(&reason, &touched_secrets));
                    state.updated_at_ms = Utc::now().timestamp_millis();
                    self.store.save_run(&state)?;
                    return Ok(build_report(
                        state,
                        steps_executed,
                        replayed_from_checkpoint,
                    ));
                }
                Ok(NodeOutcome::PauseTakeover(mut req)) => {
                    req.reason = redact_secrets_in_str(&req.reason, &touched_secrets);
                    req.page_url = req
                        .page_url
                        .map(|u| redact_secrets_in_str(&u, &touched_secrets));
                    req.remote_stream_hint = req
                        .remote_stream_hint
                        .map(|h| redact_secrets_in_str(&h, &touched_secrets));
                    state.status = WorkflowRunStatus::PausedForTakeover;
                    state.pending_takeover = Some(req);
                    state.updated_at_ms = Utc::now().timestamp_millis();
                    self.store.save_run(&state)?;
                    return Ok(build_report(
                        state,
                        steps_executed,
                        replayed_from_checkpoint,
                    ));
                }
                Ok(NodeOutcome::PauseSleep { duration_ms }) => {
                    let delta_ms = i64::try_from(duration_ms).unwrap_or(i64::MAX);
                    state.status = WorkflowRunStatus::PausedForSleep;
                    state.resume_after_ms = Some(
                        Utc::now()
                            .timestamp_millis()
                            .saturating_add(delta_ms),
                    );
                    state.updated_at_ms = Utc::now().timestamp_millis();
                    self.store.save_run(&state)?;
                    return Ok(build_report(
                        state,
                        steps_executed,
                        replayed_from_checkpoint,
                    ));
                }
                Ok(NodeOutcome::PauseEvent { event_key }) => {
                    state.status = WorkflowRunStatus::PausedForEvent;
                    state.pending_event_key =
                        Some(redact_secrets_in_str(&event_key, &touched_secrets));
                    state.updated_at_ms = Utc::now().timestamp_millis();
                    self.store.save_run(&state)?;
                    return Ok(build_report(
                        state,
                        steps_executed,
                        replayed_from_checkpoint,
                    ));
                }
                Err(raw_err) => {
                    let safe_err = redact_secrets_in_str(&raw_err, &touched_secrets);
                    state.status = WorkflowRunStatus::Failed;
                    state.last_error = Some(safe_err.clone());

                    // Zero-Token First, AI-on-Failure: propose a gated patch when enabled & budget > 0.
                    if workflow.self_heal.enabled
                        && workflow.self_heal.max_attempts > 0
                        && node.kind.is_zero_token()
                    {
                        if let Some(ref ai) = self.ai_driver {
                            match ai.propose_self_heal_patch(workflow, node, &safe_err).await {
                                Ok(mut proposal) => {
                                    proposal.requires_approval =
                                        workflow.self_heal.require_approval;
                                    proposal.error_summary = redact_secrets_in_str(
                                        &proposal.error_summary,
                                        &touched_secrets,
                                    );
                                    proposal.rationale = redact_secrets_in_str(
                                        &proposal.rationale,
                                        &touched_secrets,
                                    );
                                    state.llm_tokens_used = state
                                        .llm_tokens_used
                                        .saturating_add(proposal.llm_tokens_used);
                                    state.self_heal_proposal = Some(proposal);
                                }
                                Err(heal_err) => {
                                    let safe_heal_err =
                                        redact_secrets_in_str(&heal_err, &touched_secrets);
                                    tracing::warn!(
                                        run_id = %state.run_id,
                                        node_id = %node.id,
                                        error = %safe_heal_err,
                                        "self-heal patch proposal failed"
                                    );
                                    state.last_error = Some(format!(
                                        "{safe_err} (self-heal proposal failed: {safe_heal_err})"
                                    ));
                                }
                            }
                        }
                    }

                    state.updated_at_ms = Utc::now().timestamp_millis();
                    self.store.save_run(&state)?;
                    return Ok(build_report(
                        state,
                        steps_executed,
                        replayed_from_checkpoint,
                    ));
                }
            }
        }

        state.status = WorkflowRunStatus::Completed;
        state.updated_at_ms = Utc::now().timestamp_millis();
        self.store.save_run(&state)?;
        Ok(build_report(
            state,
            steps_executed,
            replayed_from_checkpoint,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_node(
        &self,
        workflow: &DurableWorkflow,
        state: &WorkflowRunState,
        node: &FlowNode,
        kv_snap: &BTreeMap<String, Value>,
        surface: ExecutionSurface,
        secret_fn: &(dyn Fn(&str) -> Option<String> + Sync),
        touched_secrets: &mut Vec<String>,
    ) -> Result<NodeOutcome, String> {
        match &node.kind {
            FlowNodeKind::Trigger { source } => Ok(NodeOutcome::Completed {
                output: json!({
                    "source": source,
                    "payload": state.trigger_payload,
                }),
                tokens_used: 0,
            }),
            FlowNodeKind::Approval { reason_template } => {
                let empty_locals = BTreeMap::new();
                let ctx = EvalContext {
                    trigger: &state.trigger_payload,
                    steps: &state.step_outputs,
                    locals: &empty_locals,
                    kv: kv_snap,
                    item: None,
                    secret_resolver: secret_fn,
                };
                let (reason, secrets) = resolve_template(reason_template, &ctx);
                touched_secrets.extend(secrets);
                Ok(NodeOutcome::PauseApproval { reason })
            }
            FlowNodeKind::AiStep {
                prompt_template,
                model,
                max_tokens,
            } => {
                let ai = self
                    .ai_driver
                    .as_ref()
                    .ok_or_else(|| "no WorkflowAiDriver configured for AiStep".to_string())?;
                let prompt = {
                    let empty_locals = BTreeMap::new();
                    let ctx = EvalContext {
                        trigger: &state.trigger_payload,
                        steps: &state.step_outputs,
                        locals: &empty_locals,
                        kv: kv_snap,
                        item: None,
                        secret_resolver: secret_fn,
                    };
                    let (prompt, secrets) = resolve_template(prompt_template, &ctx);
                    touched_secrets.extend(secrets);
                    prompt
                };
                let outcome = ai
                    .run_ai_step(&prompt, model.as_deref(), *max_tokens)
                    .await?;
                Ok(NodeOutcome::Completed {
                    output: outcome.output,
                    tokens_used: outcome.tokens_used,
                })
            }
            FlowNodeKind::Run {
                ops,
                max_loop_items,
            } => {
                let mut locals = BTreeMap::new();
                let mut kv_live = kv_snap.clone();
                let mut last_value = Value::Null;
                let mut remaining_op_budget = ops
                    .len()
                    .saturating_add((*max_loop_items).max(1).saturating_mul(16))
                    .min(100_000);

                for op in ops {
                    match self
                        .execute_run_op(
                            workflow,
                            state,
                            &node.id,
                            op,
                            *max_loop_items,
                            0,
                            &mut remaining_op_budget,
                            &mut locals,
                            &mut kv_live,
                            None,
                            surface,
                            secret_fn,
                            touched_secrets,
                        )
                        .await?
                    {
                        OpOutcome::Value(v) => last_value = v,
                        OpOutcome::PauseTakeover(req) => return Ok(NodeOutcome::PauseTakeover(req)),
                        OpOutcome::PauseSleep { duration_ms } => {
                            return Ok(NodeOutcome::PauseSleep { duration_ms });
                        }
                        OpOutcome::PauseEvent { event_key } => {
                            return Ok(NodeOutcome::PauseEvent { event_key });
                        }
                    }
                }

                let output = if locals.is_empty() {
                    last_value
                } else {
                    let mut obj = Map::with_capacity(locals.len() + 1);
                    for (k, v) in locals {
                        obj.insert(k, v);
                    }
                    if !obj.contains_key("result") {
                        obj.insert("result".to_string(), last_value);
                    }
                    Value::Object(obj)
                };

                Ok(NodeOutcome::Completed {
                    output,
                    tokens_used: 0,
                })
            }
        }
    }
}

enum NodeOutcome {
    Completed { output: Value, tokens_used: u64 },
    PauseApproval { reason: String },
    PauseTakeover(TakeoverRequest),
    PauseSleep { duration_ms: u64 },
    PauseEvent { event_key: String },
}

fn build_report(
    state: WorkflowRunState,
    steps_executed: usize,
    steps_replayed_from_checkpoint: usize,
) -> WorkflowRunReport {
    WorkflowRunReport {
        run_id: state.run_id,
        workflow_id: state.workflow_id,
        status: state.status,
        llm_tokens_used: state.llm_tokens_used,
        steps_executed,
        steps_skipped: state.skipped_nodes.len(),
        steps_replayed_from_checkpoint,
        step_outputs: state.step_outputs,
        pending_takeover: state.pending_takeover,
        pending_approval_reason: state.pending_approval_reason,
        pending_event_key: state.pending_event_key,
        resume_after_ms: state.resume_after_ms,
        error: state.last_error,
        self_heal_proposal: state.self_heal_proposal,
    }
}
