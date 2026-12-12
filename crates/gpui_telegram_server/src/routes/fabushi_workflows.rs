//! Canonical `/api/v1/fabushi/workflows*` and `/api/v1/fabushi/schedules/preview` HTTP routes
//! backed exclusively by `fabushi_harness::FabushiWorkflowService` (single source of truth).
//!
//! Also provides shared payload-parsing, authorization, and DTO-formatting helpers reused by
//! `routes/hermes.rs` (`/api/v1/fabushi/cron*`) and `db/agentic_store.rs` (`cron_op`).

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Json, Response},
};
use base64::Engine as _;
use bot_browser::script_app::{AutomationScriptApp, ScriptStep};
use chrono::Utc;
use fabushi_harness::apps::{
    PackageWorkflowPluginOptions, package_workflow_record_as_plugin_with_options,
};
use fabushi_harness::{
    ComputerParameter, ComputerScriptApp, ComputerStep, CreateWorkflowInput,
    DistillAutomationRequest, DistillSegment, DurableWorkflow, ExecutionSurface,
    FABUSHI_INTERNAL_RUNTIME, FabushiWorkflowService, FlowNodeKind, MisfirePolicy,
    QuickBrowserWorkflowRequest, QuickComputerWorkflowRequest, QuickScriptWorkflowRequest,
    ResumeDecision, ScheduleSpec, SchedulerError, SelfHealPolicy, UpdateWorkflowInput,
    WorkflowEngineError, WorkflowExecutionMode, WorkflowRecord, WorkflowRunOptions,
    WorkflowRunReport, WorkflowRunState, WorkflowRunStatus, WorkflowServiceError,
    distill_computer_steps_to_app, distill_zero_token_workflow, format_schedule_timestamp,
    summarize_workflow_report,
};
use gpui_telegram_core::types::{ChatId, UserId};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::routes::hermes::{
    caller_is_admin, caller_owns_bot_or_admin, is_bot_member_of_chat, is_official_bot,
    parse_bot_id_str_u64,
};
use crate::routes::{check_active_membership, err_resp, err_resp_with_hint, parse_json_object};
use crate::server::{AppState, AuthBearer};

#[derive(Debug, Default, Deserialize)]
pub struct WorkflowListQuery {
    pub bot_id: Option<String>,
    pub enabled_only: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
pub struct WorkflowRunsQuery {
    pub limit: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
pub struct WorkflowPackageQuery {
    pub format: Option<String>,
}

fn parse_delay_secs_value(v: &Value) -> Result<ScheduleSpec, String> {
    let secs = v
        .as_i64()
        .ok_or_else(|| "`delay_secs` must be a positive integer".to_string())?;
    if secs <= 0 {
        return Err("`delay_secs` must be > 0".to_string());
    }
    Ok(ScheduleSpec::after_secs(secs as u64))
}

pub(crate) fn parse_schedule_from_value(payload: &Value) -> Result<Option<ScheduleSpec>, String> {
    let tz = payload
        .get("timezone")
        .or_else(|| payload.get("tz"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    if let Some(sched) = payload.get("schedule") {
        if sched.is_null() {
            return Ok(None);
        }
        if let Some(expr) = sched.as_str() {
            let trimmed = expr.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            return Ok(Some(ScheduleSpec::Cron {
                expression: trimmed.to_string(),
                timezone: tz,
            }));
        }
        if sched.is_object() {
            if sched.get("kind").is_some() {
                let parsed: ScheduleSpec = serde_json::from_value(sched.clone())
                    .map_err(|e| format!("Invalid `schedule` object: {e}"))?;
                return Ok(Some(parsed));
            }
            if let Some(delay_v) = sched.get("delay_secs").filter(|v| !v.is_null()) {
                return Ok(Some(parse_delay_secs_value(delay_v)?));
            }
            if let Some(run_at_ms) = sched.get("run_at_ms").and_then(Value::as_i64) {
                return Ok(Some(ScheduleSpec::OnceAt { run_at_ms }));
            }
            if let Some(expr) = sched
                .get("expression")
                .or_else(|| sched.get("cron"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let nested_tz = sched
                    .get("timezone")
                    .or_else(|| sched.get("tz"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .or(tz);
                return Ok(Some(ScheduleSpec::Cron {
                    expression: expr.to_string(),
                    timezone: nested_tz,
                }));
            }
            return Err(
                "Invalid `schedule` object: expected `kind` (`cron`|`interval`|`once_at`), `expression`, `delay_secs`, or `run_at_ms`"
                    .to_string(),
            );
        }
        return Err("`schedule` must be a cron string, schedule object, or null".to_string());
    }

    if let Some(expr) = payload
        .get("schedule_cron")
        .or_else(|| payload.get("cron"))
        .or_else(|| payload.get("expression"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(Some(ScheduleSpec::Cron {
            expression: expr.to_string(),
            timezone: tz,
        }));
    }

    if let Some(ms) = payload.get("interval_ms").and_then(Value::as_i64) {
        if ms < 10 {
            return Err("`interval_ms` must be >= 10".to_string());
        }
        let now_ms = Utc::now().timestamp_millis();
        return Ok(Some(ScheduleSpec::Interval {
            every_ms: ms,
            first_run_at_ms: now_ms.saturating_add(ms),
        }));
    }

    if let Some(secs) = payload.get("interval_secs").and_then(Value::as_i64) {
        if secs <= 0 {
            return Err("`interval_secs` must be > 0".to_string());
        }
        let every_ms = secs.saturating_mul(1_000);
        let now_ms = Utc::now().timestamp_millis();
        return Ok(Some(ScheduleSpec::Interval {
            every_ms,
            first_run_at_ms: now_ms.saturating_add(every_ms),
        }));
    }

    if let Some(delay_v) = payload.get("delay_secs").filter(|v| !v.is_null()) {
        return Ok(Some(parse_delay_secs_value(delay_v)?));
    }

    if let Some(run_at_v) = payload.get("run_at_ms").filter(|v| !v.is_null()) {
        let run_at_ms = run_at_v
            .as_i64()
            .ok_or_else(|| "`run_at_ms` must be an integer Unix timestamp in ms".to_string())?;
        return Ok(Some(ScheduleSpec::OnceAt { run_at_ms }));
    }

    Ok(None)
}

pub(crate) fn parse_target_chat_id_patch(payload: &Value) -> Result<Option<Option<i64>>, String> {
    let raw = payload
        .get("target_chat_id")
        .or_else(|| payload.get("chat_id"));
    match raw {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(v) => v
            .as_i64()
            .map(|cid| Ok(Some(Some(cid))))
            .unwrap_or_else(|| Err("`target_chat_id` must be an integer or null".to_string())),
    }
}

pub(crate) fn parse_deliver_to_chat_opt(payload: &Value) -> Result<Option<bool>, String> {
    match payload.get("deliver_to_chat") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_bool()
            .map(|b| Ok(Some(b)))
            .unwrap_or_else(|| Err("`deliver_to_chat` must be a boolean".to_string())),
    }
}

pub(crate) fn parse_misfire_from_value(payload: &Value) -> Result<MisfirePolicy, String> {
    let Some(raw) = payload.get("misfire_policy") else {
        return Ok(MisfirePolicy::default());
    };
    if raw.is_null() {
        return Ok(MisfirePolicy::default());
    }
    if let Some(s) = raw.as_str() {
        return match s.trim().to_ascii_lowercase().as_str() {
            "skip" => Ok(MisfirePolicy::Skip),
            "run_once_on_wake" | "run_once" | "catch_up" | "" => {
                Ok(MisfirePolicy::RunOnceOnWake {
                    misfire_grace_secs: payload.get("misfire_grace_secs").and_then(Value::as_u64),
                })
            }
            other => Err(format!(
                "Invalid `misfire_policy` '{other}' (expected 'run_once_on_wake' or 'skip')"
            )),
        };
    }
    serde_json::from_value(raw.clone()).map_err(|e| format!("Invalid `misfire_policy`: {e}"))
}

fn slugify_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut prev_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "workflow-browser-app".to_string()
    } else {
        trimmed
    }
}

fn parse_string_vec(val: Option<&Value>) -> Result<Vec<String>, String> {
    let Some(v) = val else {
        return Ok(Vec::new());
    };
    if v.is_null() {
        return Ok(Vec::new());
    }
    if let Some(arr) = v.as_array() {
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let s = item
                .as_str()
                .ok_or_else(|| "Script arguments must be strings".to_string())?;
            out.push(s.to_string());
        }
        return Ok(out);
    }
    if let Some(raw) = v.as_str() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        return serde_json::from_str::<Vec<String>>(trimmed)
            .map_err(|e| format!("Invalid `script_args` JSON array: {e}"));
    }
    Err("Script arguments must be an array of strings".to_string())
}

fn parse_string_map(val: Option<&Value>) -> Result<BTreeMap<String, String>, String> {
    let Some(v) = val else {
        return Ok(BTreeMap::new());
    };
    if v.is_null() {
        return Ok(BTreeMap::new());
    }
    let obj = v
        .as_object()
        .ok_or_else(|| "Expected JSON object of string key/value pairs".to_string())?;
    let mut out = BTreeMap::new();
    for (k, val) in obj {
        let s = val
            .as_str()
            .map(ToString::to_string)
            .unwrap_or_else(|| val.to_string());
        out.insert(k.clone(), s);
    }
    Ok(out)
}

fn parse_computer_app_from_value(
    payload: &Value,
    default_name: &str,
    default_desc: &str,
) -> Result<Option<ComputerScriptApp>, String> {
    if let Some(raw_app) = payload.get("computer_app") {
        if !raw_app.is_null() {
            let app: ComputerScriptApp = if let Some(s) = raw_app.as_str() {
                serde_json::from_str(s)
                    .map_err(|e| format!("Invalid `computer_app` JSON string: {e}"))?
            } else {
                serde_json::from_value(raw_app.clone())
                    .map_err(|e| format!("Invalid `computer_app` object: {e}"))?
            };
            return Ok(Some(app));
        }
    }

    if let Some(raw_steps) = payload.get("computer_steps") {
        if !raw_steps.is_null() {
            let steps: Vec<ComputerStep> = if let Some(s) = raw_steps.as_str() {
                serde_json::from_str(s)
                    .map_err(|e| format!("Invalid `computer_steps` JSON string: {e}"))?
            } else {
                serde_json::from_value(raw_steps.clone())
                    .map_err(|e| format!("Invalid `computer_steps` array: {e}"))?
            };
            let name = if default_name.trim().is_empty() {
                "Computer Workflow".to_string()
            } else {
                default_name.trim().to_string()
            };
            let target_app = payload
                .get("target_app")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let computer_node_id = payload
                .get("computer_node_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let parameters: Vec<ComputerParameter> = payload
                .get("computer_parameters")
                .or_else(|| payload.get("app_parameters"))
                .filter(|v| !v.is_null())
                .map(|v| {
                    serde_json::from_value(v.clone())
                        .map_err(|e| format!("Invalid `computer_parameters`: {e}"))
                })
                .transpose()?
                .unwrap_or_default();
            let mut app = distill_computer_steps_to_app(
                None,
                name,
                default_desc,
                target_app,
                computer_node_id,
                steps,
                parameters,
            )?;
            if let Some(bundle_id) = payload
                .get("target_bundle_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                app.target_bundle_id = Some(bundle_id.to_string());
            }
            if let Some(bg) = payload.get("background_preferred").and_then(Value::as_bool) {
                app.background_preferred = bg;
            }
            return Ok(Some(app));
        }
    }

    Ok(None)
}

fn parse_browser_app_from_value(
    payload: &Value,
    default_name: &str,
    default_desc: &str,
) -> Result<Option<AutomationScriptApp>, String> {
    if let Some(raw_app) = payload.get("browser_app").or_else(|| payload.get("app")) {
        if !raw_app.is_null() {
            let app: AutomationScriptApp = if let Some(s) = raw_app.as_str() {
                serde_json::from_str(s)
                    .map_err(|e| format!("Invalid `browser_app` JSON string: {e}"))?
            } else {
                serde_json::from_value(raw_app.clone())
                    .map_err(|e| format!("Invalid `browser_app` object: {e}"))?
            };
            return Ok(Some(app));
        }
    }

    if let Some(raw_steps) = payload.get("browser_steps") {
        if !raw_steps.is_null() {
            let steps: Vec<ScriptStep> = if let Some(s) = raw_steps.as_str() {
                serde_json::from_str(s)
                    .map_err(|e| format!("Invalid `browser_steps` JSON string: {e}"))?
            } else {
                serde_json::from_value(raw_steps.clone())
                    .map_err(|e| format!("Invalid `browser_steps` array: {e}"))?
            };
            let name = if default_name.trim().is_empty() {
                "Browser Workflow".to_string()
            } else {
                default_name.trim().to_string()
            };
            return Ok(Some(AutomationScriptApp {
                schema_version: 1,
                app_id: format!("app_{}", Uuid::new_v4().simple()),
                slug: slugify_name(&name),
                name,
                version: "1.0.0".to_string(),
                description: default_desc.to_string(),
                category: "workflow".to_string(),
                target_domains: Vec::new(),
                parameters: Vec::new(),
                steps,
                required_capabilities: vec!["browser".to_string()],
                author_id: None,
                source_trace_summary: None,
            }));
        }
    }

    Ok(None)
}

fn parse_durable_workflow_from_value(payload: &Value) -> Result<Option<DurableWorkflow>, String> {
    if let Some(raw) = payload
        .get("workflow")
        .or_else(|| payload.get("workflow_json"))
    {
        if !raw.is_null() {
            let wf: DurableWorkflow = if let Some(s) = raw.as_str() {
                serde_json::from_str(s)
                    .map_err(|e| format!("Invalid `workflow_json` string: {e}"))?
            } else {
                serde_json::from_value(raw.clone())
                    .map_err(|e| format!("Invalid `workflow` object: {e}"))?
            };
            return Ok(Some(wf));
        }
    }

    if payload.get("nodes").is_some() {
        let wf: DurableWorkflow = serde_json::from_value(payload.clone())
            .map_err(|e| format!("Invalid top-level DurableWorkflow JSON: {e}"))?;
        return Ok(Some(wf));
    }

    Ok(None)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModeFlavor {
    Generic,
    Browser,
    Computer,
}

fn parse_mode_str(raw: &str) -> Option<(WorkflowExecutionMode, ModeFlavor)> {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "browser_script" | "browser" | "zero_token_browser" => Some((
            WorkflowExecutionMode::ZeroTokenWorkflow,
            ModeFlavor::Browser,
        )),
        "computer_script" | "desktop_script" | "zero_token_computer" | "computer" => Some((
            WorkflowExecutionMode::ZeroTokenWorkflow,
            ModeFlavor::Computer,
        )),
        _ => WorkflowExecutionMode::parse(&lower).map(|m| (m, ModeFlavor::Generic)),
    }
}

/// Returns `true` when an incoming `/cron` or `cron_op` payload specifies a workflow-backed
/// execution mode (script, browser_script, computer_script, durable workflow, segments) or
/// Layer-1 one-shot/interval schedule (`delay_secs`, `run_at_ms`, `interval_secs`, `interval_ms`).
pub(crate) fn payload_is_workflow_backed(payload: &Value) -> bool {
    if let Some(raw_mode) = payload
        .get("execution_mode")
        .or_else(|| payload.get("mode"))
        .and_then(Value::as_str)
    {
        if let Some((mode, flavor)) = parse_mode_str(raw_mode) {
            if flavor != ModeFlavor::Generic || mode != WorkflowExecutionMode::AiPrompt {
                return true;
            }
        }
    }
    for key in [
        "inline_script",
        "script_program",
        "program",
        "workflow_json",
        "workflow",
        "computer_app",
        "computer_steps",
        "browser_app",
        "browser_steps",
        "segments",
        "app",
        "nodes",
        "delay_secs",
        "run_at_ms",
        "interval_secs",
        "interval_ms",
    ] {
        if let Some(v) = payload.get(key) {
            match v {
                Value::Null => {}
                Value::String(s) if s.trim().is_empty() => {}
                _ => return true,
            }
        }
    }
    false
}

/// Builds a `(DurableWorkflow, WorkflowExecutionMode, Option<ScheduleSpec>)` tuple from any
/// supported API payload (full `DurableWorkflow`, `computer_script`, `browser_script`, `script`,
/// or `ai_prompt`).
pub(crate) fn build_validation_target_from_json(
    payload: &Value,
) -> Result<(DurableWorkflow, WorkflowExecutionMode, Option<ScheduleSpec>), String> {
    let schedule = parse_schedule_from_value(payload)?;
    let requested_id = payload
        .get("workflow_id")
        .or_else(|| payload.get("job_id"))
        .or_else(|| payload.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let requested_name = payload
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let description = payload
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mode_hint = payload
        .get("mode")
        .or_else(|| payload.get("execution_mode"))
        .and_then(Value::as_str)
        .map(|s| {
            parse_mode_str(s).ok_or_else(|| {
                format!(
                    "Invalid workflow mode '{s}' (expected script|zero_token_script|browser_script|computer_script|workflow|zero_token_workflow|hybrid_workflow|ai_prompt)"
                )
            })
        })
        .transpose()?;

    if let Some(mut wf) = parse_durable_workflow_from_value(payload)? {
        if let Some(id) = requested_id {
            wf.workflow_id = id;
        }
        if wf.workflow_id.trim().is_empty() {
            wf.workflow_id = format!("wf_{}", Uuid::new_v4().simple());
        }
        if let Some(name) = requested_name {
            wf.name = name;
        }
        if !description.trim().is_empty() && wf.description.trim().is_empty() {
            wf.description = description;
        }
        let mode = mode_hint
            .map(|(m, _)| m)
            .unwrap_or(WorkflowExecutionMode::ZeroTokenWorkflow);
        return Ok((wf, mode, schedule));
    }

    let trigger_src = if schedule.is_some() {
        "schedule"
    } else {
        "manual"
    };
    let workflow_id = requested_id.unwrap_or_else(|| format!("wf_{}", Uuid::new_v4().simple()));
    let name = requested_name.unwrap_or_else(|| "Fabushi Workflow".to_string());

    if let Some(app) = parse_computer_app_from_value(payload, &name, &description)? {
        let params = parse_string_map(payload.get("params"))?;
        let auto_checkpoint = payload
            .get("auto_checkpoint_on_blocked")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let mut wf = DurableWorkflow::computer_script(workflow_id, name, trigger_src, app, params);
        if let Some(node) = wf.nodes.get_mut(1) {
            if let FlowNodeKind::Run { ops, .. } = &mut node.kind {
                if let Some(fabushi_harness::RunOp::ComputerScript {
                    auto_checkpoint_on_blocked,
                    ..
                }) = ops.first_mut()
                {
                    *auto_checkpoint_on_blocked = auto_checkpoint;
                }
            }
        }
        if !description.trim().is_empty() {
            wf.description = description;
        }
        let mode = mode_hint
            .map(|(m, _)| m)
            .unwrap_or(WorkflowExecutionMode::ZeroTokenWorkflow);
        return Ok((wf, mode, schedule));
    }

    if let Some(app) = parse_browser_app_from_value(payload, &name, &description)? {
        let params = parse_string_map(payload.get("params"))?;
        let session_namespace = payload
            .get("session_namespace")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let mut wf = DurableWorkflow::browser_script(
            workflow_id,
            name,
            trigger_src,
            app,
            params,
            session_namespace,
        );
        if !description.trim().is_empty() {
            wf.description = description;
        }
        let mode = mode_hint
            .map(|(m, _)| m)
            .unwrap_or(WorkflowExecutionMode::ZeroTokenWorkflow);
        return Ok((wf, mode, schedule));
    }

    let inline_script = payload
        .get("inline_script")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let program = payload
        .get("script_program")
        .or_else(|| payload.get("program"))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let interpreter = payload
        .get("interpreter")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let args = parse_string_vec(
        payload
            .get("script_args")
            .or_else(|| payload.get("args")),
    )?;
    let cwd = payload
        .get("script_cwd")
        .or_else(|| payload.get("cwd"))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let env = parse_string_map(payload.get("env"))?;
    let timeout_secs = payload.get("timeout_secs").and_then(Value::as_u64);

    if inline_script.is_some()
        || program.as_deref().is_some_and(|s| !s.trim().is_empty())
        || matches!(mode_hint, Some((WorkflowExecutionMode::ZeroTokenScript, _)))
    {
        let mut wf = if let Some(code) = inline_script {
            let interp = interpreter
                .or(program)
                .unwrap_or_else(|| "sh".to_string());
            DurableWorkflow::inline_script(
                workflow_id,
                name,
                trigger_src,
                interp,
                code,
                args,
                env,
                timeout_secs,
            )
        } else {
            let prog = program.or(interpreter).unwrap_or_default();
            DurableWorkflow::single_script(
                workflow_id,
                name,
                trigger_src,
                prog,
                args,
                cwd,
                env,
                timeout_secs,
            )
        };
        if !description.trim().is_empty() {
            wf.description = description;
        }
        let mode = mode_hint
            .map(|(m, _)| m)
            .unwrap_or(WorkflowExecutionMode::ZeroTokenScript);
        return Ok((wf, mode, schedule));
    }

    let prompt = payload
        .get("prompt")
        .or_else(|| payload.get("prompt_template"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if prompt.is_some() || matches!(mode_hint, Some((WorkflowExecutionMode::AiPrompt, _))) {
        let prompt_str = prompt.ok_or_else(|| {
            "Missing required non-empty `prompt` for `ai_prompt` workflow".to_string()
        })?;
        let model = payload
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let max_tokens = payload
            .get("max_tokens")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok());
        let mut wf =
            DurableWorkflow::ai_prompt(workflow_id, name, trigger_src, prompt_str, model, max_tokens);
        if !description.trim().is_empty() {
            wf.description = description;
        }
        let mode = mode_hint
            .map(|(m, _)| m)
            .unwrap_or(WorkflowExecutionMode::AiPrompt);
        return Ok((wf, mode, schedule));
    }

    Err("Missing workflow definition: provide `workflow`/`workflow_json`, `computer_app`/`computer_steps`, `browser_app`/`browser_steps`, `inline_script`/`script_program`, or `prompt`".to_string())
}

/// Creates a persisted workflow via [`FabushiWorkflowService`] from any supported API payload.
pub(crate) fn create_workflow_from_json(
    svc: &FabushiWorkflowService,
    payload: &Value,
    owner_bot_id: Option<String>,
    owner_user_id: Option<String>,
) -> Result<WorkflowRecord, WorkflowServiceError> {
    let schedule = parse_schedule_from_value(payload).map_err(WorkflowServiceError::Validation)?;
    let misfire_policy =
        parse_misfire_from_value(payload).map_err(WorkflowServiceError::Validation)?;
    let target_chat_id = parse_target_chat_id_patch(payload)
        .map_err(WorkflowServiceError::Validation)?
        .flatten();
    let deliver_to_chat = parse_deliver_to_chat_opt(payload)
        .map_err(WorkflowServiceError::Validation)?
        .unwrap_or(target_chat_id.is_some());
    let enabled = payload
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let requested_id = payload
        .get("workflow_id")
        .or_else(|| payload.get("job_id"))
        .or_else(|| payload.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let requested_name = payload
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let description = payload
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mode_hint = payload
        .get("mode")
        .or_else(|| payload.get("execution_mode"))
        .and_then(Value::as_str)
        .map(|s| {
            parse_mode_str(s).ok_or_else(|| {
                WorkflowServiceError::Validation(format!(
                    "Invalid workflow mode '{s}' (expected script|zero_token_script|browser_script|computer_script|workflow|zero_token_workflow|hybrid_workflow|ai_prompt)"
                ))
            })
        })
        .transpose()?;

    if let Some(mut wf) =
        parse_durable_workflow_from_value(payload).map_err(WorkflowServiceError::Validation)?
    {
        if let Some(id) = requested_id {
            wf.workflow_id = id;
        }
        if wf.workflow_id.trim().is_empty() {
            wf.workflow_id = format!("wf_{}", Uuid::new_v4().simple());
        }
        if let Some(name) = requested_name {
            wf.name = name;
        }
        if !description.trim().is_empty() && wf.description.trim().is_empty() {
            wf.description = description;
        }
        let mode = mode_hint
            .map(|(m, _)| m)
            .unwrap_or(WorkflowExecutionMode::ZeroTokenWorkflow);
        return svc.create_workflow(CreateWorkflowInput {
            owner_bot_id,
            owner_user_id,
            target_chat_id,
            deliver_to_chat,
            mode,
            workflow: wf,
            schedule,
            misfire_policy,
            enabled,
            source_plugin_app_id: None,
            source_plugin_automation_id: None,
            has_plugin_ui: false,
        });
    }

    let name = requested_name.ok_or_else(|| {
        WorkflowServiceError::Validation("Missing required `name` for workflow".to_string())
    })?;

    if let Some(app) = parse_computer_app_from_value(payload, &name, &description)
        .map_err(WorkflowServiceError::Validation)?
    {
        let params =
            parse_string_map(payload.get("params")).map_err(WorkflowServiceError::Validation)?;
        let auto_checkpoint_on_blocked = payload
            .get("auto_checkpoint_on_blocked")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        return svc.create_computer_script_workflow(QuickComputerWorkflowRequest {
            workflow_id: requested_id,
            name,
            description,
            owner_bot_id,
            owner_user_id,
            target_chat_id,
            deliver_to_chat,
            app,
            params,
            auto_checkpoint_on_blocked,
            schedule,
            misfire_policy,
            enabled,
        });
    }

    if let Some(app) = parse_browser_app_from_value(payload, &name, &description)
        .map_err(WorkflowServiceError::Validation)?
    {
        let params =
            parse_string_map(payload.get("params")).map_err(WorkflowServiceError::Validation)?;
        let session_namespace = payload
            .get("session_namespace")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        return svc.create_browser_script_workflow(QuickBrowserWorkflowRequest {
            workflow_id: requested_id,
            name,
            description,
            owner_bot_id,
            owner_user_id,
            target_chat_id,
            deliver_to_chat,
            app,
            params,
            session_namespace,
            schedule,
            misfire_policy,
            enabled,
        });
    }

    let inline_script = payload
        .get("inline_script")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let program = payload
        .get("script_program")
        .or_else(|| payload.get("program"))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let interpreter = payload
        .get("interpreter")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let args = parse_string_vec(
        payload
            .get("script_args")
            .or_else(|| payload.get("args")),
    )
    .map_err(WorkflowServiceError::Validation)?;
    let cwd = payload
        .get("script_cwd")
        .or_else(|| payload.get("cwd"))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let env = parse_string_map(payload.get("env")).map_err(WorkflowServiceError::Validation)?;
    let timeout_secs = payload.get("timeout_secs").and_then(Value::as_u64);

    if inline_script.is_some()
        || program.as_deref().is_some_and(|s| !s.trim().is_empty())
        || matches!(mode_hint, Some((WorkflowExecutionMode::ZeroTokenScript, _)))
    {
        return svc.create_quick_script_workflow(QuickScriptWorkflowRequest {
            workflow_id: requested_id,
            name,
            description,
            owner_bot_id,
            owner_user_id,
            target_chat_id,
            deliver_to_chat,
            interpreter,
            inline_script,
            program,
            args,
            cwd,
            env,
            timeout_secs,
            schedule,
            misfire_policy,
            enabled,
        });
    }

    let prompt = payload
        .get("prompt")
        .or_else(|| payload.get("prompt_template"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if prompt.is_some() || matches!(mode_hint, Some((WorkflowExecutionMode::AiPrompt, _))) {
        let prompt_str = prompt.ok_or_else(|| {
            WorkflowServiceError::Validation(
                "Missing required non-empty `prompt` for `ai_prompt` workflow".to_string(),
            )
        })?;
        let workflow_id =
            requested_id.unwrap_or_else(|| format!("wf_{}", Uuid::new_v4().simple()));
        let trigger_src = if schedule.is_some() {
            "schedule"
        } else {
            "manual"
        };
        let model = payload
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let max_tokens = payload
            .get("max_tokens")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok());
        let mut wf =
            DurableWorkflow::ai_prompt(workflow_id, name, trigger_src, prompt_str, model, max_tokens);
        if !description.trim().is_empty() {
            wf.description = description;
        }
        let mode = mode_hint
            .map(|(m, _)| m)
            .unwrap_or(WorkflowExecutionMode::AiPrompt);
        return svc.create_workflow(CreateWorkflowInput {
            owner_bot_id,
            owner_user_id,
            target_chat_id,
            deliver_to_chat,
            mode,
            workflow: wf,
            schedule,
            misfire_policy,
            enabled,
            source_plugin_app_id: None,
            source_plugin_automation_id: None,
            has_plugin_ui: false,
        });
    }

    Err(WorkflowServiceError::Validation(
        "Missing workflow definition: provide `workflow`/`workflow_json`, `computer_app`/`computer_steps`, `browser_app`/`browser_steps`, `inline_script`/`script_program`, or `prompt`"
            .to_string(),
    ))
}

pub(crate) fn parse_owner_bot_id_patch(payload: &Value) -> Result<Option<Option<String>>, String> {
    if payload
        .get("clear_owner_bot")
        .and_then(Value::as_bool)
        == Some(true)
    {
        return Ok(Some(None));
    }
    let raw = payload
        .get("owner_bot_id")
        .or_else(|| payload.get("bot_id"));
    match raw {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(Some(None))
            } else {
                Ok(Some(Some(trimmed.to_string())))
            }
        }
        Some(v) => v
            .as_u64()
            .filter(|n| *n > 0)
            .map(|n| Ok(Some(Some(n.to_string()))))
            .unwrap_or_else(|| {
                Err("`owner_bot_id` must be a string, positive integer, or null".to_string())
            }),
    }
}

pub(crate) fn build_update_input_from_json(
    payload: &Value,
) -> Result<UpdateWorkflowInput, WorkflowServiceError> {
    let mut patch = UpdateWorkflowInput::default();
    if let Some(name) = payload
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        patch.name = Some(name.to_string());
    }
    if let Some(desc) = payload.get("description").and_then(Value::as_str) {
        patch.description = Some(desc.to_string());
    }
    if let Some(raw_mode) = payload
        .get("mode")
        .or_else(|| payload.get("execution_mode"))
        .and_then(Value::as_str)
    {
        let (mode, _) = parse_mode_str(raw_mode).ok_or_else(|| {
            WorkflowServiceError::Validation(format!("Invalid workflow mode '{raw_mode}'"))
        })?;
        patch.mode = Some(mode);
    }
    if let Some(wf) =
        parse_durable_workflow_from_value(payload).map_err(WorkflowServiceError::Validation)?
    {
        patch.workflow = Some(wf);
    }
    let has_schedule_key = payload.get("schedule").is_some()
        || payload.get("schedule_cron").is_some()
        || payload.get("cron").is_some()
        || payload.get("interval_ms").is_some()
        || payload.get("interval_secs").is_some()
        || payload.get("delay_secs").is_some()
        || payload.get("run_at_ms").is_some();
    if has_schedule_key {
        let parsed =
            parse_schedule_from_value(payload).map_err(WorkflowServiceError::Validation)?;
        patch.schedule = Some(parsed);
    }
    if payload.get("misfire_policy").is_some() {
        patch.misfire_policy =
            Some(parse_misfire_from_value(payload).map_err(WorkflowServiceError::Validation)?);
    }
    if let Some(enabled) = payload.get("enabled").and_then(Value::as_bool) {
        patch.enabled = Some(enabled);
    }
    if let Some(chat_patch) =
        parse_target_chat_id_patch(payload).map_err(WorkflowServiceError::Validation)?
    {
        patch.target_chat_id = Some(chat_patch);
    }
    if let Some(deliver) =
        parse_deliver_to_chat_opt(payload).map_err(WorkflowServiceError::Validation)?
    {
        patch.deliver_to_chat = Some(deliver);
    }
    if let Some(bot_patch) =
        parse_owner_bot_id_patch(payload).map_err(WorkflowServiceError::Validation)?
    {
        patch.owner_bot_id = Some(bot_patch);
    }
    Ok(patch)
}

pub(crate) fn parse_resume_decision(payload: &Value) -> Result<ResumeDecision, String> {
    if payload.get("action").is_some() {
        return serde_json::from_value(payload.clone())
            .map_err(|e| format!("Invalid resume decision payload: {e}"));
    }
    let kind = payload
        .get("decision")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_ascii_lowercase();
    let extra_payload = payload.get("payload").cloned().unwrap_or(Value::Null);
    match kind.as_str() {
        "approve" | "approved" => Ok(ResumeDecision::Approve {
            payload: extra_payload,
        }),
        "reject" | "rejected" | "deny" | "denied" => Ok(ResumeDecision::Reject {
            reason: payload
                .get("reason")
                .and_then(Value::as_str)
                .map(ToString::to_string),
        }),
        "takeover_completed" | "takeover" | "resume" | "continue" => {
            Ok(ResumeDecision::TakeoverCompleted {
                payload: extra_payload,
                resume_step_index: payload
                    .get("resume_step_index")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize),
            })
        }
        "event_received" | "event" => Ok(ResumeDecision::EventReceived {
            payload: extra_payload,
        }),
        "sleep_elapsed" | "sleep" => Ok(ResumeDecision::SleepElapsed),
        other => Err(format!(
            "Unsupported resume decision '{other}' (expected action/decision: approve|reject|takeover_completed|event_received|sleep_elapsed)"
        )),
    }
}

pub(crate) fn schedule_expression_and_tz(spec: Option<&ScheduleSpec>) -> (String, Option<String>) {
    match spec {
        Some(ScheduleSpec::Cron {
            expression,
            timezone,
        }) => (expression.clone(), timezone.clone()),
        Some(ScheduleSpec::Interval { every_ms, .. }) => {
            if *every_ms % 1_000 == 0 {
                (format!("@every {}s", every_ms / 1_000), None)
            } else {
                (format!("@every {every_ms}ms"), None)
            }
        }
        Some(ScheduleSpec::OnceAt { run_at_ms }) => (format!("once:{run_at_ms}"), None),
        None => (String::new(), None),
    }
}

pub(crate) fn compute_next_run_info(
    svc: &FabushiWorkflowService,
    rec: &WorkflowRecord,
) -> (Option<i64>, Option<String>) {
    if !rec.enabled {
        return (None, None);
    }
    let job_id = format!("wfjob_{}", rec.workflow_id);
    let next_ms = svc
        .scheduler()
        .get_job(&job_id)
        .ok()
        .flatten()
        .and_then(|j| j.next_run_at_ms)
        .or_else(|| {
            rec.schedule
                .as_ref()
                .and_then(|spec| svc.preview_schedule(spec, 1).ok())
                .and_then(|mut v| v.pop().map(|p| p.timestamp_ms))
        });
    let (_, tz) = schedule_expression_and_tz(rec.schedule.as_ref());
    let formatted = next_ms.and_then(|ms| format_schedule_timestamp(ms, tz.as_deref()).ok());
    (next_ms, formatted)
}

fn extract_ai_prompt_from_workflow(wf: &DurableWorkflow) -> Option<String> {
    wf.nodes.iter().find_map(|n| match &n.kind {
        FlowNodeKind::AiStep {
            prompt_template, ..
        } if !prompt_template.trim().is_empty() => Some(prompt_template.clone()),
        _ => None,
    })
}

pub(crate) fn workflow_record_to_dto(
    svc: &FabushiWorkflowService,
    rec: &WorkflowRecord,
) -> Value {
    let (next_run_at_ms, next_run_formatted) = compute_next_run_info(svc, rec);
    let mut obj = match serde_json::to_value(rec) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    };
    obj.insert("id".to_string(), Value::String(rec.workflow_id.clone()));
    obj.insert(
        "runtime".to_string(),
        Value::String(FABUSHI_INTERNAL_RUNTIME.to_string()),
    );
    obj.insert(
        "execution_mode".to_string(),
        Value::String(rec.mode.as_str().to_string()),
    );
    obj.insert(
        "zero_token".to_string(),
        Value::Bool(rec.mode.is_strictly_zero_token()),
    );
    obj.insert(
        "has_computer_script".to_string(),
        Value::Bool(rec.workflow.has_computer_script()),
    );
    obj.insert(
        "has_browser_script".to_string(),
        Value::Bool(rec.workflow.has_browser_script()),
    );
    obj.insert(
        "has_shell_script".to_string(),
        Value::Bool(rec.workflow.has_shell_script()),
    );
    obj.insert(
        "has_wasm_automation".to_string(),
        Value::Bool(rec.workflow.has_wasm_automation()),
    );
    obj.insert(
        "has_ai_step".to_string(),
        Value::Bool(rec.workflow.has_ai_step()),
    );
    obj.insert(
        "source_plugin_app_id".to_string(),
        rec.source_plugin_app_id
            .clone()
            .map_or(Value::Null, Value::String),
    );
    obj.insert(
        "source_plugin_automation_id".to_string(),
        rec.source_plugin_automation_id
            .clone()
            .map_or(Value::Null, Value::String),
    );
    obj.insert("has_plugin_ui".to_string(), Value::Bool(rec.has_plugin_ui));
    obj.insert(
        "next_run_at_ms".to_string(),
        next_run_at_ms.map_or(Value::Null, |ms| json!(ms)),
    );
    obj.insert(
        "next_run_formatted".to_string(),
        next_run_formatted.map_or(Value::Null, Value::String),
    );
    Value::Object(obj)
}

pub(crate) fn workflow_record_to_cron_dto(
    svc: &FabushiWorkflowService,
    rec: &WorkflowRecord,
) -> Value {
    let (schedule_str, timezone) = schedule_expression_and_tz(rec.schedule.as_ref());
    let (next_run_ms, next_run_formatted) = compute_next_run_info(svc, rec);
    let bot_id = rec.owner_bot_id.as_deref().and_then(parse_bot_id_str_u64);
    let prompt = extract_ai_prompt_from_workflow(&rec.workflow)
        .unwrap_or_else(|| rec.description.clone());
    json!({
        "job_id": rec.workflow_id,
        "id": rec.workflow_id,
        "workflow_id": rec.workflow_id,
        "name": rec.name,
        "description": rec.description,
        "schedule": schedule_str,
        "schedule_spec": rec.schedule,
        "timezone": timezone,
        "prompt": prompt,
        "execution_mode": rec.mode.as_str(),
        "mode": rec.mode.as_str(),
        "runtime": FABUSHI_INTERNAL_RUNTIME,
        "chat_id": rec.target_chat_id,
        "target_chat_id": rec.target_chat_id,
        "deliver_to_chat": rec.deliver_to_chat,
        "bot_id": bot_id,
        "source_plugin_app_id": rec.source_plugin_app_id,
        "source_plugin_automation_id": rec.source_plugin_automation_id,
        "has_plugin_ui": rec.has_plugin_ui,
        "enabled": rec.enabled,
        "version": rec.version,
        "has_computer_script": rec.workflow.has_computer_script(),
        "has_browser_script": rec.workflow.has_browser_script(),
        "has_wasm_automation": rec.workflow.has_wasm_automation(),
        "has_ai_step": rec.workflow.has_ai_step(),
        "last_run_id": rec.last_run_id,
        "last_run_ms": rec.last_run_at_ms,
        "next_run_ms": next_run_ms,
        "next_run_formatted": next_run_formatted,
        "last_status": rec.last_run_status.map(|s| s.as_str()),
        "created_at_ms": rec.created_at_ms,
        "updated_at_ms": rec.updated_at_ms,
    })
}

pub(crate) fn summarize_run_report(report: &WorkflowRunReport) -> String {
    summarize_workflow_report(report)
}

pub(crate) fn summarize_run_state(run: &WorkflowRunState) -> String {
    if let Some(ref err) = run.last_error {
        return format!("Failed: {err}");
    }
    if let Some(ref takeover) = run.pending_takeover {
        return format!("Paused for takeover: {}", takeover.reason);
    }
    if let Some(ref reason) = run.pending_approval_reason {
        return format!("Paused for approval: {reason}");
    }
    for trace in run.traces.iter().rev() {
        if let Some(ref out) = trace.output {
            if let Some(s) = out.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                return s.to_string();
            }
            if let Some(obj) = out.as_object() {
                for key in ["response_text", "text", "answer", "summary", "reason", "stdout"] {
                    if let Some(s) = obj
                        .get(key)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        return if run.status == WorkflowRunStatus::Skipped {
                            format!("Skipped (no-op): {s}")
                        } else {
                            s.to_string()
                        };
                    }
                }
            }
        }
        if let Some(ref stdout) = trace.stdout_preview {
            let trimmed = stdout.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        if let Some(ref err) = trace.error {
            let trimmed = err.trim();
            if !trimmed.is_empty() {
                return format!("Error: {trimmed}");
            }
        }
    }
    if run.status == WorkflowRunStatus::Skipped {
        return "Skipped (no-op, exit 10)".to_string();
    }
    format!(
        "{} ({} traces, {} LLM tokens)",
        run.status.as_str(),
        run.traces.len(),
        run.llm_tokens_used
    )
}

pub(crate) fn workflow_run_state_to_history_dto(run: &WorkflowRunState) -> Value {
    let duration_ms = run
        .finished_at_ms
        .map(|fin| fin.saturating_sub(run.started_at_ms).max(0))
        .unwrap_or(0);
    let summary = summarize_run_state(run);
    json!({
        "id": run.run_id,
        "run_id": run.run_id,
        "job_id": run.workflow_id,
        "workflow_id": run.workflow_id,
        "runtime": FABUSHI_INTERNAL_RUNTIME,
        "run_at": run.started_at_ms,
        "started_at_ms": run.started_at_ms,
        "finished_at_ms": run.finished_at_ms,
        "duration_ms": duration_ms,
        "status": run.status.as_str(),
        "skipped": run.status == WorkflowRunStatus::Skipped,
        "needs_takeover": run.status == WorkflowRunStatus::PausedForTakeover,
        "dry_run": run.dry_run,
        "trigger_source": run.trigger_source,
        "llm_tokens_used": run.llm_tokens_used,
        "output_preview": summary,
        "summary": summary,
        "error": run.last_error,
        "traces": run.traces,
        "pending_takeover": run.pending_takeover,
        "pending_approval_reason": run.pending_approval_reason,
    })
}

pub(crate) fn authorize_workflow_access(
    state: &AppState,
    user_id: UserId,
    rec: &WorkflowRecord,
) -> Result<(), Response> {
    if caller_is_admin(state, user_id) {
        return Ok(());
    }
    let uid_str = user_id.0.to_string();
    if rec.owner_user_id.as_deref() == Some(uid_str.as_str()) {
        return Ok(());
    }
    if let Some(ref owner_bot) = rec.owner_bot_id {
        if owner_bot.starts_with(&format!("user_{}_", user_id.0))
            || owner_bot == &format!("user_{}", user_id.0)
        {
            return Ok(());
        }
        if let Some(bid) = parse_bot_id_str_u64(owner_bot) {
            if caller_owns_bot_or_admin(state, user_id, bid).is_ok() {
                return Ok(());
            }
        }
    }
    Err(err_resp(
        StatusCode::FORBIDDEN,
        "forbidden",
        "Only the workflow owner or server admin can access this workflow",
    ))
}

/// Fail-closed multi-tenant validation of requested `owner_bot_id` and `target_chat_id`
/// before persisting or dry-running a workflow for `user_id`.
pub(crate) fn authorize_owner_bot_and_target_chat(
    state: &AppState,
    user_id: UserId,
    owner_bot_id: Option<&str>,
    target_chat_id: Option<i64>,
) -> Result<(), Response> {
    let is_admin = caller_is_admin(state, user_id);
    if !is_admin {
        if let Some(cid) = target_chat_id {
            check_active_membership(state, ChatId(cid), user_id)?;
        }
    }

    let Some(bot_str) = owner_bot_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    if is_admin {
        return Ok(());
    }

    if bot_str.starts_with("user_") {
        let exact = format!("user_{}", user_id.0);
        let prefix = format!("user_{}_", user_id.0);
        if bot_str == exact || bot_str.starts_with(&prefix) {
            return Ok(());
        }
        return Err(err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Cannot bind workflow to another user's isolated core scope",
        ));
    }

    let resolved_bid = parse_bot_id_str_u64(bot_str).or_else(|| {
        state
            .fabushi_bots
            .get_by_agent_id_or_username(bot_str)
            .and_then(|inst| u64::try_from(inst.bot_user_id).ok().filter(|id| *id > 0))
    });
    let Some(bid) = resolved_bid else {
        return Err(err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Only the bot owner or server admin can bind this bot_id to a workflow",
        ));
    };

    if caller_owns_bot_or_admin(state, user_id, bid).is_ok() {
        return Ok(());
    }
    if let Some(cid) = target_chat_id {
        if is_official_bot(state, bid) || is_bot_member_of_chat(state, bid, ChatId(cid)) {
            return Ok(());
        }
    }
    Err(err_resp(
        StatusCode::FORBIDDEN,
        "forbidden",
        "Only the bot owner or server admin can bind this bot_id to a workflow",
    ))
}

pub(crate) fn map_workflow_service_err(err: WorkflowServiceError) -> Response {
    match err {
        WorkflowServiceError::Validation(msg) => err_resp_with_hint(
            StatusCode::BAD_REQUEST,
            "workflow_validation_failed",
            &msg,
            "Fix workflow schema/schedule/script issues and run POST /api/v1/fabushi/workflows/validate to verify.",
        ),
        WorkflowServiceError::NotFound(id) => err_resp(
            StatusCode::NOT_FOUND,
            "workflow_not_found",
            &format!("Workflow '{id}' not found"),
        ),
        WorkflowServiceError::RunNotFound(id) => err_resp(
            StatusCode::NOT_FOUND,
            "workflow_run_not_found",
            &format!("Workflow run '{id}' not found"),
        ),
        WorkflowServiceError::AlreadyExists(id) => err_resp(
            StatusCode::CONFLICT,
            "workflow_already_exists",
            &format!("Workflow '{id}' already exists"),
        ),
        WorkflowServiceError::Scheduler(SchedulerError::InvalidSchedule(msg)) => err_resp_with_hint(
            StatusCode::BAD_REQUEST,
            "invalid_schedule",
            &msg,
            "Use 5-field cron (`0 9 1 * *`), macro (`@monthly`, `@daily`), `@every <dur>`, `delay_secs`, `run_at_ms`, and valid IANA timezone (`Asia/Shanghai`, `UTC`).",
        ),
        WorkflowServiceError::Engine(WorkflowEngineError::RunNotFound { run_id }) => err_resp(
            StatusCode::NOT_FOUND,
            "workflow_run_not_found",
            &format!("Workflow run '{run_id}' not found"),
        ),
        WorkflowServiceError::Engine(ref engine_err)
            if matches!(
                engine_err,
                WorkflowEngineError::InvalidResumeState { .. }
                    | WorkflowEngineError::RunNotResumable { .. }
                    | WorkflowEngineError::WorkflowMismatch { .. }
            ) =>
        {
            err_resp(
                StatusCode::CONFLICT,
                "workflow_invalid_state",
                &engine_err.to_string(),
            )
        }
        WorkflowServiceError::Engine(WorkflowEngineError::BrowserRoute(e)) => {
            err_resp(StatusCode::UNPROCESSABLE_ENTITY, "browser_route_error", &e.to_string())
        }
        WorkflowServiceError::Engine(WorkflowEngineError::NodeExecutionFailed { node_id, reason }) => {
            err_resp(
                StatusCode::UNPROCESSABLE_ENTITY,
                "workflow_execution_failed",
                &format!("Node '{node_id}' failed: {reason}"),
            )
        }
        WorkflowServiceError::ScriptMaterialization(msg) => err_resp(
            StatusCode::BAD_REQUEST,
            "script_materialization_failed",
            &msg,
        ),
        other => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "workflow_service_error",
            &fabushi_harness::engine::p0::bounded_diag_snippet(&other.to_string(), 400),
        ),
    }
}

fn extract_owner_bot_id_from_payload(payload: &Value) -> Option<String> {
    payload
        .get("owner_bot_id")
        .or_else(|| payload.get("bot_id"))
        .and_then(|v| {
            v.as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| v.as_u64().filter(|n| *n > 0).map(|n| n.to_string()))
        })
}

// ============================================================================
// Canonical `/api/v1/fabushi/workflows*` & `/api/v1/fabushi/schedules/preview`
// ============================================================================

/// `GET /api/v1/fabushi/workflows`
pub async fn workflows_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(q): Query<WorkflowListQuery>,
) -> Response {
    let svc = state.harness.workflow_service();
    let bot_filter = q
        .bot_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let enabled_only = q.enabled_only.unwrap_or(false);
    let records = match svc.list_workflows(bot_filter, None, enabled_only) {
        Ok(list) => list,
        Err(e) => return map_workflow_service_err(e),
    };
    let workflows: Vec<Value> = records
        .iter()
        .filter(|r| authorize_workflow_access(&state, auth.user_id, r).is_ok())
        .map(|r| workflow_record_to_dto(svc, r))
        .collect();
    (
        StatusCode::OK,
        Json(json!({
            "workflows": workflows,
            "total": workflows.len(),
            "runtime": FABUSHI_INTERNAL_RUNTIME,
        })),
    )
        .into_response()
}

/// `POST /api/v1/fabushi/workflows`
pub async fn workflows_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let owner_bot_id = extract_owner_bot_id_from_payload(&payload);
    let target_chat_id = match parse_target_chat_id_patch(&payload) {
        Ok(opt) => opt.flatten(),
        Err(msg) => return err_resp(StatusCode::BAD_REQUEST, "invalid_target_chat_id", &msg),
    };
    if let Err(resp) = authorize_owner_bot_and_target_chat(
        &state,
        auth.user_id,
        owner_bot_id.as_deref(),
        target_chat_id,
    ) {
        return resp;
    }
    let svc = state.harness.workflow_service();
    match create_workflow_from_json(
        svc,
        &payload,
        owner_bot_id,
        Some(auth.user_id.0.to_string()),
    ) {
        Ok(rec) => (StatusCode::CREATED, Json(workflow_record_to_dto(svc, &rec))).into_response(),
        Err(e) => map_workflow_service_err(e),
    }
}

/// `POST /api/v1/fabushi/workflows/distill`
///
/// Compiles declared or recorded Web (`BrowserScript`), Desktop/Software (`ComputerScript`),
/// Script (`ShellScript`), HTTP, Tool, and Sleep segments into a validated, parameterized,
/// strictly **0-Token** `DurableWorkflow` using Layer-1 `distill_zero_token_workflow`.
/// Supports optional `save: true` persistence and `dry_run: true` verification in one call.
pub async fn workflows_distill(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let name = match payload
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(n) => n.to_string(),
        None => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_distill_payload",
                "Missing required non-empty `name` for distilled workflow",
            );
        }
    };
    let description = payload
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let workflow_id = payload
        .get("workflow_id")
        .or_else(|| payload.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let schedule = match parse_schedule_from_value(&payload) {
        Ok(s) => s,
        Err(msg) => return err_resp(StatusCode::BAD_REQUEST, "invalid_schedule", &msg),
    };
    let misfire_policy = match parse_misfire_from_value(&payload) {
        Ok(p) => p,
        Err(msg) => return err_resp(StatusCode::BAD_REQUEST, "invalid_misfire_policy", &msg),
    };
    let target_chat_id = match parse_target_chat_id_patch(&payload) {
        Ok(opt) => opt.flatten(),
        Err(msg) => return err_resp(StatusCode::BAD_REQUEST, "invalid_target_chat_id", &msg),
    };
    let deliver_to_chat = match parse_deliver_to_chat_opt(&payload) {
        Ok(opt) => opt.unwrap_or(target_chat_id.is_some()),
        Err(msg) => return err_resp(StatusCode::BAD_REQUEST, "invalid_deliver_to_chat", &msg),
    };
    let owner_bot_id = extract_owner_bot_id_from_payload(&payload);
    if let Err(resp) = authorize_owner_bot_and_target_chat(
        &state,
        auth.user_id,
        owner_bot_id.as_deref(),
        target_chat_id,
    ) {
        return resp;
    }

    let parameters = match parse_string_map(
        payload
            .get("parameters")
            .or_else(|| payload.get("params")),
    ) {
        Ok(m) => m,
        Err(msg) => return err_resp(StatusCode::BAD_REQUEST, "invalid_parameters", &msg),
    };
    let self_heal: SelfHealPolicy = match payload.get("self_heal").filter(|v| !v.is_null()) {
        Some(v) => match serde_json::from_value(v.clone()) {
            Ok(p) => p,
            Err(e) => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_self_heal",
                    &format!("Invalid `self_heal` policy: {e}"),
                );
            }
        },
        None => SelfHealPolicy::default(),
    };

    let mut segments: Vec<DistillSegment> = match payload.get("segments").filter(|v| !v.is_null()) {
        Some(v) => match serde_json::from_value(v.clone()) {
            Ok(segs) => segs,
            Err(e) => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_distill_segments",
                    &format!("Invalid `segments` array: {e}"),
                );
            }
        },
        None => Vec::new(),
    };

    if segments.is_empty() {
        if let Some(app) = match parse_computer_app_from_value(&payload, &name, &description) {
            Ok(a) => a,
            Err(msg) => return err_resp(StatusCode::BAD_REQUEST, "invalid_computer_app", &msg),
        } {
            let auto_checkpoint = payload
                .get("auto_checkpoint_on_blocked")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            segments.push(DistillSegment::Computer {
                id: None,
                title: format!("Computer: {}", app.name),
                app,
                params: parameters.clone(),
                auto_checkpoint_on_blocked: auto_checkpoint,
                output_key: None,
            });
        }
        if let Some(app) = match parse_browser_app_from_value(&payload, &name, &description) {
            Ok(a) => a,
            Err(msg) => return err_resp(StatusCode::BAD_REQUEST, "invalid_browser_app", &msg),
        } {
            let session_namespace = payload
                .get("session_namespace")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            segments.push(DistillSegment::Browser {
                id: None,
                title: format!("Web: {}", app.name),
                app,
                params: parameters.clone(),
                route: fabushi_harness::BrowserExecutionTarget::Auto,
                has_http_fallback: false,
                session_namespace,
                auto_checkpoint_on_protected_page: true,
                output_key: None,
            });
        }
        let inline_script = payload
            .get("inline_script")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let program = payload
            .get("script_program")
            .or_else(|| payload.get("program"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let interpreter = payload
            .get("interpreter")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        if inline_script.is_some() || program.as_deref().is_some_and(|s| !s.trim().is_empty()) {
            let args = match parse_string_vec(
                payload
                    .get("script_args")
                    .or_else(|| payload.get("args")),
            ) {
                Ok(a) => a,
                Err(msg) => return err_resp(StatusCode::BAD_REQUEST, "invalid_script_args", &msg),
            };
            let cwd = payload
                .get("script_cwd")
                .or_else(|| payload.get("cwd"))
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let env = match parse_string_map(payload.get("env")) {
                Ok(m) => m,
                Err(msg) => return err_resp(StatusCode::BAD_REQUEST, "invalid_env", &msg),
            };
            let timeout_secs = payload.get("timeout_secs").and_then(Value::as_u64);
            let resolved_prog = if inline_script.is_some() {
                interpreter
                    .clone()
                    .or(program)
                    .unwrap_or_else(|| "sh".to_string())
            } else {
                program.or_else(|| interpreter.clone()).unwrap_or_default()
            };
            segments.push(DistillSegment::Script {
                id: None,
                title: format!("Script: {name}"),
                program: resolved_prog,
                args,
                interpreter,
                inline_script,
                cwd,
                env,
                timeout_secs,
                allow_workspace_write: true,
                output_key: None,
            });
        }
    }

    let trigger_source = payload
        .get("trigger_source")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| {
            if schedule.is_some() {
                "schedule".to_string()
            } else {
                "manual".to_string()
            }
        });

    let artifact = match distill_zero_token_workflow(
        DistillAutomationRequest {
            workflow_id,
            name,
            description,
            trigger_source,
            parameters,
            segments,
            self_heal,
        },
        schedule.as_ref(),
    ) {
        Ok(a) => a,
        Err(msg) => {
            return err_resp_with_hint(
                StatusCode::BAD_REQUEST,
                "workflow_distill_failed",
                &msg,
                "Provide non-empty zero-token `segments` (browser/computer/script/http/tool/sleep) or `computer_steps`/`browser_steps`/`inline_script`.",
            );
        }
    };

    let save = payload
        .get("save")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let dry_run = payload
        .get("dry_run")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let enabled = payload
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let inputs = payload.get("inputs").cloned().unwrap_or(Value::Null);

    let svc = state.harness.workflow_service();
    let owner_uid_str = Some(auth.user_id.0.to_string());
    let saved_record = if save {
        match svc.create_workflow(CreateWorkflowInput {
            owner_bot_id: owner_bot_id.clone(),
            owner_user_id: owner_uid_str.clone(),
            target_chat_id,
            deliver_to_chat,
            mode: artifact.mode,
            workflow: artifact.workflow.clone(),
            schedule: schedule.clone(),
            misfire_policy,
            enabled,
            source_plugin_app_id: None,
            source_plugin_automation_id: None,
            has_plugin_ui: false,
        }) {
            Ok(rec) => Some(rec),
            Err(e) => return map_workflow_service_err(e),
        }
    } else {
        None
    };

    let dry_run_report = if dry_run {
        if let Some(ref rec) = saved_record {
            match svc.run_workflow_now(&rec.workflow_id, true, inputs).await {
                Ok(report) => Some(report),
                Err(e) => return map_workflow_service_err(e),
            }
        } else {
            match svc
                .engine()
                .run_with_options(
                    &artifact.workflow,
                    WorkflowRunOptions {
                        dry_run: true,
                        trigger_source: "dry_run".to_string(),
                        inputs,
                        surface: ExecutionSurface::ServerHeadless,
                        strict_zero_token: artifact.mode.is_strictly_zero_token(),
                        owner_bot_id,
                        owner_user_id: owner_uid_str,
                        target_chat_id,
                    },
                )
                .await
            {
                Ok(report) => Some(report),
                Err(e) => return map_workflow_service_err(WorkflowServiceError::Engine(e)),
            }
        }
    } else {
        None
    };

    let status = if saved_record.is_some() {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    let record_dto = saved_record
        .as_ref()
        .map(|rec| workflow_record_to_dto(svc, rec));
    (
        status,
        Json(json!({
            "distilled": true,
            "saved": saved_record.is_some(),
            "runtime": FABUSHI_INTERNAL_RUNTIME,
            "mode": artifact.mode.as_str(),
            "zero_token": artifact.mode.is_strictly_zero_token(),
            "step_count": artifact.step_count,
            "has_browser": artifact.has_browser,
            "has_computer": artifact.has_computer,
            "has_script": artifact.has_script,
            "has_http": artifact.has_http,
            "validation": artifact.validation,
            "workflow": artifact.workflow,
            "record": record_dto,
            "dry_run_report": dry_run_report,
        })),
    )
        .into_response()
}

/// `GET /api/v1/fabushi/workflows/{id}`
pub async fn workflows_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(workflow_id): Path<String>,
) -> Response {
    let svc = state.harness.workflow_service();
    let rec = match svc.get_workflow(&workflow_id) {
        Ok(Some(r)) => r,
        Ok(None) => return map_workflow_service_err(WorkflowServiceError::NotFound(workflow_id)),
        Err(e) => return map_workflow_service_err(e),
    };
    if let Err(resp) = authorize_workflow_access(&state, auth.user_id, &rec) {
        return resp;
    }
    let runs = svc.list_runs(Some(&workflow_id), 20).unwrap_or_default();
    let next_runs = rec
        .schedule
        .as_ref()
        .filter(|_| rec.enabled)
        .and_then(|spec| svc.preview_schedule(spec, 5).ok())
        .unwrap_or_default();

    let mut dto = workflow_record_to_dto(svc, &rec);
    if let Some(map) = dto.as_object_mut() {
        map.insert("runs".to_string(), json!(runs));
        map.insert("next_runs".to_string(), json!(next_runs));
    }
    (StatusCode::OK, Json(dto)).into_response()
}

/// `PUT /api/v1/fabushi/workflows/{id}` (also accepts `PATCH`)
pub async fn workflows_update(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(workflow_id): Path<String>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let svc = state.harness.workflow_service();
    let existing = match svc.get_workflow(&workflow_id) {
        Ok(Some(r)) => r,
        Ok(None) => return map_workflow_service_err(WorkflowServiceError::NotFound(workflow_id)),
        Err(e) => return map_workflow_service_err(e),
    };
    if let Err(resp) = authorize_workflow_access(&state, auth.user_id, &existing) {
        return resp;
    }
    let patch = match build_update_input_from_json(&payload) {
        Ok(p) => p,
        Err(e) => return map_workflow_service_err(e),
    };
    let effective_chat_id = patch.target_chat_id.unwrap_or(existing.target_chat_id);
    if let Some(Some(ref new_bot_id)) = patch.owner_bot_id {
        if let Err(resp) = authorize_owner_bot_and_target_chat(
            &state,
            auth.user_id,
            Some(new_bot_id.as_str()),
            effective_chat_id,
        ) {
            return resp;
        }
    } else if let Some(Some(cid)) = patch.target_chat_id {
        if !caller_is_admin(&state, auth.user_id) {
            if let Err(resp) = check_active_membership(&state, ChatId(cid), auth.user_id) {
                return resp;
            }
        }
    }
    match svc.update_workflow(&workflow_id, patch) {
        Ok(updated) => (StatusCode::OK, Json(workflow_record_to_dto(svc, &updated))).into_response(),
        Err(e) => map_workflow_service_err(e),
    }
}

/// `DELETE /api/v1/fabushi/workflows/{id}`
pub async fn workflows_delete(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(workflow_id): Path<String>,
) -> Response {
    let svc = state.harness.workflow_service();
    let existing = match svc.get_workflow(&workflow_id) {
        Ok(Some(r)) => r,
        Ok(None) => return map_workflow_service_err(WorkflowServiceError::NotFound(workflow_id)),
        Err(e) => return map_workflow_service_err(e),
    };
    if let Err(resp) = authorize_workflow_access(&state, auth.user_id, &existing) {
        return resp;
    }
    match svc.delete_workflow(&workflow_id) {
        Ok(deleted) => (
            StatusCode::OK,
            Json(json!({ "deleted": deleted, "workflow_id": workflow_id })),
        )
            .into_response(),
        Err(e) => map_workflow_service_err(e),
    }
}

/// `POST /api/v1/fabushi/workflows/{id}/run`
pub async fn workflows_run(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(workflow_id): Path<String>,
    body: Bytes,
) -> Response {
    let payload = if body.is_empty() {
        json!({})
    } else {
        match parse_json_object(&body) {
            Ok(v) => v,
            Err(resp) => return resp,
        }
    };
    let dry_run = payload
        .get("dry_run")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let inputs = payload.get("inputs").cloned().unwrap_or(Value::Null);

    let svc = state.harness.workflow_service();
    let existing = match svc.get_workflow(&workflow_id) {
        Ok(Some(r)) => r,
        Ok(None) => return map_workflow_service_err(WorkflowServiceError::NotFound(workflow_id)),
        Err(e) => return map_workflow_service_err(e),
    };
    if let Err(resp) = authorize_workflow_access(&state, auth.user_id, &existing) {
        return resp;
    }
    match svc.run_workflow_now(&workflow_id, dry_run, inputs).await {
        Ok(report) => {
            let mut val = serde_json::to_value(&report).unwrap_or_else(|_| json!({}));
            if let Some(obj) = val.as_object_mut() {
                obj.insert(
                    "skipped".to_string(),
                    Value::Bool(report.status == WorkflowRunStatus::Skipped),
                );
                obj.insert(
                    "needs_takeover".to_string(),
                    Value::Bool(report.status == WorkflowRunStatus::PausedForTakeover),
                );
                obj.insert(
                    "output_summary".to_string(),
                    Value::String(summarize_workflow_report(&report)),
                );
            }
            (StatusCode::OK, Json(val)).into_response()
        }
        Err(e) => map_workflow_service_err(e),
    }
}

/// `POST /api/v1/fabushi/workflows/{id}/pause`
pub async fn workflows_pause(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(workflow_id): Path<String>,
) -> Response {
    let svc = state.harness.workflow_service();
    let existing = match svc.get_workflow(&workflow_id) {
        Ok(Some(r)) => r,
        Ok(None) => return map_workflow_service_err(WorkflowServiceError::NotFound(workflow_id)),
        Err(e) => return map_workflow_service_err(e),
    };
    if let Err(resp) = authorize_workflow_access(&state, auth.user_id, &existing) {
        return resp;
    }
    match svc.pause_workflow(&workflow_id) {
        Ok(rec) => (StatusCode::OK, Json(workflow_record_to_dto(svc, &rec))).into_response(),
        Err(e) => map_workflow_service_err(e),
    }
}

/// `POST /api/v1/fabushi/workflows/{id}/resume`
pub async fn workflows_resume(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(workflow_id): Path<String>,
) -> Response {
    let svc = state.harness.workflow_service();
    let existing = match svc.get_workflow(&workflow_id) {
        Ok(Some(r)) => r,
        Ok(None) => return map_workflow_service_err(WorkflowServiceError::NotFound(workflow_id)),
        Err(e) => return map_workflow_service_err(e),
    };
    if let Err(resp) = authorize_workflow_access(&state, auth.user_id, &existing) {
        return resp;
    }
    match svc.resume_workflow(&workflow_id) {
        Ok(rec) => (StatusCode::OK, Json(workflow_record_to_dto(svc, &rec))).into_response(),
        Err(e) => map_workflow_service_err(e),
    }
}

/// `GET /api/v1/fabushi/workflows/{id}/runs`
pub async fn workflows_runs_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(workflow_id): Path<String>,
    Query(q): Query<WorkflowRunsQuery>,
) -> Response {
    let svc = state.harness.workflow_service();
    let existing = match svc.get_workflow(&workflow_id) {
        Ok(Some(r)) => r,
        Ok(None) => return map_workflow_service_err(WorkflowServiceError::NotFound(workflow_id)),
        Err(e) => return map_workflow_service_err(e),
    };
    if let Err(resp) = authorize_workflow_access(&state, auth.user_id, &existing) {
        return resp;
    }
    let limit = q.limit.unwrap_or(20).clamp(1, 200);
    match svc.list_runs(Some(&workflow_id), limit) {
        Ok(runs) => {
            let summaries: Vec<Value> = runs
                .iter()
                .map(workflow_run_state_to_history_dto)
                .collect();
            (
                StatusCode::OK,
                Json(json!({
                    "workflow_id": workflow_id,
                    "runs": runs,
                    "history": summaries,
                    "total": runs.len(),
                })),
            )
                .into_response()
        }
        Err(e) => map_workflow_service_err(e),
    }
}

/// `POST /api/v1/fabushi/workflows/{id}/package`
///
/// Packages an authorized persisted workflow into a verified standard `.zip` Fabushi
/// automation plugin archive (`manifest.json` + `SKILL.md` + `automations.json` + `scripts/*`
/// + auto-generated or custom `ui/web/index.html` / `ui/schema.json` + Companion Bot metadata).
/// Returns JSON with `zip_base64` by default, or raw `application/zip` bytes when
/// `?format=zip` or `{"format": "zip"}` is requested.
pub async fn workflows_package(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(workflow_id): Path<String>,
    Query(q): Query<WorkflowPackageQuery>,
    body: Bytes,
) -> Response {
    let payload = if body.is_empty() {
        json!({})
    } else {
        match parse_json_object(&body) {
            Ok(v) => v,
            Err(resp) => return resp,
        }
    };
    let svc = state.harness.workflow_service();
    let rec = match svc.get_workflow(&workflow_id) {
        Ok(Some(r)) => r,
        Ok(None) => return map_workflow_service_err(WorkflowServiceError::NotFound(workflow_id)),
        Err(e) => return map_workflow_service_err(e),
    };
    if let Err(resp) = authorize_workflow_access(&state, auth.user_id, &rec) {
        return resp;
    }

    let skill_markdown = payload
        .get("skill_markdown")
        .or_else(|| payload.get("skill_md"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            let desc = if rec.description.trim().is_empty() {
                format!("Fabushi automation plugin for {}", rec.name)
            } else {
                rec.description.clone()
            };
            Some(format!(
                "---\nname: {}\ndescription: {}\n---\n\n# {}\n\n{}\n",
                rec.workflow_id, desc, rec.name, desc
            ))
        });
    let ui_html = payload
        .get("ui_html")
        .or_else(|| payload.get("ui_web_index"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let ui_schema = payload
        .get("ui_schema")
        .filter(|v| !v.is_null())
        .cloned();
    let auto_generate_miniapp_ui = payload
        .get("auto_generate_miniapp_ui")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let mut companion_bot_user_id = payload
        .get("companion_bot_user_id")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0);
    let mut companion_bot_username = payload
        .get("companion_bot_username")
        .or_else(|| payload.get("bot_username"))
        .and_then(Value::as_str)
        .map(|s| s.trim().trim_start_matches('@').trim())
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    if let Some(owner_bot) = rec
        .owner_bot_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(inst) = state.fabushi_bots.get_by_agent_id_or_username(owner_bot) {
            if companion_bot_user_id.is_none() && inst.bot_user_id > 0 {
                companion_bot_user_id = Some(inst.bot_user_id);
            }
            if companion_bot_username.is_none() {
                let uname = inst.settings().username;
                let clean = uname.trim().trim_start_matches('@').trim();
                if !clean.is_empty() {
                    companion_bot_username = Some(clean.to_string());
                }
            }
        } else {
            if companion_bot_user_id.is_none() {
                companion_bot_user_id = owner_bot.parse::<i64>().ok().filter(|id| *id > 0);
            }
            if companion_bot_username.is_none()
                && owner_bot.parse::<i64>().is_err()
                && !owner_bot.starts_with("user_")
            {
                let clean = owner_bot.trim_start_matches('@').trim();
                if !clean.is_empty() {
                    companion_bot_username = Some(clean.to_string());
                }
            }
        }
    }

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
            return err_resp(
                StatusCode::BAD_REQUEST,
                "workflow_package_failed",
                &format!("Failed packaging workflow '{workflow_id}' as standard .zip plugin: {e}"),
            );
        }
    };

    let format_raw = q
        .format
        .as_deref()
        .or_else(|| payload.get("format").and_then(Value::as_str))
        .unwrap_or("json")
        .trim()
        .to_ascii_lowercase();

    if format_raw == "zip" || format_raw == "binary" {
        let mut resp = (StatusCode::OK, packaged.zip_bytes).into_response();
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/zip"),
        );
        if let Ok(disp) = HeaderValue::from_str(&format!(
            "attachment; filename=\"{}.zip\"",
            packaged.manifest.slug
        )) {
            resp.headers_mut().insert(header::CONTENT_DISPOSITION, disp);
        }
        if let Ok(sha) = HeaderValue::from_str(&packaged.package_sha256) {
            resp.headers_mut().insert(
                header::HeaderName::from_static("x-fabushi-package-sha256"),
                sha,
            );
        }
        return resp;
    }

    let zip_base64 = base64::engine::general_purpose::STANDARD.encode(&packaged.zip_bytes);
    (
        StatusCode::OK,
        Json(json!({
            "workflow_id": rec.workflow_id,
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
            "zip_base64": zip_base64,
            "manifest": packaged.manifest,
        })),
    )
        .into_response()
}

fn validate_server_kv_key(key: &str) -> Result<(), Response> {
    let trimmed = key.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.contains([':', '\0', '\r', '\n'])
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_kv_key",
            "Workflow KV key must be non-empty (<= 128 chars) without ':', whitespace, or control chars",
        ));
    }
    Ok(())
}

/// `GET /api/v1/fabushi/workflows/{id}/kv/{key}`
pub async fn workflows_kv_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((workflow_id, key)): Path<(String, String)>,
) -> Response {
    if let Err(resp) = validate_server_kv_key(&key) {
        return resp;
    }
    let svc = state.harness.workflow_service();
    let rec = match svc.get_workflow(&workflow_id) {
        Ok(Some(r)) => r,
        Ok(None) => return map_workflow_service_err(WorkflowServiceError::NotFound(workflow_id)),
        Err(e) => return map_workflow_service_err(e),
    };
    if let Err(resp) = authorize_workflow_access(&state, auth.user_id, &rec) {
        return resp;
    }
    match svc.engine().state_store().kv_get(&workflow_id, &key) {
        Ok(val) => (
            StatusCode::OK,
            Json(json!({
                "workflow_id": workflow_id,
                "key": key,
                "found": val.is_some(),
                "value": val,
            })),
        )
            .into_response(),
        Err(e) => map_workflow_service_err(WorkflowServiceError::Storage(e)),
    }
}

/// `PUT /api/v1/fabushi/workflows/{id}/kv/{key}`
pub async fn workflows_kv_set(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((workflow_id, key)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    if let Err(resp) = validate_server_kv_key(&key) {
        return resp;
    }
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let Some(value) = payload.get("value").cloned() else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "missing_kv_value",
            "Request body must contain a `value` field",
        );
    };
    let svc = state.harness.workflow_service();
    let rec = match svc.get_workflow(&workflow_id) {
        Ok(Some(r)) => r,
        Ok(None) => return map_workflow_service_err(WorkflowServiceError::NotFound(workflow_id)),
        Err(e) => return map_workflow_service_err(e),
    };
    if let Err(resp) = authorize_workflow_access(&state, auth.user_id, &rec) {
        return resp;
    }
    match svc.engine().state_store().kv_set(&workflow_id, &key, &value) {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({
                "workflow_id": workflow_id,
                "key": key,
                "stored": true,
                "value": value,
            })),
        )
            .into_response(),
        Err(e) => map_workflow_service_err(WorkflowServiceError::Storage(e)),
    }
}

/// `GET /api/v1/fabushi/workflows/runs/{run_id}`
pub async fn workflows_run_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(run_id): Path<String>,
) -> Response {
    let svc = state.harness.workflow_service();
    let run = match svc.get_run(&run_id) {
        Ok(Some(r)) => r,
        Ok(None) => return map_workflow_service_err(WorkflowServiceError::RunNotFound(run_id)),
        Err(e) => return map_workflow_service_err(e),
    };
    if let Ok(Some(wf)) = svc.get_workflow(&run.workflow_id) {
        if let Err(resp) = authorize_workflow_access(&state, auth.user_id, &wf) {
            return resp;
        }
    } else {
        let uid_str = auth.user_id.0.to_string();
        let owns_deleted_run = run.owner_user_id.as_deref() == Some(uid_str.as_str());
        if !owns_deleted_run && !caller_is_admin(&state, auth.user_id) {
            return err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Only the workflow owner or server admin can inspect this run",
            );
        }
    }
    (StatusCode::OK, Json(run)).into_response()
}

/// `POST /api/v1/fabushi/workflows/runs/{run_id}/resume`
pub async fn workflows_run_resume(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(run_id): Path<String>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let decision = match parse_resume_decision(&payload) {
        Ok(d) => d,
        Err(msg) => {
            return err_resp_with_hint(
                StatusCode::BAD_REQUEST,
                "invalid_resume_decision",
                &msg,
                "Send `{\"action\": \"approve\"}`, `{\"action\": \"reject\", \"reason\": \"...\"}`, or `{\"action\": \"takeover_completed\", \"resume_step_index\": 2}`.",
            );
        }
    };
    let svc = state.harness.workflow_service();
    let run = match svc.get_run(&run_id) {
        Ok(Some(r)) => r,
        Ok(None) => return map_workflow_service_err(WorkflowServiceError::RunNotFound(run_id)),
        Err(e) => return map_workflow_service_err(e),
    };
    let wf = match svc.get_workflow(&run.workflow_id) {
        Ok(Some(w)) => w,
        Ok(None) => {
            return map_workflow_service_err(WorkflowServiceError::NotFound(run.workflow_id));
        }
        Err(e) => return map_workflow_service_err(e),
    };
    if let Err(resp) = authorize_workflow_access(&state, auth.user_id, &wf) {
        return resp;
    }
    match svc.resume_checkpoint(&run_id, decision).await {
        Ok(report) => (StatusCode::OK, Json(report)).into_response(),
        Err(e) => map_workflow_service_err(e),
    }
}

/// `POST /api/v1/fabushi/workflows/validate`
pub async fn workflows_validate(
    _auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let (workflow, mode, schedule) = match build_validation_target_from_json(&payload) {
        Ok(t) => t,
        Err(msg) => {
            return err_resp_with_hint(
                StatusCode::BAD_REQUEST,
                "invalid_workflow_payload",
                &msg,
                "Provide a valid `workflow` JSON, `computer_app`/`computer_steps`, `browser_app`/`browser_steps`, `inline_script`/`script_program`, or `prompt`.",
            );
        }
    };
    let report = state
        .harness
        .workflow_service()
        .validate_workflow(&workflow, mode, schedule.as_ref());
    (StatusCode::OK, Json(report)).into_response()
}

/// `POST /api/v1/fabushi/schedules/preview`
pub async fn schedules_preview(
    _auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let spec = match parse_schedule_from_value(&payload) {
        Ok(Some(s)) => s,
        Ok(None) => {
            return err_resp_with_hint(
                StatusCode::BAD_REQUEST,
                "missing_schedule",
                "Missing required `schedule`, `expression`, `cron`, `delay_secs`, `run_at_ms`, or `interval_secs` field",
                "Pass e.g. `{\"expression\": \"0 9 1 * *\", \"timezone\": \"Asia/Shanghai\", \"count\": 5}` or `{\"delay_secs\": 60}`.",
            );
        }
        Err(msg) => {
            return err_resp(StatusCode::BAD_REQUEST, "invalid_schedule", &msg);
        }
    };
    let count = payload
        .get("count")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(5)
        .clamp(1, 50);
    match state.harness.workflow_service().preview_schedule(&spec, count) {
        Ok(runs) => (
            StatusCode::OK,
            Json(json!({
                "schedule": spec,
                "count": runs.len(),
                "runs": runs,
            })),
        )
            .into_response(),
        Err(e) => map_workflow_service_err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Body;
    use axum::http::{Method, Request};
    use tower::ServiceExt;

    use crate::config::ServerConfig;
    use crate::server::{AppState, build_router_with_state};

    async fn send_req(
        app: &Router,
        method: Method,
        uri: &str,
        auth_hdr: Option<&str>,
        json_body: Option<&str>,
    ) -> Response {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(auth) = auth_hdr {
            builder = builder.header("authorization", auth);
        }
        let body = if let Some(raw) = json_body {
            builder = builder.header("content-type", "application/json");
            Body::from(raw.to_string())
        } else {
            Body::empty()
        };
        app.clone()
            .oneshot(builder.body(body).unwrap())
            .await
            .unwrap()
    }

    async fn read_json(resp: Response) -> Value {
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn issue_bearer(app: &Router, username: &str) -> String {
        let payload = json!({
            "username": username,
            "password": "StrongPassword!2026",
            "first_name": "Workflow",
            "device_name": "wf-api-test",
            "auto_welcome": false
        })
        .to_string();
        let resp = send_req(
            app,
            Method::POST,
            "/api/v1/auth/register",
            None,
            Some(&payload),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED);
        let tok = read_json(resp).await["token"]
            .as_str()
            .expect("bearer token")
            .to_string();
        format!("Bearer {tok}")
    }

    #[tokio::test]
    async fn workflows_http_crud_real_script_dry_and_live_run_at_zero_tokens() {
        let state = Arc::new(AppState::new(ServerConfig::default()));
        let app = build_router_with_state(Arc::clone(&state));
        let auth = issue_bearer(&app, "wf_crud_tester").await;

        // 1. Validate rejects external OS scheduler commands (`launchctl`) fail-closed.
        let bad_validate = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/workflows/validate",
            Some(&auth),
            Some(
                &json!({
                    "name": "Forbidden External Timer",
                    "mode": "script",
                    "interpreter": "sh",
                    "inline_script": "launchctl load ~/Library/LaunchAgents/bad.plist"
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(bad_validate.status(), StatusCode::OK);
        let bad_v = read_json(bad_validate).await;
        assert_eq!(bad_v["valid"], false);
        assert!(
            bad_v["issues"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["code"] == "external_os_scheduler_forbidden")
        );

        // 2. Schedule preview for monthly 1st 09:00 Asia/Shanghai.
        let preview = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/schedules/preview",
            Some(&auth),
            Some(
                &json!({
                    "expression": "0 9 1 * *",
                    "timezone": "Asia/Shanghai",
                    "count": 3
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(preview.status(), StatusCode::OK);
        let prev_json = read_json(preview).await;
        assert_eq!(prev_json["count"], 3);
        let runs = prev_json["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 3);
        assert!(runs[0]["rfc3339"].as_str().unwrap().contains("+08:00"));

        // 3. Create managed pure-script scheduled workflow.
        let created = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/workflows",
            Some(&auth),
            Some(
                &json!({
                    "name": "Monthly Tax Pure Script",
                    "mode": "zero_token_script",
                    "interpreter": "sh",
                    "inline_script": "echo \"FABUSHI_SCRIPT_OK:$FABUSHI_WORKFLOW_DRY_RUN\"",
                    "schedule_cron": "0 9 1 * *",
                    "timezone": "Asia/Shanghai"
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(created.status(), StatusCode::CREATED);
        let created_json = read_json(created).await;
        let wf_id = created_json["workflow_id"]
            .as_str()
            .expect("workflow_id")
            .to_string();
        assert_eq!(created_json["runtime"], FABUSHI_INTERNAL_RUNTIME);
        assert_eq!(created_json["mode"], "zero_token_script");
        assert!(created_json["next_run_at_ms"].as_i64().is_some());

        // 4. Dry-run executes with 0 LLM tokens and reports dry_run=true.
        let dry_resp = send_req(
            &app,
            Method::POST,
            &format!("/api/v1/fabushi/workflows/{wf_id}/run"),
            Some(&auth),
            Some(&json!({ "dry_run": true }).to_string()),
        )
        .await;
        assert_eq!(dry_resp.status(), StatusCode::OK);
        let dry_report = read_json(dry_resp).await;
        assert_eq!(dry_report["runtime"], FABUSHI_INTERNAL_RUNTIME);
        assert_eq!(dry_report["status"], "completed");
        assert_eq!(dry_report["dry_run"], true);
        assert_eq!(dry_report["llm_tokens_used"], 0);

        // 5. Live run executes the real script internally at 0 LLM tokens and captures stdout.
        let live_resp = send_req(
            &app,
            Method::POST,
            &format!("/api/v1/fabushi/workflows/{wf_id}/run"),
            Some(&auth),
            None,
        )
        .await;
        assert_eq!(live_resp.status(), StatusCode::OK);
        let live_report = read_json(live_resp).await;
        assert_eq!(live_report["runtime"], FABUSHI_INTERNAL_RUNTIME);
        assert_eq!(live_report["status"], "completed");
        assert_eq!(live_report["dry_run"], false);
        assert_eq!(live_report["llm_tokens_used"], 0);
        let run_id = live_report["run_id"].as_str().expect("run_id").to_string();
        let trace_stdout = live_report["traces"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t.get("stdout_preview").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            trace_stdout.contains("FABUSHI_SCRIPT_OK:0"),
            "expected real script stdout, got: {trace_stdout}"
        );

        // 6. Runs list & run detail routes resolve cleanly.
        let runs_list = send_req(
            &app,
            Method::GET,
            &format!("/api/v1/fabushi/workflows/{wf_id}/runs?limit=10"),
            Some(&auth),
            None,
        )
        .await;
        assert_eq!(runs_list.status(), StatusCode::OK);
        assert_eq!(read_json(runs_list).await["total"], 2);

        let run_detail = send_req(
            &app,
            Method::GET,
            &format!("/api/v1/fabushi/workflows/runs/{run_id}"),
            Some(&auth),
            None,
        )
        .await;
        assert_eq!(run_detail.status(), StatusCode::OK);
        assert_eq!(read_json(run_detail).await["run_id"], run_id);

        // 7. Pause, resume, update, list, get, delete lifecycle.
        let paused = send_req(
            &app,
            Method::POST,
            &format!("/api/v1/fabushi/workflows/{wf_id}/pause"),
            Some(&auth),
            None,
        )
        .await;
        assert_eq!(paused.status(), StatusCode::OK);
        assert_eq!(read_json(paused).await["enabled"], false);

        let resumed = send_req(
            &app,
            Method::POST,
            &format!("/api/v1/fabushi/workflows/{wf_id}/resume"),
            Some(&auth),
            None,
        )
        .await;
        assert_eq!(resumed.status(), StatusCode::OK);
        assert_eq!(read_json(resumed).await["enabled"], true);

        let updated = send_req(
            &app,
            Method::PUT,
            &format!("/api/v1/fabushi/workflows/{wf_id}"),
            Some(&auth),
            Some(&json!({ "name": "Monthly Tax Pure Script v2" }).to_string()),
        )
        .await;
        assert_eq!(updated.status(), StatusCode::OK);
        let upd_json = read_json(updated).await;
        assert_eq!(upd_json["name"], "Monthly Tax Pure Script v2");
        assert_eq!(upd_json["version"], 2);

        let listed = send_req(&app, Method::GET, "/api/v1/fabushi/workflows", Some(&auth), None).await;
        assert_eq!(listed.status(), StatusCode::OK);
        assert_eq!(read_json(listed).await["total"], 1);

        let fetched = send_req(
            &app,
            Method::GET,
            &format!("/api/v1/fabushi/workflows/{wf_id}"),
            Some(&auth),
            None,
        )
        .await;
        assert_eq!(fetched.status(), StatusCode::OK);
        let fetched_json = read_json(fetched).await;
        assert_eq!(fetched_json["workflow_id"], wf_id);
        assert_eq!(fetched_json["runs"].as_array().unwrap().len(), 2);

        let deleted = send_req(
            &app,
            Method::DELETE,
            &format!("/api/v1/fabushi/workflows/{wf_id}"),
            Some(&auth),
            None,
        )
        .await;
        assert_eq!(deleted.status(), StatusCode::OK);
        assert_eq!(read_json(deleted).await["deleted"], true);
    }

    #[tokio::test]
    async fn workflows_checkpoint_approval_resume_and_unified_cron_history() {
        let state = Arc::new(AppState::new(ServerConfig::default()));
        let app = build_router_with_state(Arc::clone(&state));
        let auth = issue_bearer(&app, "wf_resume_cron_tester").await;

        // 1. Create workflow with Approval gate -> run pauses -> resume completes at 0 tokens.
        let wf_payload = json!({
            "mode": "zero_token_workflow",
            "workflow": {
                "workflow_id": "wf_tax_approval",
                "name": "Tax Approval Gate",
                "version": 1,
                "description": "Pauses for human confirmation before finalizing",
                "nodes": [
                    { "id": "trig", "title": "Schedule", "kind": { "type": "trigger", "source": "schedule" } },
                    { "id": "gate", "title": "Approve Filing", "kind": { "type": "approval", "reason_template": "Confirm monthly filing submission" } },
                    {
                        "id": "finalize",
                        "title": "Emit Receipt",
                        "kind": {
                            "type": "run",
                            "ops": [{
                                "op": "transform",
                                "value": { "submitted": true },
                                "output_key": "receipt"
                            }]
                        }
                    }
                ]
            }
        });
        let created = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/workflows",
            Some(&auth),
            Some(&wf_payload.to_string()),
        )
        .await;
        assert_eq!(created.status(), StatusCode::CREATED);

        let run1 = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/workflows/wf_tax_approval/run",
            Some(&auth),
            None,
        )
        .await;
        assert_eq!(run1.status(), StatusCode::OK);
        let run1_json = read_json(run1).await;
        assert_eq!(run1_json["status"], "paused_for_approval");
        let run_id = run1_json["run_id"].as_str().expect("run_id").to_string();

        let resumed = send_req(
            &app,
            Method::POST,
            &format!("/api/v1/fabushi/workflows/runs/{run_id}/resume"),
            Some(&auth),
            Some(&json!({ "action": "approve", "payload": { "confirmed": true } }).to_string()),
        )
        .await;
        assert_eq!(resumed.status(), StatusCode::OK);
        let resumed_json = read_json(resumed).await;
        assert_eq!(resumed_json["status"], "completed");
        assert_eq!(resumed_json["llm_tokens_used"], 0);

        // 2. Unified `/api/v1/fabushi/cron` creates & runs a zero-token script and persists history.
        let cron_created = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/cron",
            Some(&auth),
            Some(
                &json!({
                    "name": "Cron Pure Script",
                    "schedule": "0 9 1 * *",
                    "timezone": "Asia/Shanghai",
                    "execution_mode": "zero_token_script",
                    "interpreter": "sh",
                    "inline_script": "echo CRON_REAL_SCRIPT_RAN"
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(cron_created.status(), StatusCode::CREATED);
        let cron_json = read_json(cron_created).await;
        let cron_id = cron_json["job_id"].as_str().expect("job_id").to_string();
        assert_eq!(cron_json["execution_mode"], "zero_token_script");

        let cron_list = send_req(&app, Method::GET, "/api/v1/fabushi/cron", Some(&auth), None).await;
        assert_eq!(cron_list.status(), StatusCode::OK);
        let list_json = read_json(cron_list).await;
        assert!(
            list_json["jobs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|j| j["job_id"] == cron_id)
        );

        let cron_run = send_req(
            &app,
            Method::POST,
            &format!("/api/v1/fabushi/cron/{cron_id}/run"),
            Some(&auth),
            None,
        )
        .await;
        assert_eq!(cron_run.status(), StatusCode::OK);
        let run_json = read_json(cron_run).await;
        assert_eq!(run_json["status"], "completed");
        assert_eq!(run_json["llm_tokens_used"], 0);
        assert!(
            run_json["response_text"]
                .as_str()
                .unwrap_or("")
                .contains("CRON_REAL_SCRIPT_RAN")
        );

        // 3. History endpoint works on canonical `/api/v1/fabushi/cron/{id}/history`
        //    AND legacy `/api/v1/hermes/cron/{id}/history` with `Deprecation: true`.
        let hist = send_req(
            &app,
            Method::GET,
            &format!("/api/v1/fabushi/cron/{cron_id}/history"),
            Some(&auth),
            None,
        )
        .await;
        assert_eq!(hist.status(), StatusCode::OK);
        assert_eq!(read_json(hist).await["total"], 1);

        let legacy_hist = send_req(
            &app,
            Method::GET,
            &format!("/api/v1/hermes/cron/{cron_id}/history"),
            Some(&auth),
            None,
        )
        .await;
        assert_eq!(legacy_hist.status(), StatusCode::OK);
        assert_eq!(
            legacy_hist
                .headers()
                .get("deprecation")
                .and_then(|v| v.to_str().ok()),
            Some("true")
        );
    }

    async fn issue_bearer_with_uid(app: &Router, username: &str) -> (String, u64) {
        let payload = json!({
            "username": username,
            "password": "StrongPassword!2026",
            "first_name": "Workflow",
            "device_name": "wf-api-test",
            "auto_welcome": false
        })
        .to_string();
        let resp = send_req(
            app,
            Method::POST,
            "/api/v1/auth/register",
            None,
            Some(&payload),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body = read_json(resp).await;
        let tok = body["token"].as_str().expect("bearer token").to_string();
        let uid = body["user_id"].as_u64().expect("user_id");
        (format!("Bearer {tok}"), uid)
    }

    struct TestRouteComputerBackend;

    #[async_trait::async_trait]
    impl fabushi_harness::WorkflowComputerBackend for TestRouteComputerBackend {
        async fn run_computer_script(
            &self,
            req: &fabushi_harness::ComputerRunRequest,
        ) -> Result<fabushi_harness::ComputerRunOutcome, String> {
            Ok(fabushi_harness::ComputerRunOutcome::completed(
                json!({
                    "summary": format!(
                        "ROUTE_COMPUTER_OK:{}:steps={}:dry={}",
                        req.app.name,
                        req.app.steps.len(),
                        req.dry_run
                    )
                }),
                vec![json!({ "ok": true, "app": req.app.target_app })],
                None,
            ))
        }
    }

    struct TestRouteAiDriver;

    #[async_trait::async_trait]
    impl fabushi_harness::WorkflowAiDriver for TestRouteAiDriver {
        async fn run_ai_step(
            &self,
            prompt: &str,
            _model: Option<&str>,
            _max_tokens: Option<u32>,
        ) -> Result<fabushi_harness::AiStepOutcome, String> {
            Ok(fabushi_harness::AiStepOutcome {
                output: json!({ "response_text": format!("ROUTE_AI_OK:{prompt}") }),
                tokens_used: 29,
            })
        }

        async fn run_ai_step_with_request(
            &self,
            req: &fabushi_harness::AiStepRequest,
        ) -> Result<fabushi_harness::AiStepOutcome, String> {
            if req.dry_run {
                return Ok(fabushi_harness::AiStepOutcome {
                    output: json!({
                        "dry_run": true,
                        "response_text": format!("ROUTE_AI_DRY:{}", req.prompt),
                    }),
                    tokens_used: 0,
                });
            }
            Ok(fabushi_harness::AiStepOutcome {
                output: json!({
                    "response_text": format!(
                        "ROUTE_AI_LIVE:{}:uid={:?}:chat={:?}",
                        req.prompt, req.owner_user_id, req.target_chat_id
                    )
                }),
                tokens_used: 55,
            })
        }

        async fn propose_self_heal_patch(
            &self,
            _workflow: &DurableWorkflow,
            _failed_node: &fabushi_harness::FlowNode,
            _error_summary: &str,
        ) -> Result<fabushi_harness::SelfHealPatchProposal, String> {
            Err("not used in test".to_string())
        }
    }

    #[tokio::test]
    async fn workflows_multi_tenant_isolation_and_proactive_chat_delivery_fail_closed() {
        let state = Arc::new(AppState::new(ServerConfig::default()));
        let app = build_router_with_state(Arc::clone(&state));
        assert!(
            state.harness.workflow_service().has_event_sink(),
            "AppState must wire ServerWorkflowEventSink onto FabushiWorkflowService"
        );

        let (auth_a, uid_a) = issue_bearer_with_uid(&app, "wf_tenant_alpha").await;
        let (auth_b, uid_b) = issue_bearer_with_uid(&app, "wf_tenant_beta").await;
        let chat_a = state
            .db
            .create_chat_with_creator(
                UserId(uid_a),
                "Alpha Private Room",
                &[UserId(uid_a)],
                Utc::now().timestamp_millis(),
            )
            .expect("create chat_a");

        // 1. User A creates a workflow bound to chat_a with delay_secs -> OnceAt & deliver_to_chat=true.
        let created = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/workflows",
            Some(&auth_a),
            Some(
                &json!({
                    "name": "Alpha Delivery Script",
                    "mode": "script",
                    "interpreter": "sh",
                    "inline_script": "echo ALPHA_PROACTIVE_DELIVERY_PAYLOAD",
                    "delay_secs": 90,
                    "target_chat_id": chat_a.chat_id.0,
                    "deliver_to_chat": true
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(created.status(), StatusCode::CREATED);
        let created_json = read_json(created).await;
        let wf_id = created_json["workflow_id"]
            .as_str()
            .expect("workflow_id")
            .to_string();
        assert_eq!(created_json["target_chat_id"], chat_a.chat_id.0);
        assert_eq!(created_json["deliver_to_chat"], true);
        assert_eq!(created_json["schedule"]["kind"], "once_at");

        // 2. Tenant B is strictly blocked on every route and cannot target Alpha's chat or spoof Alpha's core scope.
        let list_b = send_req(&app, Method::GET, "/api/v1/fabushi/workflows", Some(&auth_b), None).await;
        assert_eq!(list_b.status(), StatusCode::OK);
        assert_eq!(read_json(list_b).await["total"], 0);

        for (method, uri) in [
            (Method::GET, format!("/api/v1/fabushi/workflows/{wf_id}")),
            (Method::PUT, format!("/api/v1/fabushi/workflows/{wf_id}")),
            (Method::POST, format!("/api/v1/fabushi/workflows/{wf_id}/run")),
            (Method::POST, format!("/api/v1/fabushi/workflows/{wf_id}/pause")),
            (Method::POST, format!("/api/v1/fabushi/workflows/{wf_id}/resume")),
            (Method::DELETE, format!("/api/v1/fabushi/workflows/{wf_id}")),
        ] {
            let body = if method == Method::PUT {
                Some(r#"{"name":"Hijacked"}"#)
            } else {
                None
            };
            let resp = send_req(&app, method, &uri, Some(&auth_b), body).await;
            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "expected 403 for {uri}");
        }

        let cross_chat = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/workflows",
            Some(&auth_b),
            Some(
                &json!({
                    "name": "Cross-Tenant Chat Attempt",
                    "mode": "script",
                    "interpreter": "sh",
                    "inline_script": "echo NOPE",
                    "target_chat_id": chat_a.chat_id.0,
                    "deliver_to_chat": true
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(cross_chat.status(), StatusCode::FORBIDDEN);

        let spoof_scope = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/workflows",
            Some(&auth_b),
            Some(
                &json!({
                    "name": "Spoofed User Scope",
                    "owner_bot_id": format!("user_{uid_a}_core"),
                    "mode": "script",
                    "interpreter": "sh",
                    "inline_script": "echo NOPE"
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(spoof_scope.status(), StatusCode::FORBIDDEN);

        // 3. Dry-run MUST NOT emit a proactive message to chat_a.
        let dry_resp = send_req(
            &app,
            Method::POST,
            &format!("/api/v1/fabushi/workflows/{wf_id}/run"),
            Some(&auth_a),
            Some(&json!({ "dry_run": true }).to_string()),
        )
        .await;
        assert_eq!(dry_resp.status(), StatusCode::OK);
        let msgs_after_dry = state
            .db
            .list_messages(chat_a.chat_id, None, 20)
            .expect("list messages");
        assert_eq!(msgs_after_dry.len(), 0);

        // 4. Live run emits real proactive delivery into chat_a.
        let live_resp = send_req(
            &app,
            Method::POST,
            &format!("/api/v1/fabushi/workflows/{wf_id}/run"),
            Some(&auth_a),
            None,
        )
        .await;
        assert_eq!(live_resp.status(), StatusCode::OK);
        let msgs_after_live = state
            .db
            .list_messages(chat_a.chat_id, None, 20)
            .expect("list messages");
        assert_eq!(msgs_after_live.len(), 1);
        assert!(
            msgs_after_live[0]
                .content_json
                .contains("ALPHA_PROACTIVE_DELIVERY_PAYLOAD"),
            "expected delivered output in chat_a, got: {}",
            msgs_after_live[0].content_json
        );

        // 5. Defense-in-depth: even if an unauthorized or unowned workflow exists directly in
        //    FabushiWorkflowService targeting chat_a, ServerWorkflowEventSink blocks delivery fail-closed.
        let svc = state.harness.workflow_service();
        let unauth_rec = svc
            .create_quick_script_workflow(QuickScriptWorkflowRequest {
                workflow_id: Some("wf_bypass_tenant_b".to_string()),
                name: "Unauthorized Tenant B Delivery".to_string(),
                description: String::new(),
                owner_bot_id: None,
                owner_user_id: Some(uid_b.to_string()),
                target_chat_id: Some(chat_a.chat_id.0),
                deliver_to_chat: true,
                interpreter: Some("sh".to_string()),
                inline_script: Some("echo SHOULD_NEVER_DELIVER_B".to_string()),
                program: None,
                args: Vec::new(),
                cwd: None,
                env: BTreeMap::new(),
                timeout_secs: None,
                schedule: None,
                misfire_policy: MisfirePolicy::default(),
                enabled: true,
            })
            .expect("direct insert");
        let _ = svc
            .run_workflow_now(&unauth_rec.workflow_id, false, Value::Null)
            .await
            .expect("run unauth workflow");

        let unowned_rec = svc
            .create_quick_script_workflow(QuickScriptWorkflowRequest {
                workflow_id: Some("wf_unowned_delivery".to_string()),
                name: "Unowned Delivery".to_string(),
                description: String::new(),
                owner_bot_id: None,
                owner_user_id: None,
                target_chat_id: Some(chat_a.chat_id.0),
                deliver_to_chat: true,
                interpreter: Some("sh".to_string()),
                inline_script: Some("echo SHOULD_NEVER_DELIVER_UNOWNED".to_string()),
                program: None,
                args: Vec::new(),
                cwd: None,
                env: BTreeMap::new(),
                timeout_secs: None,
                schedule: None,
                misfire_policy: MisfirePolicy::default(),
                enabled: true,
            })
            .expect("direct insert unowned");
        let _ = svc
            .run_workflow_now(&unowned_rec.workflow_id, false, Value::Null)
            .await
            .expect("run unowned workflow");

        let msgs_after_blocked = state
            .db
            .list_messages(chat_a.chat_id, None, 20)
            .expect("list messages");
        assert_eq!(
            msgs_after_blocked.len(),
            1,
            "unauthorized/unowned workflow events must be blocked fail-closed from chat_a"
        );
    }

    #[tokio::test]
    async fn workflows_computer_script_distill_and_ai_prompt_end_to_end() {
        let state = Arc::new(AppState::new(ServerConfig::default()));
        state
            .harness
            .workflow_service()
            .set_computer_backend(Arc::new(TestRouteComputerBackend));
        state
            .harness
            .workflow_service()
            .set_ai_driver(Arc::new(TestRouteAiDriver));
        let app = build_router_with_state(Arc::clone(&state));
        let (auth, uid) = issue_bearer_with_uid(&app, "wf_v234_poweruser").await;
        let chat = state
            .db
            .create_chat_with_creator(
                UserId(uid),
                "Poweruser Automation Chat",
                &[UserId(uid)],
                Utc::now().timestamp_millis(),
            )
            .expect("create chat");

        // 1. Create & run 0-token `computer_script` workflow with `delay_secs`.
        let comp_created = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/workflows",
            Some(&auth),
            Some(
                &json!({
                    "name": "Desktop Invoice Export",
                    "mode": "computer_script",
                    "target_app": "Numbers",
                    "delay_secs": 60,
                    "computer_steps": [
                        { "kind": "launch_app", "app_name": "Numbers" },
                        { "kind": "hotkey", "keys": ["cmd", "e"] }
                    ]
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(comp_created.status(), StatusCode::CREATED);
        let comp_json = read_json(comp_created).await;
        let comp_id = comp_json["workflow_id"].as_str().unwrap().to_string();
        assert_eq!(comp_json["zero_token"], true);
        assert_eq!(comp_json["has_computer_script"], true);
        assert_eq!(comp_json["schedule"]["kind"], "once_at");

        let comp_run = send_req(
            &app,
            Method::POST,
            &format!("/api/v1/fabushi/workflows/{comp_id}/run"),
            Some(&auth),
            None,
        )
        .await;
        assert_eq!(comp_run.status(), StatusCode::OK);
        let comp_report = read_json(comp_run).await;
        assert_eq!(comp_report["status"], "completed");
        assert_eq!(comp_report["llm_tokens_used"], 0);

        // 2. Distill a multi-segment (Computer + Script) 0-token workflow with save=true & dry_run=true.
        let distilled = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/workflows/distill",
            Some(&auth),
            Some(
                &json!({
                    "name": "Distilled App + Script Pipeline",
                    "target_app": "Finder",
                    "computer_steps": [
                        { "kind": "focus_app", "app_name": "Finder" }
                    ],
                    "interpreter": "sh",
                    "inline_script": "echo DISTILLED_PIPE_OK",
                    "delay_secs": 180,
                    "save": true,
                    "dry_run": true
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(distilled.status(), StatusCode::CREATED);
        let dist_json = read_json(distilled).await;
        assert_eq!(dist_json["distilled"], true);
        assert_eq!(dist_json["saved"], true);
        assert_eq!(dist_json["zero_token"], true);
        assert_eq!(dist_json["has_computer"], true);
        assert_eq!(dist_json["has_script"], true);
        assert_eq!(dist_json["dry_run_report"]["status"], "completed");
        assert_eq!(dist_json["dry_run_report"]["llm_tokens_used"], 0);
        assert_eq!(dist_json["record"]["schedule"]["kind"], "once_at");

        // 3. Create & run `ai_prompt` workflow via `/api/v1/fabushi/cron` with delay_secs & chat delivery.
        let ai_created = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/cron",
            Some(&auth),
            Some(
                &json!({
                    "name": "One-Shot AI Reminder",
                    "prompt": "Prepare standup highlights",
                    "delay_secs": 30,
                    "target_chat_id": chat.chat_id.0,
                    "deliver_to_chat": true
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(ai_created.status(), StatusCode::CREATED);
        let ai_json = read_json(ai_created).await;
        let ai_id = ai_json["job_id"].as_str().unwrap().to_string();
        assert_eq!(ai_json["execution_mode"], "ai_prompt");
        assert_eq!(ai_json["has_ai_step"], true);
        assert_eq!(ai_json["target_chat_id"], chat.chat_id.0);
        assert_eq!(ai_json["deliver_to_chat"], true);
        assert_eq!(ai_json["schedule_spec"]["kind"], "once_at");

        let ai_run = send_req(
            &app,
            Method::POST,
            &format!("/api/v1/fabushi/cron/{ai_id}/run"),
            Some(&auth),
            None,
        )
        .await;
        assert_eq!(ai_run.status(), StatusCode::OK);
        let ai_report = read_json(ai_run).await;
        assert_eq!(ai_report["status"], "completed");
        assert_eq!(ai_report["llm_tokens_used"], 55);
        assert!(
            ai_report["response_text"]
                .as_str()
                .unwrap_or("")
                .contains("ROUTE_AI_LIVE:Prepare standup highlights")
        );

        let delivered = state
            .db
            .list_messages(chat.chat_id, None, 20)
            .expect("list chat messages");
        assert_eq!(delivered.len(), 1);
        assert!(
            delivered[0]
                .content_json
                .contains("ROUTE_AI_LIVE:Prepare standup highlights")
        );
    }

    #[tokio::test]
    async fn workflows_package_kv_and_skipped_takeover_routes_enforced_per_tenant() {
        let state = Arc::new(AppState::new(ServerConfig::default()));
        let app = build_router_with_state(Arc::clone(&state));

        let auth_a = issue_bearer(&app, "wf_pkg_owner").await;
        let auth_b = issue_bearer(&app, "wf_pkg_intruder").await;

        // 1. Create an exit-10 no-op script workflow.
        let created = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/workflows",
            Some(&auth_a),
            Some(
                &json!({
                    "workflow_id": "wf_srv_skip",
                    "name": "Server Skip Watcher",
                    "mode": "script",
                    "interpreter": "sh",
                    "inline_script": "printf '{\"status\":\"skipped\",\"summary\":\"up to date\",\"notify\":false}' > \"$FABUSHI_OUTPUT\"; exit 10",
                    "schedule_cron": "0 8 * * *",
                    "timezone": "Asia/Shanghai"
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(created.status(), StatusCode::CREATED);

        // 2. Run it and verify Skipped status + history DTO.
        let run_resp = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/workflows/wf_srv_skip/run",
            Some(&auth_a),
            Some(&json!({}).to_string()),
        )
        .await;
        assert_eq!(run_resp.status(), StatusCode::OK);
        let run_val = read_json(run_resp).await;
        assert_eq!(run_val["status"], "skipped");
        assert_eq!(run_val["skipped"], true);
        assert_eq!(run_val["needs_takeover"], false);

        let runs_resp = send_req(
            &app,
            Method::GET,
            "/api/v1/fabushi/workflows/wf_srv_skip/runs",
            Some(&auth_a),
            None,
        )
        .await;
        assert_eq!(runs_resp.status(), StatusCode::OK);
        let runs_val = read_json(runs_resp).await;
        assert_eq!(runs_val["history"][0]["status"], "skipped");
        assert_eq!(runs_val["history"][0]["skipped"], true);

        // 3. Export as standard .zip plugin (JSON base64 + raw application/zip).
        let pkg_json_resp = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/workflows/wf_srv_skip/package",
            Some(&auth_a),
            Some(
                &json!({
                    "ui_html": "<!doctype html><html><body><h1>Skip Watcher</h1></body></html>"
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(pkg_json_resp.status(), StatusCode::OK);
        let pkg_json = read_json(pkg_json_resp).await;
        assert_eq!(pkg_json["has_ui"], true);
        assert_eq!(pkg_json["requires_desktop"], true);
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(pkg_json["zip_base64"].as_str().expect("zip_base64"))
            .expect("decode base64 zip");
        let policy = fabushi_harness::apps::FappVerificationPolicy::default().allow_local_dev(true);
        let normalized = fabushi_harness::apps::normalize_plugin_archive_for_local_install(
            &decoded,
            Some("wf_srv_skip.zip"),
            &policy,
        )
        .expect("server exported .zip must normalize cleanly");
        assert!(normalized.has_zero_token_automations);
        assert!(normalized.has_plugin_ui());

        let pkg_zip_resp = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/workflows/wf_srv_skip/package?format=zip",
            Some(&auth_a),
            None,
        )
        .await;
        assert_eq!(pkg_zip_resp.status(), StatusCode::OK);
        assert_eq!(
            pkg_zip_resp
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/zip")
        );
        let raw_bytes = axum::body::to_bytes(pkg_zip_resp.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap();
        assert!(raw_bytes.starts_with(b"PK\x03\x04"));

        // 4. Cross-tenant package & KV access must be Forbidden (403).
        let forbidden_pkg = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/workflows/wf_srv_skip/package",
            Some(&auth_b),
            None,
        )
        .await;
        assert_eq!(forbidden_pkg.status(), StatusCode::FORBIDDEN);

        let kv_put = send_req(
            &app,
            Method::PUT,
            "/api/v1/fabushi/workflows/wf_srv_skip/kv/cursor",
            Some(&auth_a),
            Some(&json!({ "value": { "seq": 42 } }).to_string()),
        )
        .await;
        assert_eq!(kv_put.status(), StatusCode::OK);

        let kv_get = send_req(
            &app,
            Method::GET,
            "/api/v1/fabushi/workflows/wf_srv_skip/kv/cursor",
            Some(&auth_a),
            None,
        )
        .await;
        assert_eq!(kv_get.status(), StatusCode::OK);
        let kv_val = read_json(kv_get).await;
        assert_eq!(kv_val["found"], true);
        assert_eq!(kv_val["value"]["seq"], 42);

        let forbidden_kv = send_req(
            &app,
            Method::GET,
            "/api/v1/fabushi/workflows/wf_srv_skip/kv/cursor",
            Some(&auth_b),
            None,
        )
        .await;
        assert_eq!(forbidden_kv.status(), StatusCode::FORBIDDEN);
    }
}
