//! Pure Layer-1 Zero-Token Automation Distillation Compiler (`distill.rs`).
//!
//! Compiles recorded or declared Web (`BrowserScript`), Desktop/Software (`ComputerScript`),
//! Local Script (`ShellScript`), HTTP (`HttpFetch`), Tool (`ToolCall`), and durable `Sleep`
//! segments into a single validated, parameterized, strictly **0-Token** [`DurableWorkflow`]
//! supporting multi-step DAGs across Web + Software + Computer + Script + HTTP!

use std::collections::BTreeMap;

use bot_browser::script_app::AutomationScriptApp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::scheduler::ScheduleSpec;
use crate::workflows::computer_bridge::{
    COMPUTER_SCRIPT_SCHEMA_VERSION, ComputerParameter, ComputerScriptApp, ComputerStep,
};
use crate::workflows::model::{
    BrowserExecutionTarget, DurableWorkflow, FlowNode, FlowNodeKind, RunOp, SelfHealPolicy,
    WorkflowExecutionMode,
};
use crate::workflows::validator::{ValidationReport, validate_workflow};

fn default_trigger_source() -> String {
    "schedule".to_string()
}

fn default_true() -> bool {
    true
}

/// Single composable zero-token automation segment compiled by [`distill_zero_token_workflow`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DistillSegment {
    Browser {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default)]
        title: String,
        app: AutomationScriptApp,
        #[serde(default)]
        params: BTreeMap<String, String>,
        #[serde(default)]
        route: BrowserExecutionTarget,
        #[serde(default)]
        has_http_fallback: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_namespace: Option<String>,
        #[serde(default = "default_true")]
        auto_checkpoint_on_protected_page: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_key: Option<String>,
    },
    Computer {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default)]
        title: String,
        app: ComputerScriptApp,
        #[serde(default)]
        params: BTreeMap<String, String>,
        #[serde(default = "default_true")]
        auto_checkpoint_on_blocked: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_key: Option<String>,
    },
    Script {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default)]
        title: String,
        #[serde(default)]
        program: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        interpreter: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inline_script: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_secs: Option<u64>,
        #[serde(default = "default_true")]
        allow_workspace_write: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_key: Option<String>,
    },
    Http {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default)]
        title: String,
        method: String,
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_key: Option<String>,
    },
    Tool {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default)]
        title: String,
        tool_name: String,
        #[serde(default)]
        args: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_key: Option<String>,
    },
    Sleep {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default)]
        title: String,
        duration_ms: u64,
    },
}

/// Request payload for compiling one or more automation segments into a 0-Token [`DurableWorkflow`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DistillAutomationRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_trigger_source")]
    pub trigger_source: String,
    /// Shared default parameters merged into Browser/Computer segments unless overridden per-segment.
    #[serde(default)]
    pub parameters: BTreeMap<String, String>,
    pub segments: Vec<DistillSegment>,
    #[serde(default)]
    pub self_heal: SelfHealPolicy,
}

/// Validated zero-token workflow compilation artifact returned by [`distill_zero_token_workflow`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DistilledWorkflowArtifact {
    pub workflow: DurableWorkflow,
    pub mode: WorkflowExecutionMode,
    pub validation: ValidationReport,
    pub step_count: usize,
    pub has_browser: bool,
    pub has_computer: bool,
    pub has_script: bool,
    pub has_http: bool,
}

/// Wraps a sequence of recorded or declared [`ComputerStep`]s into a reusable [`ComputerScriptApp`].
pub fn distill_computer_steps_to_app(
    app_id: Option<String>,
    name: impl Into<String>,
    description: impl Into<String>,
    target_app: Option<String>,
    computer_node_id: Option<String>,
    steps: Vec<ComputerStep>,
    parameters: Vec<ComputerParameter>,
) -> Result<ComputerScriptApp, String> {
    let name_str = name.into();
    if name_str.trim().is_empty() {
        return Err("computer script app name cannot be empty".to_string());
    }
    if steps.is_empty() {
        return Err(
            "computer script app must contain at least one deterministic ComputerStep".to_string(),
        );
    }
    let resolved_id = app_id
        .map(|s| sanitize_identifier(&s))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("capp_{}", Uuid::new_v4().simple()));
    let slug = slugify(&name_str);
    Ok(ComputerScriptApp {
        schema_version: COMPUTER_SCRIPT_SCHEMA_VERSION,
        app_id: resolved_id,
        slug,
        name: name_str,
        version: "1.0.0".to_string(),
        description: description.into(),
        target_app,
        target_bundle_id: None,
        computer_node_id,
        background_preferred: true,
        parameters,
        steps,
        source_trace_summary: None,
    })
}

/// Compiles Web, Computer/Software, Script, HTTP, Tool, and Sleep segments into a single
/// validated, parameterized, strictly **0-Token** [`DurableWorkflow`] DAG.
pub fn distill_zero_token_workflow(
    req: DistillAutomationRequest,
    schedule: Option<&ScheduleSpec>,
) -> Result<DistilledWorkflowArtifact, String> {
    if req.name.trim().is_empty() {
        return Err("distilled workflow name cannot be empty".to_string());
    }
    if req.segments.is_empty() {
        return Err(
            "distill_zero_token_workflow requires at least one automation segment".to_string(),
        );
    }

    let workflow_id = req
        .workflow_id
        .as_deref()
        .map(sanitize_identifier)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("wf_{}", Uuid::new_v4().simple()));

    let trigger_src = if req.trigger_source.trim().is_empty() {
        if schedule.is_some() {
            "schedule".to_string()
        } else {
            "manual".to_string()
        }
    } else {
        req.trigger_source.trim().to_string()
    };

    let mut nodes = Vec::with_capacity(req.segments.len() + 1);
    nodes.push(FlowNode::new(
        "trigger",
        "Trigger",
        FlowNodeKind::Trigger {
            source: trigger_src,
        },
    ));

    let mut prev_node_id = "trigger".to_string();
    let mut has_browser = false;
    let mut has_computer = false;
    let mut has_script = false;
    let mut has_http = false;
    let mut all_scripts = true;
    let mut total_steps = 0usize;

    for (idx, segment) in req.segments.into_iter().enumerate() {
        let ordinal = idx + 1;
        let (raw_id, raw_title, op, seg_steps) = match segment {
            DistillSegment::Browser {
                id,
                title,
                app,
                params,
                route,
                has_http_fallback,
                session_namespace,
                auto_checkpoint_on_protected_page,
                output_key,
            } => {
                has_browser = true;
                all_scripts = false;
                let step_len = app.steps.len();
                let merged_params = merge_params(&req.parameters, params);
                let ns = session_namespace.or_else(|| Some(format!("wf:{workflow_id}")));
                let default_title = if title.trim().is_empty() {
                    format!("Web: {}", app.name)
                } else {
                    title
                };
                (
                    id.unwrap_or_else(|| format!("browser_step_{ordinal}")),
                    default_title,
                    RunOp::BrowserScript {
                        app,
                        params: merged_params,
                        route,
                        has_http_fallback,
                        session_namespace: ns,
                        auto_checkpoint_on_protected_page,
                        output_key: output_key.or_else(|| Some(format!("browser_{ordinal}"))),
                    },
                    step_len,
                )
            }
            DistillSegment::Computer {
                id,
                title,
                app,
                params,
                auto_checkpoint_on_blocked,
                output_key,
            } => {
                has_computer = true;
                all_scripts = false;
                let step_len = app.steps.len();
                let merged_params = merge_params(&req.parameters, params);
                let default_title = if title.trim().is_empty() {
                    format!("Computer: {}", app.name)
                } else {
                    title
                };
                (
                    id.unwrap_or_else(|| format!("computer_step_{ordinal}")),
                    default_title,
                    RunOp::ComputerScript {
                        app,
                        params: merged_params,
                        auto_checkpoint_on_blocked,
                        output_key: output_key.or_else(|| Some(format!("computer_{ordinal}"))),
                    },
                    step_len,
                )
            }
            DistillSegment::Script {
                id,
                title,
                program,
                args,
                interpreter,
                inline_script,
                cwd,
                env,
                timeout_secs,
                allow_workspace_write,
                output_key,
            } => {
                has_script = true;
                let default_title = if title.trim().is_empty() {
                    format!("Script step {ordinal}")
                } else {
                    title
                };
                (
                    id.unwrap_or_else(|| format!("script_step_{ordinal}")),
                    default_title,
                    RunOp::ShellScript {
                        program,
                        args,
                        interpreter,
                        inline_script,
                        cwd,
                        env,
                        timeout_secs,
                        allow_workspace_write,
                        output_key: output_key.or_else(|| Some(format!("script_{ordinal}"))),
                    },
                    1,
                )
            }
            DistillSegment::Http {
                id,
                title,
                method,
                url,
                headers,
                body,
                output_key,
            } => {
                has_http = true;
                all_scripts = false;
                let default_title = if title.trim().is_empty() {
                    format!("HTTP {} step {ordinal}", method.to_ascii_uppercase())
                } else {
                    title
                };
                (
                    id.unwrap_or_else(|| format!("http_step_{ordinal}")),
                    default_title,
                    RunOp::HttpFetch {
                        method,
                        url,
                        headers,
                        body,
                        output_key: output_key.or_else(|| Some(format!("http_{ordinal}"))),
                    },
                    1,
                )
            }
            DistillSegment::Tool {
                id,
                title,
                tool_name,
                args,
                output_key,
            } => {
                all_scripts = false;
                let default_title = if title.trim().is_empty() {
                    format!("Tool: {tool_name}")
                } else {
                    title
                };
                (
                    id.unwrap_or_else(|| format!("tool_step_{ordinal}")),
                    default_title,
                    RunOp::ToolCall {
                        tool_name,
                        args,
                        output_key: output_key.or_else(|| Some(format!("tool_{ordinal}"))),
                    },
                    1,
                )
            }
            DistillSegment::Sleep {
                id,
                title,
                duration_ms,
            } => {
                all_scripts = false;
                let default_title = if title.trim().is_empty() {
                    format!("Wait {duration_ms}ms")
                } else {
                    title
                };
                (
                    id.unwrap_or_else(|| format!("sleep_step_{ordinal}")),
                    default_title,
                    RunOp::Sleep { duration_ms },
                    1,
                )
            }
        };

        total_steps = total_steps.saturating_add(seg_steps);
        let node_id = {
            let clean = sanitize_identifier(&raw_id);
            if clean.is_empty() || clean == "trigger" {
                format!("step_{ordinal}")
            } else {
                clean
            }
        };

        let mut node = FlowNode::new(
            node_id.clone(),
            raw_title,
            FlowNodeKind::Run {
                ops: vec![op],
                max_loop_items: 64,
            },
        );
        node.depends_on = vec![prev_node_id];
        prev_node_id = node_id;
        nodes.push(node);
    }

    let mode = if all_scripts {
        WorkflowExecutionMode::ZeroTokenScript
    } else {
        WorkflowExecutionMode::ZeroTokenWorkflow
    };

    let description = if req.description.trim().is_empty() {
        format!("Distilled 0-token automation workflow: {}", req.name.trim())
    } else {
        req.description
    };

    let workflow = DurableWorkflow {
        workflow_id,
        name: req.name.trim().to_string(),
        version: 1,
        description,
        nodes,
        self_heal: req.self_heal,
    };

    let validation = validate_workflow(&workflow, mode, schedule);
    if !validation.valid {
        validation.clone().into_result()?;
    }

    Ok(DistilledWorkflowArtifact {
        workflow,
        mode,
        validation,
        step_count: total_steps,
        has_browser,
        has_computer,
        has_script,
        has_http,
    })
}

fn merge_params(
    defaults: &BTreeMap<String, String>,
    overrides: BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut merged = defaults.clone();
    for (k, v) in overrides {
        merged.insert(k, v);
    }
    merged
}

fn sanitize_identifier(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || ch == '.' {
            out.push(ch);
        } else if ch.is_whitespace() {
            out.push('_');
        }
    }
    out.trim_matches('.').to_string()
}

fn slugify(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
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
        "computer-automation".to_string()
    } else {
        trimmed
    }
}
