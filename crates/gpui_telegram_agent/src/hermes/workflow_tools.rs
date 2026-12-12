//! Thin Layer-2 adapters connecting `gpui_telegram_agent` LLM tools (`workflow_manage`,
//! `distill_automation_workflow`, `replay_browser_script_app`, and unified `cronjob_manage`
//! routing) directly to the canonical Layer-1 `fabushi_harness::FabushiWorkflowService`
//! and `bot-browser`.
//!
//! Fabushi workflows are **code-first automation plugins**: prefer concise PEP 723 Python /
//! Node / Shell / BrowserScript / ComputerScript units crystallized into standard `.zip`
//! automation plugins with a mounted Companion Bot and interactive Mini-App UI rather than
//! complex multi-node visual DAG graphs.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use bot_browser::orchestrator::BotBrowserOrchestrator;
use bot_browser::script_app::{
    AutomationScriptApp, SCRIPT_APP_SCHEMA_VERSION, ScriptAppMetadata, ScriptRunOptions, ScriptStep,
};
use chrono::Utc;
use fabushi_harness::apps::{
    FabushiAppInstaller, FappVerificationPolicy, InstallOptions, InstallerError,
    PackageWorkflowPluginOptions, PackagedAutomationPlugin, PluginAutomationSyncOptions,
    package_workflow_record_as_plugin_with_options, parse_pep723_metadata,
    scan_script_content_safety, sync_installed_plugin_automations,
};
use fabushi_harness::{
    BotBrowserWorkflowBackend, BrowserRunOutcome, BrowserRunRequest, ComputerParameter,
    ComputerScriptApp, ComputerStep, CreateWorkflowInput, DistillAutomationRequest, DistillSegment,
    DistilledWorkflowArtifact, DurableWorkflow, FABUSHI_INTERNAL_RUNTIME, FabushiStateDb,
    FabushiWorkflowService, FlowNode, FlowNodeKind, MisfirePolicy, PredicateExpr,
    QuickBrowserWorkflowRequest, QuickComputerWorkflowRequest, QuickScriptWorkflowRequest,
    ResumeDecision, RunOp, ScheduleSpec, SelfHealPolicy, UpdateWorkflowInput,
    VaultWorkflowSecretResolver, WorkflowBrowserBackend, WorkflowExecutionMode, WorkflowRecord,
    WorkflowRunOptions, WorkflowRunReport, WorkflowRunStatus, distill_computer_steps_to_app,
    distill_zero_token_workflow, format_schedule_timestamp, summarize_workflow_report,
    validate_workflow,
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

fn collect_run_ops_plugin_invokes(ops: &[RunOp], out: &mut Vec<String>) {
    for op in ops {
        match op {
            RunOp::PluginInvoke { app_id, .. } => {
                let trimmed = app_id.trim();
                if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
                    out.push(trimmed.to_string());
                }
            }
            RunOp::ForEach { body, .. } => collect_run_ops_plugin_invokes(body, out),
            _ => {}
        }
    }
}

fn collect_workflow_plugin_bindings(wf: &DurableWorkflow) -> (Vec<String>, Vec<String>) {
    let mut invoked = Vec::new();
    let mut bound = Vec::new();
    for node in &wf.nodes {
        match &node.kind {
            FlowNodeKind::Run { ops, .. } => collect_run_ops_plugin_invokes(ops, &mut invoked),
            FlowNodeKind::AiStep {
                bound_plugin_app_ids,
                ..
            } => {
                for raw in bound_plugin_app_ids {
                    let trimmed = raw.trim();
                    if !trimmed.is_empty() && !bound.iter().any(|existing| existing == trimmed) {
                        bound.push(trimmed.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    (invoked, bound)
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
    let (invoked_plugin_app_ids, bound_plugin_app_ids) =
        collect_workflow_plugin_bindings(&rec.workflow);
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
        "source_plugin_app_id": rec.source_plugin_app_id,
        "source_plugin_automation_id": rec.source_plugin_automation_id,
        "has_plugin_ui": rec.has_plugin_ui,
        "mode": rec.mode.as_str(),
        "execution_mode": rec.mode.as_str(),
        "is_zero_token": rec.mode.is_strictly_zero_token(),
        "has_computer_script": rec.workflow.has_computer_script(),
        "has_browser_script": rec.workflow.has_browser_script(),
        "has_shell_script": rec.workflow.has_shell_script(),
        "has_wasm_automation": rec.workflow.has_wasm_automation(),
        "has_plugin_invoke": rec.workflow.has_plugin_invoke(),
        "has_ai_step": rec.workflow.has_ai_step(),
        "invoked_plugin_app_ids": invoked_plugin_app_ids,
        "bound_plugin_app_ids": bound_plugin_app_ids,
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
        "skipped": report.status == WorkflowRunStatus::Skipped,
        "needs_takeover": report.status == WorkflowRunStatus::PausedForTakeover,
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

/// Validates and inspects `fabushi.automation/v1` zero-token scripts inside `wf`:
/// - Fails closed on unclosed PEP 723 `# /// script` headers or static safety violations
///   (external OS timers, `curl | sh`, hardcoded credentials, IMDS SSRF, BiDi smuggling).
/// - Surfaces extracted PEP 723 dependencies and structured I/O / state / exit-code guidance.
fn inspect_workflow_script_contract(wf: &DurableWorkflow) -> Result<Value, String> {
    let mut script_summaries = Vec::new();
    let mut guidance = Vec::new();

    for node in &wf.nodes {
        let fabushi_harness::FlowNodeKind::Run { ops, .. } = &node.kind else {
            continue;
        };
        for op in ops {
            let fabushi_harness::RunOp::ShellScript {
                program,
                interpreter,
                inline_script: Some(code),
                ..
            } = op
            else {
                continue;
            };

            let interp = interpreter
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(program.as_str());

            // 1. Validate PEP 723 header block integrity when present.
            let has_pep723_start = code.lines().any(|l| l.trim() == "# /// script");
            if has_pep723_start {
                let mut seen_start = false;
                let mut closed = false;
                for line in code.lines() {
                    let t = line.trim();
                    if !seen_start {
                        if t == "# /// script" {
                            seen_start = true;
                        }
                    } else if t == "# ///" {
                        closed = true;
                        break;
                    }
                }
                if !closed {
                    return Err(format!(
                        "Malformed PEP 723 header in node '{}': found `# /// script` without closing `# ///` delimiter",
                        node.id
                    ));
                }
            }
            let (requires_python, dependencies) = parse_pep723_metadata(code);

            // 2. Static safety scan (blocks external OS schedulers, curl|sh, secrets, IMDS, BiDi).
            let safety_issues = scan_script_content_safety(&node.id, code);
            if !safety_issues.is_empty() {
                let formatted: Vec<String> = safety_issues
                    .iter()
                    .map(|i| format!("[{}] {}: {} ({})", i.rule_id, i.path, i.message, i.fix_hint))
                    .collect();
                return Err(format!(
                    "Script safety validation failed: {}",
                    formatted.join("; ")
                ));
            }

            // 3. Check fabushi.automation/v1 I/O, state, and exit-code adoption.
            let uses_input = code.contains("FABUSHI_INPUT");
            let uses_output = code.contains("FABUSHI_OUTPUT");
            let uses_state = code.contains("FABUSHI_STATE_FILE");
            let uses_exit_codes = code.contains("exit(10)")
                || code.contains("exit 10")
                || code.contains("exit(20)")
                || code.contains("exit 20");
            if !uses_output {
                guidance.push(format!(
                    "Node '{}': write structured JSON ({{status, summary, markdown, data, notify}}) to $FABUSHI_OUTPUT and keep stderr for logs.",
                    node.id
                ));
            }
            if !uses_exit_codes {
                guidance.push(format!(
                    "Node '{}': use standard exit codes — 0=completed, 10=clean no-op skipped (no notification spam), 20=human takeover checkpoint (with checkpoint_reason/checkpoint_url in $FABUSHI_OUTPUT).",
                    node.id
                ));
            }
            if interp.to_ascii_lowercase().contains("python") && !has_pep723_start {
                guidance.push(format!(
                    "Node '{}': for third-party Python packages, add a PEP 723 `# /// script` header so Fabushi runs via `uv run --script`.",
                    node.id
                ));
            }

            script_summaries.push(json!({
                "node_id": node.id,
                "interpreter": interp,
                "pep723_present": has_pep723_start,
                "pep723_requires_python": requires_python,
                "pep723_dependencies": dependencies,
                "uses_fabushi_input": uses_input,
                "uses_fabushi_output": uses_output,
                "uses_fabushi_state_file": uses_state,
                "uses_standard_exit_codes": uses_exit_codes,
            }));
        }
    }

    Ok(json!({
        "protocol": "fabushi.automation/v1",
        "paradigm": "code_first_automation_plugin",
        "recommendation": "Prefer concise PEP 723 Python / Node / Shell / BrowserScript / ComputerScript crystallized into a standard `.zip` automation plugin with a mounted Companion Bot and auto-generated Mini-App UI rather than multi-node DAG graphs.",
        "exit_codes": { "success": 0, "no_op_skip": 10, "needs_human_takeover": 20 },
        "scripts": script_summaries,
        "guidance": guidance,
    }))
}

fn default_skill_markdown_for_workflow(wf: &DurableWorkflow, schedule_str: Option<&str>) -> String {
    let desc = if wf.description.trim().is_empty() {
        format!("Code-first Fabushi automation plugin `{}`.", wf.name)
    } else {
        wf.description.trim().to_string()
    };
    let sched_line = schedule_str
        .map(|s| format!("- Schedule: `{s}`\n"))
        .unwrap_or_default();
    format!(
        "---\nname: {}\ndescription: {}\n---\n\n# {}\n\n{}\n\n## Code-First Automation Plugin Contract (`fabushi.automation/v1`)\n{}- Runtime: `{}` (zero-token deterministic execution, optionally paired with a Companion Bot & interactive Mini-App UI)\n- Exit Codes: `0` success, `10` no-op skip (no notification spam), `20` human takeover checkpoint\n- I/O & State: `$FABUSHI_INPUT`, `$FABUSHI_OUTPUT`, `$FABUSHI_STATE_FILE`\n",
        wf.workflow_id, desc, wf.name, desc, sched_line, FABUSHI_INTERNAL_RUNTIME
    )
}

fn resolve_companion_bot_metadata(
    args: &Value,
    owner_bot_id: Option<&str>,
    ctx: &HermesToolContext,
) -> (Option<i64>, Option<String>) {
    let companion_bot_user_id = args
        .get("companion_bot_user_id")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0)
        .or_else(|| {
            owner_bot_id
                .and_then(|s| s.trim().parse::<i64>().ok())
                .filter(|id| *id > 0)
        })
        .or_else(|| ctx.bot_id.filter(|id| *id > 0));
    let companion_bot_username = args
        .get("companion_bot_username")
        .or_else(|| args.get("bot_username"))
        .and_then(Value::as_str)
        .map(|s| s.trim().trim_start_matches('@').trim())
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            owner_bot_id
                .map(|s| s.trim().trim_start_matches('@').trim())
                .filter(|s| !s.is_empty() && s.parse::<i64>().is_err() && !s.starts_with("user_"))
                .map(ToString::to_string)
        });
    (companion_bot_user_id, companion_bot_username)
}

struct PluginPackageToolError {
    message: String,
    structured: Option<Value>,
}

impl PluginPackageToolError {
    fn plain(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            structured: None,
        }
    }
}

fn resolve_safe_plugin_output_path(
    ctx: &HermesToolContext,
    svc: &FabushiWorkflowService,
    requested: Option<&str>,
    slug: &str,
) -> Result<PathBuf, String> {
    let default_name = format!("{slug}.zip");
    let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) else {
        let exports_dir = svc.workflows_root().join("_exports");
        std::fs::create_dir_all(&exports_dir)
            .map_err(|e| format!("Failed creating plugin export dir: {e}"))?;
        return Ok(exports_dir.join(default_name));
    };
    if raw.contains('\0') {
        return Err("Invalid output path containing NUL byte".to_string());
    }
    let rel = Path::new(raw);
    for comp in rel.components() {
        if matches!(comp, std::path::Component::ParentDir) {
            return Err(format!(
                "Refusing path traversal in output path `{raw}`"
            ));
        }
    }
    if rel.file_name().is_none() {
        return Err(format!("Invalid output path `{raw}`: missing file name"));
    }
    let candidate = if rel.is_absolute() {
        rel.to_path_buf()
    } else {
        ctx.workspace_root.join(rel)
    };
    let final_path = if candidate
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
    {
        candidate
    } else {
        candidate.with_extension("zip")
    };
    let parent = final_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("Invalid output path `{raw}`"))?;

    let ws_canon = ctx.workspace_root.canonicalize().ok();
    let wf_canon = svc.workflows_root().canonicalize().ok();
    if ws_canon.is_none() && wf_canon.is_none() {
        return Err(format!(
            "Output path '{}' cannot be validated: neither the active workspace nor Fabushi workflows directory exists",
            final_path.display()
        ));
    }
    let is_in_allowed_root = |path: &Path| -> bool {
        ws_canon
            .as_ref()
            .is_some_and(|root| path.starts_with(root))
            || wf_canon
                .as_ref()
                .is_some_and(|root| path.starts_with(root))
    };

    // Walk up `parent` to its deepest existing ancestor BEFORE calling `create_dir_all`
    // so an out-of-sandbox path or symlink escape can never create directories outside
    // the allowed roots. `symlink_metadata` stops on symlinks (including dangling ones).
    let mut probe = parent;
    let mut uncreated_rev: Vec<std::ffi::OsString> = Vec::new();
    let deepest_existing = loop {
        match std::fs::symlink_metadata(probe) {
            Ok(_) => break probe,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let seg = probe.file_name().ok_or_else(|| {
                    format!(
                        "Output path '{}' must stay inside the active workspace or Fabushi workflows directory",
                        final_path.display()
                    )
                })?;
                uncreated_rev.push(seg.to_os_string());
                probe = probe
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .ok_or_else(|| {
                        format!(
                            "Output path '{}' must stay inside the active workspace or Fabushi workflows directory",
                            final_path.display()
                        )
                    })?;
            }
            Err(err) => {
                return Err(format!(
                    "Failed inspecting output directory '{}': {err}",
                    probe.display()
                ));
            }
        }
    };

    // Reject any `..` (`Component::ParentDir`) or root/prefix components in the uncreated suffix.
    let uncreated_suffix = parent
        .strip_prefix(deepest_existing)
        .map_err(|_| format!("Invalid output path `{raw}`"))?;
    for comp in uncreated_suffix.components() {
        match comp {
            std::path::Component::Normal(_) | std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                return Err(format!(
                    "Refusing path traversal in uncreated output path `{raw}`"
                ));
            }
            _ => {
                return Err(format!("Invalid path component in output path `{raw}`"));
            }
        }
    }

    let ancestor_canon = deepest_existing.canonicalize().map_err(|e| {
        format!(
            "Failed canonicalizing existing ancestor of output directory '{}': {e}",
            final_path.display()
        )
    })?;
    if !ancestor_canon.is_dir() {
        return Err(format!(
            "Output directory ancestor '{}' is not a directory",
            ancestor_canon.display()
        ));
    }
    if !is_in_allowed_root(&ancestor_canon) {
        return Err(format!(
            "Output path '{}' must stay inside the active workspace or Fabushi workflows directory",
            final_path.display()
        ));
    }

    let mut safe_parent = ancestor_canon;
    for seg in uncreated_rev.into_iter().rev() {
        let seg_path = Path::new(&seg);
        if seg_path
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return Err(format!(
                "Refusing unsafe path component in output path `{raw}`"
            ));
        }
        safe_parent.push(seg);
    }

    std::fs::create_dir_all(&safe_parent).map_err(|e| {
        format!(
            "Failed creating output directory '{}': {e}",
            safe_parent.display()
        )
    })?;
    let canon_parent = safe_parent
        .canonicalize()
        .map_err(|e| format!("Failed canonicalizing output directory: {e}"))?;
    if !is_in_allowed_root(&canon_parent) {
        return Err(format!(
            "Output path '{}' must stay inside the active workspace or Fabushi workflows directory",
            final_path.display()
        ));
    }
    let file_name = final_path
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
        .ok_or_else(|| format!("Invalid output file name in `{raw}`"))?;
    let safe_target = canon_parent.join(file_name);
    if let Ok(meta) = std::fs::symlink_metadata(&safe_target) {
        if meta.file_type().is_symlink() || meta.file_type().is_dir() {
            return Err(format!(
                "Refusing to overwrite symlink or directory at output path '{}'",
                safe_target.display()
            ));
        }
    }
    Ok(safe_target)
}

fn write_and_optionally_install_plugin_package(
    ctx: &HermesToolContext,
    svc: &FabushiWorkflowService,
    packaged: &PackagedAutomationPlugin,
    out_path_opt: Option<&str>,
    install_local: bool,
    owner_bot_id: Option<String>,
    owner_user_id: Option<String>,
    target_chat_id: Option<i64>,
    deliver_to_chat: bool,
) -> Result<Value, PluginPackageToolError> {
    let zip_path = resolve_safe_plugin_output_path(ctx, svc, out_path_opt, &packaged.manifest.slug)
        .map_err(PluginPackageToolError::plain)?;
    fabushi_harness::atomic_io::write_file_atomic(&zip_path, &packaged.zip_bytes, false).map_err(
        |e| {
            PluginPackageToolError::plain(format!(
                "Failed writing plugin archive '{}': {e}",
                zip_path.display()
            ))
        },
    )?;

    let mut installed_summary: Option<Value> = None;
    if install_local {
        let apps_root = svc.apps_root();
        let installer = FabushiAppInstaller::open(&apps_root).map_err(|e| {
            PluginPackageToolError::plain(format!("Failed opening FabushiAppInstaller: {e}"))
        })?;
        let file_name = zip_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("automation-plugin.zip");
        let policy = FappVerificationPolicy::default().allow_local_dev(true);
        // Fail closed on permission-expanding upgrades (`approved_permission_diff: false`):
        // LLM-invoked tool calls must never auto-approve capability expansion; fresh installs
        // and non-expanding updates succeed while permission-expanding upgrades require explicit
        // user confirmation in Fabushi Desktop or CLI.
        let install_opts = InstallOptions::default();
        let sync_opts = PluginAutomationSyncOptions {
            owner_bot_id,
            owner_user_id,
            target_chat_id,
            default_deliver_to_chat: Some(deliver_to_chat),
        };
        let (outcome, _normalized) = installer
            .install_standard_archive(&packaged.zip_bytes, Some(file_name), &policy, &install_opts)
            .map_err(|err| match err {
                InstallerError::PermissionDiffApprovalRequired { diff } => {
                    let message = format!(
                        "Plugin archive saved to '{}', but local upgrade of `{}` was blocked by the Permission Diff Gate because the updated package requests new permissions (added_required={:?}, added_optional={:?}, added_hosts={:?}). Automatic approval is disallowed on LLM tool paths; ask the user to review and explicitly confirm the permission diff before upgrading.",
                        zip_path.display(),
                        diff.app_id,
                        diff.added_required,
                        diff.added_optional,
                        diff.added_hosts,
                    );
                    let structured = json!({
                        "error": message,
                        "error_code": "permission_diff_approval_required",
                        "requires_user_approval": true,
                        "installed": false,
                        "app_id": packaged.manifest.id,
                        "slug": packaged.manifest.slug,
                        "version": packaged.manifest.version,
                        "zip_path": zip_path.display().to_string(),
                        "permission_diff": diff,
                    });
                    PluginPackageToolError {
                        message,
                        structured: Some(structured),
                    }
                }
                other => PluginPackageToolError::plain(format!("plugin installation failed: {other}")),
            })?;
        let sync_report = sync_installed_plugin_automations(
            &installer,
            svc,
            &outcome.record.app_id,
            &sync_opts,
        )
        .map_err(PluginPackageToolError::plain)?;
        installed_summary = Some(json!({
            "app_id": outcome.record.app_id,
            "version": outcome.record.version,
            "apps_root": apps_root.display().to_string(),
            "sync_report": sync_report,
        }));
    }

    Ok(json!({
        "app_id": packaged.manifest.id,
        "slug": packaged.manifest.slug,
        "name": packaged.manifest.name,
        "version": packaged.manifest.version,
        "package_sha256": packaged.package_sha256,
        "file_count": packaged.file_count,
        "size_bytes": packaged.zip_bytes.len(),
        "requires_desktop": packaged.requires_desktop,
        "has_ui": packaged.has_ui,
        "companion_bot_user_id": packaged.manifest.author.creator_bot_user_id,
        "companion_bot_username": packaged.manifest.compat.as_ref().and_then(|c| c.bot_username.clone()),
        "zip_path": zip_path.display().to_string(),
        "installed": installed_summary.is_some(),
        "install_result": installed_summary,
    }))
}

async fn verify_scheduled_script_before_enable(
    svc: &FabushiWorkflowService,
    rec: &WorkflowRecord,
    delete_on_failure: bool,
) -> Result<(WorkflowRecord, Value), (String, Value)> {
    let tz = schedule_timezone(rec.schedule.as_ref()).map(ToString::to_string);
    match svc.run_workflow_now(&rec.workflow_id, true, json!({})).await {
        Ok(report) => {
            let report_json = run_report_to_json(&report, tz.as_deref());
            if report.status == WorkflowRunStatus::Failed {
                if delete_on_failure {
                    let _ = svc.delete_workflow(&rec.workflow_id);
                }
                let reason = report
                    .error
                    .clone()
                    .unwrap_or_else(|| "Zero-token script dry-run exited with error".to_string());
                return Err((
                    format!(
                        "Mandatory dry-run verification failed before enabling unattended schedule for '{}': {reason}",
                        rec.workflow_id
                    ),
                    report_json,
                ));
            }
            let enabled_rec = svc.resume_workflow(&rec.workflow_id).map_err(|e| {
                (
                    format!("Dry-run passed, but failed enabling workflow '{}': {e}", rec.workflow_id),
                    report_json.clone(),
                )
            })?;
            Ok((enabled_rec, report_json))
        }
        Err(err) => {
            if delete_on_failure {
                let _ = svc.delete_workflow(&rec.workflow_id);
            }
            Err((
                format!(
                    "Mandatory dry-run verification failed before enabling unattended schedule for '{}': {err}",
                    rec.workflow_id
                ),
                json!({ "error": err.to_string(), "dry_run": true }),
            ))
        }
    }
}

fn parse_bound_plugin_app_ids(args: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = args.get("bound_plugin_app_ids").and_then(Value::as_array) {
        for item in arr {
            if let Some(raw) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                if !out.iter().any(|existing| existing == raw) {
                    out.push(raw.to_string());
                }
            }
        }
    }
    if let Some(single) = args
        .get("bound_plugin_app_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !out.iter().any(|existing| existing == single) {
            out.push(single.to_string());
        }
    }
    out
}

fn parse_bound_plugin_automation_id(args: &Value) -> Option<String> {
    args.get("bound_plugin_automation_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn sanitize_composed_node_id(raw: &str, fallback: &str) -> String {
    let clean: String = raw
        .trim()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
                ch
            } else if ch.is_whitespace() {
                '_'
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim_matches('.')
        .to_string();
    if clean.is_empty() || clean == "trigger" {
        fallback.to_string()
    } else {
        clean
    }
}

fn merge_param_maps(
    defaults: &BTreeMap<String, String>,
    overrides: BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut merged = defaults.clone();
    for (k, v) in overrides {
        merged.insert(k, v);
    }
    merged
}

struct ComposedStepResult {
    node: FlowNode,
    is_script: bool,
    is_ai: bool,
}

fn compile_declarative_step_value(
    step_val: &Value,
    ordinal: usize,
    prev_node_id: &str,
    default_params: &BTreeMap<String, String>,
    workflow_id: &str,
) -> Result<ComposedStepResult, String> {
    let obj = step_val
        .as_object()
        .ok_or_else(|| format!("Step #{ordinal} must be a JSON object"))?;

    let raw_kind = obj
        .get("kind")
        .or_else(|| obj.get("type"))
        .or_else(|| obj.get("op"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if obj.get("prompt_template").is_some() || obj.get("prompt").is_some() {
                "ai_step".to_string()
            } else if obj.get("app_id").is_some() || obj.get("plugin_app_id").is_some() {
                "plugin_invoke".to_string()
            } else if obj.get("inline_script").is_some() || obj.get("program").is_some() {
                "script".to_string()
            } else if obj.get("url").is_some() {
                "http".to_string()
            } else if obj.get("tool_name").is_some() {
                "tool".to_string()
            } else if obj.get("value").is_some() {
                "transform".to_string()
            } else {
                String::new()
            }
        });

    let raw_id = obj
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let raw_title = obj
        .get("title")
        .or_else(|| obj.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let explicit_deps = parse_string_vec(obj.get("depends_on"));
    let depends_on = if explicit_deps.is_empty() {
        vec![prev_node_id.to_string()]
    } else {
        explicit_deps
    };
    let when: Option<PredicateExpr> = match obj.get("when").filter(|v| !v.is_null()) {
        Some(v) => Some(
            serde_json::from_value(v.clone())
                .map_err(|e| format!("Invalid `when` predicate in step #{ordinal}: {e}"))?,
        ),
        None => None,
    };

    let (default_id, default_title, kind, is_script, is_ai) = match raw_kind.as_str() {
        "plugin_invoke" | "plugin_app" | "plugin" => {
            let app_id = obj
                .get("app_id")
                .or_else(|| obj.get("plugin_app_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    format!("Step #{ordinal} (`plugin_invoke`) requires non-empty `app_id`")
                })?
                .to_string();
            let automation_id = obj
                .get("automation_id")
                .or_else(|| obj.get("plugin_automation_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let params = merge_param_maps(default_params, parse_string_map(obj.get("params")));
            let output_key = obj
                .get("output_key")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| Some(format!("plugin_{ordinal}")));
            let title = match &automation_id {
                Some(aid) => format!("Plugin: {app_id}::{aid}"),
                None => format!("Plugin: {app_id}"),
            };
            (
                format!("plugin_step_{ordinal}"),
                title,
                FlowNodeKind::Run {
                    ops: vec![RunOp::PluginInvoke {
                        app_id,
                        automation_id,
                        params,
                        output_key,
                    }],
                    max_loop_items: 64,
                },
                false,
                false,
            )
        }
        "ai_step" | "bot" | "bot_step" | "ai" => {
            let prompt_template = obj
                .get("prompt_template")
                .or_else(|| obj.get("prompt"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    format!(
                        "Step #{ordinal} (`ai_step`) requires non-empty `prompt_template` or `prompt`"
                    )
                })?
                .to_string();
            let model = obj
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let max_tokens = obj
                .get("max_tokens")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok());
            let bound_plugin_app_ids = parse_bound_plugin_app_ids(step_val);
            let bound_plugin_automation_id = parse_bound_plugin_automation_id(step_val);
            (
                format!("ai_step_{ordinal}"),
                format!("Bot Step {ordinal}"),
                FlowNodeKind::AiStep {
                    prompt_template,
                    model,
                    max_tokens,
                    bound_plugin_app_ids,
                    bound_plugin_automation_id,
                },
                false,
                true,
            )
        }
        "script" | "shell_script" => {
            let interpreter = obj
                .get("interpreter")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let inline_script = obj
                .get("inline_script")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let program = obj
                .get("program")
                .or_else(|| obj.get("script_program"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| interpreter.clone())
                .unwrap_or_else(|| "sh".to_string());
            let args = parse_string_vec(obj.get("args").or_else(|| obj.get("script_args")));
            let cwd = obj
                .get("cwd")
                .or_else(|| obj.get("script_cwd"))
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let env = parse_string_map(obj.get("env"));
            let timeout_secs = obj.get("timeout_secs").and_then(Value::as_u64);
            let allow_workspace_write = obj
                .get("allow_workspace_write")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let output_key = obj
                .get("output_key")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| Some(format!("script_{ordinal}")));
            (
                format!("script_step_{ordinal}"),
                format!("Script step {ordinal}"),
                FlowNodeKind::Run {
                    ops: vec![RunOp::ShellScript {
                        program,
                        args,
                        interpreter,
                        inline_script,
                        cwd,
                        env,
                        timeout_secs,
                        allow_workspace_write,
                        output_key,
                    }],
                    max_loop_items: 64,
                },
                true,
                false,
            )
        }
        "browser" | "browser_script" => {
            let fallback_name = raw_title.unwrap_or("Browser Step");
            let app = parse_browser_app_from_args(step_val, fallback_name)?;
            let params = merge_param_maps(default_params, parse_string_map(obj.get("params")));
            let route = obj
                .get("route")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let has_http_fallback = obj
                .get("has_http_fallback")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let session_namespace = obj
                .get("session_namespace")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| Some(format!("wf:{workflow_id}")));
            let auto_checkpoint_on_protected_page = obj
                .get("auto_checkpoint_on_protected_page")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let output_key = obj
                .get("output_key")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| Some(format!("browser_{ordinal}")));
            let title = format!("Web: {}", app.name);
            (
                format!("browser_step_{ordinal}"),
                title,
                FlowNodeKind::Run {
                    ops: vec![RunOp::BrowserScript {
                        app,
                        params,
                        route,
                        has_http_fallback,
                        session_namespace,
                        auto_checkpoint_on_protected_page,
                        output_key,
                    }],
                    max_loop_items: 64,
                },
                false,
                false,
            )
        }
        "computer" | "computer_script" => {
            let fallback_name = raw_title.unwrap_or("Computer Step");
            let app = if let Some(app_val) = obj.get("app").filter(|v| !v.is_null()) {
                serde_json::from_value::<ComputerScriptApp>(app_val.clone())
                    .map_err(|e| format!("Invalid computer `app` JSON: {e}"))?
            } else {
                parse_computer_app_from_args(step_val, fallback_name)?
            };
            let params = merge_param_maps(default_params, parse_string_map(obj.get("params")));
            let auto_checkpoint_on_blocked = obj
                .get("auto_checkpoint_on_blocked")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let output_key = obj
                .get("output_key")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| Some(format!("computer_{ordinal}")));
            let title = format!("Computer: {}", app.name);
            (
                format!("computer_step_{ordinal}"),
                title,
                FlowNodeKind::Run {
                    ops: vec![RunOp::ComputerScript {
                        app,
                        params,
                        auto_checkpoint_on_blocked,
                        output_key,
                    }],
                    max_loop_items: 64,
                },
                false,
                false,
            )
        }
        "http" | "http_fetch" => {
            let method = obj
                .get("method")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("GET")
                .to_string();
            let url = obj
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("Step #{ordinal} (`http`) requires non-empty `url`"))?
                .to_string();
            let headers = parse_string_map(obj.get("headers"));
            let body = obj.get("body").cloned();
            let output_key = obj
                .get("output_key")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| Some(format!("http_{ordinal}")));
            let title = format!("HTTP {} step {ordinal}", method.to_ascii_uppercase());
            (
                format!("http_step_{ordinal}"),
                title,
                FlowNodeKind::Run {
                    ops: vec![RunOp::HttpFetch {
                        method,
                        url,
                        headers,
                        body,
                        output_key,
                    }],
                    max_loop_items: 64,
                },
                false,
                false,
            )
        }
        "tool" | "tool_call" => {
            let tool_name = obj
                .get("tool_name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    format!("Step #{ordinal} (`tool`) requires non-empty `tool_name`")
                })?
                .to_string();
            let args = obj.get("args").cloned().unwrap_or_else(|| json!({}));
            let output_key = obj
                .get("output_key")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| Some(format!("tool_{ordinal}")));
            let title = format!("Tool: {tool_name}");
            (
                format!("tool_step_{ordinal}"),
                title,
                FlowNodeKind::Run {
                    ops: vec![RunOp::ToolCall {
                        tool_name,
                        args,
                        output_key,
                    }],
                    max_loop_items: 64,
                },
                false,
                false,
            )
        }
        "transform" | "output" => {
            let value = obj
                .get("value")
                .or_else(|| obj.get("template"))
                .cloned()
                .unwrap_or_else(|| json!({}));
            let output_key = obj
                .get("output_key")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| Some("output".to_string()));
            (
                format!("output_step_{ordinal}"),
                format!("Output step {ordinal}"),
                FlowNodeKind::Run {
                    ops: vec![RunOp::Transform { value, output_key }],
                    max_loop_items: 64,
                },
                false,
                false,
            )
        }
        "wasm" | "wasm_automation" => {
            let app_id = obj
                .get("app_id")
                .or_else(|| obj.get("plugin_app_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    format!("Step #{ordinal} (`wasm_automation`) requires non-empty `app_id`")
                })?
                .to_string();
            let automation_id = obj
                .get("automation_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    format!(
                        "Step #{ordinal} (`wasm_automation`) requires non-empty `automation_id`"
                    )
                })?
                .to_string();
            let params = merge_param_maps(default_params, parse_string_map(obj.get("params")));
            let output_key = obj
                .get("output_key")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| Some(format!("wasm_{ordinal}")));
            let title = format!("WASM: {app_id}::{automation_id}");
            (
                format!("wasm_step_{ordinal}"),
                title,
                FlowNodeKind::Run {
                    ops: vec![RunOp::WasmAutomation {
                        app_id,
                        automation_id,
                        params,
                        output_key,
                    }],
                    max_loop_items: 64,
                },
                false,
                false,
            )
        }
        "sleep" => {
            let duration_ms = obj
                .get("duration_ms")
                .and_then(Value::as_u64)
                .ok_or_else(|| format!("Step #{ordinal} (`sleep`) requires `duration_ms`"))?;
            (
                format!("sleep_step_{ordinal}"),
                format!("Wait {duration_ms}ms"),
                FlowNodeKind::Run {
                    ops: vec![RunOp::Sleep { duration_ms }],
                    max_loop_items: 64,
                },
                false,
                false,
            )
        }
        "approval" => {
            let reason_template = obj
                .get("reason_template")
                .or_else(|| obj.get("reason"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    format!(
                        "Step #{ordinal} (`approval`) requires non-empty `reason_template` or `reason`"
                    )
                })?
                .to_string();
            (
                format!("approval_step_{ordinal}"),
                format!("Approval {ordinal}"),
                FlowNodeKind::Approval { reason_template },
                false,
                false,
            )
        }
        other => {
            return Err(format!(
                "Unsupported step kind '{other}' in step #{ordinal} (expected plugin_invoke, ai_step, script, browser, computer, http, tool, transform, output, wasm, sleep, or approval)"
            ));
        }
    };

    let node_id = sanitize_composed_node_id(raw_id.unwrap_or(&default_id), &default_id);
    let title = raw_title
        .map(ToString::to_string)
        .unwrap_or(default_title);
    let mut node = FlowNode::new(node_id, title, kind);
    node.depends_on = depends_on;
    node.when = when;

    Ok(ComposedStepResult {
        node,
        is_script,
        is_ai,
    })
}

fn compose_multi_node_workflow_from_steps(
    wf_id: String,
    name: String,
    description: String,
    trigger_src: &str,
    step_values: &[Value],
    default_params: &BTreeMap<String, String>,
    self_heal: SelfHealPolicy,
    explicit_mode: Option<&str>,
) -> Result<(DurableWorkflow, WorkflowExecutionMode), String> {
    if step_values.is_empty() {
        return Err("Multi-node workflow requires at least one step".to_string());
    }
    let mut nodes = Vec::with_capacity(step_values.len() + 1);
    nodes.push(FlowNode::new(
        "trigger",
        "Trigger",
        FlowNodeKind::Trigger {
            source: trigger_src.to_string(),
        },
    ));
    let mut prev_node_id = "trigger".to_string();
    let mut all_scripts = true;
    let mut has_ai = false;

    for (idx, step_val) in step_values.iter().enumerate() {
        let compiled = compile_declarative_step_value(
            step_val,
            idx + 1,
            &prev_node_id,
            default_params,
            &wf_id,
        )?;
        if !compiled.is_script {
            all_scripts = false;
        }
        if compiled.is_ai {
            has_ai = true;
        }
        prev_node_id = compiled.node.id.clone();
        nodes.push(compiled.node);
    }

    let eff_desc = if description.trim().is_empty() {
        format!("Multi-node Fabushi workflow: {name}")
    } else {
        description
    };
    let wf = DurableWorkflow {
        workflow_id: wf_id,
        name,
        version: 1,
        description: eff_desc,
        nodes,
        self_heal,
    };
    let mode = match explicit_mode {
        Some("zero_token_script") => WorkflowExecutionMode::ZeroTokenScript,
        Some("zero_token_workflow") => WorkflowExecutionMode::ZeroTokenWorkflow,
        Some("hybrid" | "hybrid_workflow") => WorkflowExecutionMode::HybridWorkflow,
        _ => {
            if has_ai {
                WorkflowExecutionMode::HybridWorkflow
            } else if all_scripts {
                WorkflowExecutionMode::ZeroTokenScript
            } else {
                WorkflowExecutionMode::ZeroTokenWorkflow
            }
        }
    };
    Ok((wf, mode))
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
    let is_explicit_browser_or_computer = matches!(
        explicit_mode.as_deref(),
        Some(
            "browser_script"
                | "browser"
                | "zero_token_browser"
                | "computer_script"
                | "desktop_script"
                | "zero_token_computer"
                | "computer"
        )
    );
    let has_pipeline_steps = args
        .get("pipeline_steps")
        .or_else(|| args.get("segments"))
        .or_else(|| (!is_explicit_browser_or_computer).then(|| args.get("steps")).flatten())
        .and_then(Value::as_array)
        .is_some_and(|arr| !arr.is_empty());
    let has_plugin_app = args
        .get("plugin_app_id")
        .or_else(|| args.get("app_id"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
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

    let mode_tag = explicit_mode.as_deref().unwrap_or(if has_workflow_json || has_pipeline_steps {
        "workflow"
    } else if has_plugin_app {
        "plugin_invoke"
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
        "plugin_invoke" | "plugin_app" | "plugin" => {
            let app_id = args
                .get("plugin_app_id")
                .or_else(|| args.get("app_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    "plugin_invoke mode requires non-empty `plugin_app_id` (or `app_id`)"
                        .to_string()
                })?;
            let automation_id = args
                .get("plugin_automation_id")
                .or_else(|| args.get("automation_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let params = parse_string_map(args.get("params").or_else(|| args.get("parameters")));
            let mut wf = DurableWorkflow::plugin_invoke(
                wf_id,
                name,
                trigger_src,
                app_id,
                automation_id,
                params,
            );
            if !description.trim().is_empty() {
                wf.description = description;
            }
            wf.self_heal = self_heal;
            Ok((wf, WorkflowExecutionMode::ZeroTokenWorkflow))
        }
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
                    if let FlowNodeKind::Run { ops, .. } = &mut node.kind {
                        for op in ops {
                            if let RunOp::BrowserScript {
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
                    if let FlowNodeKind::Run { ops, .. } = &mut node.kind {
                        for op in ops {
                            if let RunOp::ComputerScript {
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
        "workflow" | "zero_token_workflow" | "hybrid" | "hybrid_workflow" | "plugin_pipeline" => {
            if let Some(wf_val) = args.get("workflow_json").filter(|v| !v.is_null()) {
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
                let mode = if matches!(mode_tag, "hybrid" | "hybrid_workflow")
                    || (explicit_mode.is_none() && wf.has_ai_step())
                {
                    WorkflowExecutionMode::HybridWorkflow
                } else {
                    WorkflowExecutionMode::ZeroTokenWorkflow
                };
                return Ok((wf, mode));
            }
            if let Some(step_arr) = args
                .get("pipeline_steps")
                .or_else(|| args.get("segments"))
                .or_else(|| args.get("steps"))
                .and_then(Value::as_array)
            {
                let defaults = parse_string_map(args.get("params").or_else(|| args.get("parameters")));
                return compose_multi_node_workflow_from_steps(
                    wf_id,
                    name,
                    description,
                    trigger_src,
                    step_arr,
                    &defaults,
                    self_heal,
                    explicit_mode.as_deref(),
                );
            }
            Err("workflow mode requires `workflow_json` or `steps`/`pipeline_steps`".to_string())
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
            let bound_plugins = parse_bound_plugin_app_ids(args);
            let bound_automation = parse_bound_plugin_automation_id(args);
            let mut wf = DurableWorkflow::ai_prompt(
                wf_id,
                name,
                trigger_src,
                prompt.to_string(),
                model,
                max_tokens,
            );
            if !bound_plugins.is_empty() || bound_automation.is_some() {
                for node in &mut wf.nodes {
                    if let FlowNodeKind::AiStep {
                        bound_plugin_app_ids,
                        bound_plugin_automation_id,
                        ..
                    } = &mut node.kind
                    {
                        *bound_plugin_app_ids = bound_plugins.clone();
                        *bound_plugin_automation_id = bound_automation.clone();
                    }
                }
            }
            if !description.trim().is_empty() {
                wf.description = description;
            }
            wf.self_heal = self_heal;
            Ok((wf, WorkflowExecutionMode::AiPrompt))
        }
        other => Err(format!(
            "Unsupported workflow mode '{other}' (expected 'script', 'plugin_invoke', 'browser_script', 'computer_script', 'workflow', 'hybrid_workflow', or 'ai_prompt')"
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
            let contract_info = match inspect_workflow_script_contract(&wf) {
                Ok(info) => info,
                Err(e) => return HermesToolResult::err("workflow_manage", e),
            };
            let report = svc.validate_workflow(&wf, mode, schedule.as_ref());
            let mut val = serde_json::to_value(&report).unwrap_or(Value::Null);
            if let Some(obj) = val.as_object_mut() {
                obj.insert("automation_contract".to_string(), contract_info);
            }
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
            let requested_enabled = args.get("enabled").and_then(Value::as_bool).unwrap_or(true);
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

            let is_quick_script = !has_explicit_self_heal
                && (matches!(
                    mode_raw.as_deref(),
                    Some("script" | "zero_token_script" | "pure_script")
                ) || (mode_raw.is_none()
                    && (args.get("inline_script").is_some_and(|v| !v.is_null())
                        || args
                            .get("script_program")
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.trim().is_empty()))));

            // For scheduled zero-token scripts, create initially paused so we can enforce
            // mandatory dry-run verification before arming the unattended scheduler.
            let initial_enabled = if is_quick_script && schedule.is_some() && requested_enabled {
                false
            } else {
                requested_enabled
            };

            let created_res = if is_quick_script {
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
                    enabled: initial_enabled,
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
                    enabled: requested_enabled,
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
                    enabled: requested_enabled,
                })
            } else {
                let (workflow, mode) = match build_workflow_from_args(&args, None) {
                    Ok(pair) => pair,
                    Err(e) => return HermesToolResult::err("workflow_manage", e),
                };
                let defer_enable = mode == WorkflowExecutionMode::ZeroTokenScript
                    && schedule.is_some()
                    && requested_enabled;
                svc.create_workflow(CreateWorkflowInput {
                    owner_bot_id,
                    owner_user_id,
                    target_chat_id,
                    deliver_to_chat,
                    mode,
                    workflow,
                    schedule,
                    misfire_policy,
                    enabled: if defer_enable { false } else { requested_enabled },
                    source_plugin_app_id: None,
                    source_plugin_automation_id: None,
                    has_plugin_ui: false,
                })
            };

            match created_res {
                Ok(mut rec) => {
                    let contract_info = match inspect_workflow_script_contract(&rec.workflow) {
                        Ok(info) => Some(info),
                        Err(err_msg) => {
                            let _ = svc.delete_workflow(&rec.workflow_id);
                            return HermesToolResult::err("workflow_manage", err_msg);
                        }
                    };
                    let mut dry_run_report_json: Option<Value> = None;
                    let needs_mandatory_dry_run = rec.mode == WorkflowExecutionMode::ZeroTokenScript
                        && rec.schedule.is_some()
                        && requested_enabled
                        && !rec.enabled;
                    if needs_mandatory_dry_run {
                        match verify_scheduled_script_before_enable(&svc, &rec, true).await {
                            Ok((enabled_rec, dr_json)) => {
                                rec = enabled_rec;
                                dry_run_report_json = Some(dr_json);
                            }
                            Err((err_msg, dr_json)) => {
                                let mut res = HermesToolResult::err("workflow_manage", err_msg);
                                res.structured = Some(json!({
                                    "dry_run_verified": false,
                                    "dry_run_report": dr_json,
                                    "automation_contract": contract_info,
                                }));
                                return res;
                            }
                        }
                    }

                    let mut payload = workflow_record_to_json(&svc, &rec);
                    if let Some(obj) = payload.as_object_mut() {
                        if let Some(info) = contract_info {
                            obj.insert("automation_contract".to_string(), info);
                        }
                        if let Some(dr) = dry_run_report_json {
                            obj.insert("dry_run_verified".to_string(), json!(true));
                            obj.insert("dry_run_report".to_string(), dr);
                        }
                    }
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
            let existing = match require_accessible_workflow(&svc, ctx, id) {
                Ok(r) => r,
                Err(err) => return HermesToolResult::err("workflow_manage", err),
            };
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
            let owner_bot_patch = if args.get("clear_owner_bot").and_then(Value::as_bool)
                == Some(true)
            {
                Some(None)
            } else {
                match args.get("owner_bot_id") {
                    None => None,
                    Some(Value::Null) => Some(None),
                    Some(Value::String(s)) => {
                        let trimmed = s.trim();
                        if trimmed.is_empty() {
                            Some(None)
                        } else {
                            Some(Some(trimmed.to_string()))
                        }
                    }
                    Some(v) => v.as_i64().filter(|n| *n > 0).map(|n| Some(n.to_string())),
                }
            };
            let has_wf_body = args.get("inline_script").is_some_and(|v| !v.is_null())
                || args.get("script_program").is_some_and(|v| !v.is_null())
                || args.get("plugin_app_id").is_some_and(|v| !v.is_null())
                || args.get("app_id").is_some_and(|v| !v.is_null())
                || args.get("pipeline_steps").is_some_and(|v| !v.is_null())
                || args.get("segments").is_some_and(|v| !v.is_null())
                || args.get("steps").is_some_and(|v| !v.is_null())
                || args.get("browser_app").is_some_and(|v| !v.is_null())
                || args.get("browser_steps").is_some_and(|v| !v.is_null())
                || args.get("computer_app").is_some_and(|v| !v.is_null())
                || args.get("computer_steps").is_some_and(|v| !v.is_null())
                || args.get("prompt").is_some_and(|v| !v.is_null())
                || args.get("bound_plugin_app_ids").is_some_and(|v| !v.is_null())
                || args.get("bound_plugin_app_id").is_some_and(|v| !v.is_null())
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
            let contract_info = if let Some(ref new_wf) = wf_opt {
                match inspect_workflow_script_contract(new_wf) {
                    Ok(info) => Some(info),
                    Err(err_msg) => return HermesToolResult::err("workflow_manage", err_msg),
                }
            } else {
                None
            };
            let requested_enabled = args.get("enabled").and_then(Value::as_bool);
            let effective_mode = mode_opt.unwrap_or(existing.mode);
            let will_have_schedule = match &schedule_patch {
                Some(s) => s.is_some(),
                None => existing.schedule.is_some(),
            };
            let will_be_enabled = requested_enabled.unwrap_or(existing.enabled);
            let defer_enable_for_dry_run = effective_mode == WorkflowExecutionMode::ZeroTokenScript
                && will_have_schedule
                && will_be_enabled
                && (has_wf_body || schedule_patch.is_some() || requested_enabled == Some(true));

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
                enabled: if defer_enable_for_dry_run {
                    Some(false)
                } else {
                    requested_enabled
                },
                target_chat_id: target_chat_patch,
                deliver_to_chat: args.get("deliver_to_chat").and_then(Value::as_bool),
                source_plugin_app_id: None,
                source_plugin_automation_id: None,
                has_plugin_ui: None,
                owner_bot_id: owner_bot_patch,
            };
            match svc.update_workflow(id, patch) {
                Ok(mut rec) => {
                    let mut dry_run_report_json: Option<Value> = None;
                    if defer_enable_for_dry_run {
                        match verify_scheduled_script_before_enable(&svc, &rec, false).await {
                            Ok((enabled_rec, dr_json)) => {
                                rec = enabled_rec;
                                dry_run_report_json = Some(dr_json);
                            }
                            Err((err_msg, dr_json)) => {
                                let mut res = HermesToolResult::err("workflow_manage", err_msg);
                                res.structured = Some(json!({
                                    "workflow_id": rec.workflow_id,
                                    "enabled": false,
                                    "dry_run_verified": false,
                                    "dry_run_report": dr_json,
                                    "automation_contract": contract_info,
                                }));
                                return res;
                            }
                        }
                    }
                    let mut payload = workflow_record_to_json(&svc, &rec);
                    if let Some(obj) = payload.as_object_mut() {
                        if let Some(info) = contract_info {
                            obj.insert("automation_contract".to_string(), info);
                        }
                        if let Some(dr) = dry_run_report_json {
                            obj.insert("dry_run_verified".to_string(), json!(true));
                            obj.insert("dry_run_report".to_string(), dr);
                        }
                    }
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
            let existing = match require_accessible_workflow(&svc, ctx, id) {
                Ok(r) => r,
                Err(err) => return HermesToolResult::err("workflow_manage", err),
            };
            let mut dry_run_report_json: Option<Value> = None;
            let res = if action == "pause" {
                svc.pause_workflow(id)
            } else if existing.mode == WorkflowExecutionMode::ZeroTokenScript
                && existing.schedule.is_some()
                && matches!(
                    existing.last_run_status,
                    None | Some(WorkflowRunStatus::Failed)
                )
            {
                match verify_scheduled_script_before_enable(&svc, &existing, false).await {
                    Ok((rec, dr_json)) => {
                        dry_run_report_json = Some(dr_json);
                        Ok(rec)
                    }
                    Err((err_msg, dr_json)) => {
                        let mut res = HermesToolResult::err("workflow_manage", err_msg);
                        res.structured = Some(json!({
                            "workflow_id": id,
                            "enabled": false,
                            "dry_run_verified": false,
                            "dry_run_report": dr_json,
                        }));
                        return res;
                    }
                }
            } else {
                svc.resume_workflow(id)
            };
            match res {
                Ok(rec) => {
                    let mut payload = workflow_record_to_json(&svc, &rec);
                    if let Some(dr) = dry_run_report_json {
                        if let Some(obj) = payload.as_object_mut() {
                            obj.insert("dry_run_verified".to_string(), json!(true));
                            obj.insert("dry_run_report".to_string(), dr);
                        }
                    }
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
        "package_plugin" | "distill_to_plugin" | "export_plugin" => {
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
            let skill_markdown = args
                .get("skill_markdown")
                .or_else(|| args.get("skill_md"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| {
                    Some(default_skill_markdown_for_workflow(
                        &rec.workflow,
                        schedule_summary_str(rec.schedule.as_ref()).as_deref(),
                    ))
                });
            let ui_html = args
                .get("ui_html")
                .or_else(|| args.get("ui_web_index"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let ui_schema = args
                .get("ui_schema")
                .filter(|v| !v.is_null())
                .cloned();
            let auto_generate_miniapp_ui = args
                .get("auto_generate_miniapp_ui")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let owner_bot_id = rec
                .owner_bot_id
                .clone()
                .or_else(|| ctx.bound_agent_id.clone())
                .or_else(|| ctx.bot_id.map(|b| b.to_string()));
            let owner_user_id = rec
                .owner_user_id
                .clone()
                .or_else(|| ctx.user_id.map(|u| u.to_string()));
            let (companion_bot_user_id, companion_bot_username) =
                resolve_companion_bot_metadata(&args, owner_bot_id.as_deref(), ctx);
            let mut ui_web_files = BTreeMap::new();
            if let Some(html) = ui_html {
                ui_web_files.insert("ui/web/index.html".to_string(), html.into_bytes());
            }
            let packaged = match package_workflow_record_as_plugin_with_options(
                &rec,
                PackageWorkflowPluginOptions {
                    skill_markdown,
                    ui_web_files,
                    ui_schema,
                    companion_bot_user_id,
                    companion_bot_username,
                    auto_generate_miniapp_ui,
                },
                None,
            ) {
                Ok(p) => p,
                Err(e) => {
                    return HermesToolResult::err(
                        "workflow_manage",
                        format!("Failed packaging workflow '{id}' into standard .zip plugin: {e}"),
                    );
                }
            };
            let out_path = args
                .get("out_path")
                .or_else(|| args.get("output_path"))
                .and_then(Value::as_str);
            let install_local = args
                .get("install")
                .or_else(|| args.get("install_plugin"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let pkg_summary = match write_and_optionally_install_plugin_package(
                ctx,
                &svc,
                &packaged,
                out_path,
                install_local,
                owner_bot_id,
                owner_user_id,
                rec.target_chat_id.or(ctx.chat_id),
                rec.deliver_to_chat,
            ) {
                Ok(s) => s,
                Err(e) => {
                    let mut res = HermesToolResult::err("workflow_manage", e.message);
                    if let Some(st) = e.structured {
                        res.structured = Some(st);
                    }
                    return res;
                }
            };
            let payload = json!({
                "runtime": FABUSHI_INTERNAL_RUNTIME,
                "workflow_id": rec.workflow_id,
                "plugin_package": pkg_summary,
            });
            let mut res = HermesToolResult::ok(
                "workflow_manage",
                serde_json::to_string_pretty(&payload).unwrap_or_default(),
                Some(payload),
            );
            if install_local {
                let ui_action = HermesUiAction {
                    action_type: "workflow_updated".to_string(),
                    payload: json!({
                        "action": "plugin_packaged_installed",
                        "workflow_id": rec.workflow_id,
                        "app_id": packaged.manifest.id,
                    }),
                };
                ctx.emit_ui(&ui_action);
                res = res.with_ui_action(ui_action);
            }
            res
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
                "Unsupported workflow_manage action '{other}'. Supported: create, update, get, list, delete, validate, preview_schedule, run_now, pause, resume, runs, run_detail, resume_checkpoint, package_plugin"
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

    enum DistillItem {
        Pure(DistillSegment),
        Raw(Value),
    }

    let mut ordered_prefix_items: Vec<DistillItem> = Vec::new();
    let mut segments: Vec<DistillSegment> = Vec::new();
    let mut trace_sources: Vec<String> = Vec::new();

    // 1. Explicit declarative `segments` / `plugin_steps` / `pipeline_steps` array
    //    (supports standard zero-token DistillSegments PLUS `plugin_invoke`, `ai_step`
    //    with `bound_plugin_app_ids`, `transform`/`output`, `wasm_automation`, and `approval`).
    for key in ["segments", "plugin_steps", "pipeline_steps"] {
        if let Some(seg_val) = args.get(key).filter(|v| !v.is_null()) {
            let Some(arr) = seg_val.as_array() else {
                return HermesToolResult::err(
                    "distill_automation_workflow",
                    format!("Invalid `{key}` JSON: expected an array of step objects"),
                );
            };
            for (idx, item) in arr.iter().enumerate() {
                let kind_hint = item
                    .get("kind")
                    .or_else(|| item.get("type"))
                    .or_else(|| item.get("op"))
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase());
                let is_extended = matches!(
                    kind_hint.as_deref(),
                    Some(
                        "plugin_invoke"
                            | "plugin_app"
                            | "plugin"
                            | "ai_step"
                            | "bot"
                            | "bot_step"
                            | "ai"
                            | "transform"
                            | "output"
                            | "wasm"
                            | "wasm_automation"
                            | "approval"
                    )
                ) || (kind_hint.is_none()
                    && (item.get("app_id").is_some()
                        || item.get("plugin_app_id").is_some()
                        || item.get("prompt_template").is_some()
                        || item.get("prompt").is_some()));
                if is_extended {
                    ordered_prefix_items.push(DistillItem::Raw(item.clone()));
                } else {
                    match serde_json::from_value::<DistillSegment>(item.clone()) {
                        Ok(parsed) => ordered_prefix_items.push(DistillItem::Pure(parsed)),
                        Err(pure_err) => {
                            if item.is_object()
                                && (item.get("type").is_some() || item.get("op").is_some())
                            {
                                ordered_prefix_items.push(DistillItem::Raw(item.clone()));
                            } else {
                                return HermesToolResult::err(
                                    "distill_automation_workflow",
                                    format!("Invalid `{key}[{idx}]` JSON: {pure_err}"),
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    if let Some(plugin_app_id) = args
        .get("plugin_app_id")
        .or_else(|| args.get("app_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        ordered_prefix_items.push(DistillItem::Raw(json!({
            "kind": "plugin_invoke",
            "app_id": plugin_app_id,
            "automation_id": args.get("plugin_automation_id").or_else(|| args.get("automation_id")).cloned().unwrap_or(Value::Null),
            "params": parameters,
        })));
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
        .unwrap_or_else(|| ordered_prefix_items.is_empty() && segments.is_empty());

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

    if ordered_prefix_items.is_empty() && segments.is_empty() {
        return HermesToolResult::err(
            "distill_automation_workflow",
            format!(
                "No automation segments or verified session actions found for session '{target_sid}'. Execute computer_*/browser_* steps first or pass explicit `segments`, `plugin_steps`, `computer_steps`, `browser_steps`, or `inline_script`."
            ),
        );
    }

    let trigger_source = if schedule.is_some() {
        "schedule".to_string()
    } else {
        "manual".to_string()
    };

    let has_extended_items = ordered_prefix_items
        .iter()
        .any(|item| matches!(item, DistillItem::Raw(_)));

    let artifact = if !has_extended_items {
        let mut all_pure: Vec<DistillSegment> = ordered_prefix_items
            .into_iter()
            .filter_map(|item| match item {
                DistillItem::Pure(seg) => Some(seg),
                DistillItem::Raw(_) => None,
            })
            .collect();
        all_pure.extend(segments);
        match distill_zero_token_workflow(
            DistillAutomationRequest {
                workflow_id,
                name: name.clone(),
                description,
                trigger_source,
                parameters,
                segments: all_pure,
                self_heal,
            },
            schedule.as_ref(),
        ) {
            Ok(a) => a,
            Err(e) => return HermesToolResult::err("distill_automation_workflow", e),
        }
    } else {
        let mut step_values: Vec<Value> = Vec::with_capacity(ordered_prefix_items.len() + segments.len());
        for item in ordered_prefix_items {
            match item {
                DistillItem::Raw(val) => step_values.push(val),
                DistillItem::Pure(seg) => match serde_json::to_value(&seg) {
                    Ok(val) => step_values.push(val),
                    Err(e) => {
                        return HermesToolResult::err(
                            "distill_automation_workflow",
                            format!("Failed serializing segment: {e}"),
                        );
                    }
                },
            }
        }
        for seg in segments {
            match serde_json::to_value(&seg) {
                Ok(val) => step_values.push(val),
                Err(e) => {
                    return HermesToolResult::err(
                        "distill_automation_workflow",
                        format!("Failed serializing segment: {e}"),
                    );
                }
            }
        }
        let wf_id = workflow_id
            .as_deref()
            .map(|s| sanitize_composed_node_id(s, ""))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("wf_{}", Uuid::new_v4().simple()));
        let explicit_mode = args
            .get("mode")
            .or_else(|| args.get("execution_mode"))
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase());
        let (workflow, mode) = match compose_multi_node_workflow_from_steps(
            wf_id,
            name.clone(),
            description,
            &trigger_source,
            &step_values,
            &parameters,
            self_heal,
            explicit_mode.as_deref(),
        ) {
            Ok(pair) => pair,
            Err(e) => return HermesToolResult::err("distill_automation_workflow", e),
        };
        let validation = validate_workflow(&workflow, mode, schedule.as_ref());
        if !validation.valid {
            let err_msg = validation
                .into_result()
                .err()
                .unwrap_or_else(|| "distilled workflow validation failed".to_string());
            return HermesToolResult::err("distill_automation_workflow", err_msg);
        }
        let has_browser = workflow.has_browser_script();
        let has_computer = workflow.has_computer_script();
        let has_script = workflow.has_shell_script();
        let has_http = workflow.nodes.iter().any(|n| {
            matches!(
                &n.kind,
                FlowNodeKind::Run { ops, .. }
                    if ops.iter().any(|op| matches!(op, RunOp::HttpFetch { .. }))
            )
        });
        let step_count = workflow.nodes.len().saturating_sub(1);
        DistilledWorkflowArtifact {
            workflow,
            mode,
            validation,
            step_count,
            has_browser,
            has_computer,
            has_script,
            has_http,
        }
    };

    let contract_info = match inspect_workflow_script_contract(&artifact.workflow) {
        Ok(info) => info,
        Err(e) => return HermesToolResult::err("distill_automation_workflow", e),
    };

    let save = args.get("save").and_then(Value::as_bool).unwrap_or(false);
    let dry_run = args.get("dry_run").and_then(Value::as_bool).unwrap_or(false);
    let package_plugin = args
        .get("package_plugin")
        .or_else(|| args.get("distill_to_plugin"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let install_plugin = args
        .get("install_plugin")
        .or_else(|| args.get("install"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let owner_bot_id = ctx
        .bound_agent_id
        .clone()
        .or_else(|| ctx.bot_id.map(|b| b.to_string()));
    let owner_user_id = ctx.user_id.map(|u| u.to_string());
    let (target_chat_id, deliver_to_chat) =
        resolve_delivery_from_args(&args, ctx, schedule.is_some());
    let misfire_policy = parse_misfire_policy(&args);

    let mut saved_record_json: Option<Value> = None;
    let mut ui_action_opt: Option<HermesUiAction> = None;
    let mut dry_run_report_json: Option<Value> = None;
    let mut dry_run_failed_err: Option<String> = None;
    let mut dry_run_already_executed = false;

    if save {
        let svc = match resolve_workflow_service("distill_automation_workflow", ctx) {
            Ok(s) => s,
            Err(err) => return err,
        };
        let requested_enabled = args.get("enabled").and_then(Value::as_bool).unwrap_or(true);
        let needs_mandatory_dry_run = artifact.mode == WorkflowExecutionMode::ZeroTokenScript
            && schedule.is_some()
            && requested_enabled;
        match svc.create_workflow(CreateWorkflowInput {
            owner_bot_id: owner_bot_id.clone(),
            owner_user_id: owner_user_id.clone(),
            target_chat_id,
            deliver_to_chat,
            mode: artifact.mode,
            workflow: artifact.workflow.clone(),
            schedule: schedule.clone(),
            misfire_policy: misfire_policy.clone(),
            enabled: if needs_mandatory_dry_run {
                false
            } else {
                requested_enabled
            },
            source_plugin_app_id: None,
            source_plugin_automation_id: None,
            has_plugin_ui: false,
        }) {
            Ok(mut rec) => {
                if needs_mandatory_dry_run {
                    dry_run_already_executed = true;
                    match verify_scheduled_script_before_enable(&svc, &rec, true).await {
                        Ok((enabled_rec, dr_json)) => {
                            rec = enabled_rec;
                            dry_run_report_json = Some(dr_json);
                        }
                        Err((err_msg, dr_json)) => {
                            let mut res =
                                HermesToolResult::err("distill_automation_workflow", err_msg);
                            res.structured = Some(json!({
                                "runtime": FABUSHI_INTERNAL_RUNTIME,
                                "workflow_id": artifact.workflow.workflow_id,
                                "dry_run_verified": false,
                                "dry_run_report": dr_json,
                                "automation_contract": contract_info,
                            }));
                            return res;
                        }
                    }
                }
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

    if dry_run && !dry_run_already_executed {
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
                        strict_zero_token: artifact.mode.is_strictly_zero_token(),
                        owner_bot_id: owner_bot_id.clone(),
                        owner_user_id: owner_user_id.clone(),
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

    let mut plugin_package_json: Option<Value> = None;
    if (package_plugin || install_plugin) && dry_run_failed_err.is_none() {
        let svc = match resolve_workflow_service("distill_automation_workflow", ctx) {
            Ok(s) => s,
            Err(err) => return err,
        };
        let skill_md = args
            .get("skill_markdown")
            .or_else(|| args.get("skill_md"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| {
                default_skill_markdown_for_workflow(
                    &artifact.workflow,
                    schedule_summary_str(schedule.as_ref()).as_deref(),
                )
            });
        let mut ui_web_files = BTreeMap::new();
        if let Some(html) = args
            .get("ui_html")
            .or_else(|| args.get("ui_web_index"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            ui_web_files.insert("ui/web/index.html".to_string(), html.as_bytes().to_vec());
        }
        let ui_schema = args.get("ui_schema").filter(|v| !v.is_null()).cloned();
        let auto_generate_miniapp_ui = args
            .get("auto_generate_miniapp_ui")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let (companion_bot_user_id, companion_bot_username) =
            resolve_companion_bot_metadata(&args, owner_bot_id.as_deref(), ctx);
        let now_ms = Utc::now().timestamp_millis();
        let pkg_record = WorkflowRecord {
            workflow_id: artifact.workflow.workflow_id.clone(),
            name: artifact.workflow.name.clone(),
            description: artifact.workflow.description.clone(),
            owner_bot_id: owner_bot_id.clone(),
            owner_user_id: owner_user_id.clone(),
            target_chat_id,
            deliver_to_chat,
            mode: artifact.mode,
            workflow: artifact.workflow.clone(),
            schedule: schedule.clone(),
            misfire_policy,
            enabled: true,
            version: 1,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            last_run_id: None,
            last_run_status: None,
            last_run_at_ms: None,
            source_plugin_app_id: None,
            source_plugin_automation_id: None,
            has_plugin_ui: false,
        };
        let packaged = match package_workflow_record_as_plugin_with_options(
            &pkg_record,
            PackageWorkflowPluginOptions {
                skill_markdown: Some(skill_md),
                ui_web_files,
                ui_schema,
                companion_bot_user_id,
                companion_bot_username,
                auto_generate_miniapp_ui,
            },
            None,
        ) {
            Ok(p) => p,
            Err(e) => {
                return HermesToolResult::err(
                    "distill_automation_workflow",
                    format!("Failed packaging distilled automation into standard .zip plugin: {e}"),
                );
            }
        };
        let out_path = args
            .get("out_path")
            .or_else(|| args.get("output_path"))
            .and_then(Value::as_str);
        match write_and_optionally_install_plugin_package(
            ctx,
            &svc,
            &packaged,
            out_path,
            install_plugin,
            owner_bot_id,
            owner_user_id,
            target_chat_id,
            deliver_to_chat,
        ) {
            Ok(summary) => {
                plugin_package_json = Some(summary);
                if install_plugin && ui_action_opt.is_none() {
                    let ui_action = HermesUiAction {
                        action_type: "workflow_updated".to_string(),
                        payload: json!({
                            "action": "distilled_plugin_installed",
                            "workflow_id": artifact.workflow.workflow_id,
                            "app_id": packaged.manifest.id,
                        }),
                    };
                    ctx.emit_ui(&ui_action);
                    ui_action_opt = Some(ui_action);
                }
            }
            Err(e) => {
                let mut res = HermesToolResult::err("distill_automation_workflow", e.message);
                if let Some(st) = e.structured {
                    res.structured = Some(st);
                }
                return res;
            }
        }
    }

    let (invoked_plugin_app_ids, bound_plugin_app_ids) =
        collect_workflow_plugin_bindings(&artifact.workflow);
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
        "has_plugin_invoke": artifact.workflow.has_plugin_invoke(),
        "has_ai_step": artifact.workflow.has_ai_step(),
        "invoked_plugin_app_ids": invoked_plugin_app_ids,
        "bound_plugin_app_ids": bound_plugin_app_ids,
        "trace_sources": trace_sources,
        "validation": artifact.validation,
        "automation_contract": contract_info,
        "schedule": schedule,
        "saved": save,
        "record": saved_record_json,
        "dry_run": dry_run || dry_run_already_executed,
        "dry_run_report": dry_run_report_json,
        "plugin_package": plugin_package_json,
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
                        | "plugin_invoke"
                        | "plugin_app"
                        | "plugin"
                        | "plugin_pipeline"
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
                || args
                    .get("plugin_app_id")
                    .or_else(|| args.get("app_id"))
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty())
                || args.get("pipeline_steps").is_some_and(|v| !v.is_null())
                || args.get("segments").is_some_and(|v| !v.is_null())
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
        assert!(assembled.combined_system_prompt.contains("fabushi.automation/v1"));
        assert!(assembled.combined_system_prompt.contains("PEP 723"));
        assert!(assembled.combined_system_prompt.contains("FABUSHI_STATE_FILE"));
        assert!(assembled.combined_system_prompt.contains("reusable atomic building blocks"));
        assert!(assembled.combined_system_prompt.contains("plugin_invoke"));
        assert!(assembled.combined_system_prompt.contains("bound_plugin_app_ids"));
        assert!(assembled.combined_system_prompt.contains("Canvas"));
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

    #[tokio::test]
    async fn scheduled_script_enforces_mandatory_dry_run_pep723_and_packages_installable_zip_plugin()
    {
        let dir = tempdir().expect("tempdir");
        let db = Arc::new(FabushiStateDb::open(dir.path().join("fabushi_state.db")).expect("db"));
        let svc = Arc::new(FabushiWorkflowService::new(db, dir.path().join("workflows")));
        let ctx = HermesToolContext::new(dir.path())
            .with_chat_and_bot(Some(9001), Some(777_000))
            .with_workflow_service(Arc::clone(&svc));

        // 1. Malformed unclosed PEP 723 block is rejected on validate.
        let bad_pep = HermesToolExecutor::execute(
            "workflow_manage",
            json!({
                "action": "validate",
                "name": "Broken PEP 723",
                "mode": "script",
                "interpreter": "python3",
                "inline_script": "# /// script\n# requires-python = \">=3.11\"\nprint('hi')\n"
            }),
            &ctx,
        )
        .await;
        assert!(!bad_pep.success, "unclosed PEP 723 block must fail validation");
        assert!(
            bad_pep.error.as_deref().unwrap_or("").contains("PEP 723"),
            "unexpected error: {:?}",
            bad_pep.error
        );

        // 2. Broken scheduled script MUST fail mandatory dry-run before enabling unattended schedule.
        let broken_sched = HermesToolExecutor::execute(
            "workflow_manage",
            json!({
                "action": "create",
                "workflow_id": "wf_broken_sched",
                "name": "Broken Scheduled Script",
                "mode": "script",
                "interpreter": "sh",
                "inline_script": "echo broken >&2; exit 2",
                "schedule_cron": "0 8 * * *",
                "timezone": "Asia/Shanghai",
                "enabled": true
            }),
            &ctx,
        )
        .await;
        assert!(
            !broken_sched.success,
            "broken scheduled script must be rejected by mandatory dry-run"
        );
        assert!(
            broken_sched
                .error
                .as_deref()
                .unwrap_or("")
                .contains("dry-run"),
            "expected dry-run failure message, got {:?}",
            broken_sched.error
        );
        assert!(
            svc.get_workflow("wf_broken_sched").unwrap().is_none(),
            "failed unverified scheduled script must not remain registered"
        );

        // 3. Valid fabushi.automation/v1 script using exit 10 (no-op skip) passes mandatory dry-run
        //    and gets packaged + installed locally as a standard .zip plugin with SKILL.md + UI!
        let good_script = "\
#!/bin/sh
set -eu
cat > \"$FABUSHI_OUTPUT\" <<'EOF'
{\"status\":\"skipped\",\"summary\":\"no new rows\",\"notify\":false}
EOF
exit 10
";
        let created = HermesToolExecutor::execute(
            "workflow_manage",
            json!({
                "action": "create",
                "workflow_id": "wf_price_watch",
                "name": "Price Watch",
                "mode": "script",
                "interpreter": "sh",
                "inline_script": good_script,
                "schedule_cron": "*/30 * * * *",
                "timezone": "Asia/Shanghai",
                "enabled": true
            }),
            &ctx,
        )
        .await;
        assert!(created.success, "valid exit-10 script should pass dry-run: {:?}", created);
        let created_st = created.structured.expect("structured create");
        assert_eq!(created_st["enabled"], json!(true));
        assert_eq!(created_st["dry_run_verified"], json!(true));
        assert_eq!(created_st["dry_run_report"]["status"], json!("skipped"));
        assert_eq!(created_st["dry_run_report"]["skipped"], json!(true));

        // 4. One-click package_plugin with custom SKILL.md + ui/web/index.html + local install!
        let packaged = HermesToolExecutor::execute(
            "workflow_manage",
            json!({
                "action": "package_plugin",
                "workflow_id": "wf_price_watch",
                "skill_markdown": "---\nname: price-watch\ndescription: Zero-token price watcher\n---\n# Price Watch\n",
                "ui_html": "<!doctype html><html><body><h1>Price Watch Dashboard</h1></body></html>",
                "out_path": "exports/price-watch.zip",
                "install": true
            }),
            &ctx,
        )
        .await;
        assert!(packaged.success, "package_plugin failed: {:?}", packaged);
        let pkg_st = packaged.structured.expect("packaged structured");
        let pkg = &pkg_st["plugin_package"];
        assert_eq!(pkg["has_ui"], json!(true));
        assert_eq!(pkg["requires_desktop"], json!(true));
        assert_eq!(pkg["installed"], json!(true));
        let zip_path = PathBuf::from(pkg["zip_path"].as_str().expect("zip_path"));
        assert!(zip_path.is_file(), "exported .zip must exist on disk");
        let synced_ids = pkg["install_result"]["sync_report"]["registeredWorkflowIds"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(
            !synced_ids.is_empty(),
            "installed plugin automation must be registered in FabushiWorkflowService: {pkg}"
        );

        // 5. distill_automation_workflow(package_plugin=true) works in one call too!
        let distilled = HermesToolExecutor::execute(
            "distill_automation_workflow",
            json!({
                "name": "Daily CSV Sync",
                "interpreter": "sh",
                "inline_script": "printf '{\"status\":\"ok\",\"summary\":\"synced\"}' > \"$FABUSHI_OUTPUT\"",
                "schedule_cron": "0 9 * * *",
                "timezone": "Asia/Shanghai",
                "save": true,
                "package_plugin": true,
                "out_path": "exports/daily-csv.zip"
            }),
            &ctx,
        )
        .await;
        assert!(distilled.success, "distill + package_plugin failed: {:?}", distilled);
        let dist_st = distilled.structured.expect("distilled structured");
        assert_eq!(dist_st["saved"], json!(true));
        assert_eq!(dist_st["dry_run"], json!(true));
        assert!(
            PathBuf::from(
                dist_st["plugin_package"]["zip_path"]
                    .as_str()
                    .expect("distilled zip_path")
            )
            .is_file()
        );
    }

    #[tokio::test]
    async fn resolve_safe_plugin_output_path_rejects_outside_and_symlink_escape_without_creating_dirs()
    {
        let sandbox = tempdir().expect("sandbox tempdir");
        let outside = tempdir().expect("outside tempdir");
        let db = Arc::new(
            FabushiStateDb::open(sandbox.path().join("fabushi_state.db")).expect("db"),
        );
        let svc = Arc::new(FabushiWorkflowService::new(
            db,
            sandbox.path().join("workflows"),
        ));
        let ctx = HermesToolContext::new(sandbox.path()).with_workflow_service(Arc::clone(&svc));

        // 1. Direct helper: non-existent outside parent must fail AND create zero directories.
        let outside_top = outside.path().join("never_create_a");
        let outside_parent = outside_top.join("nested_b");
        let outside_zip = outside_parent.join("escape.zip");
        assert!(!outside_top.exists());

        let err = resolve_safe_plugin_output_path(
            &ctx,
            &svc,
            Some(outside_zip.to_str().expect("utf8 path")),
            "escape",
        )
        .expect_err("out-of-sandbox path must be rejected");
        assert!(
            err.contains("must stay inside"),
            "unexpected containment error: {err}"
        );
        assert!(
            !outside_top.exists() && !outside_parent.exists(),
            "resolve_safe_plugin_output_path must not create directories outside sandbox"
        );

        // 2. End-to-end tool call `workflow_manage(action="package_plugin")` with non-existent outside parent.
        let created = HermesToolExecutor::execute(
            "workflow_manage",
            json!({
                "action": "create",
                "workflow_id": "wf_sandbox_out",
                "name": "Sandbox Output Test",
                "mode": "script",
                "interpreter": "sh",
                "inline_script": "printf '{\"status\":\"ok\"}' > \"$FABUSHI_OUTPUT\"",
                "enabled": true
            }),
            &ctx,
        )
        .await;
        assert!(created.success, "workflow create failed: {:?}", created);

        let tool_outside_top = outside.path().join("tool_never_create");
        let tool_outside_parent = tool_outside_top.join("deep_sub");
        let tool_outside_zip = tool_outside_parent.join("p.zip");
        let blocked = HermesToolExecutor::execute(
            "workflow_manage",
            json!({
                "action": "package_plugin",
                "workflow_id": "wf_sandbox_out",
                "out_path": tool_outside_zip.to_str().expect("utf8 path"),
                "install": false
            }),
            &ctx,
        )
        .await;
        assert!(
            !blocked.success,
            "package_plugin with outside out_path must fail closed"
        );
        assert!(
            !tool_outside_top.exists() && !tool_outside_parent.exists(),
            "package_plugin must not create any directory outside sandbox"
        );

        // 3. Relative path traversing a workspace symlink pointing outside (and a dangling symlink).
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let escape_link = sandbox.path().join("escape_link");
            symlink(outside.path(), &escape_link).expect("create outside symlink");
            let sym_child = outside.path().join("sym_never_create");
            let sym_err = resolve_safe_plugin_output_path(
                &ctx,
                &svc,
                Some("escape_link/sym_never_create/p.zip"),
                "p",
            )
            .expect_err("workspace symlink escaping sandbox must be rejected");
            assert!(
                sym_err.contains("must stay inside"),
                "unexpected symlink error: {sym_err}"
            );
            assert!(
                !sym_child.exists(),
                "symlink escape must not create directory outside sandbox"
            );

            let dangling_target = outside.path().join("dangling_never_create");
            let dangling_link = sandbox.path().join("dangling_link");
            symlink(&dangling_target, &dangling_link).expect("create dangling symlink");
            let dangling_err = resolve_safe_plugin_output_path(
                &ctx,
                &svc,
                Some("dangling_link/sub/p.zip"),
                "p",
            )
            .expect_err("dangling symlink must fail closed");
            assert!(!dangling_err.is_empty());
            assert!(
                !dangling_target.exists(),
                "dangling symlink must not create target outside sandbox"
            );
        }

        // 4. Fail-closed when neither workspace_root nor workflows_root exists on disk.
        let missing_ws = sandbox.path().join("missing_ws");
        let missing_wf = sandbox.path().join("missing_wf");
        let missing_db = Arc::new(
            FabushiStateDb::open(sandbox.path().join("missing_state.db")).expect("db"),
        );
        let missing_svc = Arc::new(FabushiWorkflowService::new(missing_db, missing_wf.clone()));
        let missing_ctx =
            HermesToolContext::new(&missing_ws).with_workflow_service(Arc::clone(&missing_svc));
        let missing_err = resolve_safe_plugin_output_path(
            &missing_ctx,
            &missing_svc,
            Some(outside_zip.to_str().expect("utf8 path")),
            "p",
        )
        .expect_err("missing allowed roots must fail closed");
        assert!(
            missing_err.contains("neither the active workspace nor Fabushi workflows directory exists"),
            "unexpected missing-root error: {missing_err}"
        );
        assert!(!outside_top.exists() && !missing_ws.exists() && !missing_wf.exists());

        // 5. Valid non-existent nested path inside workspace succeeds cleanly.
        let safe_path = resolve_safe_plugin_output_path(
            &ctx,
            &svc,
            Some("nested_ok/deep/pkg.zip"),
            "pkg",
        )
        .expect("in-workspace nested path should succeed");
        let ws_canon = sandbox.path().canonicalize().expect("canon sandbox");
        assert!(safe_path.starts_with(&ws_canon));
        assert!(safe_path.parent().expect("parent").is_dir());
    }

    #[tokio::test]
    async fn package_plugin_install_fails_closed_on_permission_expanding_upgrade() {
        let dir = tempdir().expect("tempdir");
        let db = Arc::new(FabushiStateDb::open(dir.path().join("fabushi_state.db")).expect("db"));
        let svc = Arc::new(FabushiWorkflowService::new(db, dir.path().join("workflows")));
        let ctx = HermesToolContext::new(dir.path())
            .with_chat_and_bot(Some(4242), Some(888_000))
            .with_workflow_service(Arc::clone(&svc));

        let created = HermesToolExecutor::execute(
            "workflow_manage",
            json!({
                "action": "create",
                "workflow_id": "wf_perm_gate",
                "name": "Permission Gate Watch",
                "mode": "script",
                "interpreter": "sh",
                "inline_script": "printf '{\"status\":\"ok\",\"summary\":\"ok\"}' > \"$FABUSHI_OUTPUT\"",
                "enabled": true
            }),
            &ctx,
        )
        .await;
        assert!(created.success, "workflow create failed: {:?}", created);

        // 1. Fresh headless install (explicitly opting out of auto Mini-App UI => only optional `theme.read`) succeeds cleanly.
        let fresh = HermesToolExecutor::execute(
            "workflow_manage",
            json!({
                "action": "package_plugin",
                "workflow_id": "wf_perm_gate",
                "auto_generate_miniapp_ui": false,
                "out_path": "exports/perm-gate-v1.zip",
                "install_plugin": true
            }),
            &ctx,
        )
        .await;
        assert!(fresh.success, "fresh plugin install must succeed: {:?}", fresh);
        let fresh_st = fresh.structured.expect("fresh structured");
        let fresh_pkg = &fresh_st["plugin_package"];
        assert_eq!(fresh_pkg["installed"], json!(true));
        assert_eq!(fresh_pkg["has_ui"], json!(false));
        assert_eq!(fresh_pkg["companion_bot_user_id"], json!(888_000));
        let app_id = fresh_pkg["app_id"]
            .as_str()
            .expect("app_id")
            .to_string();

        let apps_root = dir.path().join("apps");
        let installer = FabushiAppInstaller::open(&apps_root).expect("open installer");
        let installed_v1 = installer
            .get_installed(&app_id)
            .expect("fresh plugin must be registered");
        assert!(
            !installed_v1
                .manifest
                .capabilities
                .required
                .iter()
                .any(|c| c == "storage.local"),
            "v1 headless plugin must not have storage.local"
        );
        assert!(
            !installed_v1
                .manifest
                .capabilities
                .optional
                .iter()
                .any(|c| c == "workflow.trigger"),
            "v1 headless plugin must not have workflow.trigger"
        );

        // 2. Re-packaging the same workflow WITH `ui_html` expands capabilities
        //    (`+storage.local` required, `+workflow.trigger` optional) and MUST fail closed
        //    on the LLM tool path instead of auto-approving the Permission Diff Gate!
        let expanded = HermesToolExecutor::execute(
            "workflow_manage",
            json!({
                "action": "package_plugin",
                "workflow_id": "wf_perm_gate",
                "ui_html": "<!doctype html><html><body><h1>Expanded UI</h1></body></html>",
                "out_path": "exports/perm-gate-v2.zip",
                "install_plugin": true
            }),
            &ctx,
        )
        .await;
        assert!(
            !expanded.success,
            "permission-expanding plugin upgrade via LLM tool must fail closed: {:?}",
            expanded
        );
        assert!(
            expanded.ui_actions.is_empty(),
            "blocked upgrade must not emit plugin_packaged_installed UI action"
        );
        let err_msg = expanded.error.as_deref().unwrap_or("");
        assert!(
            err_msg.contains("Permission Diff Gate") && err_msg.contains("confirm"),
            "error must clearly explain Permission Diff Gate user confirmation requirement: {err_msg}"
        );
        let exp_st = expanded
            .structured
            .expect("blocked upgrade must return structured permission diff details");
        assert_eq!(exp_st["error_code"], json!("permission_diff_approval_required"));
        assert_eq!(exp_st["requires_user_approval"], json!(true));
        assert_eq!(exp_st["installed"], json!(false));
        assert_eq!(exp_st["permission_diff"]["requiresUserApproval"], json!(true));
        let added_req = exp_st["permission_diff"]["addedRequired"]
            .as_array()
            .expect("addedRequired");
        assert!(
            added_req.iter().any(|v| v == "storage.local"),
            "expected storage.local in addedRequired, got {:?}",
            added_req
        );
        let added_opt = exp_st["permission_diff"]["addedOptional"]
            .as_array()
            .expect("addedOptional");
        assert!(
            added_opt.iter().any(|v| v == "workflow.trigger"),
            "expected workflow.trigger in addedOptional, got {:?}",
            added_opt
        );
        assert!(
            PathBuf::from(exp_st["zip_path"].as_str().expect("zip_path")).is_file(),
            "packaged v2 archive should still be saved inside workspace for manual user review"
        );

        // Verify the on-disk installed plugin record was NOT upgraded.
        let installer_after = FabushiAppInstaller::open(&apps_root).expect("reopen installer");
        let still_v1 = installer_after
            .get_installed(&app_id)
            .expect("original v1 must remain installed");
        assert!(
            !still_v1
                .manifest
                .capabilities
                .required
                .iter()
                .any(|c| c == "storage.local"),
            "blocked upgrade must not mutate installed plugin capabilities"
        );
        assert!(
            still_v1.manifest.entry.web_index.is_none(),
            "blocked upgrade must not install unapproved UI entrypoint"
        );

        // 3. Re-installing without expanding permissions still succeeds cleanly.
        let same_perms = HermesToolExecutor::execute(
            "workflow_manage",
            json!({
                "action": "package_plugin",
                "workflow_id": "wf_perm_gate",
                "auto_generate_miniapp_ui": false,
                "out_path": "exports/perm-gate-v1-reinstall.zip",
                "install_plugin": true
            }),
            &ctx,
        )
        .await;
        assert!(
            same_perms.success,
            "non-expanding reinstall must still succeed: {:?}",
            same_perms
        );
    }

    #[tokio::test]
    async fn workflow_manage_and_distill_compose_multi_node_plugin_and_bot_pipelines() {
        let dir = tempdir().expect("tempdir");
        let db = Arc::new(FabushiStateDb::open(dir.path().join("fabushi_state.db")).expect("db"));
        let svc = Arc::new(FabushiWorkflowService::new(db, dir.path().join("workflows")));
        let ctx = HermesToolContext::new(dir.path())
            .with_chat_and_bot(Some(5151), Some(777_000))
            .with_workflow_service(Arc::clone(&svc));

        // Seed Plugin A as a zero-token registered plugin automation.
        let plug_a_wf = DurableWorkflow::inline_script(
            "plugin_com_fabushi_plugin_a_fetch",
            "Plugin A Fetcher",
            "manual",
            "sh",
            "printf '{\"status\":\"ok\",\"summary\":\"plugin_a_done\",\"data\":{\"items\":[\"x\",\"y\"]}}' > \"$FABUSHI_OUTPUT\"",
            Vec::new(),
            BTreeMap::new(),
            Some(15),
        );
        svc.create_workflow(CreateWorkflowInput {
            owner_bot_id: Some("777000".into()),
            owner_user_id: None,
            target_chat_id: None,
            deliver_to_chat: false,
            mode: WorkflowExecutionMode::ZeroTokenScript,
            workflow: plug_a_wf,
            schedule: None,
            misfire_policy: MisfirePolicy::default(),
            enabled: true,
            source_plugin_app_id: Some("com.fabushi.plugin-a".into()),
            source_plugin_automation_id: Some("fetch".into()),
            has_plugin_ui: false,
        })
        .expect("seed plugin A");

        // 1. workflow_manage(mode="plugin_invoke") creates and executes a zero-token single plugin node.
        let single_plug = HermesToolExecutor::execute(
            "workflow_manage",
            json!({
                "action": "create",
                "workflow_id": "wf_single_plugin_invoke",
                "name": "Run Plugin A",
                "mode": "plugin_invoke",
                "plugin_app_id": "com.fabushi.plugin-a",
                "plugin_automation_id": "fetch"
            }),
            &ctx,
        )
        .await;
        assert!(single_plug.success, "single plugin_invoke create failed: {:?}", single_plug);
        let sp_st = single_plug.structured.expect("single plugin structured");
        assert_eq!(sp_st["has_plugin_invoke"], json!(true));
        assert_eq!(sp_st["invoked_plugin_app_ids"], json!(["com.fabushi.plugin-a"]));
        assert_eq!(sp_st["is_zero_token"], json!(true));

        let single_run = HermesToolExecutor::execute(
            "workflow_manage",
            json!({ "action": "run_now", "workflow_id": "wf_single_plugin_invoke", "dry_run": false }),
            &ctx,
        )
        .await;
        assert!(single_run.success, "single plugin_invoke run failed: {:?}", single_run);
        let sr_st = single_run.structured.expect("single run structured");
        assert_eq!(sr_st["llm_tokens_used"], json!(0));
        assert_eq!(sr_st["status"], json!("completed"));
        assert_eq!(
            sr_st["step_outputs"]["run_plugin"]["plugin"]["summary"],
            json!("plugin_a_done")
        );

        // 2. workflow_manage(steps=[Plugin A -> Bot using Plugin B -> Output]) composes a HybridWorkflow!
        let composed = HermesToolExecutor::execute(
            "workflow_manage",
            json!({
                "action": "create",
                "workflow_id": "wf_plugin_bot_chain",
                "name": "Plugin A -> Bot(Plugin B) -> Output",
                "steps": [
                    {
                        "id": "fetch_a",
                        "kind": "plugin_invoke",
                        "app_id": "com.fabushi.plugin-a",
                        "automation_id": "fetch",
                        "output_key": "plug_a"
                    },
                    {
                        "id": "bot_b",
                        "kind": "ai_step",
                        "title": "Bot Operator B",
                        "prompt_template": "Analyze {{ $steps.fetch_a.plug_a.summary }}",
                        "bound_plugin_app_ids": ["com.fabushi.plugin-b"],
                        "bound_plugin_automation_id": "publish_report"
                    },
                    {
                        "id": "final_out",
                        "kind": "output",
                        "value": { "summary": "{{ $steps.bot_b.response_text }}" },
                        "output_key": "result"
                    }
                ]
            }),
            &ctx,
        )
        .await;
        assert!(composed.success, "multi-node workflow_manage create failed: {:?}", composed);
        let comp_st = composed.structured.expect("composed structured");
        assert_eq!(comp_st["mode"], json!("hybrid_workflow"));
        assert_eq!(comp_st["has_plugin_invoke"], json!(true));
        assert_eq!(comp_st["has_ai_step"], json!(true));
        assert_eq!(comp_st["invoked_plugin_app_ids"], json!(["com.fabushi.plugin-a"]));
        assert_eq!(comp_st["bound_plugin_app_ids"], json!(["com.fabushi.plugin-b"]));
        assert_eq!(comp_st["node_count"], json!(4));

        let saved_chain = svc
            .get_workflow("wf_plugin_bot_chain")
            .unwrap()
            .expect("saved chain");
        assert_eq!(saved_chain.workflow.nodes[1].depends_on, vec!["trigger"]);
        assert_eq!(saved_chain.workflow.nodes[2].depends_on, vec!["fetch_a"]);
        assert_eq!(saved_chain.workflow.nodes[3].depends_on, vec!["bot_b"]);
        match &saved_chain.workflow.nodes[2].kind {
            FlowNodeKind::AiStep {
                bound_plugin_app_ids,
                bound_plugin_automation_id,
                ..
            } => {
                assert_eq!(bound_plugin_app_ids, &vec!["com.fabushi.plugin-b".to_string()]);
                assert_eq!(bound_plugin_automation_id.as_deref(), Some("publish_report"));
            }
            other => panic!("expected AiStep node, got {other:?}"),
        }

        // 3. distill_automation_workflow composes multi-node Plugin + Bot + Output segments!
        let distilled = HermesToolExecutor::execute(
            "distill_automation_workflow",
            json!({
                "name": "Distilled Plugin -> Bot -> Output",
                "workflow_id": "wf_distilled_plugin_bot",
                "segments": [
                    {
                        "id": "step_plugin_a",
                        "kind": "plugin_invoke",
                        "app_id": "com.fabushi.plugin-a",
                        "automation_id": "fetch",
                        "output_key": "fetched"
                    },
                    {
                        "id": "step_bot_b",
                        "kind": "ai_step",
                        "prompt": "Format {{ $steps.step_plugin_a.fetched.summary }} with Plugin B",
                        "bound_plugin_app_ids": ["com.fabushi.plugin-b", "com.fabushi.plugin-c"],
                        "bound_plugin_automation_id": "sync"
                    },
                    {
                        "id": "step_out",
                        "kind": "output",
                        "value": { "done": true }
                    }
                ],
                "save": true
            }),
            &ctx,
        )
        .await;
        assert!(distilled.success, "distill multi-node plugin+bot failed: {:?}", distilled);
        let dist_st = distilled.structured.expect("distilled structured");
        assert_eq!(dist_st["mode"], json!("hybrid_workflow"));
        assert_eq!(dist_st["has_plugin_invoke"], json!(true));
        assert_eq!(dist_st["has_ai_step"], json!(true));
        assert_eq!(dist_st["invoked_plugin_app_ids"], json!(["com.fabushi.plugin-a"]));
        assert_eq!(
            dist_st["bound_plugin_app_ids"],
            json!(["com.fabushi.plugin-b", "com.fabushi.plugin-c"])
        );
        assert_eq!(dist_st["saved"], json!(true));

        // 4. ai_prompt mode with bound_plugin_app_ids also preserves plugin binding cleanly.
        let ai_bound = HermesToolExecutor::execute(
            "workflow_manage",
            json!({
                "action": "create",
                "workflow_id": "wf_ai_bound_plugin",
                "name": "Bot Operating Fetcher",
                "mode": "ai_prompt",
                "prompt": "Check latest updates using bound fetcher plugin",
                "bound_plugin_app_ids": ["com.fabushi.plugin-a"],
                "bound_plugin_automation_id": "fetch"
            }),
            &ctx,
        )
        .await;
        assert!(ai_bound.success, "ai_prompt with bound plugin failed: {:?}", ai_bound);
        let ab_st = ai_bound.structured.expect("ai bound structured");
        assert_eq!(ab_st["bound_plugin_app_ids"], json!(["com.fabushi.plugin-a"]));
    }
}

