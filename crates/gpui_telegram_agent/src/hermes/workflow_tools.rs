//! Thin Layer-2 adapters connecting `gpui_telegram_agent` LLM tools (`workflow_manage`,
//! `replay_browser_script_app`, and zero-token `cronjob_manage` routing) directly to the
//! canonical Layer-1 `fabushi_harness::FabushiWorkflowService` and `bot-browser`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use bot_browser::orchestrator::BotBrowserOrchestrator;
use bot_browser::script_app::{
    AutomationScriptApp, SCRIPT_APP_SCHEMA_VERSION, ScriptRunOptions, ScriptStep,
};
use chrono::Utc;
use fabushi_harness::{
    BotBrowserWorkflowBackend, BrowserRunOutcome, BrowserRunRequest, CreateWorkflowInput,
    DurableWorkflow, FABUSHI_INTERNAL_RUNTIME, FabushiStateDb, FabushiWorkflowService,
    MisfirePolicy, QuickBrowserWorkflowRequest, QuickScriptWorkflowRequest, ResumeDecision,
    ScheduleSpec, UpdateWorkflowInput, VaultWorkflowSecretResolver, WorkflowBrowserBackend,
    WorkflowExecutionMode, WorkflowRecord, WorkflowRunReport, WorkflowRunStatus,
    format_schedule_timestamp,
};
use serde_json::{Value, json};
use uuid::Uuid;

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
    if let Some(run_at_ms) = args.get("run_at_ms").and_then(Value::as_i64) {
        return Ok(Some(ScheduleSpec::OnceAt { run_at_ms }));
    }
    Ok(None)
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
        "mode": rec.mode.as_str(),
        "execution_mode": rec.mode.as_str(),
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
    json!({
        "run_id": report.run_id,
        "workflow_id": report.workflow_id,
        "runtime": report.runtime,
        "status": report.status.as_str(),
        "dry_run": report.dry_run,
        "trigger_source": report.trigger_source,
        "llm_tokens_used": report.llm_tokens_used,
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
    let has_browser = args.get("browser_app").is_some_and(|v| !v.is_null())
        || args.get("browser_steps").is_some_and(|v| !v.is_null());
    let has_script = args.get("inline_script").is_some_and(|v| !v.is_null())
        || args
            .get("script_program")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());

    let mode_tag = explicit_mode.as_deref().unwrap_or(if has_workflow_json {
        "workflow"
    } else if has_browser {
        "browser_script"
    } else if has_script {
        "script"
    } else {
        "workflow"
    });

    match mode_tag {
        "script" | "zero_token_script" | "pure_script" => {
            let trigger_src = if args
                .get("schedule_cron")
                .or_else(|| args.get("schedule"))
                .or_else(|| args.get("interval_secs"))
                .or_else(|| args.get("run_at_ms"))
                .is_some()
            {
                "schedule"
            } else {
                "manual"
            };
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
            Ok((wf, WorkflowExecutionMode::ZeroTokenScript))
        }
        "browser_script" | "browser" => {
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
            let trigger_src = if args
                .get("schedule_cron")
                .or_else(|| args.get("schedule"))
                .or_else(|| args.get("interval_secs"))
                .or_else(|| args.get("run_at_ms"))
                .is_some()
            {
                "schedule"
            } else {
                "manual"
            };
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
            let mode = if matches!(mode_tag, "hybrid" | "hybrid_workflow") {
                WorkflowExecutionMode::HybridWorkflow
            } else {
                WorkflowExecutionMode::ZeroTokenWorkflow
            };
            Ok((wf, mode))
        }
        "ai_prompt" | "prompt" => {
            let prompt = args
                .get("prompt")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "ai_prompt mode requires non-empty `prompt`".to_string())?;
            let model = args
                .get("model")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let wf = DurableWorkflow {
                workflow_id: wf_id,
                name,
                version: 1,
                description,
                nodes: vec![
                    fabushi_harness::FlowNode::new(
                        "trigger",
                        "Trigger",
                        fabushi_harness::FlowNodeKind::Trigger {
                            source: "schedule".to_string(),
                        },
                    ),
                    fabushi_harness::FlowNode::new(
                        "ai_prompt",
                        "AI Prompt Step",
                        fabushi_harness::FlowNodeKind::AiStep {
                            prompt_template: prompt.to_string(),
                            model,
                            max_tokens: None,
                        },
                    ),
                ],
                self_heal: Default::default(),
            };
            Ok((wf, WorkflowExecutionMode::AiPrompt))
        }
        other => Err(format!(
            "Unsupported workflow mode '{other}' (expected 'script', 'browser_script', 'workflow', 'hybrid_workflow', or 'ai_prompt')"
        )),
    }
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
            let user_filter = args.get("owner_user_id").and_then(Value::as_str);
            match svc.list_workflows(bot_filter, user_filter, enabled_only) {
                Ok(records) => {
                    let items: Vec<Value> = records
                        .iter()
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
                        "preview_schedule requires `schedule_cron` (or `interval_secs` / `run_at_ms`)",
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

            let mode_raw = args
                .get("mode")
                .or_else(|| args.get("execution_mode"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase());

            let created_res = if matches!(
                mode_raw.as_deref(),
                Some("script" | "zero_token_script" | "pure_script")
            ) || (mode_raw.is_none()
                && (args.get("inline_script").is_some_and(|v| !v.is_null())
                    || args
                        .get("script_program")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty())))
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
            } else if matches!(mode_raw.as_deref(), Some("browser_script" | "browser"))
                || (mode_raw.is_none()
                    && (args.get("browser_app").is_some_and(|v| !v.is_null())
                        || args.get("browser_steps").is_some_and(|v| !v.is_null())))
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
            } else {
                let (workflow, mode) = match build_workflow_from_args(&args, None) {
                    Ok(pair) => pair,
                    Err(e) => return HermesToolResult::err("workflow_manage", e),
                };
                svc.create_workflow(CreateWorkflowInput {
                    owner_bot_id,
                    owner_user_id,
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
            let has_wf_body = args.get("inline_script").is_some_and(|v| !v.is_null())
                || args.get("script_program").is_some_and(|v| !v.is_null())
                || args.get("browser_app").is_some_and(|v| !v.is_null())
                || args.get("browser_steps").is_some_and(|v| !v.is_null())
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
            match svc.get_workflow(id) {
                Ok(Some(rec)) => {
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
                Ok(None) => {
                    HermesToolResult::err("workflow_manage", format!("Workflow '{id}' not found"))
                }
                Err(e) => HermesToolResult::err("workflow_manage", e.to_string()),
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
            let dry_run = args.get("dry_run").and_then(Value::as_bool).unwrap_or(false);
            let inputs = args.get("inputs").cloned().unwrap_or(Value::Null);
            let tz = svc
                .get_workflow(id)
                .ok()
                .flatten()
                .and_then(|r| schedule_timezone(r.schedule.as_ref()).map(ToString::to_string));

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
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(20)
                .clamp(1, 100);
            match svc.list_runs(id_opt, limit) {
                Ok(runs) => {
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

/// Intercepts `cronjob_manage` calls that create or target zero-token script/browser/workflow jobs
/// and routes them DIRECTLY into `FabushiWorkflowService` across Desktop, Server, and standalone modes.
///
/// Returns `Some(result)` when handled by `FabushiWorkflowService`, or `None` to fall through to
/// legacy `ai_prompt` cron handling.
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
            let is_workflow_create = matches!(
                mode.as_deref(),
                Some("zero_token_script" | "zero_token_workflow" | "script" | "browser_script" | "workflow")
            ) || args.get("inline_script").is_some_and(|v| !v.is_null())
                || args
                    .get("script_program")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty())
                || args.get("workflow_json").is_some_and(|v| !v.is_null())
                || args.get("browser_app").is_some_and(|v| !v.is_null())
                || args.get("browser_steps").is_some_and(|v| !v.is_null());
            if !is_workflow_create {
                return None;
            }
            let mut forwarded = args.clone();
            if let Some(obj) = forwarded.as_object_mut() {
                obj.insert("action".to_string(), json!("create"));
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
        .map(|rec| workflow_record_to_json(svc, rec))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hermes::context::{PromptBuildInput, PromptBuilder, VolatileRuntimeContext};
    use crate::hermes::security::{RiskAssessment, evaluate_command_risk_detailed};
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
