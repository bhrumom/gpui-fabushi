//! Fail-closed workflow validator checking DAG acyclicity, cron+timezone validity,
//! strict zero-token mode invariants, literal URL safety, and forbidding external OS
//! schedulers (`launchctl`, `LaunchAgents`, `crontab`, `schtasks`, `systemd`) inside scripts.

use std::collections::{HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::scheduler::ScheduleSpec;
use crate::scheduler::cron::validate_schedule_spec;
use crate::workflows::computer_bridge::ComputerStep;
use crate::workflows::model::{
    DurableWorkflow, FlowNodeKind, RunOp, WorkflowExecutionMode,
};
use crate::workflows::script_safety::INTERNAL_SCHEDULE_HINT;
pub use crate::workflows::script_safety::{
    ScriptSafetyFinding, ScriptSafetyKind, detect_external_scheduler_command,
    detect_remote_pipe_to_shell, has_path_traversal, scan_script_safety,
};
use crate::workflows::script_store::{parse_pep723_metadata, validate_managed_segment};

/// Single structured validation finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationIssue {
    pub code: String,
    pub field: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// Complete validation report returned by [`validate_workflow`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationReport {
    pub valid: bool,
    pub issues: Vec<ValidationIssue>,
}

impl ValidationReport {
    pub fn into_result(self) -> Result<(), String> {
        if self.valid {
            return Ok(());
        }
        let summary = self
            .issues
            .iter()
            .map(|i| match &i.hint {
                Some(h) => format!("[{}] {}: {} (Fix: {h})", i.code, i.field, i.message),
                None => format!("[{}] {}: {}", i.code, i.field, i.message),
            })
            .collect::<Vec<_>>()
            .join("; ");
        Err(summary)
    }
}

/// Validates a [`DurableWorkflow`], its [`WorkflowExecutionMode`], and optional [`ScheduleSpec`].
pub fn validate_workflow(
    workflow: &DurableWorkflow,
    mode: WorkflowExecutionMode,
    schedule: Option<&ScheduleSpec>,
) -> ValidationReport {
    let mut issues = Vec::new();

    if let Err(msg) = validate_managed_segment("workflow_id", &workflow.workflow_id) {
        issues.push(ValidationIssue {
            code: "invalid_workflow_id".to_string(),
            field: "workflow_id".to_string(),
            message: msg,
            hint: Some("Use a non-empty identifier with [a-zA-Z0-9._-] only".to_string()),
        });
    }

    if workflow.name.trim().is_empty() {
        issues.push(ValidationIssue {
            code: "empty_name".to_string(),
            field: "name".to_string(),
            message: "workflow name cannot be empty".to_string(),
            hint: Some("Provide a human-readable workflow name".to_string()),
        });
    }

    if workflow.nodes.is_empty() {
        issues.push(ValidationIssue {
            code: "empty_nodes".to_string(),
            field: "nodes".to_string(),
            message: "workflow must contain at least one node".to_string(),
            hint: Some("Add a Trigger and at least one Run node".to_string()),
        });
    }

    if let Some(spec) = schedule {
        if let Err(err) = validate_schedule_spec(spec) {
            issues.push(ValidationIssue {
                code: "invalid_schedule".to_string(),
                field: "schedule".to_string(),
                message: err.to_string(),
                hint: Some(
                    "Use 5-field cron (`0 9 1 * *`), macro (`@monthly`, `@daily`), `@every <dur>`, and valid IANA timezone (`Asia/Shanghai`, `UTC`)".to_string(),
                ),
            });
        }
    }

    let mut seen_ids: HashSet<String> = HashSet::new();
    for (idx, node) in workflow.nodes.iter().enumerate() {
        let node_field = format!("nodes[{idx}]");
        if let Err(msg) = validate_managed_segment("node.id", &node.id) {
            issues.push(ValidationIssue {
                code: "invalid_node_id".to_string(),
                field: format!("{node_field}.id"),
                message: msg,
                hint: Some("Use a unique node ID with [a-zA-Z0-9._-] only".to_string()),
            });
        } else if !seen_ids.insert(node.id.clone()) {
            issues.push(ValidationIssue {
                code: "duplicate_node_id".to_string(),
                field: format!("{node_field}.id"),
                message: format!("duplicate node id `{}`", node.id),
                hint: Some("Assign a unique `id` to every node".to_string()),
            });
        }

        match &node.kind {
            FlowNodeKind::Trigger { source } => {
                if source.trim().is_empty() {
                    issues.push(ValidationIssue {
                        code: "empty_trigger_source".to_string(),
                        field: format!("{node_field}.source"),
                        message: "trigger source cannot be empty".to_string(),
                        hint: Some("Use e.g. `schedule`, `manual`, `webhook`, or `file_watch`".to_string()),
                    });
                }
            }
            FlowNodeKind::AiStep {
                prompt_template,
                bound_plugin_app_ids,
                bound_plugin_automation_id,
                ..
            } => {
                if mode.is_strictly_zero_token() {
                    issues.push(ValidationIssue {
                        code: "ai_step_in_zero_token_mode".to_string(),
                        field: format!("{node_field}.kind"),
                        message: format!(
                            "node `{}` uses `AiStep`, which is forbidden in `{}` mode",
                            node.id,
                            mode.as_str()
                        ),
                        hint: Some(
                            "Remove AiStep to keep 0 LLM tokens, or switch execution mode to `hybrid_workflow`"
                                .to_string(),
                        ),
                    });
                }
                if prompt_template.trim().is_empty() {
                    issues.push(ValidationIssue {
                        code: "empty_ai_prompt".to_string(),
                        field: format!("{node_field}.prompt_template"),
                        message: "AiStep prompt_template cannot be empty".to_string(),
                        hint: None,
                    });
                }
                for (p_idx, app_id) in bound_plugin_app_ids.iter().enumerate() {
                    if let Err(msg) = validate_managed_segment("bound_plugin_app_id", app_id) {
                        issues.push(ValidationIssue {
                            code: "invalid_plugin_app_id".to_string(),
                            field: format!("{node_field}.bound_plugin_app_ids[{p_idx}]"),
                            message: msg,
                            hint: Some(
                                "Reference an installed plugin `app_id` without path separators"
                                    .to_string(),
                            ),
                        });
                    }
                }
                if let Some(aid) = bound_plugin_automation_id.as_deref() {
                    if let Err(msg) = validate_managed_segment("bound_plugin_automation_id", aid) {
                        issues.push(ValidationIssue {
                            code: "invalid_plugin_automation_id".to_string(),
                            field: format!("{node_field}.bound_plugin_automation_id"),
                            message: msg,
                            hint: Some(
                                "Reference a valid plugin automation identifier without path separators"
                                    .to_string(),
                            ),
                        });
                    }
                }
            }
            FlowNodeKind::Approval { reason_template } => {
                if reason_template.trim().is_empty() {
                    issues.push(ValidationIssue {
                        code: "empty_approval_reason".to_string(),
                        field: format!("{node_field}.reason_template"),
                        message: "Approval reason_template cannot be empty".to_string(),
                        hint: None,
                    });
                }
            }
            FlowNodeKind::Run { ops, .. } => {
                if ops.is_empty() {
                    issues.push(ValidationIssue {
                        code: "empty_run_ops".to_string(),
                        field: format!("{node_field}.ops"),
                        message: format!("Run node `{}` must contain at least one op", node.id),
                        hint: Some(
                            "Add a ShellScript, BrowserScript, HttpFetch, ToolCall, or Transform op"
                                .to_string(),
                        ),
                    });
                }
                for (op_idx, op) in ops.iter().enumerate() {
                    validate_run_op(op, &format!("{node_field}.ops[{op_idx}]"), &mut issues);
                }
            }
        }
    }

    validate_dag_acyclic(workflow, &seen_ids, &mut issues);

    ValidationReport {
        valid: issues.is_empty(),
        issues,
    }
}

fn validate_run_op(op: &RunOp, field: &str, issues: &mut Vec<ValidationIssue>) {
    match op {
        RunOp::ShellScript {
            program,
            args,
            interpreter,
            inline_script,
            cwd,
            ..
        } => {
            let has_inline = inline_script
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
            let has_program = !program.trim().is_empty();
            if !has_inline && !has_program {
                issues.push(ValidationIssue {
                    code: "empty_shell_script".to_string(),
                    field: field.to_string(),
                    message: "ShellScript requires non-empty `program` or `inline_script`"
                        .to_string(),
                    hint: Some(
                        "Specify `interpreter` + `inline_script`, or an explicit `program` + `args`"
                            .to_string(),
                    ),
                });
            }

            push_script_safety_issues(issues, field, "program", program);
            push_path_traversal_issue(issues, field, "program", program);
            if let Some(interp) = interpreter {
                push_script_safety_issues(issues, field, "interpreter", interp);
                push_path_traversal_issue(issues, field, "interpreter", interp);
            }
            if let Some(dir) = cwd {
                push_path_traversal_issue(issues, field, "cwd", dir);
                if dir.trim() == "/" {
                    issues.push(ValidationIssue {
                        code: "unsafe_script_cwd".to_string(),
                        field: format!("{field}.cwd"),
                        message: "workflow script `cwd` must not be filesystem root `/`".to_string(),
                        hint: Some("Omit `cwd` to use the isolated workflow workdir".to_string()),
                    });
                }
            }
            for (i, arg) in args.iter().enumerate() {
                let sub = format!("args[{i}]");
                push_script_safety_issues(issues, field, &sub, arg);
                push_path_traversal_issue(issues, field, &sub, arg);
            }
            if let Some(script) = inline_script {
                push_script_safety_issues(issues, field, "inline_script", script);
                if let Err(err) = parse_pep723_metadata(script) {
                    issues.push(ValidationIssue {
                        code: "invalid_pep723_metadata".to_string(),
                        field: format!("{field}.inline_script"),
                        message: format!("invalid PEP 723 metadata block: {err}"),
                        hint: Some(
                            "Ensure `# /// script` has valid TOML (`requires-python`, `dependencies = [...]`) closed by `# ///`"
                                .to_string(),
                        ),
                    });
                }
            }
        }
        RunOp::WasmAutomation {
            app_id,
            automation_id,
            ..
        } => {
            if let Err(msg) = validate_managed_segment("app_id", app_id) {
                issues.push(ValidationIssue {
                    code: "invalid_wasm_app_id".to_string(),
                    field: format!("{field}.app_id"),
                    message: msg,
                    hint: Some("Reference an installed plugin `app_id` without path separators".to_string()),
                });
            }
            if let Err(msg) = validate_managed_segment("automation_id", automation_id) {
                issues.push(ValidationIssue {
                    code: "invalid_wasm_automation_id".to_string(),
                    field: format!("{field}.automation_id"),
                    message: msg,
                    hint: Some("Reference a valid plugin automation identifier".to_string()),
                });
            }
        }
        RunOp::PluginInvoke {
            app_id,
            automation_id,
            ..
        } => {
            let trimmed_app = app_id.trim();
            if trimmed_app.is_empty() {
                issues.push(ValidationIssue {
                    code: "invalid_plugin_app_id".to_string(),
                    field: format!("{field}.app_id"),
                    message: "PluginInvoke app_id cannot be empty".to_string(),
                    hint: Some(
                        "Reference an installed plugin `app_id` without path separators".to_string(),
                    ),
                });
            } else if !trimmed_app.contains("{{") {
                if let Err(msg) = validate_managed_segment("app_id", trimmed_app) {
                    issues.push(ValidationIssue {
                        code: "invalid_plugin_app_id".to_string(),
                        field: format!("{field}.app_id"),
                        message: msg,
                        hint: Some(
                            "Reference an installed plugin `app_id` without path separators"
                                .to_string(),
                        ),
                    });
                }
            } else if has_path_traversal(trimmed_app) {
                issues.push(ValidationIssue {
                    code: "path_traversal_forbidden".to_string(),
                    field: format!("{field}.app_id"),
                    message: "PluginInvoke app_id must not contain path traversal".to_string(),
                    hint: Some("Remove `..` or host paths from `app_id`".to_string()),
                });
            }
            if let Some(aid) = automation_id.as_deref() {
                let trimmed_aid = aid.trim();
                if trimmed_aid.is_empty() {
                    issues.push(ValidationIssue {
                        code: "invalid_plugin_automation_id".to_string(),
                        field: format!("{field}.automation_id"),
                        message: "PluginInvoke automation_id cannot be empty when specified"
                            .to_string(),
                        hint: Some(
                            "Omit `automation_id` to run the plugin's default enabled automation"
                                .to_string(),
                        ),
                    });
                } else if !trimmed_aid.contains("{{") {
                    if let Err(msg) = validate_managed_segment("automation_id", trimmed_aid) {
                        issues.push(ValidationIssue {
                            code: "invalid_plugin_automation_id".to_string(),
                            field: format!("{field}.automation_id"),
                            message: msg,
                            hint: Some(
                                "Reference a valid plugin automation identifier without path separators"
                                    .to_string(),
                            ),
                        });
                    }
                } else if has_path_traversal(trimmed_aid) {
                    issues.push(ValidationIssue {
                        code: "path_traversal_forbidden".to_string(),
                        field: format!("{field}.automation_id"),
                        message: "PluginInvoke automation_id must not contain path traversal"
                            .to_string(),
                        hint: Some("Remove `..` or host paths from `automation_id`".to_string()),
                    });
                }
            }
        }
        RunOp::BrowserScript { app, .. } => {
            if app.steps.is_empty() {
                issues.push(ValidationIssue {
                    code: "empty_browser_steps".to_string(),
                    field: format!("{field}.app.steps"),
                    message: "BrowserScript app must contain at least one deterministic ScriptStep"
                        .to_string(),
                    hint: Some("Add Navigate/Click/Fill/ExtractText steps to `app.steps`".to_string()),
                });
            }
        }
        RunOp::ComputerScript { app, .. } => {
            if app.steps.is_empty() {
                issues.push(ValidationIssue {
                    code: "empty_computer_steps".to_string(),
                    field: format!("{field}.app.steps"),
                    message:
                        "ComputerScript app must contain at least one deterministic ComputerStep"
                            .to_string(),
                    hint: Some(
                        "Add LaunchApp/FocusApp/ClickElement/SetElementValue/TypeText/VerifyState steps to `app.steps`"
                            .to_string(),
                    ),
                });
            }
            for (step_idx, step) in app.steps.iter().enumerate() {
                validate_computer_step(
                    step,
                    &format!("{field}.app.steps[{step_idx}]"),
                    issues,
                );
            }
        }
        RunOp::HttpFetch { url, .. } => {
            let trimmed = url.trim();
            if trimmed.is_empty() {
                issues.push(ValidationIssue {
                    code: "empty_http_url".to_string(),
                    field: format!("{field}.url"),
                    message: "HttpFetch url cannot be empty".to_string(),
                    hint: None,
                });
            } else if !trimmed.contains("{{") && !browser_policy::is_public_http_url(trimmed) {
                issues.push(ValidationIssue {
                    code: "unsafe_http_url".to_string(),
                    field: format!("{field}.url"),
                    message: format!("HttpFetch URL `{trimmed}` rejected by SSRF/public HTTP policy"),
                    hint: Some("Use a public https:// or http:// endpoint".to_string()),
                });
            }
        }
        RunOp::ToolCall {
            tool_name, args, ..
        } => {
            if tool_name.trim().is_empty() {
                issues.push(ValidationIssue {
                    code: "empty_tool_name".to_string(),
                    field: format!("{field}.tool_name"),
                    message: "ToolCall tool_name cannot be empty".to_string(),
                    hint: None,
                });
            }
            if let Some(found) = scan_json_for_external_scheduler(args) {
                issues.push(ValidationIssue {
                    code: "external_os_scheduler_forbidden".to_string(),
                    field: format!("{field}.args"),
                    message: format!(
                        "external OS scheduler reference ({found}) is forbidden inside ToolCall args"
                    ),
                    hint: Some(INTERNAL_SCHEDULE_HINT.to_string()),
                });
            }
        }
        RunOp::ForEach { body, .. } => {
            for (idx, sub_op) in body.iter().enumerate() {
                validate_run_op(sub_op, &format!("{field}.body[{idx}]"), issues);
            }
        }
        RunOp::Transform { .. }
        | RunOp::KvGet { .. }
        | RunOp::KvSet { .. }
        | RunOp::KvDedupe { .. }
        | RunOp::Sleep { .. }
        | RunOp::WaitEvent { .. } => {}
    }
}

fn push_script_safety_issues(
    issues: &mut Vec<ValidationIssue>,
    field: &str,
    sub_field: &str,
    text: &str,
) {
    for finding in scan_script_safety(text) {
        issues.push(ValidationIssue {
            code: finding.code,
            field: format!("{field}.{sub_field}"),
            message: finding.message,
            hint: Some(finding.hint),
        });
    }
}

fn push_path_traversal_issue(
    issues: &mut Vec<ValidationIssue>,
    field: &str,
    sub_field: &str,
    text: &str,
) {
    if has_path_traversal(text) {
        issues.push(ValidationIssue {
            code: "path_traversal_forbidden".to_string(),
            field: format!("{field}.{sub_field}"),
            message: format!(
                "path traversal (`..`) or sensitive host path is forbidden in `{sub_field}`"
            ),
            hint: Some(
                "Keep paths inside `FABUSHI_WORKFLOW_WORKDIR` without `..` segments".to_string(),
            ),
        });
    }
}

fn check_computer_external_scheduler(
    issues: &mut Vec<ValidationIssue>,
    field: &str,
    sub_field: &str,
    text: &str,
) {
    if let Some(found) = detect_external_scheduler_command(text) {
        issues.push(ValidationIssue {
            code: "external_os_scheduler_forbidden".to_string(),
            field: format!("{field}.{sub_field}"),
            message: format!(
                "external OS scheduler reference ({found}) is forbidden inside ComputerScript steps"
            ),
            hint: Some(INTERNAL_SCHEDULE_HINT.to_string()),
        });
    }
}

fn validate_computer_step(step: &ComputerStep, field: &str, issues: &mut Vec<ValidationIssue>) {
    match step {
        ComputerStep::LaunchApp { app_name, args, .. } => {
            if app_name.trim().is_empty() {
                issues.push(ValidationIssue {
                    code: "empty_computer_app_name".to_string(),
                    field: format!("{field}.app_name"),
                    message: "LaunchApp app_name cannot be empty".to_string(),
                    hint: None,
                });
            }
            check_computer_external_scheduler(issues, field, "app_name", app_name);
            for (i, arg) in args.iter().enumerate() {
                check_computer_external_scheduler(issues, field, &format!("args[{i}]"), arg);
            }
        }
        ComputerStep::FocusApp {
            app_name,
            window_title,
        } => {
            if app_name.trim().is_empty() {
                issues.push(ValidationIssue {
                    code: "empty_computer_app_name".to_string(),
                    field: format!("{field}.app_name"),
                    message: "FocusApp app_name cannot be empty".to_string(),
                    hint: None,
                });
            }
            check_computer_external_scheduler(issues, field, "app_name", app_name);
            if let Some(wt) = window_title {
                check_computer_external_scheduler(issues, field, "window_title", wt);
            }
        }
        ComputerStep::SetElementValue { value_template, .. } => {
            check_computer_external_scheduler(issues, field, "value_template", value_template);
        }
        ComputerStep::TypeText { text_template, .. } => {
            check_computer_external_scheduler(issues, field, "text_template", text_template);
        }
        ComputerStep::PressKey { key, .. } => {
            if key.trim().is_empty() {
                issues.push(ValidationIssue {
                    code: "empty_computer_key".to_string(),
                    field: format!("{field}.key"),
                    message: "PressKey key cannot be empty".to_string(),
                    hint: None,
                });
            }
        }
        ComputerStep::Hotkey { keys, .. } => {
            if keys.is_empty() || keys.iter().all(|k| k.trim().is_empty()) {
                issues.push(ValidationIssue {
                    code: "empty_computer_hotkey".to_string(),
                    field: format!("{field}.keys"),
                    message: "Hotkey keys cannot be empty".to_string(),
                    hint: None,
                });
            }
        }
        ComputerStep::OpenUrl {
            url_template,
            app_name,
        } => {
            let trimmed = url_template.trim();
            if trimmed.is_empty() {
                issues.push(ValidationIssue {
                    code: "empty_open_url".to_string(),
                    field: format!("{field}.url_template"),
                    message: "OpenUrl url_template cannot be empty".to_string(),
                    hint: None,
                });
            } else {
                let lower = trimmed.to_ascii_lowercase();
                if lower.starts_with("javascript:") || lower.starts_with("vbscript:") {
                    issues.push(ValidationIssue {
                        code: "unsafe_open_url".to_string(),
                        field: format!("{field}.url_template"),
                        message: format!("OpenUrl rejects unsafe script URL `{trimmed}`"),
                        hint: Some("Use https://, http://, or a valid app URI".to_string()),
                    });
                }
            }
            check_computer_external_scheduler(issues, field, "url_template", url_template);
            if let Some(app) = app_name {
                check_computer_external_scheduler(issues, field, "app_name", app);
            }
        }
        ComputerStep::FindWindow { .. }
        | ComputerStep::WaitWindow { .. }
        | ComputerStep::ClickElement { .. }
        | ComputerStep::PressElement { .. }
        | ComputerStep::ClickPoint { .. }
        | ComputerStep::DoubleClick { .. }
        | ComputerStep::RightClick { .. }
        | ComputerStep::MoveCursor { .. }
        | ComputerStep::Scroll { .. }
        | ComputerStep::Drag { .. }
        | ComputerStep::WaitMs { .. }
        | ComputerStep::VerifyState { .. }
        | ComputerStep::CaptureScreenshot { .. } => {}
    }
}

fn scan_json_for_external_scheduler(val: &Value) -> Option<&'static str> {
    match val {
        Value::String(s) => detect_external_scheduler_command(s),
        Value::Array(arr) => arr.iter().find_map(scan_json_for_external_scheduler),
        Value::Object(map) => map.values().find_map(scan_json_for_external_scheduler),
        _ => None,
    }
}

fn validate_dag_acyclic(
    workflow: &DurableWorkflow,
    known_ids: &HashSet<String>,
    issues: &mut Vec<ValidationIssue>,
) {
    let mut indegree: HashMap<&str, usize> = HashMap::with_capacity(workflow.nodes.len());
    let mut dependents: HashMap<&str, Vec<&str>> = HashMap::with_capacity(workflow.nodes.len());

    for node in &workflow.nodes {
        indegree.entry(node.id.as_str()).or_insert(0);
    }

    for (idx, node) in workflow.nodes.iter().enumerate() {
        let mut unique_deps: HashSet<&str> = HashSet::new();
        for dep in &node.depends_on {
            let trimmed = dep.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !known_ids.contains(trimmed) {
                issues.push(ValidationIssue {
                    code: "missing_dependency".to_string(),
                    field: format!("nodes[{idx}].depends_on"),
                    message: format!(
                        "node `{}` depends on unknown node `{trimmed}`",
                        node.id
                    ),
                    hint: Some("Reference an existing node id in `depends_on`".to_string()),
                });
                continue;
            }
            if unique_deps.insert(trimmed) {
                dependents
                    .entry(trimmed)
                    .or_default()
                    .push(node.id.as_str());
                if let Some(deg) = indegree.get_mut(node.id.as_str()) {
                    *deg += 1;
                }
            }
        }
    }

    let mut queue: VecDeque<&str> = indegree
        .iter()
        .filter_map(|(&id, &deg)| (deg == 0).then_some(id))
        .collect();
    let mut visited = 0usize;
    while let Some(curr) = queue.pop_front() {
        visited += 1;
        if let Some(children) = dependents.get(curr) {
            for &child in children {
                if let Some(deg) = indegree.get_mut(child) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        queue.push_back(child);
                    }
                }
            }
        }
    }

    if visited != indegree.len() {
        let mut cycle_nodes: Vec<String> = indegree
            .into_iter()
            .filter_map(|(id, deg)| (deg > 0).then_some(id.to_string()))
            .collect();
        cycle_nodes.sort();
        issues.push(ValidationIssue {
            code: "dag_cycle_detected".to_string(),
            field: "nodes".to_string(),
            message: format!("workflow dependency graph contains a cycle: {cycle_nodes:?}"),
            hint: Some("Break cyclic `depends_on` edges so the graph is acyclic".to_string()),
        });
    }
}
