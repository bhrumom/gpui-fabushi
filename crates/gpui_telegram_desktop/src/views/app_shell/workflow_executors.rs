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
    BrowserExecutionTarget, CreateWorkflowInput, DurableWorkflow, ExecutionSurface,
    FABUSHI_INTERNAL_RUNTIME, FabushiWorkflowService, FlowNode, FlowNodeKind, RunOp,
    SelfHealPolicy, UpdateWorkflowInput, WorkflowExecutionMode, WorkflowRunOptions,
    WorkflowRunReport, WorkflowRunStatus,
};
use fabushi_ui_specs::contracts::routines::RoutineSchedule;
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
                Value::Object(map) if map.get("response").and_then(Value::as_str).is_some() => map
                    .get("response")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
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
    let http_url = node_field_str(node, "http_url");
    let tool_name = node_field_str(node, "tool_name");

    let resolved_mode = explicit_mode.unwrap_or_else(|| {
        if browser_app.is_some() || browser_steps.is_some() || browser_url.is_some() {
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
}

impl HarnessWorkflowStepExecutor {
    pub fn new(
        workflow_service: Arc<FabushiWorkflowService>,
        tokio_handle: tokio::runtime::Handle,
    ) -> Self {
        Self {
            workflow_service,
            tokio_handle,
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
        match node.kind {
            WorkflowNodeKind::Run => {
                let (op, mode) = build_run_op_for_canvas_node(node, upstream_output, payload)?;
                let wf_id = format!("studio_{}_{}", node.id, Uuid::new_v4().simple());
                let wf = DurableWorkflow {
                    workflow_id: wf_id.clone(),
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
                            },
                        )
                        .await
                })
                .map_err(|e| format!("Fabushi workflow engine error: {e}"))?;

                match report.status {
                    WorkflowRunStatus::Completed => Ok(format_report_preview(&report)),
                    WorkflowRunStatus::PausedForTakeover => {
                        let reason = report
                            .pending_takeover
                            .as_ref()
                            .map(|t| t.reason.clone())
                            .unwrap_or_else(|| "Human browser takeover required".to_string());
                        Err(format!(
                            "{CHECKPOINT_MARKER_PREFIX}{}|{reason}",
                            report.run_id
                        ))
                    }
                    WorkflowRunStatus::PausedForApproval => {
                        let reason = report
                            .pending_approval_reason
                            .clone()
                            .unwrap_or_else(|| "Approval required".to_string());
                        Err(format!(
                            "{CHECKPOINT_MARKER_PREFIX}{}|{reason}",
                            report.run_id
                        ))
                    }
                    _ => Err(report
                        .error
                        .clone()
                        .unwrap_or_else(|| format_report_preview(&report))),
                }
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
            WorkflowNodeKind::Llm | WorkflowNodeKind::Agent => {
                let prompt = node_field_str(node, "prompt")
                    .or_else(|| node_field_str(node, "instructions"))
                    .unwrap_or("");
                if dry_run {
                    return Ok(format!(
                        "[{FABUSHI_INTERNAL_RUNTIME} · Dry-Run] {} node '{}' validated (prompt len={})",
                        node.kind.as_str(),
                        node.id,
                        prompt.chars().count()
                    ));
                }
                if prompt.trim().is_empty() {
                    return Err(format!(
                        "{} node '{}' requires a non-empty prompt or instructions",
                        node.kind.as_str(),
                        node.id
                    ));
                }

                let effective_prompt = match upstream_output.map(str::trim).filter(|s| !s.is_empty())
                {
                    Some(upstream) => format!("{prompt}\n\n[Upstream Output]\n{upstream}"),
                    None => prompt.to_string(),
                };
                let model = node_field_str(node, "model").map(str::to_string);
                let max_tokens =
                    node_field_str(node, "max_tokens").and_then(|raw| raw.parse::<u32>().ok());
                let owner_bot_id = node_field_str(node, "owner_bot_id")
                    .or_else(|| node_field_str(node, "bot_id"))
                    .map(str::to_string);
                let safe_node_id = sanitize_workflow_segment(&node.id, "ai_step");
                let wf_id = format!("studio_ai_{}_{}", safe_node_id, Uuid::new_v4().simple());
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
                                source: "manual".to_string(),
                            },
                        ),
                        FlowNode::new(
                            safe_node_id,
                            title,
                            FlowNodeKind::AiStep {
                                prompt_template: effective_prompt,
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

                let mut inputs_map = serde_json::Map::new();
                if let Some(up) = upstream_output {
                    inputs_map.insert("upstream".to_string(), Value::String(up.to_string()));
                }
                if let Some(pl) = payload {
                    inputs_map.insert("payload".to_string(), Value::String(pl.to_string()));
                }
                inputs_map.insert("dry_run".to_string(), Value::Bool(false));
                if let Some(bid) = owner_bot_id {
                    inputs_map.insert("owner_bot_id".to_string(), Value::String(bid));
                }
                let inputs = Value::Object(inputs_map);

                let svc = Arc::clone(&self.workflow_service);
                let report = block_on_workflow_future(&self.tokio_handle, async move {
                    svc.engine()
                        .run_with_options(
                            &wf,
                            WorkflowRunOptions {
                                dry_run: false,
                                trigger_source: "manual".to_string(),
                                inputs,
                                surface: ExecutionSurface::Desktop,
                                strict_zero_token: false,
                            },
                        )
                        .await
                })
                .map_err(|e| format!("Fabushi workflow engine error: {e}"))?;

                match report.status {
                    WorkflowRunStatus::Completed => Ok(format_report_preview(&report)),
                    WorkflowRunStatus::PausedForTakeover => {
                        let reason = report
                            .pending_takeover
                            .as_ref()
                            .map(|t| t.reason.clone())
                            .unwrap_or_else(|| "Human browser takeover required".to_string());
                        Err(format!(
                            "{CHECKPOINT_MARKER_PREFIX}{}|{reason}",
                            report.run_id
                        ))
                    }
                    WorkflowRunStatus::PausedForApproval => {
                        let reason = report
                            .pending_approval_reason
                            .clone()
                            .unwrap_or_else(|| "Approval required".to_string());
                        Err(format!(
                            "{CHECKPOINT_MARKER_PREFIX}{}|{reason}",
                            report.run_id
                        ))
                    }
                    _ => Err(report
                        .error
                        .clone()
                        .unwrap_or_else(|| format_report_preview(&report))),
                }
            }
            WorkflowNodeKind::Image => {
                let prompt = node_field_str(node, "prompt")
                    .or_else(|| node_field_str(node, "instructions"))
                    .unwrap_or("");
                if dry_run {
                    return Ok(format!(
                        "[{FABUSHI_INTERNAL_RUNTIME} · Dry-Run] {} node '{}' validated (prompt len={})",
                        node.kind.as_str(),
                        node.id,
                        prompt.chars().count()
                    ));
                }
                Err(format!(
                    "no_llm_provider_configured: '{}' node '{}' requires an active AI image provider (or use a 0-Token Run Script/Browser block)",
                    node.kind.as_str(),
                    node.id
                ))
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
}

impl HarnessRoutineStepExecutor {
    pub fn new(
        workflow_service: Arc<FabushiWorkflowService>,
        tokio_handle: tokio::runtime::Handle,
    ) -> Self {
        Self {
            workflow_service,
            tokio_handle,
        }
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

        // 1. If the routine directly maps to a registered FabushiWorkflowService workflow, run it!
        let target_wf_id = instr
            .strip_prefix("workflow_id:")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(routine.id.as_str());
        if let Ok(Some(_)) = self.workflow_service.get_workflow(target_wf_id) {
            let svc = Arc::clone(&self.workflow_service);
            let wf_id = target_wf_id.to_string();
            let inputs = json!({
                "routine_id": routine.id,
                "owner_id": routine.owner_id,
                "owner_bot_id": routine.owner_id,
                "payload": req.payload,
            });
            let report = block_on_workflow_future(&self.tokio_handle, async move {
                svc.run_workflow_now(&wf_id, dry_run, inputs).await
            })
            .map_err(|e| format!("workflow routine execution failed: {e}"))?;
            return Ok(RoutineRunOutcome {
                run_id: report.run_id,
                status: report.status.as_str().to_string(),
            });
        }

        let safe_routine_id = sanitize_workflow_segment(&routine.id, "routine");
        let wf_name = if routine.name.trim().is_empty() {
            format!("Routine {}", routine.id)
        } else {
            routine.name.clone()
        };

        // 2. If the routine instruction specifies an inline script (`sh:`, `bash:`, `python3:`, `node:`),
        //    execute it deterministically at 0 LLM tokens inside Fabushi's DurableWorkflowEngine!
        // 3. Otherwise, natural-language routines execute via a real `FlowNodeKind::AiStep`
        //    (`WorkflowExecutionMode::AiPrompt`), failing closed if no real AI provider is ready.
        let (wf, mode) = if let Some((interp, code)) = parse_prefixed_script(instr) {
            (
                DurableWorkflow::inline_script(
                    format!("routine_{safe_routine_id}"),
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
                return Err("routine instruction cannot be empty".to_string());
            }
            (
                DurableWorkflow {
                    workflow_id: format!("routine_{safe_routine_id}"),
                    name: wf_name.clone(),
                    version: 1,
                    description: format!("Routine {wf_name}"),
                    nodes: vec![
                        FlowNode::new(
                            "trigger",
                            "Trigger",
                            FlowNodeKind::Trigger {
                                source: "routine".to_string(),
                            },
                        ),
                        FlowNode::new(
                            "ai_step",
                            wf_name,
                            FlowNodeKind::AiStep {
                                prompt_template: instr.to_string(),
                                model: None,
                                max_tokens: None,
                            },
                        ),
                    ],
                    self_heal: SelfHealPolicy::default(),
                },
                WorkflowExecutionMode::AiPrompt,
            )
        };

        self.workflow_service
            .validate_workflow(&wf, mode, None)
            .into_result()
            .map_err(|e| format!("routine validation failed: {e}"))?;

        if dry_run && mode == WorkflowExecutionMode::AiPrompt {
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
            "owner_bot_id": routine.owner_id,
            "payload": req.payload,
            "report_text": req.report_text,
        });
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

fn parse_prefixed_script(raw: &str) -> Option<(String, String)> {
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

    let expr = match node.schedule.as_ref()? {
        RoutineSchedule::Hourly { minute } => format!("{minute} * * * *"),
        RoutineSchedule::Daily { time } => {
            let (hh, mm) = split_hhmm(time)?;
            format!("{mm} {hh} * * *")
        }
        RoutineSchedule::Weekdays { time } => {
            let (hh, mm) = split_hhmm(time)?;
            format!("{mm} {hh} * * 1-5")
        }
        RoutineSchedule::Weekly { weekday, time } => {
            let (hh, mm) = split_hhmm(time)?;
            format!("{mm} {hh} * * {weekday}")
        }
        RoutineSchedule::Monthly { day, time } => {
            let (hh, mm) = split_hhmm(time)?;
            format!("{mm} {hh} {day} * *")
        }
        RoutineSchedule::Custom { expression } => expression.trim().to_string(),
        _ => return None,
    };

    Some((
        ScheduleSpec::Cron {
            expression: expr,
            timezone: tz.or_else(|| Some("Asia/Shanghai".to_string())),
        },
        misfire,
    ))
}

fn split_hhmm(time: &str) -> Option<(u8, u8)> {
    let (h, m) = time.trim().split_once(':')?;
    let hh = h.parse::<u8>().ok()?;
    let mm = m.parse::<u8>().ok()?;
    (hh <= 23 && mm <= 59).then_some((hh, mm))
}

/// Synchronizes a Workflows Studio canvas workflow that contains a `schedule` Trigger + zero-token
/// `Run` node(s) into Layer-1 [`FabushiWorkflowService`] so Desktop's background `FabushiScheduler`
/// genuinely executes it on schedule (including monthly cron + wake catch-up).
pub fn sync_studio_workflow_to_harness(
    service: &FabushiWorkflowService,
    workflow_id: &str,
    title: &str,
    graph: &WorkflowGraph,
    paused: bool,
) -> Result<bool, String> {
    let schedule_info = graph
        .nodes
        .iter()
        .find_map(extract_trigger_schedule_spec);
    let Some((schedule, misfire_policy)) = schedule_info else {
        return Ok(false);
    };

    let mut ops = Vec::new();
    let mut mode = WorkflowExecutionMode::ZeroTokenWorkflow;
    for node in &graph.nodes {
        if node.kind == WorkflowNodeKind::Run {
            if let Ok((op, op_mode)) = build_run_op_for_canvas_node(node, None, None) {
                if op_mode == WorkflowExecutionMode::ZeroTokenScript && ops.is_empty() {
                    mode = WorkflowExecutionMode::ZeroTokenScript;
                }
                ops.push(op);
            }
        }
    }
    if ops.is_empty() {
        return Ok(false);
    }

    let harness_wf_id = format!("studio_{workflow_id}");
    let durable = DurableWorkflow {
        workflow_id: harness_wf_id.clone(),
        name: title.to_string(),
        version: 1,
        description: format!("Scheduled from Workflows Studio: {title}"),
        nodes: vec![
            FlowNode::new(
                "trigger",
                "Schedule Trigger",
                FlowNodeKind::Trigger {
                    source: "schedule".to_string(),
                },
            ),
            FlowNode::new(
                "run_steps",
                title.to_string(),
                FlowNodeKind::Run {
                    ops,
                    max_loop_items: 64,
                },
            ),
        ],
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
                    },
                )
                .map_err(|e| e.to_string())?;
        }
        Ok(None) => {
            service
                .create_workflow(CreateWorkflowInput {
                    owner_bot_id: None,
                    owner_user_id: None,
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
}
