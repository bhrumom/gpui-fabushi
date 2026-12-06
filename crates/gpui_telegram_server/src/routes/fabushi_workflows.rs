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
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use bot_browser::script_app::{AutomationScriptApp, ScriptStep};
use chrono::Utc;
use fabushi_harness::{
    CreateWorkflowInput, DurableWorkflow, FABUSHI_INTERNAL_RUNTIME, FabushiWorkflowService,
    MisfirePolicy, QuickBrowserWorkflowRequest, QuickScriptWorkflowRequest, ResumeDecision,
    ScheduleSpec, SchedulerError, UpdateWorkflowInput, WorkflowEngineError, WorkflowExecutionMode,
    WorkflowRecord, WorkflowRunReport, WorkflowRunState, WorkflowServiceError,
    format_schedule_timestamp,
};
use gpui_telegram_core::types::UserId;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::routes::hermes::{caller_is_admin, caller_owns_bot_or_admin, parse_bot_id_str_u64};
use crate::routes::{err_resp, err_resp_with_hint, parse_json_object};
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
                "Invalid `schedule` object: expected `kind` (`cron`|`interval`|`once_at`) or `expression`"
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

    if let Some(run_at_ms) = payload.get("run_at_ms").and_then(Value::as_i64) {
        return Ok(Some(ScheduleSpec::OnceAt { run_at_ms }));
    }

    Ok(None)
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

fn parse_mode_str(raw: &str) -> Option<(WorkflowExecutionMode, bool)> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower == "browser_script" || lower == "browser" {
        return Some((WorkflowExecutionMode::ZeroTokenWorkflow, true));
    }
    WorkflowExecutionMode::parse(&lower).map(|m| (m, false))
}

/// Returns `true` when an incoming `/cron` or `cron_op` payload specifies a zero-token script,
/// browser script, or durable workflow rather than a legacy LLM-prompt-only cron job.
pub(crate) fn payload_is_workflow_backed(payload: &Value) -> bool {
    if let Some(raw_mode) = payload
        .get("execution_mode")
        .or_else(|| payload.get("mode"))
        .and_then(Value::as_str)
    {
        if let Some((mode, is_browser)) = parse_mode_str(raw_mode) {
            if is_browser || mode != WorkflowExecutionMode::AiPrompt {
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
        "browser_app",
        "browser_steps",
        "app",
        "nodes",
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
/// supported API payload (full `DurableWorkflow`, quick script, or quick browser script).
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
                    "Invalid workflow mode '{s}' (expected script|zero_token_script|browser_script|workflow|zero_token_workflow|hybrid_workflow|ai_prompt)"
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

    Err("Missing workflow definition: provide `workflow`/`workflow_json`, `inline_script`/`script_program`, or `browser_app`/`browser_steps`".to_string())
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
                    "Invalid workflow mode '{s}' (expected script|zero_token_script|browser_script|workflow|zero_token_workflow|hybrid_workflow|ai_prompt)"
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
            mode,
            workflow: wf,
            schedule,
            misfire_policy,
            enabled,
        });
    }

    let name = requested_name.ok_or_else(|| {
        WorkflowServiceError::Validation("Missing required `name` for workflow".to_string())
    })?;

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

    Err(WorkflowServiceError::Validation(
        "Missing workflow definition: provide `workflow`/`workflow_json`, `inline_script`/`script_program`, or `browser_app`/`browser_steps`"
            .to_string(),
    ))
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
    json!({
        "job_id": rec.workflow_id,
        "id": rec.workflow_id,
        "workflow_id": rec.workflow_id,
        "name": rec.name,
        "description": rec.description,
        "schedule": schedule_str,
        "schedule_spec": rec.schedule,
        "timezone": timezone,
        "prompt": rec.description,
        "execution_mode": rec.mode.as_str(),
        "mode": rec.mode.as_str(),
        "runtime": FABUSHI_INTERNAL_RUNTIME,
        "chat_id": Value::Null,
        "bot_id": bot_id,
        "enabled": rec.enabled,
        "version": rec.version,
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
    if let Some(ref err) = report.error {
        return format!("Failed: {err}");
    }
    if let Some(ref takeover) = report.pending_takeover {
        return format!("Paused for takeover: {}", takeover.reason);
    }
    if let Some(ref reason) = report.pending_approval_reason {
        return format!("Paused for approval: {reason}");
    }
    for trace in report.traces.iter().rev() {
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
        if let Some(ref out) = trace.output {
            if let Some(s) = out.as_str() {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
        }
    }
    if report.dry_run {
        format!(
            "Dry-run {} ({} steps, {} LLM tokens)",
            report.status.as_str(),
            report.steps_executed,
            report.llm_tokens_used
        )
    } else {
        format!(
            "{} ({} steps, {} LLM tokens)",
            report.status.as_str(),
            report.steps_executed,
            report.llm_tokens_used
        )
    }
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
        if owner_bot.starts_with(&format!("user_{}_", user_id.0)) {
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
            "Use 5-field cron (`0 9 1 * *`), macro (`@monthly`, `@daily`), `@every <dur>`, and valid IANA timezone (`Asia/Shanghai`, `UTC`).",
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
    let owner_bot_id = payload
        .get("owner_bot_id")
        .or_else(|| payload.get("bot_id"))
        .and_then(|v| {
            v.as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| v.as_u64().filter(|n| *n > 0).map(|n| n.to_string()))
        });
    if let Some(ref bot_str) = owner_bot_id {
        if let Some(bid) = parse_bot_id_str_u64(bot_str) {
            if let Err(resp) = caller_owns_bot_or_admin(&state, auth.user_id, bid) {
                return resp;
            }
        }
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
        Ok(report) => (StatusCode::OK, Json(report)).into_response(),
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
        Ok(runs) => (
            StatusCode::OK,
            Json(json!({
                "workflow_id": workflow_id,
                "runs": runs,
                "total": runs.len(),
            })),
        )
            .into_response(),
        Err(e) => map_workflow_service_err(e),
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
    } else if !caller_is_admin(&state, auth.user_id) {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Only the workflow owner or server admin can inspect this run",
        );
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
                "Provide a valid `workflow` JSON, `inline_script`/`script_program`, or `browser_app`/`browser_steps`.",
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
                "Missing required `schedule`, `expression`, or `cron` field",
                "Pass e.g. `{\"expression\": \"0 9 1 * *\", \"timezone\": \"Asia/Shanghai\", \"count\": 5}`.",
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
}
