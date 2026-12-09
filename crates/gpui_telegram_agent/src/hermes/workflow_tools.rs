//! Thin Layer-2 adapters connecting `gpui_telegram_agent` LLM tools (`workflow_manage`,
//! `distill_automation_workflow`, `replay_browser_script_app`, and unified `cronjob_manage`
//! routing) directly to the canonical Layer-1 `fabushi_harness::FabushiWorkflowService`
//! and `bot-browser`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use bot_browser::orchestrator::BotBrowserOrchestrator;
use bot_browser::script_app::{
    AutomationScriptApp, SCRIPT_APP_SCHEMA_VERSION, ScriptAppMetadata, ScriptRunOptions, ScriptStep,
};
use chrono::Utc;
use fabushi_harness::{
    BotBrowserWorkflowBackend, BrowserRunOutcome, BrowserRunRequest, ComputerParameter,
    ComputerScriptApp, ComputerStep, CreateWorkflowInput, DistillAutomationRequest, DistillSegment,
    DurableWorkflow, FABUSHI_INTERNAL_RUNTIME, FabushiStateDb, FabushiWorkflowService,
    MisfirePolicy, QuickBrowserWorkflowRequest, QuickComputerWorkflowRequest,
    QuickScriptWorkflowRequest, ResumeDecision, ScheduleSpec, SelfHealPolicy, UpdateWorkflowInput,
    VaultWorkflowSecretResolver, WorkflowBrowserBackend, WorkflowExecutionMode, WorkflowRecord,
    WorkflowRunOptions, WorkflowRunReport, WorkflowRunStatus, distill_computer_steps_to_app,
    distill_zero_token_workflow, format_schedule_timestamp, summarize_workflow_report,
};
use serde_json::{Value, json};
use uuid::Uuid;

use super::security::{RiskAssessment, evaluate_command_risk_detailed};
use super::toolsets::{HermesToolContext, HermesToolResult, HermesUiAction};

/// Late-binding [`WorkflowBrowserBackend`] wrapping a shared `RwLock<Option<Arc<BotBrowserOrchestrator>>>`.
///
/// Allows `HermesEngine`, `FabushiBotHost`, and Desktop `FabushiLocalHarness` to create and start
/// `FabushiWorkflowService` at boot and attach the live `BotBrowserOrchestrator` post-login
/// without rebuilding or duplicating the background `FabushiScheduler`.
pub struct DynamicBotBrowserWorkflowBackend {
    orchestrator: RwLock<Option<Arc<BotBrowserOrchestrator>>>,
}

impl DynamicBotBrowserWorkflowBackend {
    pub fn new_empty() -> Self {
        Self {
            orchestrator: RwLock::new(None),
        }
    }

    pub fn new(orchestrator: Arc<BotBrowserOrchestrator>) -> Self {
        Self {
            orchestrator: RwLock::new(Some(orchestrator)),
        }
    }

    pub fn set_orchestrator(&self, orchestrator: Arc<BotBrowserOrchestrator>) {
        if let Ok(mut guard) = self.orchestrator.write() {
            *guard = Some(orchestrator);
        }
    }

    pub fn orchestrator(&self) -> Option<Arc<BotBrowserOrchestrator>> {
        self.orchestrator.read().ok().and_then(|g| g.clone())
    }
}

#[async_trait]
impl WorkflowBrowserBackend for DynamicBotBrowserWorkflowBackend {
    async fn run_script(&self, req: &BrowserRunRequest) -> Result<BrowserRunOutcome, String> {
        let Some(orch) = self.orchestrator() else {
            return Err(
                "Built-in browser orchestrator is not attached yet; open Fabushi Desktop or attach a BotBrowserOrchestrator before running BrowserScript workflows."
                    .to_string(),
            );
        };
        let backend = BotBrowserWorkflowBackend::new(orch);
        backend.run_script(req).await
    }
}

/// Initializes a default engine-local [`FabushiWorkflowService`] backed by `FabushiStateDb`,
/// `<base_dir>/workflows`, `SafeWorkflowHttpClient`, fail-closed OS keyring secret lookup,
/// and the engine's late-binding [`DynamicBotBrowserWorkflowBackend`].
pub(crate) fn default_engine_workflow_service(
    data_dir: Option<&Path>,
    _workspace_root: &Path,
    browser_backend: Arc<DynamicBotBrowserWorkflowBackend>,
) -> Arc<FabushiWorkflowService> {
    let base_dir: PathBuf = match data_dir {
        Some(dir) => dir.to_path_buf(),
        None => std::env::temp_dir().join(format!(
            "fabushi-agent-workflows-{}",
            Uuid::new_v4().simple()
        )),
    };
    let db_path = base_dir.join("fabushi_state.db");
    let workflows_root = base_dir.join("workflows");
    let state_db = match FabushiStateDb::open(&db_path) {
        Ok(db) => Arc::new(db),
        Err(err) => {
            tracing::warn!(
                path = %db_path.display(),
                error = %err,
                "Failed opening engine workflow state DB; falling back to isolated temp path"
            );
            let fallback_dir = std::env::temp_dir().join(format!(
                "fabushi-agent-workflows-fallback-{}",
                Uuid::new_v4().simple()
            ));
            let db = FabushiStateDb::open(fallback_dir.join("fabushi_state.db"))
                .expect("open fallback FabushiStateDb for engine workflow service");
            Arc::new(db)
        }
    };

    let svc = FabushiWorkflowService::new(state_db, workflows_root)
        .with_browser_backend(browser_backend)
        .with_secret_resolver(Arc::new(
            VaultWorkflowSecretResolver::open_default_os_keyring(),
        ));
    Arc::new(svc)
}

fn resolve_workflow_service(
    tool_name: &str,
    ctx: &HermesToolContext,
) -> Result<Arc<FabushiWorkflowService>, HermesToolResult> {
    ctx.workflow_service.clone().ok_or_else(|| {
        HermesToolResult::err(
            tool_name,
            "FabushiWorkflowService is not attached to HermesToolContext",
        )
    })
}

fn parse_string_map(val: Option<&Value>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Some(obj) = val.and_then(Value::as_object) {
        for (k, v) in obj {
            let s = match v {
                Value::String(s) => s.clone(),
                Value::Null => String::new(),
                other => other.to_string(),
            };
            out.insert(k.clone(), s);
        }
    }
    out
}

fn parse_string_vec(val: Option<&Value>) -> Vec<String> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn parse_misfire_policy(args: &Value) -> MisfirePolicy {
    let kind = args
        .get("misfire_policy")
        .and_then(Value::as_str)
        .unwrap_or("run_once_on_wake")
        .trim()
        .to_ascii_lowercase();
    let grace = args.get("misfire_grace_secs").and_then(Value::as_u64);
    match kind.as_str() {
        "skip" => MisfirePolicy::Skip,
        _ => MisfirePolicy::RunOnceOnWake {
            misfire_grace_secs: grace,
        },
    }
}

fn has_schedule_arg(args: &Value) -> bool {
    args.get("schedule_cron")
        .or_else(|| args.get("cron"))
        .or_else(|| args.get("schedule"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
        || args.get("interval_secs").is_some_and(|v| !v.is_null())
        || args.get("delay_secs").is_some_and(|v| !v.is_null())
        || args.get("run_at_ms").is_some_and(|v| !v.is_null())
}

fn parse_schedule_from_args(args: &Value) -> Result<Option<ScheduleSpec>, String> {
    if let Some(expr) = args
        .get("schedule_cron")
        .or_else(|| args.get("cron"))
        .or_else(|| args.get("schedule"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let timezone = args
            .get("timezone")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        return Ok(Some(ScheduleSpec::Cron {
            expression: expr.to_string(),
            timezone,
        }));
    }
    if let Some(secs) = args.get("interval_secs").and_then(Value::as_i64) {
        if secs <= 0 {
            return Err("interval_secs must be > 0".to_string());
        }
        let every_ms = secs.saturating_mul(1_000);
        let first_run_at_ms = Utc::now().timestamp_millis().saturating_add(every_ms);
        return Ok(Some(ScheduleSpec::Interval {
            every_ms,
            first_run_at_ms,
        }));
    }
    if let Some(delay_val) = args.get("delay_secs").filter(|v| !v.is_null()) {
        let secs = delay_val
            .as_i64()
            .ok_or_else(|| "delay_secs must be a positive integer".to_string())?;
        if secs <= 0 {
            return Err("delay_secs must be > 0".to_string());
        }
        return Ok(Some(ScheduleSpec::after_secs(secs as u64)));
    }
    if let Some(run_at_ms) = args.get("run_at_ms").and_then(Value::as_i64) {
        return Ok(Some(ScheduleSpec::OnceAt { run_at_ms }));
    }
    Ok(None)
}

fn parse_self_heal_from_args(args: &Value) -> SelfHealPolicy {
    match args.get("self_heal") {
        Some(Value::Bool(enabled)) => SelfHealPolicy {
            enabled: *enabled,
            require_approval: true,
            max_attempts: 2,
        },
        Some(val) if val.is_object() => {
            serde_json::from_value::<SelfHealPolicy>(val.clone()).unwrap_or_default()
        }
        _ => SelfHealPolicy::default(),
    }
}

fn resolve_delivery_from_args(
    args: &Value,
    ctx: &HermesToolContext,
    has_schedule: bool,
) -> (Option<i64>, bool) {
    let target_chat_id = args
        .get("target_chat_id")
        .and_then(Value::as_i64)
        .or(ctx.chat_id);
    let deliver_to_chat = args
        .get("deliver_to_chat")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| has_schedule && target_chat_id.is_some());
    (target_chat_id, deliver_to_chat)
}

fn parse_computer_parameters(args: &Value) -> Vec<ComputerParameter> {
    args.get("parameter_specs")
        .and_then(|v| serde_json::from_value::<Vec<ComputerParameter>>(v.clone()).ok())
        .unwrap_or_default()
}

fn parse_computer_app_from_args(
    args: &Value,
    default_name: &str,
) -> Result<ComputerScriptApp, String> {
    if let Some(app_val) = args.get("computer_app").filter(|v| !v.is_null()) {
        return serde_json::from_value::<ComputerScriptApp>(app_val.clone())
            .map_err(|e| format!("Invalid computer_app JSON: {e}"));
    }
    let steps_val = args
        .get("computer_steps")
        .or_else(|| args.get("steps"))
        .filter(|v| !v.is_null())
        .ok_or_else(|| {
            "computer_script mode requires either `computer_app` or `computer_steps`".to_string()
        })?;
    let steps: Vec<ComputerStep> = serde_json::from_value(steps_val.clone())
        .map_err(|e| format!("Invalid computer_steps JSON: {e}"))?;
    let description = args
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let target_app = args
        .get("target_app")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let computer_node_id = args
        .get("computer_node_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let parameters = parse_computer_parameters(args);
    distill_computer_steps_to_app(
        None,
        default_name,
        description,
        target_app,
        computer_node_id,
        steps,
        parameters,
    )
}

fn parse_browser_app_from_args(
    args: &Value,
    default_name: &str,
) -> Result<AutomationScriptApp, String> {
    if let Some(app_val) = args.get("browser_app").or_else(|| args.get("app")) {
        if !app_val.is_null() {
            return serde_json::from_value::<AutomationScriptApp>(app_val.clone())
                .map_err(|e| format!("Invalid browser_app JSON: {e}"));
        }
    }
    let steps_val = args
        .get("browser_steps")
        .or_else(|| args.get("steps"))
        .ok_or_else(|| {
            "browser_script mode requires either `browser_app` or `browser_steps`".to_string()
        })?;
    let steps: Vec<ScriptStep> = serde_json::from_value(steps_val.clone())
        .map_err(|e| format!("Invalid browser_steps JSON: {e}"))?;
    if steps.is_empty() {
        return Err("browser_steps cannot be empty".to_string());
    }

    let mut domains = parse_string_vec(args.get("target_domains"));
    if domains.is_empty() {
        for step in &steps {
            if let ScriptStep::Navigate { url_template } = step {
                if let Ok(parsed) = reqwest::Url::parse(url_template) {
                    if let Some(host) = parsed.host_str() {
                        if !domains.iter().any(|d| d == host) {
                            domains.push(host.to_string());
                        }
                    }
                }
            }
        }
    }

    let slug: String = default_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_string();
    let clean_slug = if slug.is_empty() {
        format!("browser-wf-{}", &Uuid::new_v4().simple().to_string()[..8])
    } else {
        slug
    };
    let app_id = format!("app_{}", Uuid::new_v4().simple());
    Ok(AutomationScriptApp {
        schema_version: SCRIPT_APP_SCHEMA_VERSION,
        app_id,
        slug: clean_slug,
        name: default_name.to_string(),
        version: "1.0.0".to_string(),
        description: args
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        category: "workflow".to_string(),
        target_domains: domains,
        parameters: Vec::new(),
        steps,
        required_capabilities: Vec::new(),
        author_id: None,
        source_trace_summary: None,
    })
}

fn schedule_timezone(spec: Option<&ScheduleSpec>) -> Option<&str> {
    match spec {
        Some(ScheduleSpec::Cron { timezone, .. }) => timezone.as_deref(),
        _ => None,
    }
}

fn schedule_summary_str(spec: Option<&ScheduleSpec>) -> Option<String> {
    match spec {
        Some(ScheduleSpec::Cron { expression, .. }) => Some(expression.clone()),
        Some(ScheduleSpec::Interval { every_ms, .. }) => {
            Some(format!("@every {}s", (*every_ms / 1_000).max(1)))
        }
        Some(ScheduleSpec::OnceAt { run_at_ms }) => Some(format!("once@{run_at_ms}")),
        None => None,
    }
}

fn format_next_run(next_ms: Option<i64>, tz: Option<&str>) -> Option<String> {
    next_ms.and_then(|ms| format_schedule_timestamp(ms, tz).ok())
}

fn workflow_record_to_json(svc: &FabushiWorkflowService, rec: &WorkflowRecord) -> Value {
    let job_id = format!("wfjob_{}", rec.workflow_id);
    let next_run_at_ms = svc
        .scheduler()
        .get_job(&job_id)
        .ok()
        .flatten()
        .and_then(|j| j.next_run_at_ms);
    let tz = schedule_timezone(rec.schedule.as_ref());
    let next_run_formatted = format_next_run(next_run_at_ms, tz);
    json!({
        "id": rec.workflow_id,
        "workflow_id": rec.workflow_id,
        "runtime": FABUSHI_INTERNAL_RUNTIME,
        "name": rec.name,
        "description": rec.description,
        "owner_bot_id": rec.owner_bot_id,
        "owner_user_id": rec.owner_user_id,
        "target_chat_id": rec.target_chat_id,
        "deliver_to_chat": rec.deliver_to_chat,
        "mode": rec.mode.as_str(),
        "execution_mode": rec.mode.as_str(),
        "is_zero_token": rec.mode.is_strictly_zero_token(),
        "has_computer_script": rec.workflow.has_computer_script(),
        "has_browser_script": rec.workflow.has_browser_script(),
        "has_shell_script": rec.workflow.has_shell_script(),
        "has_ai_step": rec.workflow.has_ai_step(),
        "self_heal": rec.workflow.self_heal,
        "schedule": schedule_summary_str(rec.schedule.as_ref()),
        "schedule_spec": rec.schedule,
        "timezone": tz,
        "misfire_policy": rec.misfire_policy,
        "enabled": rec.enabled,
        "version": rec.version,
        "next_run_at": next_run_at_ms,
        "next_run_at_ms": next_run_at_ms,
        "next_run_formatted": next_run_formatted,
        "last_run_id": rec.last_run_id,
        "last_run_status": rec.last_run_status.map(|s| s.as_str()),
        "last_run_at": rec.last_run_at_ms,
        "created_at": rec.created_at_ms,
        "updated_at": rec.updated_at_ms,
        "node_count": rec.workflow.nodes.len(),
    })
}

fn run_report_to_json(report: &WorkflowRunReport, tz: Option<&str>) -> Value {
    let next_run_formatted = format_next_run(report.next_run_at_ms, tz);
    let output_summary = summarize_workflow_report(report);
    json!({
        "run_id": report.run_id,
        "workflow_id": report.workflow_id,
        "runtime": report.runtime,
        "status": report.status.as_str(),
        "dry_run": report.dry_run,
        "trigger_source": report.trigger_source,
        "llm_tokens_used": report.llm_tokens_used,
        "output_summary": output_summary,
        "steps_executed": report.steps_executed,
        "steps_skipped": report.steps_skipped,
        "steps_replayed_from_checkpoint": report.steps_replayed_from_checkpoint,
        "started_at_ms": report.started_at_ms,
        "finished_at_ms": report.finished_at_ms,
        "duration_ms": report.duration_ms,
        "traces": report.traces,
        "step_outputs": report.step_outputs,
        "pending_takeover": report.pending_takeover,
        "pending_approval_reason": report.pending_approval_reason,
        "pending_event_key": report.pending_event_key,
        "resume_after_ms": report.resume_after_ms,
        "next_run_at_ms": report.next_run_at_ms,
        "next_run_formatted": next_run_formatted,
        "error": report.error,
        "self_heal_proposal": report.self_heal_proposal,
    })
}

fn build_workflow_from_args(
    args: &Value,
    workflow_id: Option<String>,
) -> Result<(DurableWorkflow, WorkflowExecutionMode), String> {
    let name = args
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Fabushi Workflow")
        .to_string();
    let description = args
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let explicit_mode = args
        .get("mode")
        .or_else(|| args.get("execution_mode"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    let self_heal = parse_self_heal_from_args(args);
    let trigger_src = if has_schedule_arg(args) {
        "schedule"
    } else {
        "manual"
    };

    let wf_id = workflow_id
        .or_else(|| {
            args.get("workflow_id")
                .or_else(|| args.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        })
        .unwrap_or_else(|| format!("wf_{}", Uuid::new_v4().simple()));

    let has_workflow_json = args.get("workflow_json").is_some_and(|v| !v.is_null());
    let has_computer = args.get("computer_app").is_some_and(|v| !v.is_null())
        || args.get("computer_steps").is_some_and(|v| !v.is_null());
    let has_browser = args.get("browser_app").is_some_and(|v| !v.is_null())
        || args.get("browser_steps").is_some_and(|v| !v.is_null());
    let has_script = args.get("inline_script").is_some_and(|v| !v.is_null())
        || args
            .get("script_program")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
    let has_prompt = args
        .get("prompt")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());

    let mode_tag = explicit_mode.as_deref().unwrap_or(if has_workflow_json {
        "workflow"
    } else if has_computer {
        "computer_script"
    } else if has_browser {
        "browser_script"
    } else if has_script {
        "script"
    } else if has_prompt {
        "ai_prompt"
    } else {
        "workflow"
    });

    match mode_tag {
        "script" | "zero_token_script" | "pure_script" => {
            let env = parse_string_map(args.get("env"));
            let script_args = parse_string_vec(args.get("script_args"));
            let timeout_secs = args.get("timeout_secs").and_then(Value::as_u64);
            let mut wf = if let Some(code) = args.get("inline_script").and_then(Value::as_str) {
                let interp = args
                    .get("interpreter")
                    .or_else(|| args.get("script_program"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("sh");
                DurableWorkflow::inline_script(
                    wf_id,
                    name,
                    trigger_src,
                    interp,
                    code,
                    script_args,
                    env,
                    timeout_secs,
                )
            } else {
                let program = args
                    .get("script_program")
                    .or_else(|| args.get("interpreter"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        "script mode requires either `inline_script` or `script_program`"
                            .to_string()
                    })?;
                let cwd = args
                    .get("script_cwd")
                    .or_else(|| args.get("cwd"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                DurableWorkflow::single_script(
                    wf_id,
                    name,
                    trigger_src,
                    program,
                    script_args,
                    cwd,
                    env,
                    timeout_secs,
                )
            };
            if !description.trim().is_empty() {
                wf.description = description;
            }
            wf.self_heal = self_heal;
            Ok((wf, WorkflowExecutionMode::ZeroTokenScript))
        }
        "browser_script" | "browser" | "zero_token_browser" => {
            let app = parse_browser_app_from_args(args, &name)?;
            let params = parse_string_map(args.get("params"));
            let session_namespace = args
                .get("session_namespace")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let auto_cp = args
                .get("auto_checkpoint_on_protected_page")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let mut wf = DurableWorkflow::browser_script(
                wf_id,
                name,
                trigger_src,
                app,
                params,
                session_namespace,
            );
            if !auto_cp {
                for node in &mut wf.nodes {
                    if let fabushi_harness::FlowNodeKind::Run { ops, .. } = &mut node.kind {
                        for op in ops {
                            if let fabushi_harness::RunOp::BrowserScript {
                                auto_checkpoint_on_protected_page,
                                ..
                            } = op
                            {
                                *auto_checkpoint_on_protected_page = false;
                            }
                        }
                    }
                }
            }
            if !description.trim().is_empty() {
                wf.description = description;
            }
            wf.self_heal = self_heal;
            Ok((wf, WorkflowExecutionMode::ZeroTokenWorkflow))
        }
        "computer_script" | "desktop_script" | "zero_token_computer" | "computer" => {
            let app = parse_computer_app_from_args(args, &name)?;
            let params = parse_string_map(args.get("params"));
            let auto_cp = args
                .get("auto_checkpoint_on_blocked")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let mut wf = DurableWorkflow::computer_script(wf_id, name, trigger_src, app, params);
            if !auto_cp {
                for node in &mut wf.nodes {
                    if let fabushi_harness::FlowNodeKind::Run { ops, .. } = &mut node.kind {
                        for op in ops {
                            if let fabushi_harness::RunOp::ComputerScript {
                                auto_checkpoint_on_blocked,
                                ..
                            } = op
                            {
                                *auto_checkpoint_on_blocked = false;
                            }
                        }
                    }
                }
            }
            if !description.trim().is_empty() {
                wf.description = description;
            }
            wf.self_heal = self_heal;
            Ok((wf, WorkflowExecutionMode::ZeroTokenWorkflow))
        }
        "workflow" | "zero_token_workflow" | "hybrid" | "hybrid_workflow" => {
            let wf_val = args
                .get("workflow_json")
                .filter(|v| !v.is_null())
                .ok_or_else(|| "workflow mode requires `workflow_json`".to_string())?;
            let mut wf: DurableWorkflow = serde_json::from_value(wf_val.clone())
                .map_err(|e| format!("Invalid workflow_json: {e}"))?;
            if wf.workflow_id.trim().is_empty() {
                wf.workflow_id = wf_id;
            }
            if wf.name.trim().is_empty() {
                wf.name = name;
            }
            if wf.description.trim().is_empty() && !description.trim().is_empty() {
                wf.description = description;
            }
            if args.get("self_heal").is_some() {
                wf.self_heal = self_heal;
            }
            let mode = if matches!(mode_tag, "hybrid" | "hybrid_workflow") {
                WorkflowExecutionMode::HybridWorkflow
            } else {
                WorkflowExecutionMode::ZeroTokenWorkflow
            };
            Ok((wf, mode))
        }
        "ai_prompt" | "prompt" | "ai" => {
            let prompt = args
                .get("prompt")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "ai_prompt mode requires non-empty `prompt`".to_string())?;
            let model = args
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let max_tokens = args
                .get("max_tokens")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok());
            let mut wf = DurableWorkflow::ai_prompt(
                wf_id,
                name,
                trigger_src,
                prompt.to_string(),
                model,
                max_tokens,
            );
            if !description.trim().is_empty() {
                wf.description = description;
            }
            wf.self_heal = self_heal;
            Ok((wf, WorkflowExecutionMode::AiPrompt))
        }
        other => Err(format!(
            "Unsupported workflow mode '{other}' (expected 'script', 'browser_script', 'computer_script', 'workflow', 'hybrid_workflow', or 'ai_prompt')"
        )),
    }
}

fn ensure_workflow_caller_access(
    ctx: &HermesToolContext,
    rec: &WorkflowRecord,
) -> Result<(), String> {
    if let Some(uid) = ctx.user_id {
        let uid_str = uid.to_string();
        if let Some(owner) = rec
            .owner_user_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if owner != uid_str {
                return Err(format!(
                    "Forbidden: workflow '{}' belongs to another user",
                    rec.workflow_id
                ));
            }
        }
    }
    Ok(())
}

fn require_accessible_workflow(
    svc: &FabushiWorkflowService,
    ctx: &HermesToolContext,
    id: &str,
) -> Result<WorkflowRecord, String> {
    let rec = svc
        .get_workflow(id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Workflow '{id}' not found"))?;
    ensure_workflow_caller_access(ctx, &rec)?;
    Ok(rec)
}

/// First-class `workflow_manage` tool backed directly by `fabushi_harness::FabushiWorkflowService`.
pub async fn tool_workflow_manage(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let svc = match resolve_workflow_service("workflow_manage", ctx) {
        Ok(s) => s,
        Err(err) => return err,
    };
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("list")
        .trim()
        .to_ascii_lowercase();

    match action.as_str() {
        "list" => {
            let enabled_only = args
                .get("enabled_only")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let bot_filter = args.get("owner_bot_id").and_then(Value::as_str);
            // NEVER let untrusted LLM `args["owner_user_id"]` override or query another tenant
            // when `ctx.user_id` is set.
            let user_filter = if ctx.user_id.is_some() {
                None
            } else {
                args.get("owner_user_id").and_then(Value::as_str)
            };
            match svc.list_workflows(bot_filter, user_filter, enabled_only) {
                Ok(records) => {
                    let items: Vec<Value> = records
                        .iter()
                        .filter(|r| ensure_workflow_caller_access(ctx, r).is_ok())
                        .map(|r| workflow_record_to_json(&svc, r))
                        .collect();
                    let out = json!({
                        "runtime": FABUSHI_INTERNAL_RUNTIME,
                        "total": items.len(),
                        "workflows": items,
                    });
                    HermesToolResult::ok(
                        "workflow_manage",
                        serde_json::to_string_pretty(&out).unwrap_or_default(),
                        Some(out),
                    )
                }
                Err(e) => HermesToolResult::err("workflow_manage", e.to_string()),
            }
        }
        "validate" => {
            let schedule = match parse_schedule_from_args(&args) {
                Ok(s) => s,
                Err(e) => return HermesToolResult::err("workflow_manage", e),
            };
            let (wf, mode) = match build_workflow_from_args(&args, None) {
                Ok(pair) => pair,
                Err(e) => return HermesToolResult::err("workflow_manage", e),
            };
            let report = svc.validate_workflow(&wf, mode, schedule.as_ref());
            let val = serde_json::to_value(&report).unwrap_or(Value::Null);
            if report.valid {
                HermesToolResult::ok(
                    "workflow_manage",
                    serde_json::to_string_pretty(&val).unwrap_or_default(),
                    Some(val),
                )
            } else {
                let err_text = report
                    .into_result()
                    .err()
                    .unwrap_or_else(|| "workflow validation failed".to_string());
                HermesToolResult::err("workflow_manage", err_text)
            }
        }
        "preview_schedule" => {
            let spec = match parse_schedule_from_args(&args) {
                Ok(Some(s)) => s,
                Ok(None) => {
                    return HermesToolResult::err(
                        "workflow_manage",
                        "preview_schedule requires `schedule_cron` (or `interval_secs` / `delay_secs` / `run_at_ms`)",
                    );
                }
                Err(e) => return HermesToolResult::err("workflow_manage", e),
            };
            let count = args
                .get("count")
                .and_then(Value::as_u64)
                .map(|c| c as usize)
                .unwrap_or(5)
                .clamp(1, 20);
            match svc.preview_schedule(&spec, count) {
                Ok(previews) => {
                    let out = json!({
                        "runtime": FABUSHI_INTERNAL_RUNTIME,
                        "schedule": spec,
                        "next_runs": previews,
                    });
                    HermesToolResult::ok(
                        "workflow_manage",
                        serde_json::to_string_pretty(&out).unwrap_or_default(),
                        Some(out),
                    )
                }
                Err(e) => HermesToolResult::err("workflow_manage", e.to_string()),
            }
        }
        "create" => {
            let schedule = match parse_schedule_from_args(&args) {
                Ok(s) => s,
                Err(e) => return HermesToolResult::err("workflow_manage", e),
            };
            let misfire_policy = parse_misfire_policy(&args);
            let enabled = args.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            let owner_bot_id = ctx
                .bound_agent_id
                .clone()
                .or_else(|| ctx.bot_id.map(|b| b.to_string()));
            let owner_user_id = ctx.user_id.map(|u| u.to_string());
            let (target_chat_id, deliver_to_chat) =
                resolve_delivery_from_args(&args, ctx, schedule.is_some());
            let has_explicit_self_heal = args.get("self_heal").is_some_and(|v| !v.is_null());

            let mode_raw = args
                .get("mode")
                .or_else(|| args.get("execution_mode"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase());

            let created_res = if !has_explicit_self_heal
                && (matches!(
                    mode_raw.as_deref(),
                    Some("script" | "zero_token_script" | "pure_script")
                ) || (mode_raw.is_none()
                    && (args.get("inline_script").is_some_and(|v| !v.is_null())
                        || args
                            .get("script_program")
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.trim().is_empty()))))
            {
                svc.create_quick_script_workflow(QuickScriptWorkflowRequest {
                    workflow_id: args
                        .get("workflow_id")
                        .or_else(|| args.get("id"))
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                    name: args
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("Fabushi Script Workflow")
                        .to_string(),
                    description: args
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    owner_bot_id,
                    owner_user_id,
                    target_chat_id,
                    deliver_to_chat,
                    interpreter: args
                        .get("interpreter")
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                    inline_script: args
                        .get("inline_script")
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                    program: args
                        .get("script_program")
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                    args: parse_string_vec(args.get("script_args")),
                    cwd: args
                        .get("script_cwd")
                        .or_else(|| args.get("cwd"))
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                    env: parse_string_map(args.get("env")),
                    timeout_secs: args.get("timeout_secs").and_then(Value::as_u64),
                    schedule,
                    misfire_policy,
                    enabled,
                })
            } else if !has_explicit_self_heal
                && (matches!(
                    mode_raw.as_deref(),
                    Some("browser_script" | "browser" | "zero_token_browser")
                ) || (mode_raw.is_none()
                    && (args.get("browser_app").is_some_and(|v| !v.is_null())
                        || args.get("browser_steps").is_some_and(|v| !v.is_null()))))
            {
                let name = args
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("Fabushi Browser Workflow")
                    .to_string();
                let app = match parse_browser_app_from_args(&args, &name) {
                    Ok(a) => a,
                    Err(e) => return HermesToolResult::err("workflow_manage", e),
                };
                svc.create_browser_script_workflow(QuickBrowserWorkflowRequest {
                    workflow_id: args
                        .get("workflow_id")
                        .or_else(|| args.get("id"))
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                    name,
                    description: args
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    owner_bot_id,
                    owner_user_id,
                    target_chat_id,
                    deliver_to_chat,
                    app,
                    params: parse_string_map(args.get("params")),
                    session_namespace: args
                        .get("session_namespace")
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                    schedule,
                    misfire_policy,
                    enabled,
                })
            } else if !has_explicit_self_heal
                && (matches!(
                    mode_raw.as_deref(),
                    Some("computer_script" | "desktop_script" | "zero_token_computer" | "computer")
                ) || (mode_raw.is_none()
                    && (args.get("computer_app").is_some_and(|v| !v.is_null())
                        || args.get("computer_steps").is_some_and(|v| !v.is_null()))))
            {
                let name = args
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("Fabushi Computer Workflow")
                    .to_string();
                let app = match parse_computer_app_from_args(&args, &name) {
                    Ok(a) => a,
                    Err(e) => return HermesToolResult::err("workflow_manage", e),
                };
                svc.create_computer_script_workflow(QuickComputerWorkflowRequest {
                    workflow_id: args
                        .get("workflow_id")
                        .or_else(|| args.get("id"))
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                    name,
                    description: args
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    owner_bot_id,
                    owner_user_id,
                    target_chat_id,
                    deliver_to_chat,
                    app,
                    params: parse_string_map(args.get("params")),
                    auto_checkpoint_on_blocked: args
                        .get("auto_checkpoint_on_blocked")
                        .and_then(Value::as_bool)
                        .unwrap_or(true),
                    schedule,
                    misfire_policy,
                    enabled,
                })
            } else {
                let (workflow, mode) = match build_workflow_from_args(&args, None) {
                    Ok(pair) => pair,
                    Err(e) => return HermesToolResult::err("workflow_manage", e),
                };
                svc.create_workflow(CreateWorkflowInput {
                    owner_bot_id,
                    owner_user_id,
                    target_chat_id,
                    deliver_to_chat,
                    mode,
                    workflow,
                    schedule,
                    misfire_policy,
                    enabled,
                })
            };

            match created_res {
                Ok(rec) => {
                    let payload = workflow_record_to_json(&svc, &rec);
                    let ui_action = HermesUiAction {
                        action_type: "workflow_updated".to_string(),
                        payload: json!({
                            "action": "created",
                            "workflow_id": rec.workflow_id,
                            "name": rec.name,
                        }),
                    };
                    ctx.emit_ui(&ui_action);
                    HermesToolResult::ok(
                        "workflow_manage",
                        serde_json::to_string_pretty(&payload).unwrap_or_default(),
                        Some(payload),
                    )
                    .with_ui_action(ui_action)
                }
                Err(e) => HermesToolResult::err("workflow_manage", e.to_string()),
            }
        }
        "update" => {
            let Some(id) = args
                .get("workflow_id")
                .or_else(|| args.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return HermesToolResult::err("workflow_manage", "Missing required `workflow_id`");
            };
            if let Err(err) = require_accessible_workflow(&svc, ctx, id) {
                return HermesToolResult::err("workflow_manage", err);
            }
            let schedule_patch = if args.get("clear_schedule").and_then(Value::as_bool) == Some(true)
            {
                Some(None)
            } else {
                match parse_schedule_from_args(&args) {
                    Ok(Some(spec)) => Some(Some(spec)),
                    Ok(None) => None,
                    Err(e) => return HermesToolResult::err("workflow_manage", e),
                }
            };
            let target_chat_patch = if args.get("clear_target_chat").and_then(Value::as_bool)
                == Some(true)
            {
                Some(None)
            } else {
                args.get("target_chat_id")
                    .and_then(Value::as_i64)
                    .map(Some)
            };
            let has_wf_body = args.get("inline_script").is_some_and(|v| !v.is_null())
                || args.get("script_program").is_some_and(|v| !v.is_null())
                || args.get("browser_app").is_some_and(|v| !v.is_null())
                || args.get("browser_steps").is_some_and(|v| !v.is_null())
                || args.get("computer_app").is_some_and(|v| !v.is_null())
                || args.get("computer_steps").is_some_and(|v| !v.is_null())
                || args.get("prompt").is_some_and(|v| !v.is_null())
                || args.get("workflow_json").is_some_and(|v| !v.is_null());
            let (wf_opt, mode_opt) = if has_wf_body {
                match build_workflow_from_args(&args, Some(id.to_string())) {
                    Ok((wf, mode)) => (Some(wf), Some(mode)),
                    Err(e) => return HermesToolResult::err("workflow_manage", e),
                }
            } else {
                let mode_opt = args
                    .get("mode")
                    .or_else(|| args.get("execution_mode"))
                    .and_then(Value::as_str)
                    .and_then(WorkflowExecutionMode::parse);
                (None, mode_opt)
            };
            let patch = UpdateWorkflowInput {
                name: args
                    .get("name")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                description: args
                    .get("description")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                mode: mode_opt,
                workflow: wf_opt,
                schedule: schedule_patch,
                misfire_policy: args
                    .get("misfire_policy")
                    .is_some()
                    .then(|| parse_misfire_policy(&args)),
                enabled: args.get("enabled").and_then(Value::as_bool),
                target_chat_id: target_chat_patch,
                deliver_to_chat: args.get("deliver_to_chat").and_then(Value::as_bool),
            };
            match svc.update_workflow(id, patch) {
                Ok(rec) => {
                    let payload = workflow_record_to_json(&svc, &rec);
                    let ui_action = HermesUiAction {
                        action_type: "workflow_updated".to_string(),
                        payload: json!({ "action": "updated", "workflow_id": rec.workflow_id }),
                    };
                    ctx.emit_ui(&ui_action);
                    HermesToolResult::ok(
                        "workflow_manage",
                        serde_json::to_string_pretty(&payload).unwrap_or_default(),
                        Some(payload),
                    )
                    .with_ui_action(ui_action)
                }
                Err(e) => HermesToolResult::err("workflow_manage", e.to_string()),
            }
        }
        "get" => {
            let Some(id) = args
                .get("workflow_id")
                .or_else(|| args.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return HermesToolResult::err("workflow_manage", "Missing required `workflow_id`");
            };
            match require_accessible_workflow(&svc, ctx, id) {
                Ok(rec) => {
                    let mut payload = workflow_record_to_json(&svc, &rec);
                    if let Some(obj) = payload.as_object_mut() {
                        obj.insert(
                            "workflow".to_string(),
                            serde_json::to_value(&rec.workflow).unwrap_or(Value::Null),
                        );
                    }
                    HermesToolResult::ok(
                        "workflow_manage",
                        serde_json::to_string_pretty(&payload).unwrap_or_default(),
                        Some(payload),
                    )
                }
                Err(e) => HermesToolResult::err("workflow_manage", e),
            }
        }
        "delete" => {
            let Some(id) = args
                .get("workflow_id")
                .or_else(|| args.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return HermesToolResult::err("workflow_manage", "Missing required `workflow_id`");
            };
            if let Err(err) = require_accessible_workflow(&svc, ctx, id) {
                return HermesToolResult::err("workflow_manage", err);
            }
            match svc.delete_workflow(id) {
                Ok(deleted) => {
                    let payload = json!({
                        "workflow_id": id,
                        "deleted": deleted,
                        "runtime": FABUSHI_INTERNAL_RUNTIME,
                    });
                    if deleted {
                        let ui_action = HermesUiAction {
                            action_type: "workflow_updated".to_string(),
                            payload: json!({ "action": "deleted", "workflow_id": id }),
                        };
                        ctx.emit_ui(&ui_action);
                        HermesToolResult::ok(
                            "workflow_manage",
                            serde_json::to_string_pretty(&payload).unwrap_or_default(),
                            Some(payload),
                        )
                        .with_ui_action(ui_action)
                    } else {
                        HermesToolResult::err(
                            "workflow_manage",
                            format!("Workflow '{id}' not found"),
                        )
                    }
                }
                Err(e) => HermesToolResult::err("workflow_manage", e.to_string()),
            }
        }
        "pause" | "resume" => {
            let Some(id) = args
                .get("workflow_id")
                .or_else(|| args.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return HermesToolResult::err("workflow_manage", "Missing required `workflow_id`");
            };
            if let Err(err) = require_accessible_workflow(&svc, ctx, id) {
                return HermesToolResult::err("workflow_manage", err);
            }
            let res = if action == "pause" {
                svc.pause_workflow(id)
            } else {
                svc.resume_workflow(id)
            };
            match res {
                Ok(rec) => {
                    let payload = workflow_record_to_json(&svc, &rec);
                    let ui_action = HermesUiAction {
                        action_type: "workflow_updated".to_string(),
                        payload: json!({ "action": action, "workflow_id": rec.workflow_id }),
                    };
                    ctx.emit_ui(&ui_action);
                    HermesToolResult::ok(
                        "workflow_manage",
                        serde_json::to_string_pretty(&payload).unwrap_or_default(),
                        Some(payload),
                    )
                    .with_ui_action(ui_action)
                }
                Err(e) => HermesToolResult::err("workflow_manage", e.to_string()),
            }
        }
        "run_now" => {
            let Some(id) = args
                .get("workflow_id")
                .or_else(|| args.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return HermesToolResult::err("workflow_manage", "Missing required `workflow_id`");
            };
            let rec = match require_accessible_workflow(&svc, ctx, id) {
                Ok(r) => r,
                Err(err) => return HermesToolResult::err("workflow_manage", err),
            };
            let dry_run = args.get("dry_run").and_then(Value::as_bool).unwrap_or(false);
            let inputs = args.get("inputs").cloned().unwrap_or(Value::Null);
            let tz = schedule_timezone(rec.schedule.as_ref()).map(ToString::to_string);

            match svc.run_workflow_now(id, dry_run, inputs).await {
                Ok(report) => {
                    let payload = run_report_to_json(&report, tz.as_deref());
                    let ui_action = HermesUiAction {
                        action_type: "workflow_updated".to_string(),
                        payload: json!({
                            "action": "run_now",
                            "workflow_id": id,
                            "run_id": report.run_id,
                            "status": report.status.as_str(),
                            "dry_run": report.dry_run,
                        }),
                    };
                    ctx.emit_ui(&ui_action);
                    let text = serde_json::to_string_pretty(&payload).unwrap_or_default();
                    if report.status == WorkflowRunStatus::Failed {
                        let mut res = HermesToolResult::err(
                            "workflow_manage",
                            report
                                .error
                                .clone()
                                .unwrap_or_else(|| format!("Workflow '{id}' failed")),
                        );
                        res.structured = Some(payload);
                        res.with_ui_action(ui_action)
                    } else {
                        HermesToolResult::ok("workflow_manage", text, Some(payload))
                            .with_ui_action(ui_action)
                    }
                }
                Err(e) => HermesToolResult::err("workflow_manage", e.to_string()),
            }
        }
        "runs" | "history" => {
            let id_opt = args
                .get("workflow_id")
                .or_else(|| args.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(wid) = id_opt {
                if let Err(err) = require_accessible_workflow(&svc, ctx, wid) {
                    return HermesToolResult::err("workflow_manage", err);
                }
            }
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(20)
                .clamp(1, 100);
            match svc.list_runs(id_opt, limit) {
                Ok(mut runs) => {
                    if id_opt.is_none() && ctx.user_id.is_some() {
                        runs.retain(|run| {
                            svc.get_workflow(&run.workflow_id)
                                .ok()
                                .flatten()
                                .is_none_or(|rec| ensure_workflow_caller_access(ctx, &rec).is_ok())
                        });
                    }
                    let out = json!({
                        "runtime": FABUSHI_INTERNAL_RUNTIME,
                        "workflow_id": id_opt,
                        "total": runs.len(),
                        "runs": runs,
                    });
                    HermesToolResult::ok(
                        "workflow_manage",
                        serde_json::to_string_pretty(&out).unwrap_or_default(),
                        Some(out),
                    )
                }
                Err(e) => HermesToolResult::err("workflow_manage", e.to_string()),
            }
        }
        "run_detail" => {
            let Some(run_id) = args
                .get("run_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return HermesToolResult::err("workflow_manage", "Missing required `run_id`");
            };
            match svc.get_run(run_id) {
                Ok(Some(state)) => {
                    if let Ok(Some(rec)) = svc.get_workflow(&state.workflow_id) {
                        if let Err(err) = ensure_workflow_caller_access(ctx, &rec) {
                            return HermesToolResult::err("workflow_manage", err);
                        }
                    }
                    let payload = serde_json::to_value(&state).unwrap_or(Value::Null);
                    HermesToolResult::ok(
                        "workflow_manage",
                        serde_json::to_string_pretty(&payload).unwrap_or_default(),
                        Some(payload),
                    )
                }
                Ok(None) => HermesToolResult::err(
                    "workflow_manage",
                    format!("Workflow run '{run_id}' not found"),
                ),
                Err(e) => HermesToolResult::err("workflow_manage", e.to_string()),
            }
        }
        "resume_checkpoint" => {
            let Some(run_id) = args
                .get("run_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return HermesToolResult::err("workflow_manage", "Missing required `run_id`");
            };
            if let Ok(Some(state)) = svc.get_run(run_id) {
                if let Ok(Some(rec)) = svc.get_workflow(&state.workflow_id) {
                    if let Err(err) = ensure_workflow_caller_access(ctx, &rec) {
                        return HermesToolResult::err("workflow_manage", err);
                    }
                }
            }
            let dec_str = args
                .get("decision")
                .and_then(Value::as_str)
                .unwrap_or("approve")
                .trim()
                .to_ascii_lowercase();
            let payload = args.get("payload").cloned().unwrap_or_else(|| json!({}));
            let decision = match dec_str.as_str() {
                "approve" => ResumeDecision::Approve { payload },
                "reject" => ResumeDecision::Reject {
                    reason: args
                        .get("reason")
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                },
                "takeover_completed" | "takeover" => ResumeDecision::TakeoverCompleted {
                    payload,
                    resume_step_index: args
                        .get("resume_step_index")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize),
                },
                "event_received" | "event" => ResumeDecision::EventReceived { payload },
                "sleep_elapsed" | "sleep" => ResumeDecision::SleepElapsed,
                other => {
                    return HermesToolResult::err(
                        "workflow_manage",
                        format!(
                            "Unsupported checkpoint decision '{other}' (expected 'approve', 'reject', 'takeover_completed', 'event_received', or 'sleep_elapsed')"
                        ),
                    );
                }
            };
            match svc.resume_checkpoint(run_id, decision).await {
                Ok(report) => {
                    let out = run_report_to_json(&report, None);
                    let text = serde_json::to_string_pretty(&out).unwrap_or_default();
                    if report.status == WorkflowRunStatus::Failed {
                        let mut res = HermesToolResult::err(
                            "workflow_manage",
                            report
                                .error
                                .clone()
                                .unwrap_or_else(|| format!("Resumed run '{run_id}' failed")),
                        );
                        res.structured = Some(out);
                        res
                    } else {
                        HermesToolResult::ok("workflow_manage", text, Some(out))
                    }
                }
                Err(e) => HermesToolResult::err("workflow_manage", e.to_string()),
            }
        }
        other => HermesToolResult::err(
            "workflow_manage",
            format!(
                "Unsupported workflow_manage action '{other}'. Supported: create, update, get, list, delete, validate, preview_schedule, run_now, pause, resume, runs, run_detail, resume_checkpoint"
            ),
        ),
    }
}

/// First-class `replay_browser_script_app` tool executing an `AutomationScriptApp`
/// deterministically (`used_llm: false`) inside Fabushi's built-in browser stack.
pub async fn tool_replay_browser_script_app(
    args: Value,
    ctx: &HermesToolContext,
) -> HermesToolResult {
    let name = args
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("Browser Script Replay");
    let app = match parse_browser_app_from_args(&args, name) {
        Ok(a) => a,
        Err(e) => return HermesToolResult::err("replay_browser_script_app", e),
    };
    let params = parse_string_map(args.get("params"));
    let dry_run = args.get("dry_run").and_then(Value::as_bool).unwrap_or(false);
    let auto_cp = args
        .get("auto_checkpoint_on_protected_page")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let start_step_index = args
        .get("start_step_index")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(0);
    let session_namespace = args
        .get("session_namespace")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let session_id = args
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(ctx.session_id.as_str())
        .to_string();

    if let Some(ref orch) = ctx.bot_browser {
        let screenshot_dir = ctx
            .workflow_service
            .as_ref()
            .map(|s| s.workflows_root().join("_replay_screenshots"));
        let opts = ScriptRunOptions {
            params,
            dry_run,
            auto_checkpoint_on_protected_page: auto_cp,
            start_step_index,
            session_namespace,
            screenshot_dir,
            ..ScriptRunOptions::workflow_default()
        };
        return match orch.run_workflow_script_app(&session_id, &app, opts).await {
            Ok(outcome) => {
                let payload = serde_json::to_value(&outcome).unwrap_or(Value::Null);
                let text = serde_json::to_string_pretty(&payload).unwrap_or_default();
                if outcome.status == bot_browser::script_app::WorkflowBrowserScriptStatus::Failed {
                    let mut res = HermesToolResult::err(
                        "replay_browser_script_app",
                        outcome
                            .error
                            .clone()
                            .unwrap_or_else(|| "Browser script replay failed".to_string()),
                    );
                    res.structured = Some(payload);
                    res
                } else {
                    HermesToolResult::ok("replay_browser_script_app", text, Some(payload))
                }
            }
            Err(e) => HermesToolResult::err("replay_browser_script_app", e.to_string()),
        };
    }

    if let Some(ref registry) = ctx.browser_sessions {
        return match registry.replay_script(&session_id, &app, &params, None).await {
            Ok(report) => {
                let payload = serde_json::to_value(&report).unwrap_or(Value::Null);
                let text = serde_json::to_string_pretty(&payload).unwrap_or_default();
                if report.success {
                    HermesToolResult::ok("replay_browser_script_app", text, Some(payload))
                } else {
                    let mut res = HermesToolResult::err(
                        "replay_browser_script_app",
                        report
                            .error
                            .clone()
                            .unwrap_or_else(|| "Browser script replay failed".to_string()),
                    );
                    res.structured = Some(payload);
                    res
                }
            }
            Err(e) => HermesToolResult::err("replay_browser_script_app", e.to_string()),
        };
    }

    HermesToolResult::err(
        "replay_browser_script_app",
        "No built-in BotBrowserOrchestrator or BrowserSessionRegistry is attached to replay browser scripts.",
    )
}

/// First-class `distill_automation_workflow` tool condensing verified session Web/Computer
/// action traces OR explicit declarative segments (`segments`, `computer_steps`, `browser_steps`,
/// `inline_script`) into a validated, parameterized, strictly **0-Token** `DurableWorkflow`.
///
/// Supports optional one-call persistence (`save: true`), dry-run verification (`dry_run: true`),
/// and scheduling (`schedule_cron`/`interval_secs`/`delay_secs`/`run_at_ms`).
pub async fn tool_distill_automation_workflow(
    args: Value,
    ctx: &HermesToolContext,
) -> HermesToolResult {
    let Some(name) = args
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
    else {
        return HermesToolResult::err(
            "distill_automation_workflow",
            "Missing required non-empty `name` parameter",
        );
    };
    let description = args
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let workflow_id = args
        .get("workflow_id")
        .or_else(|| args.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let schedule = match parse_schedule_from_args(&args) {
        Ok(s) => s,
        Err(e) => return HermesToolResult::err("distill_automation_workflow", e),
    };
    let parameters = parse_string_map(args.get("parameters").or_else(|| args.get("params")));
    let self_heal = parse_self_heal_from_args(&args);
    let target_sid = args
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(ctx.session_id.as_str());

    let mut segments: Vec<DistillSegment> = Vec::new();
    let mut trace_sources: Vec<String> = Vec::new();

    // 1. Explicit declarative `segments` array.
    if let Some(seg_val) = args.get("segments").filter(|v| !v.is_null()) {
        match serde_json::from_value::<Vec<DistillSegment>>(seg_val.clone()) {
            Ok(parsed) => segments.extend(parsed),
            Err(e) => {
                return HermesToolResult::err(
                    "distill_automation_workflow",
                    format!("Invalid `segments` JSON: {e}"),
                );
            }
        }
    }

    // 2. Explicit `browser_app` / `browser_steps`.
    if args.get("browser_app").is_some_and(|v| !v.is_null())
        || args.get("browser_steps").is_some_and(|v| !v.is_null())
    {
        match parse_browser_app_from_args(&args, &name) {
            Ok(app) => {
                segments.push(DistillSegment::Browser {
                    id: None,
                    title: format!("Web: {}", app.name),
                    app,
                    params: parameters.clone(),
                    route: fabushi_harness::BrowserExecutionTarget::Auto,
                    has_http_fallback: false,
                    session_namespace: args
                        .get("session_namespace")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string),
                    auto_checkpoint_on_protected_page: args
                        .get("auto_checkpoint_on_protected_page")
                        .and_then(Value::as_bool)
                        .unwrap_or(true),
                    output_key: Some("browser".to_string()),
                });
            }
            Err(e) => return HermesToolResult::err("distill_automation_workflow", e),
        }
    }

    // 3. Explicit `computer_app` / `computer_steps`.
    if args.get("computer_app").is_some_and(|v| !v.is_null())
        || args.get("computer_steps").is_some_and(|v| !v.is_null())
    {
        match parse_computer_app_from_args(&args, &name) {
            Ok(app) => {
                segments.push(DistillSegment::Computer {
                    id: None,
                    title: format!("Computer: {}", app.name),
                    app,
                    params: parameters.clone(),
                    auto_checkpoint_on_blocked: args
                        .get("auto_checkpoint_on_blocked")
                        .and_then(Value::as_bool)
                        .unwrap_or(true),
                    output_key: Some("computer".to_string()),
                });
            }
            Err(e) => return HermesToolResult::err("distill_automation_workflow", e),
        }
    }

    // 4. Explicit `inline_script` / `script_program`.
    if args.get("inline_script").is_some_and(|v| !v.is_null())
        || args
            .get("script_program")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
    {
        let inline_script = args
            .get("inline_script")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let interpreter = args
            .get("interpreter")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let program = args
            .get("script_program")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| interpreter.clone())
            .unwrap_or_else(|| "sh".to_string());
        segments.push(DistillSegment::Script {
            id: None,
            title: format!("Script: {name}"),
            program,
            args: parse_string_vec(args.get("script_args")),
            interpreter,
            inline_script,
            cwd: args
                .get("script_cwd")
                .or_else(|| args.get("cwd"))
                .and_then(Value::as_str)
                .map(ToString::to_string),
            env: parse_string_map(args.get("env")),
            timeout_secs: args.get("timeout_secs").and_then(Value::as_u64),
            allow_workspace_write: true,
            output_key: Some("script".to_string()),
        });
    }

    // 5. Condense verified session automation traces when requested or when no explicit segments were passed.
    let use_session_trace = args
        .get("from_session_trace")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| segments.is_empty());

    if use_session_trace {
        let mut added_browser_from_registry = false;
        if let Some(ref registry) = ctx.browser_sessions {
            let meta = ScriptAppMetadata {
                name: name.clone(),
                slug: None,
                description: description.clone(),
                category: "workflow".to_string(),
                target_domains: parse_string_vec(args.get("target_domains")),
                ..Default::default()
            };
            if let Ok(app) = registry.distill_script(target_sid, meta) {
                added_browser_from_registry = true;
                trace_sources.push(format!("browser_session_trace({} steps)", app.steps.len()));
                segments.push(DistillSegment::Browser {
                    id: None,
                    title: format!("Web: {}", app.name),
                    app,
                    params: parameters.clone(),
                    route: fabushi_harness::BrowserExecutionTarget::Auto,
                    has_http_fallback: false,
                    session_namespace: args
                        .get("session_namespace")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string),
                    auto_checkpoint_on_protected_page: args
                        .get("auto_checkpoint_on_protected_page")
                        .and_then(Value::as_bool)
                        .unwrap_or(true),
                    output_key: Some("browser".to_string()),
                });
            }
        }

        let recorded = ctx.automation_traces.snapshot(target_sid);
        if !recorded.is_empty() {
            if !added_browser_from_registry {
                let browser_steps: Vec<ScriptStep> = recorded
                    .iter()
                    .flat_map(|r| r.inferred_browser_steps.iter().cloned())
                    .collect();
                if !browser_steps.is_empty() {
                    let mut domains = parse_string_vec(args.get("target_domains"));
                    for step in &browser_steps {
                        if let ScriptStep::Navigate { url_template } = step {
                            if let Ok(parsed) = reqwest::Url::parse(url_template) {
                                if let Some(host) = parsed.host_str() {
                                    if !domains.iter().any(|d| d == host) {
                                        domains.push(host.to_string());
                                    }
                                }
                            }
                        }
                    }
                    let step_len = browser_steps.len();
                    let raw_slug = name
                        .chars()
                        .map(|c| {
                            if c.is_ascii_alphanumeric() {
                                c.to_ascii_lowercase()
                            } else {
                                '-'
                            }
                        })
                        .collect::<String>()
                        .trim_matches('-')
                        .to_string();
                    let clean_slug = if raw_slug.is_empty() {
                        format!("browser-wf-{}", &Uuid::new_v4().simple().to_string()[..8])
                    } else {
                        raw_slug
                    };
                    let app = AutomationScriptApp {
                        schema_version: SCRIPT_APP_SCHEMA_VERSION,
                        app_id: format!("app_{}", Uuid::new_v4().simple()),
                        slug: clean_slug,
                        name: name.clone(),
                        version: "1.0.0".to_string(),
                        description: description.clone(),
                        category: "workflow".to_string(),
                        target_domains: domains,
                        parameters: Vec::new(),
                        steps: browser_steps,
                        required_capabilities: Vec::new(),
                        author_id: None,
                        source_trace_summary: Some(format!(
                            "Distilled from {step_len} verified browser tool action(s) in session `{target_sid}`"
                        )),
                    };
                    trace_sources.push(format!("session_browser_trace({step_len} steps)"));
                    segments.push(DistillSegment::Browser {
                        id: None,
                        title: format!("Web: {name}"),
                        app,
                        params: parameters.clone(),
                        route: fabushi_harness::BrowserExecutionTarget::Auto,
                        has_http_fallback: false,
                        session_namespace: args
                            .get("session_namespace")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string),
                        auto_checkpoint_on_protected_page: args
                            .get("auto_checkpoint_on_protected_page")
                            .and_then(Value::as_bool)
                            .unwrap_or(true),
                        output_key: Some("browser".to_string()),
                    });
                }
            }

            let mut computer_steps: Vec<ComputerStep> = Vec::new();
            let mut inferred_target_app: Option<String> = args
                .get("target_app")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let mut inferred_node_id: Option<String> = args
                .get("computer_node_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let mut shell_commands: Vec<String> = Vec::new();

            for rec in &recorded {
                if inferred_target_app.is_none() {
                    inferred_target_app = rec.target_app.clone();
                }
                if inferred_node_id.is_none() {
                    inferred_node_id = rec.computer_node_id.clone();
                }
                if let Some(ref cstep) = rec.inferred_computer_step {
                    computer_steps.push(cstep.clone());
                }
                if let Some(ref cmd) = rec.inferred_shell_command {
                    let risk = evaluate_command_risk_detailed(cmd);
                    if risk.rule_id.as_deref() != Some("external_os_scheduler_persistence")
                        && !matches!(risk.assessment, RiskAssessment::Dangerous { .. })
                    {
                        shell_commands.push(cmd.clone());
                    }
                }
            }

            if !computer_steps.is_empty() {
                let count = computer_steps.len();
                match distill_computer_steps_to_app(
                    None,
                    name.clone(),
                    description.clone(),
                    inferred_target_app,
                    inferred_node_id,
                    computer_steps,
                    parse_computer_parameters(&args),
                ) {
                    Ok(mut app) => {
                        app.source_trace_summary = Some(format!(
                            "Distilled from {count} verified computer action(s) in session `{target_sid}`"
                        ));
                        trace_sources.push(format!("session_computer_trace({count} steps)"));
                        segments.push(DistillSegment::Computer {
                            id: None,
                            title: format!("Computer: {}", app.name),
                            app,
                            params: parameters.clone(),
                            auto_checkpoint_on_blocked: args
                                .get("auto_checkpoint_on_blocked")
                                .and_then(Value::as_bool)
                                .unwrap_or(true),
                            output_key: Some("computer".to_string()),
                        });
                    }
                    Err(e) => return HermesToolResult::err("distill_automation_workflow", e),
                }
            }

            if !shell_commands.is_empty() {
                let joined = format!("set -eu\n{}", shell_commands.join("\n"));
                trace_sources.push(format!("session_shell_trace({} cmds)", shell_commands.len()));
                segments.push(DistillSegment::Script {
                    id: None,
                    title: format!("Script: {name}"),
                    program: "sh".to_string(),
                    args: Vec::new(),
                    interpreter: Some("sh".to_string()),
                    inline_script: Some(joined),
                    cwd: None,
                    env: parse_string_map(args.get("env")),
                    timeout_secs: args.get("timeout_secs").and_then(Value::as_u64),
                    allow_workspace_write: true,
                    output_key: Some("script".to_string()),
                });
            }
        }
    }

    if segments.is_empty() {
        return HermesToolResult::err(
            "distill_automation_workflow",
            format!(
                "No automation segments or verified session actions found for session '{target_sid}'. Execute computer_*/browser_* steps first or pass explicit `segments`, `computer_steps`, `browser_steps`, or `inline_script`."
            ),
        );
    }

    let trigger_source = if schedule.is_some() {
        "schedule".to_string()
    } else {
        "manual".to_string()
    };

    let artifact = match distill_zero_token_workflow(
        DistillAutomationRequest {
            workflow_id,
            name: name.clone(),
            description,
            trigger_source,
            parameters,
            segments,
            self_heal,
        },
        schedule.as_ref(),
    ) {
        Ok(a) => a,
        Err(e) => return HermesToolResult::err("distill_automation_workflow", e),
    };

    let save = args.get("save").and_then(Value::as_bool).unwrap_or(false);
    let dry_run = args.get("dry_run").and_then(Value::as_bool).unwrap_or(false);
    let owner_bot_id = ctx
        .bound_agent_id
        .clone()
        .or_else(|| ctx.bot_id.map(|b| b.to_string()));
    let owner_user_id = ctx.user_id.map(|u| u.to_string());
    let (target_chat_id, deliver_to_chat) =
        resolve_delivery_from_args(&args, ctx, schedule.is_some());

    let mut saved_record_json: Option<Value> = None;
    let mut ui_action_opt: Option<HermesUiAction> = None;

    if save {
        let svc = match resolve_workflow_service("distill_automation_workflow", ctx) {
            Ok(s) => s,
            Err(err) => return err,
        };
        let misfire_policy = parse_misfire_policy(&args);
        let enabled = args.get("enabled").and_then(Value::as_bool).unwrap_or(true);
        match svc.create_workflow(CreateWorkflowInput {
            owner_bot_id: owner_bot_id.clone(),
            owner_user_id: owner_user_id.clone(),
            target_chat_id,
            deliver_to_chat,
            mode: artifact.mode,
            workflow: artifact.workflow.clone(),
            schedule: schedule.clone(),
            misfire_policy,
            enabled,
        }) {
            Ok(rec) => {
                saved_record_json = Some(workflow_record_to_json(&svc, &rec));
                let ui_action = HermesUiAction {
                    action_type: "workflow_updated".to_string(),
                    payload: json!({
                        "action": "distilled_created",
                        "workflow_id": rec.workflow_id,
                        "name": rec.name,
                    }),
                };
                ctx.emit_ui(&ui_action);
                ui_action_opt = Some(ui_action);
            }
            Err(e) => return HermesToolResult::err("distill_automation_workflow", e.to_string()),
        }
    }

    let mut dry_run_report_json: Option<Value> = None;
    let mut dry_run_failed_err: Option<String> = None;

    if dry_run {
        let svc = match resolve_workflow_service("distill_automation_workflow", ctx) {
            Ok(s) => s,
            Err(err) => return err,
        };
        let report_res = if save {
            svc.run_workflow_now(&artifact.workflow.workflow_id, true, json!({}))
                .await
                .map_err(|e| e.to_string())
        } else {
            svc.engine()
                .run_with_options(
                    &artifact.workflow,
                    WorkflowRunOptions {
                        dry_run: true,
                        trigger_source: "dry_run".to_string(),
                        inputs: json!({
                            "workflow_id": artifact.workflow.workflow_id,
                            "workflow_name": artifact.workflow.name,
                            "dry_run": true,
                        }),
                        strict_zero_token: true,
                        owner_bot_id,
                        owner_user_id,
                        target_chat_id,
                        ..WorkflowRunOptions::default()
                    },
                )
                .await
                .map_err(|e| e.to_string())
        };
        match report_res {
            Ok(report) => {
                if report.status == WorkflowRunStatus::Failed {
                    dry_run_failed_err = Some(
                        report
                            .error
                            .clone()
                            .unwrap_or_else(|| "Distilled workflow dry_run failed".to_string()),
                    );
                }
                dry_run_report_json = Some(run_report_to_json(
                    &report,
                    schedule_timezone(schedule.as_ref()),
                ));
            }
            Err(e) => {
                dry_run_failed_err = Some(e);
            }
        }
    }

    let payload = json!({
        "runtime": FABUSHI_INTERNAL_RUNTIME,
        "workflow_id": artifact.workflow.workflow_id,
        "name": artifact.workflow.name,
        "mode": artifact.mode.as_str(),
        "llm_tokens_used": 0,
        "step_count": artifact.step_count,
        "has_browser": artifact.has_browser,
        "has_computer": artifact.has_computer,
        "has_script": artifact.has_script,
        "has_http": artifact.has_http,
        "trace_sources": trace_sources,
        "validation": artifact.validation,
        "schedule": schedule,
        "saved": save,
        "record": saved_record_json,
        "dry_run": dry_run,
        "dry_run_report": dry_run_report_json,
        "workflow": artifact.workflow,
    });

    if let Some(err_msg) = dry_run_failed_err {
        let mut res = HermesToolResult::err("distill_automation_workflow", err_msg);
        res.structured = Some(payload);
        if let Some(act) = ui_action_opt {
            res = res.with_ui_action(act);
        }
        return res;
    }

    let mut res = HermesToolResult::ok(
        "distill_automation_workflow",
        serde_json::to_string_pretty(&payload).unwrap_or_default(),
        Some(payload),
    );
    if let Some(act) = ui_action_opt {
        res = res.with_ui_action(act);
    }
    res
}

/// Intercepts `cronjob_manage` calls and routes creations (zero-token scripts/browser/computer,
/// `delay_secs`/`run_at_ms`/`interval_secs`, AND `ai_prompt` whenever `svc.has_ai_driver()`)
/// plus workflow-owned ID operations directly into `FabushiWorkflowService`.
///
/// Preserves full backward compatibility for existing legacy cron IDs on
/// `list`/`get`/`pause`/`resume`/`delete`/`run_now`/`history`/`preview`.
pub async fn try_handle_cron_via_workflow_service(
    args: &Value,
    ctx: &HermesToolContext,
) -> Option<HermesToolResult> {
    let svc = ctx.workflow_service.as_ref()?;
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("list")
        .trim()
        .to_ascii_lowercase();

    match action.as_str() {
        "create" => {
            let mode = args
                .get("execution_mode")
                .or_else(|| args.get("mode"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase());
            let is_zero_token_or_hybrid = matches!(
                mode.as_deref(),
                Some(
                    "zero_token_script"
                        | "zero_token_workflow"
                        | "script"
                        | "pure_script"
                        | "browser_script"
                        | "zero_token_browser"
                        | "computer_script"
                        | "desktop_script"
                        | "zero_token_computer"
                        | "workflow"
                        | "hybrid"
                        | "hybrid_workflow"
                )
            ) || args.get("inline_script").is_some_and(|v| !v.is_null())
                || args
                    .get("script_program")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty())
                || args.get("workflow_json").is_some_and(|v| !v.is_null())
                || args.get("browser_app").is_some_and(|v| !v.is_null())
                || args.get("browser_steps").is_some_and(|v| !v.is_null())
                || args.get("computer_app").is_some_and(|v| !v.is_null())
                || args.get("computer_steps").is_some_and(|v| !v.is_null());

            let has_modern_schedule = args.get("delay_secs").is_some_and(|v| !v.is_null())
                || args.get("run_at_ms").is_some_and(|v| !v.is_null())
                || args.get("interval_secs").is_some_and(|v| !v.is_null());

            let should_route = is_zero_token_or_hybrid || has_modern_schedule || svc.has_ai_driver();
            if !should_route {
                return None;
            }
            let mut forwarded = args.clone();
            if let Some(obj) = forwarded.as_object_mut() {
                obj.insert("action".to_string(), json!("create"));
                if !is_zero_token_or_hybrid
                    && !obj.contains_key("mode")
                    && !obj.contains_key("execution_mode")
                    && obj
                        .get("prompt")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty())
                {
                    obj.insert("mode".to_string(), json!("ai_prompt"));
                }
                if !obj.contains_key("deliver_to_chat")
                    && (obj.get("target_chat_id").and_then(Value::as_i64).is_some()
                        || ctx.chat_id.is_some())
                {
                    obj.insert("deliver_to_chat".to_string(), json!(true));
                }
            }
            let mut res = tool_workflow_manage(forwarded, ctx).await;
            res.tool_name = "cronjob_manage".to_string();
            Some(res)
        }
        "get" | "pause" | "resume" | "delete" | "run_now" | "history" | "runs" | "preview" => {
            let id = args
                .get("id")
                .or_else(|| args.get("workflow_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?;
            let rec = svc.get_workflow(id).ok().flatten()?;
            if let Err(err) = ensure_workflow_caller_access(ctx, &rec) {
                return Some(HermesToolResult::err("cronjob_manage", err));
            }
            if action == "preview" {
                let Some(spec) = rec.schedule.as_ref() else {
                    return Some(HermesToolResult::err(
                        "cronjob_manage",
                        format!("Workflow '{id}' has no schedule configured"),
                    ));
                };
                return match svc.preview_schedule(spec, 5) {
                    Ok(previews) => {
                        let out = json!({
                            "id": rec.workflow_id,
                            "runtime": FABUSHI_INTERNAL_RUNTIME,
                            "schedule": schedule_summary_str(rec.schedule.as_ref()),
                            "next_runs": previews,
                        });
                        Some(HermesToolResult::ok(
                            "cronjob_manage",
                            serde_json::to_string_pretty(&out).unwrap_or_default(),
                            Some(out),
                        ))
                    }
                    Err(e) => Some(HermesToolResult::err("cronjob_manage", e.to_string())),
                };
            }
            let mapped_action = if action == "history" { "runs" } else { action.as_str() };
            let mut forwarded = args.clone();
            if let Some(obj) = forwarded.as_object_mut() {
                obj.insert("action".to_string(), json!(mapped_action));
                obj.insert("workflow_id".to_string(), json!(id));
            }
            let mut res = tool_workflow_manage(forwarded, ctx).await;
            res.tool_name = "cronjob_manage".to_string();
            Some(res)
        }
        _ => None,
    }
}

/// Lists all workflow-backed scheduled jobs from `ctx.workflow_service` formatted as cron-list entries
/// so `cronjob_manage(action="list")` merges workflow jobs and legacy prompt cron jobs cleanly.
pub fn list_workflow_jobs_for_cron_merge(ctx: &HermesToolContext) -> Vec<Value> {
    let Some(ref svc) = ctx.workflow_service else {
        return Vec::new();
    };
    svc.list_workflows(None, None, false)
        .unwrap_or_default()
        .iter()
        .filter(|rec| ensure_workflow_caller_access(ctx, rec).is_ok())
        .map(|rec| workflow_record_to_json(svc, rec))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hermes::context::{PromptBuildInput, PromptBuilder, VolatileRuntimeContext};
    use crate::hermes::toolsets::{HermesStateBridge, HermesToolExecutor, SubagentDelegationOutcome, SubagentDelegationRequest};
    use std::future::Future;
    use std::pin::Pin;
    use tempfile::tempdir;

    /// Dummy `HermesStateBridge` that ALWAYS fails `cron_op` if accidentally reached — proves
    /// zero-token `workflow_manage` and `cronjob_manage` route directly to `FabushiWorkflowService`
    /// even when `ctx.state_bridge == Some(...)` (the exact production configuration!).
    struct TrapCronBridge;

    impl HermesStateBridge for TrapCronBridge {
        fn memory_op<'a>(&'a self, _a: &'a Value) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>> {
            Box::pin(async { Ok(json!({})) })
        }
        fn skill_op<'a>(&'a self, _a: &'a Value) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>> {
            Box::pin(async { Ok(json!({})) })
        }
        fn session_search<'a>(&'a self, _q: &'a str, _l: usize) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>> {
            Box::pin(async { Ok(json!({})) })
        }
        fn honcho_op<'a>(&'a self, _a: &'a Value) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>> {
            Box::pin(async { Ok(json!({})) })
        }
        fn cron_op<'a>(&'a self, args: &'a Value) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>> {
            Box::pin(async move {
                if args.get("action").and_then(Value::as_str) == Some("list") {
                    return Ok(json!({ "jobs": [] }));
                }
                Err("TrapCronBridge::cron_op should NOT be called for zero-token workflow jobs".to_string())
            })
        }
        fn kanban_op<'a>(&'a self, _ac: &'a str, _a: &'a Value) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>> {
            Box::pin(async { Ok(json!({})) })
        }
        fn delegate_subagent<'a>(&'a self, _r: SubagentDelegationRequest) -> Pin<Box<dyn Future<Output = Result<SubagentDelegationOutcome, String>> + Send + 'a>> {
            Box::pin(async { Err("unused".to_string()) })
        }
        fn emit_ui_action<'a>(&'a self, _a: HermesUiAction) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>> {
            Box::pin(async { Ok(json!({})) })
        }
    }

    #[tokio::test]
    async fn workflow_manage_and_cronjob_manage_execute_real_scripts_with_state_bridge_attached() {
        let dir = tempdir().expect("tempdir");
        let db = Arc::new(FabushiStateDb::open(dir.path().join("wf.db")).expect("db"));
        let svc = Arc::new(FabushiWorkflowService::new(db, dir.path().join("workflows")));

        let ctx = HermesToolContext::new(dir.path())
            .with_state_bridge(Arc::new(TrapCronBridge))
            .with_workflow_service(Arc::clone(&svc));

        // 1. workflow_manage create + validate + dry_run + live run_now at 0 LLM tokens!
        let created = HermesToolExecutor::execute(
            "workflow_manage",
            json!({
                "action": "create",
                "workflow_id": "wf_tax_monthly",
                "name": "Monthly Tax Script",
                "mode": "script",
                "interpreter": "sh",
                "inline_script": "printf 'TAX_OK dry=%s' \"$FABUSHI_WORKFLOW_DRY_RUN\"",
                "schedule_cron": "0 9 1 * *",
                "timezone": "Asia/Shanghai",
                "misfire_policy": "run_once_on_wake"
            }),
            &ctx,
        )
        .await;
        assert!(created.success, "workflow_manage create failed: {}", created.output);

        let dry = HermesToolExecutor::execute(
            "workflow_manage",
            json!({ "action": "run_now", "workflow_id": "wf_tax_monthly", "dry_run": true }),
            &ctx,
        )
        .await;
        assert!(dry.success, "workflow_manage dry_run failed: {}", dry.output);
        let dry_st = dry.structured.expect("dry structured");
        assert_eq!(dry_st["runtime"], json!(FABUSHI_INTERNAL_RUNTIME));
        assert_eq!(dry_st["llm_tokens_used"], json!(0));
        assert_eq!(dry_st["dry_run"], json!(true));
        assert_eq!(
            dry_st["step_outputs"]["run_script"]["script"]["stdout"],
            json!("TAX_OK dry=1")
        );

        let live = HermesToolExecutor::execute(
            "workflow_manage",
            json!({ "action": "run_now", "workflow_id": "wf_tax_monthly", "dry_run": false }),
            &ctx,
        )
        .await;
        assert!(live.success, "workflow_manage live run failed: {}", live.output);
        let live_st = live.structured.expect("live structured");
        assert_eq!(live_st["llm_tokens_used"], json!(0));
        assert_eq!(
            live_st["step_outputs"]["run_script"]["script"]["stdout"],
            json!("TAX_OK dry=0")
        );

        // 2. cronjob_manage(execution_mode="zero_token_script") MUST route through
        //    FabushiWorkflowService even with TrapCronBridge attached, and run real script!
        let cron_created = HermesToolExecutor::execute(
            "cronjob_manage",
            json!({
                "action": "create",
                "id": "cron_script_tax",
                "name": "Cron Pure Script",
                "schedule": "0 9 1 * *",
                "timezone": "Asia/Shanghai",
                "execution_mode": "zero_token_script",
                "interpreter": "sh",
                "inline_script": "printf 'CRON_REAL_SCRIPT_RAN'"
            }),
            &ctx,
        )
        .await;
        assert!(
            cron_created.success,
            "cronjob_manage zero_token_script create failed: {}",
            cron_created.output
        );

        let cron_run = HermesToolExecutor::execute(
            "cronjob_manage",
            json!({ "action": "run_now", "id": "cron_script_tax" }),
            &ctx,
        )
        .await;
        assert!(
            cron_run.success,
            "cronjob_manage run_now failed: {}",
            cron_run.output
        );
        let cron_st = cron_run.structured.expect("cron run structured");
        assert_eq!(cron_st["runtime"], json!(FABUSHI_INTERNAL_RUNTIME));
        assert_eq!(cron_st["llm_tokens_used"], json!(0));
        assert_eq!(
            cron_st["step_outputs"]["run_script"]["script"]["stdout"],
            json!("CRON_REAL_SCRIPT_RAN")
        );

        // 3. cronjob_manage(action="list") merges workflow-backed scheduled jobs cleanly.
        let listed = HermesToolExecutor::execute(
            "cronjob_manage",
            json!({ "action": "list" }),
            &ctx,
        )
        .await;
        assert!(listed.success);
        let jobs = listed.structured.unwrap()["jobs"].as_array().cloned().unwrap();
        assert!(jobs.iter().any(|j| j["id"] == json!("wf_tax_monthly")));
        assert!(jobs.iter().any(|j| j["id"] == json!("cron_script_tax")));
    }

    #[test]
    fn security_flags_external_os_scheduler_commands_and_prompt_contains_workflow_doctrine() {
        for cmd in [
            "launchctl bootstrap gui/501 ~/Library/LaunchAgents/com.tax.plist",
            "launchctl load ~/Library/LaunchAgents/com.tax.plist",
            "cat <<EOF > ~/Library/LaunchAgents/com.tax.plist",
            "echo '0 9 1 * * /tmp/tax.sh' | crontab -",
            "schtasks /create /tn Tax /tr C:\\tax.py /sc MONTHLY",
            "systemctl enable --now tax.timer",
            "systemd-run --on-calendar=monthly /usr/bin/python3 /tmp/tax.py",
        ] {
            let det = evaluate_command_risk_detailed(cmd);
            assert!(
                matches!(det.assessment, RiskAssessment::Dangerous { .. }),
                "expected Dangerous for `{cmd}`, got {:?}",
                det.assessment
            );
            assert_eq!(det.rule_id.as_deref(), Some("external_os_scheduler_persistence"));
            assert!(
                det.reason.as_deref().unwrap_or("").contains("workflow_manage"),
                "reason must point user/LLM to workflow_manage"
            );
        }

        // Harmless read-only `crontab -l` should NOT be flagged dangerous.
        assert!(!evaluate_command_risk_detailed("crontab -l").assessment.is_dangerous());

        let assembled = PromptBuilder::new().build(PromptBuildInput {
            volatile: VolatileRuntimeContext {
                session_id: "sess_1".to_string(),
                source: "direct".to_string(),
                model: "test-model".to_string(),
                ..Default::default()
            },
            ..Default::default()
        });
        assert!(assembled.combined_system_prompt.contains("Internal Workflow & Pure-Script Execution Doctrine"));
        assert!(assembled.combined_system_prompt.contains("workflow_manage"));
        assert!(assembled.combined_system_prompt.contains("launchctl"));
    }

    #[test]
    fn default_engine_workflow_service_uses_canonical_fabushi_state_db() {
        let dir = tempdir().expect("tempdir");
        let svc = default_engine_workflow_service(
            Some(dir.path()),
            dir.path(),
            Arc::new(DynamicBotBrowserWorkflowBackend::new_empty()),
        );
        assert!(
            dir.path().join("fabushi_state.db").is_file(),
            "standalone engine workflow service must open canonical fabushi_state.db"
        );
        assert!(
            !dir.path().join("fabushi_workflows.db").exists(),
            "legacy fabushi_workflows.db filename must not be created"
        );
        assert_eq!(svc.workflows_root(), dir.path().join("workflows").as_path());
    }
}
