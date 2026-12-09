//! Production Desktop workflow & routine executors bridging `FabushiBotFusionRuntime`
//! (Workflows Studio & Bot Inspector Routines) directly to Layer-1 `FabushiWorkflowService`
//! and `DurableWorkflowEngine`.
//!
//! Eliminates all `"unavailable"` / `routine_executor_unavailable` dead-ends in Desktop while
//! preserving strict zero-token execution for pure scripts, HTTP fetches, and internal browser
//! script workflows.

use std::collections::BTreeMap;
use std::sync::Arc;

use bot_browser::script_app::{AutomationScriptApp, SCRIPT_APP_SCHEMA_VERSION, ScriptStep};
use fabushi_harness::scheduler::{MisfirePolicy, ScheduleSpec};
use fabushi_harness::workflows::{
    BrowserExecutionTarget, COMPUTER_SCRIPT_SCHEMA_VERSION, ComputerScriptApp, ComputerStep,
    CreateWorkflowInput, DurableWorkflow, ExecutionSurface, FABUSHI_INTERNAL_RUNTIME,
    FabushiWorkflowService, FlowNode, FlowNodeKind, RunOp, SelfHealPolicy, UpdateWorkflowInput,
    WorkflowExecutionMode, WorkflowRecord, WorkflowRunOptions, WorkflowRunReport,
    WorkflowRunStatus,
};
use fabushi_ui_specs::contracts::routines::{
    RoutineIntervalUnit, RoutineMissedPolicy, RoutineRunPlace, RoutineSchedule,
};
use fabushi_ui_specs::contracts::workflows::{
    WorkflowFieldValue, WorkflowGraph, WorkflowNode, WorkflowNodeKind,
};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::views::app_shell::bot_fusion_runtime::{
    FusionRoutineRecord, RoutineRunOutcome, RoutineRunRequest, RoutineStepExecutor,
    WorkflowStepExecutor,
};

/// Prefix used inside step output/error messages when a browser or approval checkpoint paused
/// an underlying `FabushiWorkflowService` run so Workflows Studio HUD can render a Resume button.
pub const CHECKPOINT_MARKER_PREFIX: &str = "checkpoint_paused:";

fn block_on_workflow_future<F, T>(handle: &tokio::runtime::Handle, fut: F) -> T
where
    F: std::future::Future<Output = T> + Send,
    T: Send,
{
    if handle.runtime_flavor() != tokio::runtime::RuntimeFlavor::MultiThread {
        return std::thread::scope(|s| {
            s.spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("build workflow executor bridge tokio runtime");
                rt.block_on(fut)
            })
            .join()
            .expect("workflow executor bridge thread panicked")
        });
    }
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|s| {
            s.spawn(move || handle.block_on(fut))
                .join()
                .expect("workflow executor bridge thread panicked")
        })
    } else {
        handle.block_on(fut)
    }
}

fn node_field_str<'a>(node: &'a WorkflowNode, key: &str) -> Option<&'a str> {
    match node.fields.get(key)? {
        WorkflowFieldValue::Text(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        }
        _ => None,
    }
}

fn node_field_bool(node: &WorkflowNode, key: &str, default: bool) -> bool {
    match node.fields.get(key) {
        Some(WorkflowFieldValue::Bool(b)) => *b,
        Some(WorkflowFieldValue::Text(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => true,
            "false" | "0" | "no" => false,
            _ => default,
        },
        _ => default,
    }
}

fn is_dry_run_payload(payload: Option<&str>) -> bool {
    let Some(raw) = payload else {
        return false;
    };
    raw.contains("[dry_run]") || raw.contains("\"dry_run\":true")
}

fn format_report_preview(report: &WorkflowRunReport) -> String {
    let mode_tag = if report.dry_run { "Dry-Run" } else { "Live" };
    let mut lines = vec![format!(
        "[{} · {} · {} Token · {}ms]",
        report.runtime, mode_tag, report.llm_tokens_used, report.duration_ms
    )];
    for trace in &report.traces {
        if trace.node_kind == "trigger" {
            continue;
        }
        let mut detail = Vec::new();
        if let Some(code) = trace.exit_code {
            detail.push(format!("exit={code}"));
        }
        if let Some(ref stdout) = trace.stdout_preview {
            let trimmed = stdout.trim();
            if !trimmed.is_empty() {
                detail.push(trimmed.to_string());
            }
        } else if let Some(ref out) = trace.output {
            let rendered = match out {
                Value::String(s) => s.clone(),
                Value::Object(map) => map
                    .get("response_text")
                    .or_else(|| map.get("response"))
                    .or_else(|| map.get("text"))
                    .or_else(|| map.get("summary"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| out.to_string()),
                other => other.to_string(),
            };
            let trimmed = rendered.trim();
            if !trimmed.is_empty() {
                let clipped: String = trimmed.chars().take(480).collect();
                detail.push(clipped);
            }
        }
        if let Some(ref stderr) = trace.stderr_preview {
            let trimmed = stderr.trim();
            if !trimmed.is_empty() {
                detail.push(format!("stderr: {trimmed}"));
            }
        }
        if let Some(ref shot) = trace.screenshot_path {
            detail.push(format!("screenshot: {shot}"));
        }
        if let Some(ref err) = trace.error {
            detail.push(format!("error: {err}"));
        }
        if detail.is_empty() {
            lines.push(format!("{}: {}", trace.node_id, trace.status));
        } else {
            lines.push(format!(
                "{} ({}): {}",
                trace.node_id,
                trace.status,
                detail.join(" · ")
            ));
        }
    }
    lines.join("\n")
}

fn build_browser_app_from_node(node: &WorkflowNode) -> Result<AutomationScriptApp, String> {
    if let Some(raw_app) = node_field_str(node, "browser_app_json") {
        return serde_json::from_str::<AutomationScriptApp>(raw_app)
            .map_err(|e| format!("invalid browser_app_json on node '{}': {e}", node.id));
    }

    let steps: Vec<ScriptStep> = if let Some(raw_steps) = node_field_str(node, "browser_steps_json")
    {
        serde_json::from_str::<Vec<ScriptStep>>(raw_steps)
            .map_err(|e| format!("invalid browser_steps_json on node '{}': {e}", node.id))?
    } else if let Some(url) = node_field_str(node, "browser_url")
        .or_else(|| node_field_str(node, "url"))
        .or_else(|| {
            node_field_str(node, "op")
                .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
        })
    {
        vec![
            ScriptStep::Navigate {
                url_template: url.to_string(),
            },
            ScriptStep::Screenshot {
                name: Some(format!("node_{}", node.id)),
                full_page: Some(false),
            },
        ]
    } else {
        return Err(format!(
            "browser_script node '{}' requires browser_url, browser_steps_json, or browser_app_json",
            node.id
        ));
    };

    if steps.is_empty() {
        return Err(format!(
            "browser_script node '{}' has zero browser steps",
            node.id
        ));
    }

    let target_domains = steps
        .iter()
        .find_map(|s| match s {
            ScriptStep::Navigate { url_template } => {
                bot_browser::NormalizedOrigin::parse(url_template)
                    .ok()
                    .map(|o| o.host().to_string())
            }
            _ => None,
        })
        .into_iter()
        .collect();

    let slug = node
        .id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>();

    Ok(AutomationScriptApp {
        schema_version: SCRIPT_APP_SCHEMA_VERSION,
        app_id: format!("wfnode_{}", node.id),
        slug: if slug.is_empty() {
            "browser-workflow".to_string()
        } else {
            slug
        },
        name: node_field_str(node, "title")
            .unwrap_or(&node.id)
            .to_string(),
        version: "1.0.0".to_string(),
        description: "Desktop Workflows Studio browser script node".to_string(),
        category: "workflow".to_string(),
        target_domains,
        parameters: Vec::new(),
        steps,
        required_capabilities: Vec::new(),
        author_id: None,
        source_trace_summary: None,
    })
}

fn build_computer_app_from_node(node: &WorkflowNode) -> Result<ComputerScriptApp, String> {
    if let Some(raw_app) =
        node_field_str(node, "computer_app_json").or_else(|| node_field_str(node, "computer_app"))
    {
        let app = serde_json::from_str::<ComputerScriptApp>(raw_app)
            .map_err(|e| format!("invalid computer_app JSON on node '{}': {e}", node.id))?;
        if app.steps.is_empty() {
            return Err(format!(
                "computer_script node '{}' computer_app has zero steps",
                node.id
            ));
        }
        return Ok(app);
    }

    let target_app = node_field_str(node, "computer_target_app")
        .or_else(|| node_field_str(node, "target_app"))
        .or_else(|| node_field_str(node, "app_name"))
        .map(str::to_string);

    let steps: Vec<ComputerStep> = if let Some(raw_steps) = node_field_str(node, "computer_steps_json")
        .or_else(|| node_field_str(node, "computer_steps"))
    {
        serde_json::from_str::<Vec<ComputerStep>>(raw_steps)
            .map_err(|e| format!("invalid computer_steps JSON on node '{}': {e}", node.id))?
    } else if let Some(ref app_name) = target_app {
        vec![ComputerStep::FocusApp {
            app_name: app_name.clone(),
            window_title: node_field_str(node, "window_title").map(str::to_string),
        }]
    } else {
        return Err(format!(
            "computer_script node '{}' requires computer_app, computer_steps, or computer_target_app",
            node.id
        ));
    };

    if steps.is_empty() {
        return Err(format!(
            "computer_script node '{}' has zero computer steps",
            node.id
        ));
    }

    let slug = node
        .id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>();

    Ok(ComputerScriptApp {
        schema_version: COMPUTER_SCRIPT_SCHEMA_VERSION,
        app_id: format!("wfnode_cua_{}", node.id),
        slug: if slug.is_empty() {
            "computer-workflow".to_string()
        } else {
            slug
        },
        name: node_field_str(node, "title")
            .unwrap_or(&node.id)
            .to_string(),
        version: "1.0.0".to_string(),
        description: "Desktop Workflows Studio zero-token computer automation node".to_string(),
        target_app,
        target_bundle_id: node_field_str(node, "target_bundle_id").map(str::to_string),
        computer_node_id: node_field_str(node, "computer_node_id").map(str::to_string),
        background_preferred: node_field_bool(node, "background_preferred", true),
        parameters: Vec::new(),
        steps,
        source_trace_summary: None,
    })
}

fn build_run_op_for_canvas_node(
    node: &WorkflowNode,
    upstream_output: Option<&str>,
    payload: Option<&str>,
) -> Result<(RunOp, WorkflowExecutionMode), String> {
    let explicit_mode = node_field_str(node, "run_mode")
        .or_else(|| node_field_str(node, "op_kind"))
        .map(|s| s.to_ascii_lowercase());
    let op_text = node_field_str(node, "op").unwrap_or("");
    let inline_script = node_field_str(node, "inline_script");
    let script_program = node_field_str(node, "script_program");
    let browser_url = node_field_str(node, "browser_url");
    let browser_steps = node_field_str(node, "browser_steps_json");
    let browser_app = node_field_str(node, "browser_app_json");
    let computer_app =
        node_field_str(node, "computer_app_json").or_else(|| node_field_str(node, "computer_app"));
    let computer_steps = node_field_str(node, "computer_steps_json")
        .or_else(|| node_field_str(node, "computer_steps"));
    let computer_target_app = node_field_str(node, "computer_target_app");
    let http_url = node_field_str(node, "http_url");
    let tool_name = node_field_str(node, "tool_name");

    let resolved_mode = explicit_mode.unwrap_or_else(|| {
        if computer_app.is_some() || computer_steps.is_some() || computer_target_app.is_some() {
            "computer_script".to_string()
        } else if browser_app.is_some() || browser_steps.is_some() || browser_url.is_some() {
            "browser_script".to_string()
        } else if inline_script.is_some() || script_program.is_some() {
            "shell_script".to_string()
        } else if http_url.is_some()
            || op_text.starts_with("http://")
            || op_text.starts_with("https://")
        {
            "http_fetch".to_string()
        } else if tool_name.is_some() {
            "tool_call".to_string()
        } else if op_text.starts_with("sh:")
            || op_text.starts_with("bash:")
            || op_text.starts_with("python3:")
            || op_text.starts_with("node:")
        {
            "shell_script".to_string()
        } else {
            "transform".to_string()
        }
    });

    match resolved_mode.as_str() {
        "computer_script" | "desktop_script" | "zero_token_computer" | "computer" => {
            let app = build_computer_app_from_node(node)?;
            let params: BTreeMap<String, String> = node_field_str(node, "computer_params_json")
                .or_else(|| node_field_str(node, "params_json"))
                .and_then(|raw| serde_json::from_str::<BTreeMap<String, String>>(raw).ok())
                .unwrap_or_default();
            let auto_cp = node_field_bool(node, "auto_checkpoint_on_blocked", true);
            Ok((
                RunOp::ComputerScript {
                    app,
                    params,
                    auto_checkpoint_on_blocked: auto_cp,
                    output_key: Some("computer".to_string()),
                },
                WorkflowExecutionMode::ZeroTokenWorkflow,
            ))
        }
        "browser_script" => {
            let app = build_browser_app_from_node(node)?;
            let ns = node_field_str(node, "session_namespace")
                .map(str::to_string)
                .or_else(|| Some(format!("wf:{}", node.id)));
            let auto_cp = node_field_bool(node, "auto_checkpoint_on_protected_page", true);
            let target = match node_field_str(node, "target").unwrap_or("auto") {
                "desktop" => BrowserExecutionTarget::DesktopLocal,
                "remote-daemon" => BrowserExecutionTarget::RemoteDesktop,
                "mobile-web-view" => BrowserExecutionTarget::MobileWebView,
                "http-only" => BrowserExecutionTarget::HttpDistilled,
                _ => BrowserExecutionTarget::Auto,
            };
            Ok((
                RunOp::BrowserScript {
                    app,
                    params: BTreeMap::new(),
                    route: target,
                    has_http_fallback: false,
                    session_namespace: ns,
                    auto_checkpoint_on_protected_page: auto_cp,
                    output_key: Some("browser".to_string()),
                },
                WorkflowExecutionMode::ZeroTokenWorkflow,
            ))
        }
        "shell_script" => {
            let (interp, code, prog, args) = if let Some(code_str) = inline_script {
                let interp = node_field_str(node, "interpreter")
                    .unwrap_or("sh")
                    .to_string();
                (
                    Some(interp.clone()),
                    Some(code_str.to_string()),
                    interp,
                    Vec::new(),
                )
            } else if let Some(prog_str) = script_program {
                let args: Vec<String> = node_field_str(node, "script_args")
                    .map(|raw| {
                        serde_json::from_str::<Vec<String>>(raw).unwrap_or_else(|_| {
                            raw.split_whitespace().map(str::to_string).collect()
                        })
                    })
                    .unwrap_or_default();
                (None, None, prog_str.to_string(), args)
            } else if let Some((prefix, body)) = op_text.split_once(':') {
                let interp = prefix.trim().to_string();
                (
                    Some(interp.clone()),
                    Some(body.trim().to_string()),
                    interp,
                    Vec::new(),
                )
            } else if !op_text.is_empty() {
                let interp = node_field_str(node, "interpreter")
                    .unwrap_or("sh")
                    .to_string();
                (
                    Some(interp.clone()),
                    Some(op_text.to_string()),
                    interp,
                    Vec::new(),
                )
            } else {
                return Err(format!(
                    "shell_script node '{}' requires inline_script or script_program",
                    node.id
                ));
            };
            Ok((
                RunOp::ShellScript {
                    program: prog,
                    args,
                    interpreter: interp,
                    inline_script: code,
                    cwd: node_field_str(node, "script_cwd").map(str::to_string),
                    env: BTreeMap::new(),
                    timeout_secs: Some(60),
                    allow_workspace_write: true,
                    output_key: Some("script".to_string()),
                },
                WorkflowExecutionMode::ZeroTokenScript,
            ))
        }
        "http_fetch" => {
            let method = node_field_str(node, "http_method")
                .unwrap_or("GET")
                .to_ascii_uppercase();
            let url = http_url.unwrap_or(op_text).to_string();
            if url.trim().is_empty() {
                return Err(format!("http_fetch node '{}' requires http_url", node.id));
            }
            let body = node_field_str(node, "http_body").map(|raw| {
                serde_json::from_str::<Value>(raw).unwrap_or_else(|_| Value::String(raw.to_string()))
            });
            Ok((
                RunOp::HttpFetch {
                    method,
                    url,
                    headers: BTreeMap::new(),
                    body,
                    output_key: Some("http".to_string()),
                },
                WorkflowExecutionMode::ZeroTokenWorkflow,
            ))
        }
        "tool_call" => {
            let tname = tool_name.unwrap_or(op_text).to_string();
            if tname.trim().is_empty() {
                return Err(format!("tool_call node '{}' requires tool_name", node.id));
            }
            let args = node_field_str(node, "tool_args")
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                .unwrap_or_else(|| json!({}));
            Ok((
                RunOp::ToolCall {
                    tool_name: tname,
                    args,
                    output_key: Some("tool".to_string()),
                },
                WorkflowExecutionMode::ZeroTokenWorkflow,
            ))
        }
        _ => Ok((
            RunOp::Transform {
                value: json!({
                    "runtime": FABUSHI_INTERNAL_RUNTIME,
                    "node_id": node.id,
                    "op": op_text,
                    "upstream": upstream_output,
                    "payload": payload,
                    "llm_tokens_used": 0,
                }),
                output_key: Some("result".to_string()),
            },
            WorkflowExecutionMode::ZeroTokenWorkflow,
        )),
    }
}

/// Production [`WorkflowStepExecutor`] delegating Workflows Studio nodes directly to Layer-1
/// [`FabushiWorkflowService`] / [`fabushi_harness::workflows::DurableWorkflowEngine`].
pub struct HarnessWorkflowStepExecutor {
    workflow_service: Arc<FabushiWorkflowService>,
    tokio_handle: tokio::runtime::Handle,
    default_owner_bot_id: Option<String>,
    default_owner_user_id: Option<String>,
}

impl HarnessWorkflowStepExecutor {
    pub fn new(
        workflow_service: Arc<FabushiWorkflowService>,
        tokio_handle: tokio::runtime::Handle,
    ) -> Self {
        Self {
            workflow_service,
            tokio_handle,
            default_owner_bot_id: None,
            default_owner_user_id: None,
        }
    }

    /// Attaches default owner bot/user identity forwarded to `WorkflowRunOptions` for AI & CUA nodes.
    pub fn with_owner_context(
        mut self,
        owner_bot_id: Option<String>,
        owner_user_id: Option<String>,
    ) -> Self {
        self.default_owner_bot_id = owner_bot_id;
        self.default_owner_user_id = owner_user_id;
        self
    }

    fn resolve_node_owner_context(
        &self,
        node: &WorkflowNode,
    ) -> (Option<String>, Option<String>, Option<i64>) {
        let owner_bot_id = node_field_str(node, "owner_bot_id")
            .or_else(|| node_field_str(node, "bot_id"))
            .or_else(|| node_field_str(node, "agent_id"))
            .map(str::to_string)
            .or_else(|| self.default_owner_bot_id.clone());
        let owner_user_id = node_field_str(node, "owner_user_id")
            .map(str::to_string)
            .or_else(|| self.default_owner_user_id.clone());
        let target_chat_id =
            node_field_str(node, "target_chat_id").and_then(|raw| raw.parse::<i64>().ok());
        (owner_bot_id, owner_user_id, target_chat_id)
    }

    fn map_report_to_step_result(report: &WorkflowRunReport) -> Result<String, String> {
        match report.status {
            WorkflowRunStatus::Completed => Ok(format_report_preview(report)),
            WorkflowRunStatus::PausedForTakeover => {
                let reason = report
                    .pending_takeover
                    .as_ref()
                    .map(|t| t.reason.clone())
                    .unwrap_or_else(|| "Human takeover checkpoint required".to_string());
                Err(format!("{CHECKPOINT_MARKER_PREFIX}{}|{reason}", report.run_id))
            }
            WorkflowRunStatus::PausedForApproval => {
                let reason = report
                    .pending_approval_reason
                    .clone()
                    .unwrap_or_else(|| "Approval required".to_string());
                Err(format!("{CHECKPOINT_MARKER_PREFIX}{}|{reason}", report.run_id))
            }
            _ => Err(report
                .error
                .clone()
                .unwrap_or_else(|| format_report_preview(report))),
        }
    }
}

impl WorkflowStepExecutor for HarnessWorkflowStepExecutor {
    fn execute_node(
        &self,
        node: &WorkflowNode,
        upstream_output: Option<&str>,
        payload: Option<&str>,
    ) -> Result<String, String> {
        let dry_run = is_dry_run_payload(payload);
        let (owner_bot_id, owner_user_id, target_chat_id) = self.resolve_node_owner_context(node);
        match node.kind {
            WorkflowNodeKind::Run => {
                let (op, mode) = build_run_op_for_canvas_node(node, upstream_output, payload)?;
                let wf_id = format!("studio_{}_{}", node.id, Uuid::new_v4().simple());
                let wf = DurableWorkflow {
                    workflow_id: wf_id,
                    name: node_field_str(node, "title")
                        .unwrap_or(&node.id)
                        .to_string(),
                    version: 1,
                    description: format!("Desktop Workflows Studio node {}", node.id),
                    nodes: vec![
                        FlowNode::new(
                            "trigger",
                            "Trigger",
                            FlowNodeKind::Trigger {
                                source: if dry_run { "dry_run" } else { "manual" }.to_string(),
                            },
                        ),
                        FlowNode::new(
                            node.id.clone(),
                            node.id.clone(),
                            FlowNodeKind::Run {
                                ops: vec![op],
                                max_loop_items: 64,
                            },
                        ),
                    ],
                    self_heal: SelfHealPolicy::default(),
                };

                self.workflow_service
                    .validate_workflow(&wf, mode, None)
                    .into_result()
                    .map_err(|e| format!("workflow validation failed: {e}"))?;

                let inputs = json!({
                    "upstream": upstream_output,
                    "payload": payload,
                    "dry_run": dry_run,
                });
                let svc = Arc::clone(&self.workflow_service);
                let report = block_on_workflow_future(&self.tokio_handle, async move {
                    svc.engine()
                        .run_with_options(
                            &wf,
                            WorkflowRunOptions {
                                dry_run,
                                trigger_source: if dry_run { "dry_run" } else { "manual" }
                                    .to_string(),
                                inputs,
                                surface: ExecutionSurface::Desktop,
                                strict_zero_token: mode.is_strictly_zero_token(),
                                owner_bot_id,
                                owner_user_id,
                                target_chat_id,
                            },
                        )
                        .await
                })
                .map_err(|e| format!("Fabushi workflow engine error: {e}"))?;

                Self::map_report_to_step_result(&report)
            }
            WorkflowNodeKind::Asset => {
                let target = node_field_str(node, "path")
                    .or_else(|| node_field_str(node, "label"))
                    .unwrap_or("asset");
                Ok(format!(
                    "[{FABUSHI_INTERNAL_RUNTIME} · 0 Token] Asset resolved: {target}"
                ))
            }
            WorkflowNodeKind::Condition => {
                let expr = node_field_str(node, "condition")
                    .or_else(|| node_field_str(node, "prompt"))
                    .unwrap_or("");
                let hay = upstream_output.or(payload).unwrap_or("");
                let matched = if expr.is_empty() {
                    !hay.trim().is_empty()
                } else {
                    hay.to_ascii_lowercase()
                        .contains(&expr.to_ascii_lowercase())
                };
                Ok(if matched { "true" } else { "false" }.to_string())
            }
            WorkflowNodeKind::Llm | WorkflowNodeKind::Agent | WorkflowNodeKind::Image => {
                let raw_prompt = node_field_str(node, "prompt")
                    .or_else(|| node_field_str(node, "instructions"))
                    .or_else(|| node_field_str(node, "text"))
                    .unwrap_or("");
                if dry_run && !self.workflow_service.has_ai_driver() {
                    return Ok(format!(
                        "[{FABUSHI_INTERNAL_RUNTIME} · Dry-Run] {} node '{}' validated (prompt len={})",
                        node.kind.as_str(),
                        node.id,
                        raw_prompt.chars().count()
                    ));
                }
                let upstream_trimmed = upstream_output.map(str::trim).filter(|s| !s.is_empty());
                let prompt_template = match (raw_prompt.is_empty(), upstream_trimmed) {
                    (true, Some(up)) => up.to_string(),
                    (true, None) => {
                        return Err(format!(
                            "ai_step_missing_prompt: '{}' node '{}' requires a non-empty prompt",
                            node.kind.as_str(),
                            node.id
                        ));
                    }
                    (false, Some(up)) if !raw_prompt.contains("{{") => {
                        format!("{raw_prompt}\n\n[Upstream Input]\n{up}")
                    }
                    (false, _) => raw_prompt.to_string(),
                };
                let model = node_field_str(node, "model").map(str::to_string);
                let max_tokens = node_field_str(node, "max_tokens")
                    .and_then(|s| s.parse::<u32>().ok())
                    .filter(|&n| n > 0);
                let safe_node_id = sanitize_workflow_segment(&node.id, "ai_step");
                let wf_id = format!("studio_ai_{}_{}", safe_node_id, Uuid::new_v4().simple());
                let trigger_source = if dry_run { "dry_run" } else { "manual" }.to_string();
                let title = node_field_str(node, "title")
                    .unwrap_or(&node.id)
                    .to_string();
                let wf = DurableWorkflow {
                    workflow_id: wf_id,
                    name: if title.trim().is_empty() {
                        format!("AI Step {}", node.id)
                    } else {
                        title.clone()
                    },
                    version: 1,
                    description: format!(
                        "Desktop Workflows Studio {} node {}",
                        node.kind.as_str(),
                        node.id
                    ),
                    nodes: vec![
                        FlowNode::new(
                            "trigger",
                            "Trigger",
                            FlowNodeKind::Trigger {
                                source: trigger_source.clone(),
                            },
                        ),
                        FlowNode::new(
                            safe_node_id,
                            title,
                            FlowNodeKind::AiStep {
                                prompt_template,
                                model,
                                max_tokens,
                            },
                        ),
                    ],
                    self_heal: SelfHealPolicy::default(),
                };

                self.workflow_service
                    .validate_workflow(&wf, WorkflowExecutionMode::AiPrompt, None)
                    .into_result()
                    .map_err(|e| format!("workflow validation failed: {e}"))?;

                let inputs = json!({
                    "node_id": node.id,
                    "node_kind": node.kind.as_str(),
                    "upstream": upstream_output,
                    "payload": payload,
                    "dry_run": dry_run,
                });
                let svc = Arc::clone(&self.workflow_service);
                let report = block_on_workflow_future(&self.tokio_handle, async move {
                    svc.engine()
                        .run_with_options(
                            &wf,
                            WorkflowRunOptions {
                                dry_run,
                                trigger_source,
                                inputs,
                                surface: ExecutionSurface::Desktop,
                                strict_zero_token: false,
                                owner_bot_id,
                                owner_user_id,
                                target_chat_id,
                            },
                        )
                        .await
                })
                .map_err(|e| format!("Fabushi workflow AI engine error: {e}"))?;

                Self::map_report_to_step_result(&report)
            }
            _ => Ok(upstream_output.unwrap_or("ok").to_string()),
        }
    }
}

/// Production [`RoutineStepExecutor`] routing Bot Inspector Routines into Layer-1
/// [`FabushiWorkflowService`] so routines execute deterministically inside Fabushi with real runs.
pub struct HarnessRoutineStepExecutor {
    workflow_service: Arc<FabushiWorkflowService>,
    tokio_handle: tokio::runtime::Handle,
    default_owner_user_id: Option<String>,
}

impl HarnessRoutineStepExecutor {
    pub fn new(
        workflow_service: Arc<FabushiWorkflowService>,
        tokio_handle: tokio::runtime::Handle,
    ) -> Self {
        Self {
            workflow_service,
            tokio_handle,
            default_owner_user_id: None,
        }
    }

    /// Attaches default `owner_user_id` forwarded to `WorkflowRunOptions` for ad-hoc routine runs.
    pub fn with_owner_user_id(mut self, owner_user_id: Option<String>) -> Self {
        self.default_owner_user_id = owner_user_id;
        self
    }
}

impl RoutineStepExecutor for HarnessRoutineStepExecutor {
    fn run_routine(
        &self,
        routine: &FusionRoutineRecord,
        req: &RoutineRunRequest,
    ) -> Result<RoutineRunOutcome, String> {
        let dry_run = is_dry_run_payload(req.payload.as_deref());
        let instr = routine.instruction.trim();

        // 1. If the routine maps to a registered FabushiWorkflowService workflow (by explicit
        //    `workflow_id:` prefix, direct ID, or synced `routine_<id>`), run it through the
        //    unified service so persisted schedule, delivery metadata, and event sinks fire!
        let explicit_wf_id = instr
            .strip_prefix("workflow_id:")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let synced_wf_id = routine_workflow_id(&routine.id);
        let registered_wf_id = explicit_wf_id
            .filter(|id| matches!(self.workflow_service.get_workflow(id), Ok(Some(_))))
            .map(str::to_string)
            .or_else(|| {
                matches!(self.workflow_service.get_workflow(&routine.id), Ok(Some(_)))
                    .then(|| routine.id.clone())
            })
            .or_else(|| {
                matches!(self.workflow_service.get_workflow(&synced_wf_id), Ok(Some(_)))
                    .then_some(synced_wf_id.clone())
            });

        if let Some(wf_id) = registered_wf_id {
            let svc = Arc::clone(&self.workflow_service);
            let inputs = json!({
                "routine_id": routine.id,
                "owner_id": routine.owner_id,
                "owner_bot_id": routine.owner_id,
                "payload": req.payload,
                "report_text": req.report_text,
            });
            let report = block_on_workflow_future(&self.tokio_handle, async move {
                svc.run_workflow_now(&wf_id, dry_run, inputs).await
            })
            .map_err(|e| format!("workflow routine execution failed: {e}"))?;
            if report.status == WorkflowRunStatus::Failed {
                return Err(report
                    .error
                    .unwrap_or_else(|| "workflow routine execution failed".to_string()));
            }
            return Ok(RoutineRunOutcome {
                run_id: report.run_id,
                status: report.status.as_str().to_string(),
            });
        }

        let wf_name = if routine.name.trim().is_empty() {
            format!("Routine {}", routine.id)
        } else {
            routine.name.clone()
        };

        // 2. Inline script routines (`sh:`, `bash:`, `python3:`, `node:`) execute deterministically
        //    at strict 0 LLM tokens; all other routines execute via live `FlowNodeKind::AiStep`
        //    through the bound `WorkflowAiDriver` (fail-closed if no AI provider is configured).
        let (wf, mode) = if let Some((interp, code)) = parse_prefixed_script(instr) {
            (
                DurableWorkflow::inline_script(
                    synced_wf_id,
                    wf_name,
                    "routine",
                    interp,
                    code,
                    Vec::new(),
                    BTreeMap::new(),
                    Some(60),
                ),
                WorkflowExecutionMode::ZeroTokenScript,
            )
        } else {
            if instr.is_empty() {
                return Err(format!("routine '{}' has an empty instruction", routine.id));
            }
            (
                DurableWorkflow::ai_prompt(
                    synced_wf_id,
                    wf_name,
                    "routine",
                    instr.to_string(),
                    None,
                    None,
                ),
                WorkflowExecutionMode::AiPrompt,
            )
        };

        self.workflow_service
            .validate_workflow(&wf, mode, None)
            .into_result()
            .map_err(|e| format!("routine validation failed: {e}"))?;

        if dry_run && mode == WorkflowExecutionMode::AiPrompt && !self.workflow_service.has_ai_driver()
        {
            return Ok(RoutineRunOutcome {
                run_id: format!("dry_run_{}", Uuid::new_v4().simple()),
                status: format!(
                    "dry_run_preview (ai_prompt, prompt_len={})",
                    instr.chars().count()
                ),
            });
        }

        let svc = Arc::clone(&self.workflow_service);
        let inputs = json!({
            "routine_id": routine.id,
            "owner_id": routine.owner_id,
            "owner_bot_id": routine.owner_id,
            "timezone": routine.timezone,
            "payload": req.payload,
            "report_text": req.report_text,
        });
        let owner_bot_id = (!routine.owner_id.trim().is_empty()).then(|| routine.owner_id.clone());
        let owner_user_id = self.default_owner_user_id.clone();
        let report = block_on_workflow_future(&self.tokio_handle, async move {
            svc.engine()
                .run_with_options(
                    &wf,
                    WorkflowRunOptions {
                        dry_run,
                        trigger_source: "routine".to_string(),
                        inputs,
                        surface: ExecutionSurface::Desktop,
                        strict_zero_token: mode.is_strictly_zero_token(),
                        owner_bot_id,
                        owner_user_id,
                        target_chat_id: None,
                    },
                )
                .await
        })
        .map_err(|e| format!("routine execution failed: {e}"))?;

        if report.status == WorkflowRunStatus::Failed {
            return Err(report
                .error
                .unwrap_or_else(|| "routine execution failed".to_string()));
        }

        Ok(RoutineRunOutcome {
            run_id: report.run_id,
            status: report.status.as_str().to_string(),
        })
    }
}

fn sanitize_workflow_segment(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Canonical `FabushiWorkflowService` workflow ID for a Bot Inspector `FusionRoutineRecord`.
pub fn routine_workflow_id(routine_id: &str) -> String {
    let trimmed = routine_id.trim();
    if trimmed.starts_with("routine_") {
        trimmed.to_string()
    } else {
        format!("routine_{trimmed}")
    }
}

pub(crate) fn parse_prefixed_script(raw: &str) -> Option<(String, String)> {
    for prefix in ["python3:", "node:", "bash:", "sh:"] {
        if let Some(rest) = raw.strip_prefix(prefix) {
            let code = rest.trim();
            if !code.is_empty() {
                return Some((prefix.trim_end_matches(':').to_string(), code.to_string()));
            }
        }
    }
    None
}

/// Converts a UI [`RoutineSchedule`] + IANA timezone string into a Layer-1 [`ScheduleSpec`].
pub fn routine_schedule_to_spec(
    schedule: &RoutineSchedule,
    timezone: &str,
) -> Option<ScheduleSpec> {
    let tz = (!timezone.trim().is_empty())
        .then(|| timezone.trim().to_string())
        .or_else(|| Some("Asia/Shanghai".to_string()));
    match schedule {
        RoutineSchedule::Hourly { minute } => Some(ScheduleSpec::Cron {
            expression: format!("{minute} * * * *"),
            timezone: tz,
        }),
        RoutineSchedule::Daily { time } => {
            let (hh, mm) = split_hhmm(time)?;
            Some(ScheduleSpec::Cron {
                expression: format!("{mm} {hh} * * *"),
                timezone: tz,
            })
        }
        RoutineSchedule::Weekdays { time } => {
            let (hh, mm) = split_hhmm(time)?;
            Some(ScheduleSpec::Cron {
                expression: format!("{mm} {hh} * * 1-5"),
                timezone: tz,
            })
        }
        RoutineSchedule::Weekly { weekday, time } => {
            let (hh, mm) = split_hhmm(time)?;
            Some(ScheduleSpec::Cron {
                expression: format!("{mm} {hh} * * {weekday}"),
                timezone: tz,
            })
        }
        RoutineSchedule::Monthly { day, time } => {
            let (hh, mm) = split_hhmm(time)?;
            Some(ScheduleSpec::Cron {
                expression: format!("{mm} {hh} {day} * *"),
                timezone: tz,
            })
        }
        RoutineSchedule::Interval {
            amount,
            unit,
            anchor_at,
        } => {
            let unit_ms: i64 = match unit {
                RoutineIntervalUnit::Minutes => 60_000,
                RoutineIntervalUnit::Hours => 3_600_000,
                RoutineIntervalUnit::Days => 86_400_000,
            };
            let every_ms = i64::from((*amount).max(1)).saturating_mul(unit_ms);
            let first_run_at_ms = chrono::DateTime::parse_from_rfc3339(anchor_at)
                .ok()
                .map(|dt| dt.timestamp_millis())
                .unwrap_or_else(|| chrono::Utc::now().timestamp_millis().saturating_add(every_ms));
            Some(ScheduleSpec::Interval {
                every_ms,
                first_run_at_ms,
            })
        }
        RoutineSchedule::Custom { expression } => {
            let expr = expression.trim();
            (!expr.is_empty()).then(|| ScheduleSpec::Cron {
                expression: expr.to_string(),
                timezone: tz,
            })
        }
        RoutineSchedule::Once { date, time } => {
            let raw = format!("{}T{}:00Z", date.trim(), time.trim());
            let run_at_ms = chrono::DateTime::parse_from_rfc3339(&raw)
                .ok()?
                .timestamp_millis();
            Some(ScheduleSpec::OnceAt { run_at_ms })
        }
        RoutineSchedule::Advanced { .. } => None,
    }
}

/// Synchronizes a Bot Inspector [`FusionRoutineRecord`] into Layer-1 [`FabushiWorkflowService`]
/// so it is durably scheduled in `FabushiScheduler`, surfaces in `GlobalTasksWorkspace`, and
/// delivers scheduled results back to the bot's chat timeline.
pub fn sync_fusion_routine_to_harness(
    service: &FabushiWorkflowService,
    routine: &FusionRoutineRecord,
    owner_bot_id: Option<String>,
    owner_user_id: Option<String>,
    target_chat_id: Option<i64>,
    deliver_to_chat: bool,
) -> Result<WorkflowRecord, String> {
    let wf_id = routine_workflow_id(&routine.id);
    let instr = routine.instruction.trim();
    if instr.is_empty() {
        return Err(format!("routine '{}' has an empty instruction", routine.id));
    }

    let schedule = routine_schedule_to_spec(&routine.trigger.schedule, &routine.timezone);
    let trigger_src = if schedule.is_some() {
        "schedule"
    } else {
        "routine"
    };
    let (mut durable, mode) = if let Some((interp, code)) = parse_prefixed_script(instr) {
        (
            DurableWorkflow::inline_script(
                wf_id.clone(),
                routine.name.clone(),
                trigger_src,
                interp,
                code,
                Vec::new(),
                BTreeMap::new(),
                Some(60),
            ),
            WorkflowExecutionMode::ZeroTokenScript,
        )
    } else {
        (
            DurableWorkflow::ai_prompt(
                wf_id.clone(),
                routine.name.clone(),
                trigger_src,
                instr.to_string(),
                None,
                None,
            ),
            WorkflowExecutionMode::AiPrompt,
        )
    };
    durable.description = format!("Bot Inspector Routine: {}", routine.name);

    let misfire_policy = match routine.missed_policy {
        Some(RoutineMissedPolicy::Skip) => MisfirePolicy::Skip,
        _ => MisfirePolicy::RunOnceOnWake {
            misfire_grace_secs: None,
        },
    };
    let effective_deliver = deliver_to_chat
        && matches!(
            routine.run_in.unwrap_or(RoutineRunPlace::Chat),
            RoutineRunPlace::Chat
        );

    match service.get_workflow(&wf_id) {
        Ok(Some(_)) => service
            .update_workflow(
                &wf_id,
                UpdateWorkflowInput {
                    name: Some(routine.name.clone()),
                    description: Some(durable.description.clone()),
                    mode: Some(mode),
                    workflow: Some(durable),
                    schedule: Some(schedule),
                    misfire_policy: Some(misfire_policy),
                    enabled: Some(routine.active),
                    target_chat_id: Some(target_chat_id),
                    deliver_to_chat: Some(effective_deliver),
                },
            )
            .map_err(|e| e.to_string()),
        Ok(None) => service
            .create_workflow(CreateWorkflowInput {
                owner_bot_id,
                owner_user_id,
                target_chat_id,
                deliver_to_chat: effective_deliver,
                mode,
                workflow: durable,
                schedule,
                misfire_policy,
                enabled: routine.active,
            })
            .map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    }
}

/// Extracts a `ScheduleSpec` + `MisfirePolicy` from a canvas `Trigger` node (preferring explicit
/// `schedule_cron` / `timezone` / `misfire_policy` fields, falling back to `RoutineSchedule`).
pub fn extract_trigger_schedule_spec(
    node: &WorkflowNode,
) -> Option<(ScheduleSpec, MisfirePolicy)> {
    if node.kind != WorkflowNodeKind::Trigger {
        return None;
    }
    let trig_kind = node_field_str(node, "trigger").unwrap_or("manual");
    if trig_kind != "schedule" {
        return None;
    }

    let misfire = match node_field_str(node, "misfire_policy").unwrap_or("run_once_on_wake") {
        "skip" => MisfirePolicy::Skip,
        _ => MisfirePolicy::RunOnceOnWake {
            misfire_grace_secs: None,
        },
    };
    let tz = node_field_str(node, "timezone").map(str::to_string);

    if let Some(expr) = node_field_str(node, "schedule_cron") {
        return Some((
            ScheduleSpec::Cron {
                expression: expr.to_string(),
                timezone: tz,
            },
            misfire,
        ));
    }

    let sched = routine_schedule_to_spec(
        node.schedule.as_ref()?,
        tz.as_deref().unwrap_or("Asia/Shanghai"),
    )?;
    Some((sched, misfire))
}

fn split_hhmm(time: &str) -> Option<(u8, u8)> {
    let (h, m) = time.trim().split_once(':')?;
    let hh = h.parse::<u8>().ok()?;
    let mm = m.parse::<u8>().ok()?;
    (hh <= 23 && mm <= 59).then_some((hh, mm))
}

/// Synchronizes a Workflows Studio canvas workflow that contains a `schedule` Trigger + zero-token
/// `Run` node(s) and/or AI (`Llm`/`Agent`/`Image`) node(s) into Layer-1 [`FabushiWorkflowService`]
/// so Desktop's background `FabushiScheduler` genuinely executes it on schedule (including monthly
/// cron + wake catch-up).
pub fn sync_studio_workflow_to_harness(
    service: &FabushiWorkflowService,
    workflow_id: &str,
    title: &str,
    graph: &WorkflowGraph,
    paused: bool,
) -> Result<bool, String> {
    let trigger_node = graph
        .nodes
        .iter()
        .find(|n| extract_trigger_schedule_spec(n).is_some());
    let Some(trig) = trigger_node else {
        return Ok(false);
    };
    let Some((schedule, misfire_policy)) = extract_trigger_schedule_spec(trig) else {
        return Ok(false);
    };
    let target_chat_id =
        node_field_str(trig, "target_chat_id").and_then(|s| s.parse::<i64>().ok());
    let deliver_to_chat = node_field_bool(trig, "deliver_to_chat", target_chat_id.is_some());

    let mut ops = Vec::new();
    let mut all_ops_pure_script = true;
    let mut ai_nodes = Vec::new();
    for node in &graph.nodes {
        match node.kind {
            WorkflowNodeKind::Run => {
                if let Ok((op, op_mode)) = build_run_op_for_canvas_node(node, None, None) {
                    if op_mode != WorkflowExecutionMode::ZeroTokenScript {
                        all_ops_pure_script = false;
                    }
                    ops.push(op);
                }
            }
            WorkflowNodeKind::Llm | WorkflowNodeKind::Agent | WorkflowNodeKind::Image => {
                if let Some(prompt) = node_field_str(node, "prompt")
                    .or_else(|| node_field_str(node, "instructions"))
                    .or_else(|| node_field_str(node, "text"))
                {
                    let node_id = if node.id == "trigger" || node.id == "run_steps" {
                        format!("ai_{}", node.id)
                    } else {
                        node.id.clone()
                    };
                    ai_nodes.push(FlowNode::new(
                        node_id,
                        node_field_str(node, "title")
                            .unwrap_or(&node.id)
                            .to_string(),
                        FlowNodeKind::AiStep {
                            prompt_template: prompt.to_string(),
                            model: node_field_str(node, "model").map(str::to_string),
                            max_tokens: node_field_str(node, "max_tokens")
                                .and_then(|s| s.parse::<u32>().ok())
                                .filter(|&n| n > 0),
                        },
                    ));
                }
            }
            _ => {}
        }
    }
    if ops.is_empty() && ai_nodes.is_empty() {
        return Ok(false);
    }

    let mode = match (!ops.is_empty(), !ai_nodes.is_empty()) {
        (true, true) => WorkflowExecutionMode::HybridWorkflow,
        (false, true) => WorkflowExecutionMode::AiPrompt,
        (true, false) if all_ops_pure_script => WorkflowExecutionMode::ZeroTokenScript,
        (true, false) => WorkflowExecutionMode::ZeroTokenWorkflow,
        (false, false) => return Ok(false),
    };

    let mut flow_nodes = vec![FlowNode::new(
        "trigger",
        "Schedule Trigger",
        FlowNodeKind::Trigger {
            source: "schedule".to_string(),
        },
    )];
    if !ops.is_empty() {
        flow_nodes.push(FlowNode::new(
            "run_steps",
            title.to_string(),
            FlowNodeKind::Run {
                ops,
                max_loop_items: 64,
            },
        ));
    }
    flow_nodes.extend(ai_nodes);

    let harness_wf_id = format!("studio_{workflow_id}");
    let durable = DurableWorkflow {
        workflow_id: harness_wf_id.clone(),
        name: title.to_string(),
        version: 1,
        description: format!("Scheduled from Workflows Studio: {title}"),
        nodes: flow_nodes,
        self_heal: SelfHealPolicy::default(),
    };

    match service.get_workflow(&harness_wf_id) {
        Ok(Some(_)) => {
            service
                .update_workflow(
                    &harness_wf_id,
                    UpdateWorkflowInput {
                        name: Some(title.to_string()),
                        description: Some(durable.description.clone()),
                        mode: Some(mode),
                        workflow: Some(durable),
                        schedule: Some(Some(schedule)),
                        misfire_policy: Some(misfire_policy),
                        enabled: Some(!paused),
                        target_chat_id: Some(target_chat_id),
                        deliver_to_chat: Some(deliver_to_chat),
                    },
                )
                .map_err(|e| e.to_string())?;
        }
        Ok(None) => {
            service
                .create_workflow(CreateWorkflowInput {
                    owner_bot_id: None,
                    owner_user_id: None,
                    target_chat_id,
                    deliver_to_chat,
                    mode,
                    workflow: durable,
                    schedule: Some(schedule),
                    misfire_policy,
                    enabled: !paused,
                })
                .map_err(|e| e.to_string())?;
        }
        Err(e) => return Err(e.to_string()),
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::app_shell::bot_fusion_runtime::{
        FabushiBotFusionRuntime, RoutineSaveRequest, WorkflowRunRequest, WorkflowSaveRequest,
    };
    use crate::views::app_shell::fabushi_local_harness::FabushiLocalHarness;
    use fabushi_ui_specs::contracts::routines::{
        RoutineLimitPolicy, RoutineMissedPolicy, RoutineRunKind, RoutineRunPlace,
    };
    use fabushi_ui_specs::contracts::workflows::{
        WorkflowEdge, WorkflowPoint, WorkflowPortType,
    };

    #[tokio::test]
    async fn fusion_runtime_with_harness_executors_runs_script_node_and_routine_without_unavailable()
    {
        let tmp = tempfile::tempdir().expect("tempdir");
        let harness = FabushiLocalHarness::open_ephemeral(tmp.path(), tmp.path(), None)
            .expect("open harness");
        let wf_service = harness.workflow_service();
        let handle = tokio::runtime::Handle::current();

        let rt = FabushiBotFusionRuntime::open(&tmp.path().join("fusion"))
            .expect("open fusion runtime")
            .with_workflow_service(Arc::clone(&wf_service))
            .with_workflow_executor(Arc::new(HarnessWorkflowStepExecutor::new(
                Arc::clone(&wf_service),
                handle.clone(),
            )))
            .with_routine_executor(Arc::new(HarnessRoutineStepExecutor::new(
                Arc::clone(&wf_service),
                handle,
            )));

        // 1. Save & run a Trigger -> Run(inline shell script) workflow through Workflows Studio runtime.
        let mut run_fields = BTreeMap::new();
        run_fields.insert(
            "run_mode".to_string(),
            WorkflowFieldValue::Text("shell_script".to_string()),
        );
        run_fields.insert(
            "interpreter".to_string(),
            WorkflowFieldValue::Text("sh".to_string()),
        );
        run_fields.insert(
            "inline_script".to_string(),
            WorkflowFieldValue::Text("echo tax_step_ok:$FABUSHI_WORKFLOW_DRY_RUN".to_string()),
        );

        let graph = WorkflowGraph {
            nodes: vec![
                WorkflowNode {
                    id: "trig_1".to_string(),
                    kind: WorkflowNodeKind::Trigger,
                    at: WorkflowPoint { x: 0.0, y: 0.0 },
                    size: None,
                    locked: None,
                    fields: BTreeMap::from([(
                        "trigger".to_string(),
                        WorkflowFieldValue::Text("schedule".to_string()),
                    ), (
                        "schedule_cron".to_string(),
                        WorkflowFieldValue::Text("0 9 1 * *".to_string()),
                    ), (
                        "timezone".to_string(),
                        WorkflowFieldValue::Text("Asia/Shanghai".to_string()),
                    )]),
                    schedule: Some(RoutineSchedule::Monthly {
                        day: 1,
                        time: "09:00".to_string(),
                    }),
                },
                WorkflowNode {
                    id: "run_1".to_string(),
                    kind: WorkflowNodeKind::Run,
                    at: WorkflowPoint { x: 260.0, y: 0.0 },
                    size: None,
                    locked: None,
                    fields: run_fields,
                    schedule: None,
                },
            ],
            edges: vec![WorkflowEdge {
                id: "e1".to_string(),
                from: "trig_1".to_string(),
                to: "run_1".to_string(),
                port_type: WorkflowPortType::Json,
                branch: None,
            }],
            strokes: Vec::new(),
        };

        let saved = rt
            .workflows()
            .save_workflow(WorkflowSaveRequest {
                workflow_id: None,
                title: "Monthly Tax Check".to_string(),
                graph: graph.clone(),
                raw_json_bytes: None,
                allow_loops: false,
                base_revision: None,
            })
            .expect("save workflow");

        // Dry-run executes real script with FABUSHI_WORKFLOW_DRY_RUN=1 and 0 LLM tokens!
        let dry = rt
            .workflows()
            .run_workflow(WorkflowRunRequest {
                workflow_id: saved.workflow_id.clone(),
                run_id: None,
                payload: Some("[dry_run] Manual dry-run".to_string()),
                approve_node: None,
                reject_node: None,
                idempotency_key: None,
            })
            .expect("dry-run must execute");
        assert_eq!(dry.status, "completed");
        let run_step = dry
            .steps
            .iter()
            .find(|s| s.node_id == "run_1")
            .expect("run_1 step present");
        assert_eq!(run_step.status, "done");
        let preview = run_step.output.as_deref().unwrap_or("");
        assert!(
            preview.contains("tax_step_ok:1"),
            "expected real script stdout in dry-run, got: {preview}"
        );
        assert!(preview.contains("0 Token"));

        // Live run executes real script with FABUSHI_WORKFLOW_DRY_RUN=0!
        let live = rt
            .workflows()
            .run_workflow(WorkflowRunRequest {
                workflow_id: saved.workflow_id.clone(),
                run_id: None,
                payload: Some("Manual live run".to_string()),
                approve_node: None,
                reject_node: None,
                idempotency_key: None,
            })
            .expect("live run must execute");
        assert_eq!(live.status, "completed");
        let live_step = live
            .steps
            .iter()
            .find(|s| s.node_id == "run_1")
            .expect("run_1 live step");
        assert!(
            live_step
                .output
                .as_deref()
                .unwrap_or("")
                .contains("tax_step_ok:0")
        );

        // Sync scheduled canvas workflow into FabushiWorkflowService & verify monthly schedule stored!
        let synced = sync_studio_workflow_to_harness(
            &wf_service,
            &saved.workflow_id,
            "Monthly Tax Check",
            &graph,
            false,
        )
        .expect("sync to harness");
        assert!(synced);
        let stored = wf_service
            .get_workflow(&format!("studio_{}", saved.workflow_id))
            .expect("get synced workflow")
            .expect("workflow persisted in FabushiWorkflowService");
        assert_eq!(
            stored.schedule,
            Some(ScheduleSpec::Cron {
                expression: "0 9 1 * *".to_string(),
                timezone: Some("Asia/Shanghai".to_string()),
            })
        );

        // 2. Save & run a Bot Inspector Routine through HarnessRoutineStepExecutor (no unavailable!).
        let routine = rt
            .routines()
            .save_routine(RoutineSaveRequest {
                owner_id: "bot_1".to_string(),
                routine_id: None,
                is_channel: false,
                name: "Tax Script Routine".to_string(),
                instruction: "sh: echo routine_ok".to_string(),
                timezone: "Asia/Shanghai".to_string(),
                active: true,
                schedule: None,
                webhook_event_type: None,
                webhook_filters: Vec::new(),
                webhook_secret: None,
                limit_policy: RoutineLimitPolicy::Wait,
                missed_policy: RoutineMissedPolicy::Skip,
                run_in: RoutineRunPlace::Chat,
            })
            .expect("save routine");
        let outcome = rt
            .routines()
            .run_routine(RoutineRunRequest {
                owner_id: "bot_1".to_string(),
                routine_id: routine.id,
                is_channel: false,
                kind: RoutineRunKind::Manual,
                source: None,
                payload: None,
                wait_id: None,
                quiet_no_update: false,
                report_text: None,
                await_events: Vec::new(),
            })
            .expect("routine must execute without routine_executor_unavailable");
        assert_eq!(outcome.status, "completed");
    }

    #[derive(Default)]
    struct CapturingTestAiDriver {
        calls: parking_lot::Mutex<Vec<(String, Option<String>, String)>>,
    }

    #[async_trait::async_trait]
    impl fabushi_harness::workflows::WorkflowAiDriver for CapturingTestAiDriver {
        async fn run_ai_step(
            &self,
            prompt: &str,
            _model: Option<&str>,
            _max_tokens: Option<u32>,
        ) -> Result<fabushi_harness::workflows::AiStepOutcome, String> {
            self.run_ai_step_with_context(prompt, None, None, None, "adhoc")
                .await
        }

        async fn run_ai_step_with_context(
            &self,
            prompt: &str,
            _model: Option<&str>,
            _max_tokens: Option<u32>,
            owner_bot_id: Option<&str>,
            workflow_id: &str,
        ) -> Result<fabushi_harness::workflows::AiStepOutcome, String> {
            self.calls.lock().push((
                prompt.to_string(),
                owner_bot_id.map(str::to_string),
                workflow_id.to_string(),
            ));
            Ok(fabushi_harness::workflows::AiStepOutcome {
                output: json!({
                    "response": format!("ai_done:{prompt}"),
                    "model": "test-model",
                    "provider": "test-provider",
                    "tool_calls": 0,
                }),
                tokens_used: 42,
            })
        }

        async fn propose_self_heal_patch(
            &self,
            _workflow: &DurableWorkflow,
            _failed_node: &FlowNode,
            _error_summary: &str,
        ) -> Result<fabushi_harness::workflows::SelfHealPatchProposal, String> {
            Err("self_heal_patch_proposal_requires_explicit_approval".to_string())
        }
    }

    #[tokio::test]
    async fn natural_language_routine_and_llm_node_fail_closed_without_ai_driver_and_run_when_attached()
    {
        let tmp = tempfile::tempdir().expect("tempdir");
        let harness = FabushiLocalHarness::open_ephemeral(tmp.path(), tmp.path(), None)
            .expect("open harness");
        let wf_service = harness.workflow_service();
        let handle = tokio::runtime::Handle::current();

        let rt = FabushiBotFusionRuntime::open(&tmp.path().join("fusion"))
            .expect("open fusion runtime")
            .with_workflow_service(Arc::clone(&wf_service))
            .with_workflow_executor(Arc::new(HarnessWorkflowStepExecutor::new(
                Arc::clone(&wf_service),
                handle.clone(),
            )))
            .with_routine_executor(Arc::new(HarnessRoutineStepExecutor::new(
                Arc::clone(&wf_service),
                handle,
            )));

        // 1. Natural-language routine MUST fail closed when no AI driver is attached (never fake completed!).
        let nl_routine = rt
            .routines()
            .save_routine(RoutineSaveRequest {
                owner_id: "bot-42".to_string(),
                routine_id: None,
                is_channel: false,
                name: "Morning Briefing".to_string(),
                instruction: "Summarize unread updates and list top 3 priorities.".to_string(),
                timezone: "Asia/Shanghai".to_string(),
                active: true,
                schedule: None,
                webhook_event_type: None,
                webhook_filters: Vec::new(),
                webhook_secret: None,
                limit_policy: RoutineLimitPolicy::Wait,
                missed_policy: RoutineMissedPolicy::Skip,
                run_in: RoutineRunPlace::Chat,
            })
            .expect("save natural-language routine");

        let no_driver_err = rt
            .routines()
            .run_routine(RoutineRunRequest {
                owner_id: "bot-42".to_string(),
                routine_id: nl_routine.id.clone(),
                is_channel: false,
                kind: RoutineRunKind::Manual,
                source: None,
                payload: None,
                wait_id: None,
                quiet_no_update: false,
                report_text: None,
                await_events: Vec::new(),
            })
            .expect_err("natural-language routine must fail closed when no AI driver is attached");
        assert!(
            no_driver_err.contains("no WorkflowAiDriver configured"),
            "unexpected error without AI driver: {no_driver_err}"
        );

        // Dry-run returns a preview without invoking AI.
        let dry_routine = rt
            .routines()
            .run_routine(RoutineRunRequest {
                owner_id: "bot-42".to_string(),
                routine_id: nl_routine.id.clone(),
                is_channel: false,
                kind: RoutineRunKind::Manual,
                source: None,
                payload: Some("[dry_run]".to_string()),
                wait_id: None,
                quiet_no_update: false,
                report_text: None,
                await_events: Vec::new(),
            })
            .expect("dry-run natural-language routine returns preview");
        assert!(
            dry_routine.status.contains("dry_run"),
            "expected dry-run preview status, got: {}",
            dry_routine.status
        );

        // 2. Canvas LLM node fails closed without AI driver, validates on dry-run, and runs once attached.
        let llm_graph = WorkflowGraph {
            nodes: vec![
                WorkflowNode {
                    id: "trig_1".to_string(),
                    kind: WorkflowNodeKind::Trigger,
                    at: WorkflowPoint { x: 0.0, y: 0.0 },
                    size: None,
                    locked: None,
                    fields: BTreeMap::from([(
                        "trigger".to_string(),
                        WorkflowFieldValue::Text("manual".to_string()),
                    )]),
                    schedule: None,
                },
                WorkflowNode {
                    id: "llm_1".to_string(),
                    kind: WorkflowNodeKind::Llm,
                    at: WorkflowPoint { x: 260.0, y: 0.0 },
                    size: None,
                    locked: None,
                    fields: BTreeMap::from([
                        (
                            "prompt".to_string(),
                            WorkflowFieldValue::Text("Draft concise summary".to_string()),
                        ),
                        (
                            "owner_bot_id".to_string(),
                            WorkflowFieldValue::Text("bot-42".to_string()),
                        ),
                    ]),
                    schedule: None,
                },
            ],
            edges: vec![WorkflowEdge {
                id: "e1".to_string(),
                from: "trig_1".to_string(),
                to: "llm_1".to_string(),
                port_type: WorkflowPortType::Json,
                branch: None,
            }],
            strokes: Vec::new(),
        };

        let saved_llm = rt
            .workflows()
            .save_workflow(WorkflowSaveRequest {
                workflow_id: None,
                title: "LLM Summary Flow".to_string(),
                graph: llm_graph,
                raw_json_bytes: None,
                allow_loops: false,
                base_revision: None,
            })
            .expect("save llm workflow");

        let llm_dry = rt
            .workflows()
            .run_workflow(WorkflowRunRequest {
                workflow_id: saved_llm.workflow_id.clone(),
                run_id: None,
                payload: Some("[dry_run] preview".to_string()),
                approve_node: None,
                reject_node: None,
                idempotency_key: None,
            })
            .expect("llm dry-run validates without calling AI");
        assert_eq!(llm_dry.status, "completed");

        let llm_live_unconfigured = rt
            .workflows()
            .run_workflow(WorkflowRunRequest {
                workflow_id: saved_llm.workflow_id.clone(),
                run_id: None,
                payload: Some("live payload".to_string()),
                approve_node: None,
                reject_node: None,
                idempotency_key: None,
            })
            .expect("workflow run returns failed status");
        assert_eq!(llm_live_unconfigured.status, "failed");
        let failed_step = llm_live_unconfigured
            .steps
            .iter()
            .find(|s| s.node_id == "llm_1")
            .expect("llm_1 step present");
        assert!(
            failed_step
                .error
                .as_deref()
                .unwrap_or("")
                .contains("no WorkflowAiDriver configured"),
            "expected fail-closed error on llm_1, got {:?}",
            failed_step.error
        );

        // 3. Attach real AI driver via FabushiLocalHarness -> both natural-language routine & LLM node execute!
        let driver = Arc::new(CapturingTestAiDriver::default());
        harness.set_workflow_ai_driver(Arc::clone(&driver) as Arc<dyn fabushi_harness::workflows::WorkflowAiDriver>);

        let nl_ok = rt
            .routines()
            .run_routine(RoutineRunRequest {
                owner_id: "bot-42".to_string(),
                routine_id: nl_routine.id.clone(),
                is_channel: false,
                kind: RoutineRunKind::Manual,
                source: None,
                payload: None,
                wait_id: None,
                quiet_no_update: false,
                report_text: None,
                await_events: Vec::new(),
            })
            .expect("natural-language routine succeeds with attached AI driver");
        assert_eq!(nl_ok.status, "completed");

        let llm_live_ok = rt
            .workflows()
            .run_workflow(WorkflowRunRequest {
                workflow_id: saved_llm.workflow_id.clone(),
                run_id: None,
                payload: Some("live payload".to_string()),
                approve_node: None,
                reject_node: None,
                idempotency_key: None,
            })
            .expect("llm workflow succeeds with attached AI driver");
        assert_eq!(llm_live_ok.status, "completed");
        let llm_step = llm_live_ok
            .steps
            .iter()
            .find(|s| s.node_id == "llm_1")
            .expect("llm_1 completed step");
        assert!(
            llm_step
                .output
                .as_deref()
                .unwrap_or("")
                .contains("ai_done:Draft concise summary"),
            "expected AI response in llm_1 output, got {:?}",
            llm_step.output
        );

        let calls = driver.calls.lock();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "Summarize unread updates and list top 3 priorities.");
        assert_eq!(calls[0].1.as_deref(), Some("bot-42"));
        assert!(calls[1].0.contains("Draft concise summary"));
        assert_eq!(calls[1].1.as_deref(), Some("bot-42"));
    }

    #[tokio::test]
    async fn harness_executors_run_real_ai_step_and_zero_token_computer_script_and_sync_routines() {
        use async_trait::async_trait;
        use fabushi_harness::workflows::{
            AiStepOutcome, AiStepRequest, ComputerRunOutcome, ComputerRunRequest,
            SelfHealPatchProposal, TakeoverRequest, WorkflowAiDriver, WorkflowComputerBackend,
        };
        use parking_lot::Mutex;

        struct RecordingAiDriver {
            seen: Arc<Mutex<Vec<AiStepRequest>>>,
        }
        #[async_trait]
        impl WorkflowAiDriver for RecordingAiDriver {
            async fn run_ai_step(
                &self,
                prompt: &str,
                _model: Option<&str>,
                _max_tokens: Option<u32>,
            ) -> Result<AiStepOutcome, String> {
                Ok(AiStepOutcome {
                    output: json!({ "response_text": format!("legacy:{prompt}") }),
                    tokens_used: 10,
                })
            }

            async fn run_ai_step_with_request(
                &self,
                req: &AiStepRequest,
            ) -> Result<AiStepOutcome, String> {
                self.seen.lock().push(req.clone());
                let tokens = if req.dry_run { 0 } else { 42 };
                Ok(AiStepOutcome {
                    output: json!({
                        "response_text": format!(
                            "ai_ok:dry={}:bot={}:prompt={}",
                            req.dry_run,
                            req.owner_bot_id.as_deref().unwrap_or("none"),
                            req.prompt
                        )
                    }),
                    tokens_used: tokens,
                })
            }

            async fn propose_self_heal_patch(
                &self,
                _workflow: &DurableWorkflow,
                _failed_node: &FlowNode,
                _error_summary: &str,
            ) -> Result<SelfHealPatchProposal, String> {
                Err("not used".to_string())
            }
        }

        struct RecordingComputerBackend {
            seen: Arc<Mutex<Vec<ComputerRunRequest>>>,
            pause_on_blocked: bool,
        }
        #[async_trait]
        impl WorkflowComputerBackend for RecordingComputerBackend {
            async fn run_computer_script(
                &self,
                req: &ComputerRunRequest,
            ) -> Result<ComputerRunOutcome, String> {
                self.seen.lock().push(req.clone());
                if self.pause_on_blocked {
                    return Ok(ComputerRunOutcome::paused_checkpoint(
                        TakeoverRequest {
                            run_id: req.run_id.clone(),
                            node_id: req.node_id.clone(),
                            reason: "computer_control_kill_switch_active".to_string(),
                            page_url: None,
                            remote_stream_hint: None,
                            checkpoint_kind: Some("computer_blocked".to_string()),
                            screenshot_path: None,
                            step_index: Some(0),
                        },
                        Vec::new(),
                    ));
                }
                Ok(ComputerRunOutcome::completed(
                    json!({
                        "summary": format!(
                            "cua_ok:app={}:steps={}",
                            req.app.target_app.as_deref().unwrap_or("unknown"),
                            req.app.steps.len()
                        )
                    }),
                    vec![json!({ "step": 0, "ok": true })],
                    None,
                ))
            }
        }

        let tmp = tempfile::tempdir().expect("tempdir");
        let harness = FabushiLocalHarness::open_ephemeral(tmp.path(), tmp.path(), None)
            .expect("open harness");
        let wf_service = harness.workflow_service();
        let handle = tokio::runtime::Handle::current();

        let step_exec = HarnessWorkflowStepExecutor::new(Arc::clone(&wf_service), handle.clone())
            .with_owner_context(Some("bot_9001".to_string()), Some("user_42".to_string()));
        let routine_exec = HarnessRoutineStepExecutor::new(Arc::clone(&wf_service), handle.clone())
            .with_owner_user_id(Some("user_42".to_string()));

        // 1. Before attaching a WorkflowAiDriver, AiStep nodes and AI routines MUST fail closed!
        let llm_node = WorkflowNode {
            id: "llm_1".to_string(),
            kind: WorkflowNodeKind::Llm,
            at: WorkflowPoint { x: 100.0, y: 0.0 },
            size: None,
            locked: None,
            fields: BTreeMap::from([(
                "prompt".to_string(),
                WorkflowFieldValue::Text("Summarize daily invoices".to_string()),
            )]),
            schedule: None,
        };
        let err_without_driver = step_exec
            .execute_node(&llm_node, Some("3 invoices found"), Some("Manual"))
            .expect_err("Llm node must fail closed without WorkflowAiDriver");
        assert!(
            err_without_driver.contains("WorkflowAiDriver"),
            "unexpected error without driver: {err_without_driver}"
        );

        let rt = FabushiBotFusionRuntime::open(&tmp.path().join("fusion"))
            .expect("open fusion runtime")
            .with_workflow_service(Arc::clone(&wf_service))
            .with_workflow_executor(Arc::new(
                HarnessWorkflowStepExecutor::new(Arc::clone(&wf_service), handle.clone())
                    .with_owner_context(Some("bot_9001".to_string()), Some("user_42".to_string())),
            ))
            .with_routine_executor(Arc::new(
                HarnessRoutineStepExecutor::new(Arc::clone(&wf_service), handle.clone())
                    .with_owner_user_id(Some("user_42".to_string())),
            ));

        let ai_routine = rt
            .routines()
            .save_routine(RoutineSaveRequest {
                owner_id: "bot_9001".to_string(),
                routine_id: None,
                is_channel: false,
                name: "Morning AI Digest".to_string(),
                instruction: "Summarize today's pending approvals".to_string(),
                timezone: "Asia/Shanghai".to_string(),
                active: true,
                schedule: Some(RoutineSchedule::Daily {
                    time: "09:00".to_string(),
                }),
                webhook_event_type: None,
                webhook_filters: Vec::new(),
                webhook_secret: None,
                limit_policy: RoutineLimitPolicy::Skip,
                missed_policy: RoutineMissedPolicy::Skip,
                run_in: RoutineRunPlace::Chat,
            })
            .expect("save AI routine");

        let routine_err = routine_exec
            .run_routine(
                &ai_routine,
                &RoutineRunRequest {
                    owner_id: "bot_9001".to_string(),
                    routine_id: ai_routine.id.clone(),
                    is_channel: false,
                    kind: RoutineRunKind::Manual,
                    source: None,
                    payload: None,
                    wait_id: None,
                    quiet_no_update: false,
                    report_text: None,
                    await_events: Vec::new(),
                },
            )
            .expect_err("AI routine must fail closed when no WorkflowAiDriver is attached");
        assert!(
            routine_err.contains("WorkflowAiDriver"),
            "expected honest missing-driver error, got: {routine_err}"
        );

        // 2. Late-bind live WorkflowAiDriver via &self slot — immediately takes effect!
        let seen_ai = Arc::new(Mutex::new(Vec::new()));
        harness.set_ai_driver(Arc::new(RecordingAiDriver {
            seen: Arc::clone(&seen_ai),
        }));

        let dry_ai_out = step_exec
            .execute_node(&llm_node, None, Some("[dry_run] Test"))
            .expect("Llm dry-run must succeed with live AI driver");
        assert!(dry_ai_out.contains("ai_ok:dry=true:bot=bot_9001"));
        assert!(dry_ai_out.contains("0 Token"));

        let live_ai_out = step_exec
            .execute_node(&llm_node, Some("3 invoices found"), Some("Live run"))
            .expect("Llm live run must succeed with live AI driver");
        assert!(live_ai_out.contains("ai_ok:dry=false:bot=bot_9001"));
        assert!(live_ai_out.contains("3 invoices found"));
        assert!(live_ai_out.contains("42 Token"));

        // 3. Sync Bot Inspector Routine into FabushiWorkflowService & verify persisted schedule + delivery!
        let synced_rec = sync_fusion_routine_to_harness(
            &wf_service,
            &ai_routine,
            Some("9001".to_string()),
            Some("42".to_string()),
            Some(555),
            true,
        )
        .expect("sync routine to harness");
        assert_eq!(synced_rec.workflow_id, routine_workflow_id(&ai_routine.id));
        assert_eq!(synced_rec.mode, WorkflowExecutionMode::AiPrompt);
        assert_eq!(synced_rec.target_chat_id, Some(555));
        assert!(synced_rec.deliver_to_chat);
        assert!(synced_rec.enabled);
        assert_eq!(
            synced_rec.schedule,
            Some(ScheduleSpec::Cron {
                expression: "0 9 * * *".to_string(),
                timezone: Some("Asia/Shanghai".to_string()),
            })
        );

        let routine_live = routine_exec
            .run_routine(
                &ai_routine,
                &RoutineRunRequest {
                    owner_id: "bot_9001".to_string(),
                    routine_id: ai_routine.id.clone(),
                    is_channel: false,
                    kind: RoutineRunKind::Manual,
                    source: None,
                    payload: None,
                    wait_id: None,
                    quiet_no_update: false,
                    report_text: None,
                    await_events: Vec::new(),
                },
            )
            .expect("synced AI routine must execute via live WorkflowAiDriver");
        assert_eq!(routine_live.status, "completed");

        // Pausing the routine syncs `enabled = false` into FabushiWorkflowService.
        let mut paused_routine = ai_routine.clone();
        paused_routine.active = false;
        let updated_rec = sync_fusion_routine_to_harness(
            &wf_service,
            &paused_routine,
            Some("9001".to_string()),
            Some("42".to_string()),
            Some(555),
            true,
        )
        .expect("sync paused routine");
        assert!(!updated_rec.enabled);

        // 4. Zero-Token ComputerScript canvas Run block executes at 0 LLM tokens!
        let seen_cua = Arc::new(Mutex::new(Vec::new()));
        harness.set_computer_backend(Arc::new(RecordingComputerBackend {
            seen: Arc::clone(&seen_cua),
            pause_on_blocked: false,
        }));

        let cua_steps_json = serde_json::to_string(&vec![
            ComputerStep::FocusApp {
                app_name: "Calculator".to_string(),
                window_title: None,
            },
            ComputerStep::TypeText {
                window_id: None,
                text_template: "2+2".to_string(),
                press_enter: true,
            },
        ])
        .expect("serialize computer steps");

        let cua_node = WorkflowNode {
            id: "cua_1".to_string(),
            kind: WorkflowNodeKind::Run,
            at: WorkflowPoint { x: 240.0, y: 0.0 },
            size: None,
            locked: None,
            fields: BTreeMap::from([
                (
                    "run_mode".to_string(),
                    WorkflowFieldValue::Text("computer_script".to_string()),
                ),
                (
                    "computer_target_app".to_string(),
                    WorkflowFieldValue::Text("Calculator".to_string()),
                ),
                (
                    "computer_steps".to_string(),
                    WorkflowFieldValue::Text(cua_steps_json.clone()),
                ),
            ]),
            schedule: None,
        };
        let cua_out = step_exec
            .execute_node(&cua_node, None, Some("Live"))
            .expect("ComputerScript canvas node must run at 0 tokens");
        assert!(cua_out.contains("0 Token"), "must consume 0 tokens: {cua_out}");
        assert!(cua_out.contains("cua_ok:app=Calculator:steps=2"), "got: {cua_out}");
        {
            let calls = seen_cua.lock();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].owner_bot_id.as_deref(), Some("bot_9001"));
            assert_eq!(calls[0].owner_user_id.as_deref(), Some("user_42"));
        }

        // When blocked by kill-switch, ComputerScript returns checkpoint marker cleanly (never fake success).
        harness.set_computer_backend(Arc::new(RecordingComputerBackend {
            seen: Arc::clone(&seen_cua),
            pause_on_blocked: true,
        }));
        let blocked_err = step_exec
            .execute_node(&cua_node, None, Some("Live"))
            .expect_err("blocked computer script must surface checkpoint marker");
        assert!(
            blocked_err.starts_with(CHECKPOINT_MARKER_PREFIX)
                && blocked_err.contains("computer_control_kill_switch_active"),
            "expected checkpoint marker on blocked CUA, got: {blocked_err}"
        );
    }
}
