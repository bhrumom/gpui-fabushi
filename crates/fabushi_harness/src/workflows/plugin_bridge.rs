//! First-class `.zip` Plugin App invocation bridge (`WorkflowPluginBackend`) for multi-step Workflows.
//!
//! Enables `RunOp::PluginInvoke` nodes to compose installed `.zip` plugin automations (pure scripts,
//! browser/computer scripts, or headless WASM) with deterministic upstream payload forwarding,
//! `0`/`10`/`20` outcome parity, and fail-closed cycle/depth protection (`MAX_PLUGIN_INVOKE_DEPTH`).

use std::collections::BTreeMap;
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::workflows::browser_bridge::ExecutionSurface;
use crate::workflows::expr::{EvalContext, resolve_template};
use crate::workflows::model::{
    DurableWorkflow, TakeoverRequest, WorkflowRunOptions, WorkflowRunReport, WorkflowRunState,
    WorkflowRunStatus,
};
use crate::workflows::ops::{OpOutcome, RunNodeTelemetry};
use crate::workflows::runtime::DurableWorkflowEngine;
use crate::workflows::script_protocol::AUTOMATION_PROTOCOL_VERSION;
use crate::workflows::script_store::validate_managed_segment;
use crate::workflows::service::FabushiWorkflowService;
use crate::workflows::service_types::summarize_workflow_report;
use crate::workflows::store::{WorkflowRecord, WorkflowRegistry};

/// Maximum nested `RunOp::PluginInvoke` call depth permitted before failing closed.
pub const MAX_PLUGIN_INVOKE_DEPTH: u8 = 4;

fn default_notify_true() -> bool {
    true
}

/// Request payload dispatched to [`WorkflowPluginBackend::invoke_plugin`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginInvokeRequest {
    pub run_id: String,
    pub workflow_id: String,
    pub node_id: String,
    pub app_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation_id: Option<String>,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    #[serde(default)]
    pub upstream_payload: Value,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub surface: ExecutionSurface,
    #[serde(default)]
    pub depth: u8,
    #[serde(default)]
    pub visited_workflow_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_user_id: Option<String>,
}

/// Structured outcome returned by a plugin invocation (`0`/`10`/`20` parity with scripts & WASM).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PluginInvokeOutcome {
    /// Completed normally (equivalent to script exit `0`; delivers output unless `notify == false`).
    Completed {
        #[serde(default)]
        output: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        markdown: Option<String>,
        #[serde(default = "default_notify_true")]
        notify: bool,
        #[serde(default)]
        tokens_used: u64,
    },
    /// Clean `NO_OP` skip (equivalent to script exit `10`; skips downstream nodes & notifications).
    Skipped {
        reason: String,
        #[serde(default)]
        output: Value,
    },
    /// Human intervention required (equivalent to script exit `20`; pauses as `PausedForTakeover`).
    NeedsHuman(TakeoverRequest),
}

/// Pluggable backend executing `RunOp::PluginInvoke` nodes against installed `.zip` plugin apps.
#[async_trait]
pub trait WorkflowPluginBackend: Send + Sync {
    async fn invoke_plugin(
        &self,
        req: &PluginInvokeRequest,
    ) -> Result<PluginInvokeOutcome, String>;
}

/// Internal task-scoped call-stack guard propagated across nested `PluginInvoke` executions.
#[derive(Debug, Clone, Default)]
pub(crate) struct PluginCallContext {
    pub depth: u8,
    pub visited_workflow_ids: Vec<String>,
    pub strict_zero_token: bool,
    pub owner_user_id: Option<String>,
}

tokio::task_local! {
    pub(crate) static ACTIVE_PLUGIN_CALL_CONTEXT: PluginCallContext;
}

pub(crate) fn normalize_owner_user_id(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub(crate) fn active_plugin_call_context() -> PluginCallContext {
    ACTIVE_PLUGIN_CALL_CONTEXT
        .try_with(Clone::clone)
        .unwrap_or_default()
}

pub(crate) fn current_plugin_call_context(
    workflow_id: &str,
    strict_zero_token: bool,
    owner_user_id: Option<&str>,
) -> PluginCallContext {
    let mut ctx = active_plugin_call_context();
    if !workflow_id.is_empty() && !ctx.visited_workflow_ids.iter().any(|id| id == workflow_id) {
        ctx.visited_workflow_ids.push(workflow_id.to_string());
    }
    ctx.strict_zero_token = ctx.strict_zero_token || strict_zero_token;
    if ctx.owner_user_id.is_none() {
        ctx.owner_user_id = normalize_owner_user_id(owner_user_id);
    }
    ctx
}

/// Default `Weak`-backed [`WorkflowPluginBackend`] auto-attached by [`FabushiWorkflowService::new`].
///
/// Holds a `Weak<DurableWorkflowEngine>` so the engine's backend slot table never creates an `Arc`
/// reference cycle while allowing any `FabushiWorkflowService` to chain registered plugin
/// automations out-of-the-box.
pub struct ServicePluginBackend {
    registry: Arc<WorkflowRegistry>,
    engine: Weak<DurableWorkflowEngine>,
}

impl ServicePluginBackend {
    pub fn new(registry: Arc<WorkflowRegistry>, engine: Weak<DurableWorkflowEngine>) -> Self {
        Self { registry, engine }
    }
}

#[async_trait]
impl WorkflowPluginBackend for ServicePluginBackend {
    async fn invoke_plugin(
        &self,
        req: &PluginInvokeRequest,
    ) -> Result<PluginInvokeOutcome, String> {
        let engine = self.engine.upgrade().ok_or_else(|| {
            "DurableWorkflowEngine is no longer alive for plugin invocation".to_string()
        })?;
        invoke_registered_plugin_automation_impl(&self.registry, &engine, req).await
    }
}

impl FabushiWorkflowService {
    /// Looks up a registered plugin automation by `req.app_id` (and optional `req.automation_id`),
    /// enforces multi-tenant isolation and depth/cycle guards, executes it via the internal
    /// [`DurableWorkflowEngine`] passing `req.upstream_payload` + `req.params`, and maps
    /// `Completed`/`Skipped`/`PausedForTakeover` back into a [`PluginInvokeOutcome`].
    pub async fn invoke_registered_plugin_automation(
        &self,
        req: &PluginInvokeRequest,
    ) -> Result<PluginInvokeOutcome, String> {
        invoke_registered_plugin_automation_impl(&self.registry, &self.engine, req).await
    }
}

pub(crate) async fn invoke_registered_plugin_automation_impl(
    registry: &WorkflowRegistry,
    engine: &DurableWorkflowEngine,
    req: &PluginInvokeRequest,
) -> Result<PluginInvokeOutcome, String> {
    if req.depth > MAX_PLUGIN_INVOKE_DEPTH {
        return Err(format!(
            "plugin invoke max depth exceeded ({} > {MAX_PLUGIN_INVOKE_DEPTH})",
            req.depth
        ));
    }

    let app_id = validate_managed_segment("app_id", &req.app_id)?;
    let requested_automation_id = match req.automation_id.as_deref().map(str::trim) {
        Some(raw) if !raw.is_empty() => Some(validate_managed_segment("automation_id", raw)?),
        _ => None,
    };

    let active_ctx = active_plugin_call_context();
    let caller_uid = normalize_owner_user_id(req.owner_user_id.as_deref())
        .or_else(|| normalize_owner_user_id(active_ctx.owner_user_id.as_deref()));

    let records = registry
        .list_by_plugin_app_id(&app_id)
        .map_err(|e| format!("failed listing plugin automations for `{app_id}`: {e}"))?;
    if records.is_empty() {
        return Err(format!(
            "no registered plugin automations found for app_id `{app_id}`"
        ));
    }

    let accessible = filter_accessible_plugin_records(records, caller_uid.as_deref());
    if accessible.is_empty() {
        return Err(format!(
            "no accessible plugin automations for app_id `{app_id}` under caller tenant"
        ));
    }

    let target =
        select_plugin_target_record(&app_id, requested_automation_id.as_deref(), &accessible)?;

    if req.workflow_id == target.workflow_id
        || req
            .visited_workflow_ids
            .iter()
            .any(|id| id == &target.workflow_id)
    {
        return Err(format!(
            "plugin invoke cycle detected: workflow `{}` is already active in call chain {:?}",
            target.workflow_id, req.visited_workflow_ids
        ));
    }

    let mut child_visited = req.visited_workflow_ids.clone();
    if !req.workflow_id.is_empty() && !child_visited.iter().any(|id| id == &req.workflow_id) {
        child_visited.push(req.workflow_id.clone());
    }

    let child_trigger_payload = build_child_trigger_payload(req, target);
    let strict_zero_token = target.mode.is_strictly_zero_token() || active_ctx.strict_zero_token;
    let child_owner_user_id =
        normalize_owner_user_id(target.owner_user_id.as_deref()).or_else(|| caller_uid.clone());
    let opts = WorkflowRunOptions {
        dry_run: req.dry_run,
        trigger_source: format!("plugin_invoke:{}", req.workflow_id),
        inputs: child_trigger_payload,
        surface: req.surface,
        strict_zero_token,
        owner_bot_id: target.owner_bot_id.clone(),
        owner_user_id: child_owner_user_id.clone(),
        target_chat_id: target.target_chat_id,
    };

    let report = engine
        .run_with_plugin_context(
            &target.workflow,
            opts,
            PluginCallContext {
                depth: req.depth,
                visited_workflow_ids: child_visited,
                strict_zero_token,
                owner_user_id: child_owner_user_id,
            },
        )
        .await
        .map_err(|e| e.to_string())?;

    let _ = registry.record_last_run(
        &target.workflow_id,
        &report.run_id,
        report.status,
        Utc::now().timestamp_millis(),
    );

    map_report_to_plugin_outcome(req, target, report)
}

fn filter_accessible_plugin_records(
    records: Vec<WorkflowRecord>,
    caller_uid: Option<&str>,
) -> Vec<WorkflowRecord> {
    let Some(uid) = caller_uid else {
        return records;
    };
    let mut own = Vec::new();
    let mut shared = Vec::new();
    for rec in records {
        match normalize_owner_user_id(rec.owner_user_id.as_deref()) {
            Some(owner) if owner == uid => own.push(rec),
            None => shared.push(rec),
            Some(_) => {}
        }
    }
    own.extend(shared);
    own
}

fn select_plugin_target_record<'a>(
    app_id: &str,
    requested_automation_id: Option<&str>,
    records: &'a [WorkflowRecord],
) -> Result<&'a WorkflowRecord, String> {
    if let Some(wanted) = requested_automation_id {
        let matched = records
            .iter()
            .find(|r| r.source_plugin_automation_id.as_deref() == Some(wanted))
            .or_else(|| records.iter().find(|r| r.workflow_id == wanted));
        let Some(rec) = matched else {
            return Err(format!(
                "plugin `{app_id}` has no registered automation `{wanted}`"
            ));
        };
        if !rec.enabled {
            return Err(format!(
                "plugin `{app_id}` automation `{wanted}` is disabled"
            ));
        }
        return Ok(rec);
    }

    records
        .iter()
        .find(|r| r.enabled)
        .ok_or_else(|| format!("plugin `{app_id}` has no enabled automations"))
}

fn build_child_trigger_payload(req: &PluginInvokeRequest, target: &WorkflowRecord) -> Value {
    let mut params_map = Map::new();
    if let Some(existing) = req
        .upstream_payload
        .get("params")
        .and_then(Value::as_object)
    {
        for (k, v) in existing {
            params_map.insert(k.clone(), v.clone());
        }
    }
    for (k, v) in &req.params {
        params_map.insert(k.clone(), Value::String(v.clone()));
    }
    json!({
        "upstream": req.upstream_payload,
        "params": Value::Object(params_map),
        "caller_workflow_id": req.workflow_id,
        "caller_run_id": req.run_id,
        "caller_node_id": req.node_id,
        "app_id": req.app_id,
        "automation_id": target.source_plugin_automation_id,
    })
}

fn map_report_to_plugin_outcome(
    req: &PluginInvokeRequest,
    target: &WorkflowRecord,
    report: WorkflowRunReport,
) -> Result<PluginInvokeOutcome, String> {
    match report.status {
        WorkflowRunStatus::Completed => {
            let output = extract_primary_report_output(&report);
            let summary = find_string_field(&output, "summary").or_else(|| {
                let s = summarize_workflow_report(&report);
                (!s.trim().is_empty()).then_some(s)
            });
            let markdown = find_string_field(&output, "markdown");
            let notify = report.should_deliver_notification();
            Ok(PluginInvokeOutcome::Completed {
                output,
                summary,
                markdown,
                notify,
                tokens_used: report.llm_tokens_used,
            })
        }
        WorkflowRunStatus::Skipped => {
            let output = extract_skipped_report_output(&report);
            let reason = report
                .traces
                .iter()
                .rev()
                .find(|t| t.status == "skipped")
                .and_then(|t| t.checkpoint_reason.clone())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| summarize_workflow_report(&report));
            Ok(PluginInvokeOutcome::Skipped { reason, output })
        }
        WorkflowRunStatus::PausedForTakeover => {
            let mut takeover = report.pending_takeover.unwrap_or_else(|| TakeoverRequest {
                run_id: req.run_id.clone(),
                node_id: req.node_id.clone(),
                reason: format!(
                    "Plugin `{}` requested human intervention",
                    req.app_id
                ),
                page_url: None,
                remote_stream_hint: None,
                checkpoint_kind: Some("plugin_needs_human".to_string()),
                screenshot_path: None,
                step_index: None,
            });
            takeover.run_id = req.run_id.clone();
            takeover.node_id = req.node_id.clone();
            if takeover.checkpoint_kind.is_none() {
                takeover.checkpoint_kind = Some("plugin_needs_human".to_string());
            }
            Ok(PluginInvokeOutcome::NeedsHuman(takeover))
        }
        WorkflowRunStatus::PausedForApproval => Ok(PluginInvokeOutcome::NeedsHuman(TakeoverRequest {
            run_id: req.run_id.clone(),
            node_id: req.node_id.clone(),
            reason: report.pending_approval_reason.unwrap_or_else(|| {
                format!("Plugin `{}` requires human approval", req.app_id)
            }),
            page_url: None,
            remote_stream_hint: None,
            checkpoint_kind: Some("plugin_approval_required".to_string()),
            screenshot_path: None,
            step_index: None,
        })),
        other => Err(report.error.unwrap_or_else(|| {
            format!(
                "plugin `{}` workflow `{}` ended with status `{}`",
                req.app_id,
                target.workflow_id,
                other.as_str()
            )
        })),
    }
}

fn extract_primary_report_output(report: &WorkflowRunReport) -> Value {
    for trace in report.traces.iter().rev() {
        if trace.node_kind == "trigger" || trace.status == "skipped" {
            continue;
        }
        if let Some(ref out) = trace.output {
            return unwrap_single_step_envelope(out);
        }
    }
    for (node_id, val) in report.step_outputs.iter().rev() {
        if node_id == "trigger" {
            continue;
        }
        return unwrap_single_step_envelope(val);
    }
    json!({
        "workflow_id": report.workflow_id,
        "run_id": report.run_id,
        "step_outputs": report.step_outputs,
    })
}

fn extract_skipped_report_output(report: &WorkflowRunReport) -> Value {
    for trace in report.traces.iter().rev() {
        if trace.status == "skipped" {
            if let Some(ref out) = trace.output {
                return unwrap_single_step_envelope(out);
            }
        }
    }
    json!({
        "workflow_id": report.workflow_id,
        "run_id": report.run_id,
        "status": "skipped",
    })
}

fn unwrap_single_step_envelope(val: &Value) -> Value {
    let Some(obj) = val.as_object() else {
        return val.clone();
    };
    for key in ["script", "wasm", "plugin"] {
        if let Some(inner) = obj.get(key) {
            return inner.clone();
        }
    }
    val.clone()
}

fn find_string_field(val: &Value, key: &str) -> Option<String> {
    let obj = val.as_object()?;
    if let Some(s) = obj.get(key).and_then(Value::as_str) {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    for nested_key in ["output", "script", "wasm", "plugin", "result"] {
        if let Some(nested) = obj.get(nested_key) {
            if let Some(found) = find_string_field(nested, key) {
                return Some(found);
            }
        }
    }
    None
}

impl DurableWorkflowEngine {
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn execute_plugin_invoke_op(
        &self,
        workflow: &DurableWorkflow,
        state: &WorkflowRunState,
        node_id: &str,
        app_id: &str,
        automation_id: Option<&str>,
        params: &BTreeMap<String, String>,
        output_key: Option<&str>,
        locals: &mut BTreeMap<String, Value>,
        kv_live: &BTreeMap<String, Value>,
        item: Option<&Value>,
        surface: ExecutionSurface,
        secret_fn: &(dyn Fn(&str) -> Option<String> + Sync),
        touched_secrets: &mut Vec<String>,
        telemetry: &mut RunNodeTelemetry,
    ) -> Result<OpOutcome, String> {
        let backend = self.backends.plugin_backend().ok_or_else(|| {
            "no WorkflowPluginBackend configured for PluginInvoke".to_string()
        })?;

        let (resolved_app_id, resolved_automation_id, resolved_params) = {
            let ctx = EvalContext {
                trigger: &state.trigger_payload,
                steps: &state.step_outputs,
                locals,
                kv: kv_live,
                item,
                secret_resolver: secret_fn,
            };
            let (ra, s1) = resolve_template(app_id, &ctx);
            touched_secrets.extend(s1);
            let raid = match automation_id {
                Some(raw) => {
                    let (rid, s2) = resolve_template(raw, &ctx);
                    touched_secrets.extend(s2);
                    let trimmed = rid.trim().to_string();
                    (!trimmed.is_empty()).then_some(trimmed)
                }
                None => None,
            };
            let mut out_params = BTreeMap::new();
            for (k, v) in params {
                let (rv, sp) = resolve_template(v, &ctx);
                touched_secrets.extend(sp);
                out_params.insert(k.clone(), rv);
            }
            (ra, raid, out_params)
        };

        let safe_app_id = validate_managed_segment("app_id", &resolved_app_id)?;
        let safe_automation_id = match resolved_automation_id.as_deref() {
            Some(aid) => Some(validate_managed_segment("automation_id", aid)?),
            None => None,
        };

        let current_ctx = current_plugin_call_context(
            &workflow.workflow_id,
            state.strict_zero_token,
            state.owner_user_id.as_deref(),
        );
        let next_depth = current_ctx.depth.saturating_add(1);
        if next_depth > MAX_PLUGIN_INVOKE_DEPTH {
            return Err(format!(
                "plugin invoke max depth exceeded ({next_depth} > {MAX_PLUGIN_INVOKE_DEPTH})"
            ));
        }

        let effective_owner_user_id = normalize_owner_user_id(state.owner_user_id.as_deref())
            .or_else(|| current_ctx.owner_user_id.clone());

        let latest_upstream = state
            .traces
            .iter()
            .rev()
            .find(|t| t.node_kind != "trigger" && t.status != "skipped" && t.output.is_some())
            .and_then(|t| t.output.clone())
            .unwrap_or_else(|| state.trigger_payload.clone());
        let upstream_payload = json!({
            "trigger": state.trigger_payload,
            "steps": state.step_outputs,
            "locals": locals,
            "latest": latest_upstream,
        });

        let req = PluginInvokeRequest {
            run_id: state.run_id.clone(),
            workflow_id: workflow.workflow_id.clone(),
            node_id: node_id.to_string(),
            app_id: safe_app_id.clone(),
            automation_id: safe_automation_id.clone(),
            params: resolved_params,
            upstream_payload,
            dry_run: state.dry_run,
            surface,
            depth: next_depth,
            visited_workflow_ids: current_ctx.visited_workflow_ids.clone(),
            owner_user_id: effective_owner_user_id.clone(),
        };

        let child_scope = PluginCallContext {
            depth: next_depth,
            visited_workflow_ids: current_ctx.visited_workflow_ids,
            strict_zero_token: current_ctx.strict_zero_token || state.strict_zero_token,
            owner_user_id: effective_owner_user_id,
        };
        let outcome = ACTIVE_PLUGIN_CALL_CONTEXT
            .scope(child_scope, backend.invoke_plugin(&req))
            .await?;

        match outcome {
            PluginInvokeOutcome::Completed {
                output,
                summary,
                markdown,
                notify,
                tokens_used,
            } => {
                if state.strict_zero_token && tokens_used > 0 {
                    return Err(format!(
                        "plugin `{safe_app_id}` consumed {tokens_used} LLM tokens during strict zero-token workflow execution"
                    ));
                }
                telemetry.exit_code = Some(0);
                telemetry.tokens_used = telemetry.tokens_used.saturating_add(tokens_used);
                let val = json!({
                    "protocol": AUTOMATION_PROTOCOL_VERSION,
                    "status": "completed",
                    "app_id": safe_app_id,
                    "automation_id": safe_automation_id,
                    "output": output,
                    "summary": summary,
                    "markdown": markdown,
                    "notify": notify,
                    "tokens_used": tokens_used,
                    "dry_run": state.dry_run,
                });
                if let Some(key) = output_key {
                    locals.insert(key.to_string(), val.clone());
                }
                Ok(OpOutcome::Value(val))
            }
            PluginInvokeOutcome::Skipped { reason, output } => {
                telemetry.exit_code = Some(10);
                let val = json!({
                    "protocol": AUTOMATION_PROTOCOL_VERSION,
                    "status": "skipped",
                    "app_id": safe_app_id,
                    "automation_id": safe_automation_id,
                    "reason": reason,
                    "output": output,
                    "notify": false,
                    "dry_run": state.dry_run,
                });
                if let Some(key) = output_key {
                    locals.insert(key.to_string(), val.clone());
                }
                Ok(OpOutcome::SkipRun {
                    reason,
                    output: val,
                })
            }
            PluginInvokeOutcome::NeedsHuman(mut takeover) => {
                telemetry.exit_code = Some(20);
                if takeover.run_id.trim().is_empty() {
                    takeover.run_id = state.run_id.clone();
                }
                if takeover.node_id.trim().is_empty() {
                    takeover.node_id = node_id.to_string();
                }
                if takeover.checkpoint_kind.is_none() {
                    takeover.checkpoint_kind = Some("plugin_needs_human".to_string());
                }
                if let Some(ref sp) = takeover.screenshot_path {
                    telemetry.screenshot_path = Some(sp.clone());
                }
                Ok(OpOutcome::PauseTakeover(takeover))
            }
        }
    }
}
