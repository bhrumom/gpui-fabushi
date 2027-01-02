//! Pure workflow payload-parsing and DTO-formatting helpers shared between
//! `fabushi_server_db::agentic_store` (`cron_op`) and `fabushi_server::routes::{fabushi_workflows, hermes}`.

use std::collections::BTreeMap;

use bot_browser::script_app::{AutomationScriptApp, ScriptStep};
use chrono::Utc;
use fabushi_harness::{
    ComputerParameter, ComputerScriptApp, ComputerStep, CreateWorkflowInput, DurableWorkflow,
    FABUSHI_INTERNAL_RUNTIME, FabushiWorkflowService, FlowNodeKind, MisfirePolicy,
    QuickBrowserWorkflowRequest, QuickComputerWorkflowRequest, QuickScriptWorkflowRequest,
    ResumeDecision, ScheduleSpec, UpdateWorkflowInput, WorkflowExecutionMode, WorkflowRecord,
    WorkflowRunReport, WorkflowRunState, WorkflowRunStatus, WorkflowServiceError,
    distill_computer_steps_to_app, format_schedule_timestamp, summarize_workflow_report,
};
use serde_json::{Map, Value, json};
use uuid::Uuid;

fn parse_delay_secs_value(v: &Value) -> Result<ScheduleSpec, String> {
    let secs = v
        .as_i64()
        .ok_or_else(|| "`delay_secs` must be a positive integer".to_string())?;
    if secs <= 0 {
        return Err("`delay_secs` must be > 0".to_string());
    }
    Ok(ScheduleSpec::after_secs(secs as u64))
}

pub fn parse_schedule_from_value(payload: &Value) -> Result<Option<ScheduleSpec>, String> {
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

pub fn parse_target_chat_id_patch(payload: &Value) -> Result<Option<Option<i64>>, String> {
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

pub fn parse_deliver_to_chat_opt(payload: &Value) -> Result<Option<bool>, String> {
    match payload.get("deliver_to_chat") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_bool()
            .map(|b| Ok(Some(b)))
            .unwrap_or_else(|| Err("`deliver_to_chat` must be a boolean".to_string())),
    }
}

pub fn parse_misfire_from_value(payload: &Value) -> Result<MisfirePolicy, String> {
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

pub fn parse_string_vec(val: Option<&Value>) -> Result<Vec<String>, String> {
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

pub fn parse_string_map(val: Option<&Value>) -> Result<BTreeMap<String, String>, String> {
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

pub fn parse_computer_app_from_value(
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

pub fn parse_browser_app_from_value(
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
pub fn payload_is_workflow_backed(payload: &Value) -> bool {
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
pub fn build_validation_target_from_json(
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
pub fn create_workflow_from_json(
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

pub fn parse_owner_bot_id_patch(payload: &Value) -> Result<Option<Option<String>>, String> {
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

pub fn build_update_input_from_json(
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

pub fn parse_resume_decision(payload: &Value) -> Result<ResumeDecision, String> {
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

pub fn schedule_expression_and_tz(spec: Option<&ScheduleSpec>) -> (String, Option<String>) {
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

pub fn compute_next_run_info(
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

pub fn workflow_record_to_dto(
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

pub fn workflow_record_to_cron_dto(
    svc: &FabushiWorkflowService,
    rec: &WorkflowRecord,
) -> Value {
    let (schedule_str, timezone) = schedule_expression_and_tz(rec.schedule.as_ref());
    let (next_run_ms, next_run_formatted) = compute_next_run_info(svc, rec);
    let bot_id = rec.owner_bot_id.as_deref().and_then(crate::shared_helpers::parse_bot_id_str_u64);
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

pub fn summarize_run_report(report: &WorkflowRunReport) -> String {
    summarize_workflow_report(report)
}

pub fn summarize_run_state(run: &WorkflowRunState) -> String {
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

pub fn workflow_run_state_to_history_dto(run: &WorkflowRunState) -> Value {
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

