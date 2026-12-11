//! Zero-Token Durable Workflow Execution Runtime (`DurableWorkflowEngine`).
//!
//! Architecture (Plan B):
//! - Runs `Trigger`, `Run` (ToolCall/MCP, HttpFetch, Transform, KvGet/KvSet/KvDedupe,
//!   ForEach, BrowserScript, ShellScript, Sleep, WaitEvent), and `Approval` with **0 LLM tokens**.
//! - Persists every completed node output & [`NodeExecutionTrace`] to `FabushiStateDb`
//!   so runs survive restarts and resume cleanly after `Approval`, `Sleep`, `WaitEvent`,
//!   or `HumanCheckpoint` takeover.
//! - Supports per-node retries, backoff, wall-clock timeouts, `NodeErrorPolicy`, dry-run mode,
//!   strict zero-token enforcement, and optional gated AI self-healing.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::storage::FabushiStateDb;
use crate::workflows::browser_bridge::ExecutionSurface;
use crate::workflows::durable::{
    ResumeClaimFailure, ResumeClaimOutcome, WorkflowBootRecoveryReport, WorkflowStateStore,
};
pub use crate::workflows::dynamic_backends::{
    AiStepOutcome, AiStepRequest, WorkflowAiDriver, WorkflowEngineError, WorkflowHttpClient,
    WorkflowSecretResolver,
};
use crate::workflows::dynamic_backends::WorkflowBackendSlots;
use crate::workflows::expr::{
    EvalContext, eval_predicate, redact_secrets_in_str, redact_secrets_in_value, resolve_template,
};
use crate::workflows::model::{
    DurableWorkflow, FlowNode, FlowNodeKind, NodeErrorPolicy, ResumeDecision, TakeoverRequest,
    WorkflowRunOptions, WorkflowRunReport, WorkflowRunState, WorkflowRunStatus,
};
use crate::workflows::ops::{OpOutcome, RunNodeTelemetry};
use crate::workflows::plugin_bridge::{
    ACTIVE_PLUGIN_CALL_CONTEXT, MAX_PLUGIN_INVOKE_DEPTH, PluginCallContext,
    active_plugin_call_context,
};
use crate::workflows::trace::{
    apply_skipped_run_outcome, build_report, make_completed_trace, make_continued_error_output,
    make_error_takeover_request, make_error_trace, make_paused_trace, make_skipped_trace,
    maybe_attach_self_heal_proposal,
};

/// Zero-token durable workflow orchestrator integrating `FabushiStateDb`, `ToolExecutor` (MCP),
/// HTTP, cross-device `WorkflowBrowserBackend`, zero-token `WorkflowComputerBackend`, managed
/// scripts, headless WASM plugins, installed `.zip` plugin invocation, and optional AI
/// reasoning/self-healing via late-bindable slots.
#[derive(Clone)]
pub struct DurableWorkflowEngine {
    pub(crate) store: WorkflowStateStore,
    pub(crate) backends: WorkflowBackendSlots,
    pub(crate) managed_scripts_root: Option<PathBuf>,
}

impl DurableWorkflowEngine {
    pub fn new(db: Arc<FabushiStateDb>) -> Self {
        Self {
            store: WorkflowStateStore::new(db),
            backends: WorkflowBackendSlots::new(),
            managed_scripts_root: None,
        }
    }

    pub fn state_store(&self) -> &WorkflowStateStore {
        &self.store
    }

    /// Runs startup crash recovery for stale `Running` workflow runs and returns paused sleep runs.
    pub fn recover_on_boot(&self) -> Result<WorkflowBootRecoveryReport, WorkflowEngineError> {
        let now_ms = Utc::now().timestamp_millis();
        Ok(self.store.recover_interrupted_runs(now_ms)?)
    }

    /// Starts a fresh durable workflow run on the specified [`ExecutionSurface`].
    pub async fn run(
        &self,
        workflow: &DurableWorkflow,
        trigger_payload: Value,
        surface: ExecutionSurface,
    ) -> Result<WorkflowRunReport, WorkflowEngineError> {
        self.run_with_options(
            workflow,
            WorkflowRunOptions {
                inputs: trigger_payload,
                surface,
                ..WorkflowRunOptions::default()
            },
        )
        .await
    }

    /// Starts a fresh durable workflow run with explicit [`WorkflowRunOptions`] (`dry_run`,
    /// `trigger_source`, `strict_zero_token`, `owner_*`, `target_chat_id`, `inputs`, `surface`).
    pub async fn run_with_options(
        &self,
        workflow: &DurableWorkflow,
        opts: WorkflowRunOptions,
    ) -> Result<WorkflowRunReport, WorkflowEngineError> {
        let inherited = active_plugin_call_context();
        self.run_with_plugin_context(workflow, opts, inherited)
            .await
    }

    /// Executes a workflow run under an explicit nested [`PluginCallContext`] enforcing
    /// [`MAX_PLUGIN_INVOKE_DEPTH`] and cycle detection across `RunOp::PluginInvoke` chains.
    pub(crate) async fn run_with_plugin_context(
        &self,
        workflow: &DurableWorkflow,
        opts: WorkflowRunOptions,
        mut call_ctx: PluginCallContext,
    ) -> Result<WorkflowRunReport, WorkflowEngineError> {
        if call_ctx.depth > MAX_PLUGIN_INVOKE_DEPTH {
            return Err(WorkflowEngineError::NodeExecutionFailed {
                node_id: "plugin_invoke".to_string(),
                reason: format!(
                    "plugin invoke max depth exceeded ({} > {MAX_PLUGIN_INVOKE_DEPTH})",
                    call_ctx.depth
                ),
            });
        }
        if call_ctx.depth > 0
            && call_ctx
                .visited_workflow_ids
                .iter()
                .any(|id| id == &workflow.workflow_id)
        {
            return Err(WorkflowEngineError::NodeExecutionFailed {
                node_id: "plugin_invoke".to_string(),
                reason: format!(
                    "plugin invoke cycle detected: workflow `{}` is already active in call chain {:?}",
                    workflow.workflow_id, call_ctx.visited_workflow_ids
                ),
            });
        }
        if !call_ctx
            .visited_workflow_ids
            .iter()
            .any(|id| id == &workflow.workflow_id)
        {
            call_ctx.visited_workflow_ids.push(workflow.workflow_id.clone());
        }
        let effective_strict = opts.strict_zero_token || call_ctx.strict_zero_token;
        call_ctx.strict_zero_token = effective_strict;

        let opts_owner = opts
            .owner_user_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if call_ctx.depth > 0 {
            if let (Some(caller_uid), Some(target_uid)) =
                (call_ctx.owner_user_id.as_deref(), opts_owner.as_deref())
            {
                if caller_uid != target_uid {
                    return Err(WorkflowEngineError::NodeExecutionFailed {
                        node_id: "plugin_invoke".to_string(),
                        reason: format!(
                            "cross-tenant plugin execution forbidden: caller `{caller_uid}` cannot invoke workflow owned by `{target_uid}`"
                        ),
                    });
                }
            }
        }
        let effective_owner_user_id = opts_owner.or_else(|| call_ctx.owner_user_id.clone());
        call_ctx.owner_user_id = effective_owner_user_id.clone();

        let now_ms = Utc::now().timestamp_millis();
        let state = WorkflowRunState {
            run_id: format!("wfr_{}", Uuid::new_v4().simple()),
            workflow_id: workflow.workflow_id.clone(),
            status: WorkflowRunStatus::Running,
            trigger_payload: opts.inputs,
            dry_run: opts.dry_run,
            trigger_source: opts.trigger_source,
            strict_zero_token: effective_strict,
            owner_bot_id: opts.owner_bot_id,
            owner_user_id: effective_owner_user_id,
            target_chat_id: opts.target_chat_id,
            next_node_index: 0,
            resume_browser_step_index: None,
            step_outputs: BTreeMap::new(),
            skipped_nodes: Vec::new(),
            traces: Vec::new(),
            llm_tokens_used: 0,
            pending_takeover: None,
            pending_approval_reason: None,
            pending_event_key: None,
            resume_after_ms: None,
            last_error: None,
            self_heal_proposal: None,
            started_at_ms: now_ms,
            finished_at_ms: None,
            updated_at_ms: now_ms,
        };
        self.store.save_run(&state)?;
        ACTIVE_PLUGIN_CALL_CONTEXT
            .scope(
                call_ctx,
                self.execute_from_state(workflow, state, 0, opts.surface),
            )
            .await
    }

    /// Atomically claims and resumes a paused durable workflow run (backward-compatible helper).
    pub async fn resume(
        &self,
        workflow: &DurableWorkflow,
        run_id: &str,
        resume_payload: Value,
        surface: ExecutionSurface,
    ) -> Result<WorkflowRunReport, WorkflowEngineError> {
        self.resume_with_decision(
            workflow,
            run_id,
            ResumeDecision::Approve {
                payload: resume_payload,
            },
            surface,
        )
        .await
    }

    /// Atomically claims and resumes (or rejects) a paused durable workflow run according to [`ResumeDecision`].
    pub async fn resume_with_decision(
        &self,
        workflow: &DurableWorkflow,
        run_id: &str,
        decision: ResumeDecision,
        surface: ExecutionSurface,
    ) -> Result<WorkflowRunReport, WorkflowEngineError> {
        let node_ids: Vec<String> = workflow.nodes.iter().map(|n| n.id.clone()).collect();
        let now_ms = Utc::now().timestamp_millis();
        let claim = match self.store.claim_paused_run_for_resume_decision(
            &workflow.workflow_id,
            run_id,
            &node_ids,
            decision,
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

        match claim {
            ResumeClaimOutcome::Rejected { state, replayed } => Ok(build_report(state, 0, replayed)),
            ResumeClaimOutcome::Continue { state, replayed } => {
                self.execute_from_state(workflow, state, replayed, surface)
                    .await
            }
        }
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
            self.backends
                .secret_resolver()
                .and_then(|r| r.get_secret(key))
        };

        while state.next_node_index < workflow.nodes.len() {
            let node = &workflow.nodes[state.next_node_index];
            let kv_snap = self.store.kv_snapshot(&workflow.workflow_id)?;
            let node_start_ms = Utc::now().timestamp_millis();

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
                    let now_ms = Utc::now().timestamp_millis();
                    state.skipped_nodes.push(node.id.clone());
                    state
                        .traces
                        .push(make_skipped_trace(node, node_start_ms, now_ms));
                    state.next_node_index += 1;
                    state.resume_browser_step_index = None;
                    state.updated_at_ms = now_ms;
                    self.store.save_run(&state)?;
                    continue;
                }
            }

            let mut touched_secrets: Vec<String> = Vec::new();
            let (final_outcome, attempts, telemetry) = self
                .execute_node_with_retry(
                    workflow,
                    &state,
                    node,
                    &kv_snap,
                    surface,
                    &secret_fn,
                    &mut touched_secrets,
                )
                .await;
            let node_end_ms = Utc::now().timestamp_millis();

            match final_outcome {
                Ok(NodeOutcome::Completed {
                    output,
                    tokens_used,
                }) => {
                    let safe_output = redact_secrets_in_value(&output, &touched_secrets);
                    state.traces.push(make_completed_trace(
                        node,
                        node_start_ms,
                        node_end_ms,
                        attempts,
                        telemetry,
                        safe_output.clone(),
                        tokens_used,
                    ));
                    state.step_outputs.insert(node.id.clone(), safe_output);
                    state.llm_tokens_used = state.llm_tokens_used.saturating_add(tokens_used);
                    state.next_node_index += 1;
                    state.resume_browser_step_index = None;
                    state.updated_at_ms = node_end_ms;
                    steps_executed += 1;
                    self.store.save_run(&state)?;
                }
                Ok(NodeOutcome::SkippedRun { reason, output }) => {
                    let safe_reason = redact_secrets_in_str(&reason, &touched_secrets);
                    let safe_output = redact_secrets_in_value(&output, &touched_secrets);
                    apply_skipped_run_outcome(&mut state, node, node_start_ms, node_end_ms, attempts, telemetry, safe_reason, safe_output);
                    self.store.save_run(&state)?;
                    return Ok(build_report(state, steps_executed, replayed_from_checkpoint));
                }
                Ok(NodeOutcome::PauseApproval { reason }) => {
                    let safe_reason = redact_secrets_in_str(&reason, &touched_secrets);
                    state.status = WorkflowRunStatus::PausedForApproval;
                    state.pending_approval_reason = Some(safe_reason.clone());
                    state.traces.push(make_paused_trace(
                        node,
                        "paused_approval",
                        node_start_ms,
                        node_end_ms,
                        attempts,
                        telemetry,
                        None,
                        safe_reason,
                        None,
                    ));
                    state.updated_at_ms = node_end_ms;
                    self.store.save_run(&state)?;
                    return Ok(build_report(state, steps_executed, replayed_from_checkpoint));
                }
                Ok(NodeOutcome::PauseTakeover(mut req)) => {
                    req.reason = redact_secrets_in_str(&req.reason, &touched_secrets);
                    req.page_url = req
                        .page_url
                        .map(|u| redact_secrets_in_str(&u, &touched_secrets));
                    req.remote_stream_hint = req
                        .remote_stream_hint
                        .map(|h| redact_secrets_in_str(&h, &touched_secrets));
                    state.traces.push(make_paused_trace(
                        node,
                        "paused_takeover",
                        node_start_ms,
                        node_end_ms,
                        attempts,
                        telemetry,
                        req.screenshot_path.clone(),
                        req.reason.clone(),
                        None,
                    ));
                    state.status = WorkflowRunStatus::PausedForTakeover;
                    state.pending_takeover = Some(req);
                    state.updated_at_ms = node_end_ms;
                    self.store.save_run(&state)?;
                    return Ok(build_report(state, steps_executed, replayed_from_checkpoint));
                }
                Ok(NodeOutcome::PauseSleep { duration_ms }) => {
                    let delta_ms = i64::try_from(duration_ms).unwrap_or(i64::MAX);
                    state.status = WorkflowRunStatus::PausedForSleep;
                    state.resume_after_ms = Some(node_end_ms.saturating_add(delta_ms));
                    state.traces.push(make_paused_trace(
                        node,
                        "paused_sleep",
                        node_start_ms,
                        node_end_ms,
                        attempts,
                        telemetry,
                        None,
                        format!("sleeping for {duration_ms}ms"),
                        None,
                    ));
                    state.updated_at_ms = node_end_ms;
                    self.store.save_run(&state)?;
                    return Ok(build_report(state, steps_executed, replayed_from_checkpoint));
                }
                Ok(NodeOutcome::PauseEvent { event_key }) => {
                    let safe_key = redact_secrets_in_str(&event_key, &touched_secrets);
                    state.status = WorkflowRunStatus::PausedForEvent;
                    state.pending_event_key = Some(safe_key.clone());
                    state.traces.push(make_paused_trace(
                        node,
                        "paused_event",
                        node_start_ms,
                        node_end_ms,
                        attempts,
                        telemetry,
                        None,
                        format!("waiting for event `{safe_key}`"),
                        None,
                    ));
                    state.updated_at_ms = node_end_ms;
                    self.store.save_run(&state)?;
                    return Ok(build_report(state, steps_executed, replayed_from_checkpoint));
                }
                Err(raw_err) => {
                    let safe_err = redact_secrets_in_str(&raw_err, &touched_secrets);
                    match node.on_error {
                        NodeErrorPolicy::Continue => {
                            let err_output = make_continued_error_output(&safe_err);
                            state.traces.push(make_error_trace(
                                node,
                                "continued_after_error",
                                node_start_ms,
                                node_end_ms,
                                attempts,
                                telemetry,
                                Some(err_output.clone()),
                                safe_err,
                            ));
                            state.step_outputs.insert(node.id.clone(), err_output);
                            state.next_node_index += 1;
                            state.resume_browser_step_index = None;
                            state.updated_at_ms = node_end_ms;
                            steps_executed += 1;
                            self.store.save_run(&state)?;
                        }
                        NodeErrorPolicy::PauseForHuman => {
                            let req = make_error_takeover_request(
                                &state,
                                node,
                                &safe_err,
                                telemetry.screenshot_path.clone(),
                            );
                            state.traces.push(make_paused_trace(
                                node,
                                "paused_takeover",
                                node_start_ms,
                                node_end_ms,
                                attempts,
                                telemetry,
                                None,
                                req.reason.clone(),
                                Some(safe_err),
                            ));
                            state.status = WorkflowRunStatus::PausedForTakeover;
                            state.pending_takeover = Some(req);
                            state.updated_at_ms = node_end_ms;
                            self.store.save_run(&state)?;
                            return Ok(build_report(state, steps_executed, replayed_from_checkpoint));
                        }
                        NodeErrorPolicy::Fail => {
                            state.status = WorkflowRunStatus::Failed;
                            state.last_error = Some(safe_err.clone());
                            state.traces.push(make_error_trace(
                                node,
                                "failed",
                                node_start_ms,
                                node_end_ms,
                                attempts,
                                telemetry,
                                None,
                                safe_err.clone(),
                            ));
                            let ai_driver = self.backends.ai_driver();
                            maybe_attach_self_heal_proposal(
                                ai_driver.as_deref(),
                                workflow,
                                node,
                                &mut state,
                                &safe_err,
                                &touched_secrets,
                            )
                            .await;
                            state.finished_at_ms = Some(node_end_ms);
                            state.updated_at_ms = node_end_ms;
                            self.store.save_run(&state)?;
                            return Ok(build_report(state, steps_executed, replayed_from_checkpoint));
                        }
                    }
                }
            }
        }

        let finished_ms = Utc::now().timestamp_millis();
        state.status = WorkflowRunStatus::Completed;
        state.finished_at_ms = Some(finished_ms);
        state.updated_at_ms = finished_ms;
        self.store.save_run(&state)?;
        Ok(build_report(state, steps_executed, replayed_from_checkpoint))
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_node_with_retry(
        &self,
        workflow: &DurableWorkflow,
        state: &WorkflowRunState,
        node: &FlowNode,
        kv_snap: &BTreeMap<String, Value>,
        surface: ExecutionSurface,
        secret_fn: &(dyn Fn(&str) -> Option<String> + Sync),
        touched_secrets: &mut Vec<String>,
    ) -> (Result<NodeOutcome, String>, u32, RunNodeTelemetry) {
        let max_attempts = node.retry_max.saturating_add(1).min(10);
        let mut attempts = 0u32;
        let mut telemetry = RunNodeTelemetry::default();
        let mut final_outcome: Result<NodeOutcome, String> =
            Err("node did not execute".to_string());

        for attempt in 1..=max_attempts {
            attempts = attempt;
            telemetry = RunNodeTelemetry::default();
            let exec_fut = self.execute_node(
                workflow,
                state,
                node,
                kv_snap,
                surface,
                secret_fn,
                touched_secrets,
                &mut telemetry,
            );
            let step_outcome = match node.timeout_ms {
                Some(ms) if ms > 0 => {
                    match tokio::time::timeout(Duration::from_millis(ms), exec_fut).await {
                        Ok(res) => res,
                        Err(_) => Err(format!("node `{}` timed out after {ms}ms", node.id)),
                    }
                }
                _ => exec_fut.await,
            };

            match step_outcome {
                Ok(ok) => {
                    final_outcome = Ok(ok);
                    break;
                }
                Err(err) => {
                    final_outcome = Err(err);
                    if attempt < max_attempts && node.retry_backoff_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(
                            node.retry_backoff_ms.min(60_000),
                        ))
                        .await;
                    }
                }
            }
        }
        (final_outcome, attempts, telemetry)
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
        telemetry: &mut RunNodeTelemetry,
    ) -> Result<NodeOutcome, String> {
        match &node.kind {
            FlowNodeKind::Trigger { source } => Ok(NodeOutcome::Completed {
                output: json!({
                    "source": source,
                    "trigger_source": state.trigger_source,
                    "dry_run": state.dry_run,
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
                bound_plugin_app_ids,
                bound_plugin_automation_id,
            } => {
                if state.strict_zero_token {
                    return Err(
                        "AiStep is forbidden during strict zero-token workflow execution"
                            .to_string(),
                    );
                }
                let ai = self
                    .backends
                    .ai_driver()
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
                let req = AiStepRequest {
                    prompt,
                    model: model.clone(),
                    max_tokens: *max_tokens,
                    workflow_id: workflow.workflow_id.clone(),
                    workflow_name: workflow.name.clone(),
                    run_id: state.run_id.clone(),
                    node_id: node.id.clone(),
                    owner_bot_id: state.owner_bot_id.clone(),
                    owner_user_id: state.owner_user_id.clone(),
                    target_chat_id: state.target_chat_id,
                    trigger_source: state.trigger_source.clone(),
                    dry_run: state.dry_run,
                    inputs: state.trigger_payload.clone(),
                    bound_plugin_app_ids: bound_plugin_app_ids.clone(),
                    bound_plugin_automation_id: bound_plugin_automation_id.clone(),
                };
                let outcome = ai.run_ai_step_with_request(&req).await?;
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
                            telemetry,
                        )
                        .await?
                    {
                        OpOutcome::Value(v) => last_value = v,
                        OpOutcome::SkipRun { reason, output } => {
                            return Ok(NodeOutcome::SkippedRun { reason, output });
                        }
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
                    tokens_used: telemetry.tokens_used,
                })
            }
        }
    }
}

enum NodeOutcome {
    Completed { output: Value, tokens_used: u64 },
    SkippedRun { reason: String, output: Value },
    PauseApproval { reason: String },
    PauseTakeover(TakeoverRequest),
    PauseSleep { duration_ms: u64 },
    PauseEvent { event_key: String },
}
