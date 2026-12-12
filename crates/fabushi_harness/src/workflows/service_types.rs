//! Public request/response DTOs, error types, event sink, and script-materialization helpers
//! for [`super::service::FabushiWorkflowService`].

use std::collections::BTreeMap;
use std::path::Path;

use bot_browser::script_app::AutomationScriptApp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::atomic_io::truncate_utf8_bytes;
use crate::scheduler::{MisfirePolicy, ScheduleSpec, SchedulerError};
use crate::storage::StorageError;
use crate::workflows::computer_bridge::ComputerScriptApp;
use crate::workflows::model::{
    DurableWorkflow, FlowNodeKind, RunOp, WorkflowExecutionMode, WorkflowRunReport,
    WorkflowRunStatus,
};
use crate::workflows::runtime::WorkflowEngineError;
use crate::workflows::script_store::{ensure_workflow_workdir, materialize_inline_script};
use crate::workflows::store::WorkflowRecord;

const MAX_EVENT_SUMMARY_BYTES: usize = 2_048;

/// Errors produced by [`super::service::FabushiWorkflowService`].
#[derive(Debug, Error)]
pub enum WorkflowServiceError {
    #[error("workflow validation failed: {0}")]
    Validation(String),
    #[error("workflow `{0}` not found")]
    NotFound(String),
    #[error("workflow `{0}` already exists")]
    AlreadyExists(String),
    #[error("workflow run `{0}` not found")]
    RunNotFound(String),
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
    #[error("scheduler error: {0}")]
    Scheduler(#[from] SchedulerError),
    #[error("workflow engine error: {0}")]
    Engine(#[from] WorkflowEngineError),
    #[error("script materialization failed: {0}")]
    ScriptMaterialization(String),
}

/// Lifecycle event emitted by [`super::service::FabushiWorkflowService`] for Desktop/Server notifications
/// and proactive chat delivery.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum WorkflowRuntimeEvent {
    RunCompleted {
        workflow_id: String,
        workflow_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner_bot_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner_user_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_chat_id: Option<i64>,
        #[serde(default)]
        deliver_to_chat: bool,
        #[serde(default)]
        trigger_source: String,
        #[serde(default)]
        output_summary: String,
        report: WorkflowRunReport,
    },
    RunFailed {
        workflow_id: String,
        workflow_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner_bot_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner_user_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_chat_id: Option<i64>,
        #[serde(default)]
        deliver_to_chat: bool,
        #[serde(default)]
        trigger_source: String,
        #[serde(default)]
        output_summary: String,
        report: WorkflowRunReport,
    },
    CheckpointRequired {
        workflow_id: String,
        workflow_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner_bot_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner_user_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_chat_id: Option<i64>,
        #[serde(default)]
        deliver_to_chat: bool,
        #[serde(default)]
        trigger_source: String,
        #[serde(default)]
        output_summary: String,
        run_id: String,
        status: WorkflowRunStatus,
        reason: String,
        page_url: Option<String>,
        screenshot_path: Option<String>,
    },
}

/// Callback interface allowing Desktop or Server hosts to surface scheduled workflow outcomes
/// and human-checkpoint takeover alerts directly into user chat sessions.
pub trait WorkflowEventSink: Send + Sync {
    fn on_event(&self, event: WorkflowRuntimeEvent);
}

/// Input payload for [`super::service::FabushiWorkflowService::create_workflow`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateWorkflowInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_bot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_chat_id: Option<i64>,
    #[serde(default)]
    pub deliver_to_chat: bool,
    #[serde(default)]
    pub mode: WorkflowExecutionMode,
    pub workflow: DurableWorkflow,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<ScheduleSpec>,
    #[serde(default)]
    pub misfire_policy: MisfirePolicy,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_plugin_app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_plugin_automation_id: Option<String>,
    #[serde(default)]
    pub has_plugin_ui: bool,
}

fn default_true() -> bool {
    true
}

/// Partial update payload for [`super::service::FabushiWorkflowService::update_workflow`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateWorkflowInput {
    pub name: Option<String>,
    pub description: Option<String>,
    pub mode: Option<WorkflowExecutionMode>,
    pub workflow: Option<DurableWorkflow>,
    /// `Some(Some(spec))` sets/replaces schedule; `Some(None)` clears schedule; `None` leaves unchanged.
    pub schedule: Option<Option<ScheduleSpec>>,
    pub misfire_policy: Option<MisfirePolicy>,
    pub enabled: Option<bool>,
    /// `Some(Some(chat_id))` sets/replaces target chat; `Some(None)` clears it; `None` leaves unchanged.
    #[serde(default)]
    pub target_chat_id: Option<Option<i64>>,
    #[serde(default)]
    pub deliver_to_chat: Option<bool>,
    /// `Some(Some(id))` sets/replaces plugin app ID; `Some(None)` clears it; `None` leaves unchanged.
    #[serde(default)]
    pub source_plugin_app_id: Option<Option<String>>,
    /// `Some(Some(id))` sets/replaces plugin automation ID; `Some(None)` clears it; `None` leaves unchanged.
    #[serde(default)]
    pub source_plugin_automation_id: Option<Option<String>>,
    #[serde(default)]
    pub has_plugin_ui: Option<bool>,
    /// `Some(Some(bot_id))` sets/replaces owning companion bot; `Some(None)` clears it; `None` leaves unchanged.
    #[serde(default)]
    pub owner_bot_id: Option<Option<String>>,
}

/// Ergonomic builder input for creating a pure-script scheduled workflow in one call.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuickScriptWorkflowRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_bot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_chat_id: Option<i64>,
    #[serde(default)]
    pub deliver_to_chat: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interpreter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_script: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<ScheduleSpec>,
    #[serde(default)]
    pub misfire_policy: MisfirePolicy,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// Ergonomic builder input for creating a pure-browser-script scheduled workflow in one call.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuickBrowserWorkflowRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_bot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_chat_id: Option<i64>,
    #[serde(default)]
    pub deliver_to_chat: bool,
    pub app: AutomationScriptApp,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_namespace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<ScheduleSpec>,
    #[serde(default)]
    pub misfire_policy: MisfirePolicy,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// Ergonomic builder input for creating a 0-token computer/software automation workflow in one call.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuickComputerWorkflowRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_bot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_chat_id: Option<i64>,
    #[serde(default)]
    pub deliver_to_chat: bool,
    pub app: ComputerScriptApp,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    #[serde(default = "default_true")]
    pub auto_checkpoint_on_blocked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<ScheduleSpec>,
    #[serde(default)]
    pub misfire_policy: MisfirePolicy,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

pub(crate) fn scheduler_job_id(workflow_id: &str) -> String {
    format!("wfjob_{workflow_id}")
}

/// Delivery & ownership metadata attached to emitted [`WorkflowRuntimeEvent`] notifications.
#[derive(Debug, Clone)]
pub(crate) struct WorkflowEventMeta {
    pub workflow_name: String,
    pub owner_bot_id: Option<String>,
    pub owner_user_id: Option<String>,
    pub target_chat_id: Option<i64>,
    pub deliver_to_chat: bool,
}

impl WorkflowEventMeta {
    pub(crate) fn from_record(record: &WorkflowRecord) -> Self {
        Self {
            workflow_name: record.name.clone(),
            owner_bot_id: record.owner_bot_id.clone(),
            owner_user_id: record.owner_user_id.clone(),
            target_chat_id: record.target_chat_id,
            deliver_to_chat: record.deliver_to_chat,
        }
    }

    pub(crate) fn anonymous(workflow_name: impl Into<String>) -> Self {
        Self {
            workflow_name: workflow_name.into(),
            owner_bot_id: None,
            owner_user_id: None,
            target_chat_id: None,
            deliver_to_chat: false,
        }
    }
}

/// Extracts a concise, UTF-8-bounded, human-readable summary from a [`WorkflowRunReport`]
/// for chat delivery, history logs, and Desktop/Server notifications.
pub fn summarize_workflow_report(report: &WorkflowRunReport) -> String {
    let raw = match report.status {
        WorkflowRunStatus::Failed => report
            .error
            .clone()
            .unwrap_or_else(|| "Workflow execution failed".to_string()),
        WorkflowRunStatus::Skipped => extract_skipped_reason(report)
            .unwrap_or_else(|| "No-op skipped (exit 10)".to_string()),
        WorkflowRunStatus::PausedForApproval => report
            .pending_approval_reason
            .clone()
            .unwrap_or_else(|| "Workflow approval required".to_string()),
        WorkflowRunStatus::PausedForTakeover => report
            .pending_takeover
            .as_ref()
            .map(|t| t.reason.clone())
            .unwrap_or_else(|| "Human takeover checkpoint required".to_string()),
        _ => extract_last_meaningful_output(report).unwrap_or_else(|| {
            format!(
                "{} · {} tokens · {}ms",
                report.runtime, report.llm_tokens_used, report.duration_ms
            )
        }),
    };
    truncate_utf8_bytes(raw.trim(), MAX_EVENT_SUMMARY_BYTES).to_string()
}

fn extract_skipped_reason(report: &WorkflowRunReport) -> Option<String> {
    for trace in report.traces.iter().rev() {
        if trace.status == "skipped" {
            if let Some(ref reason) = trace.checkpoint_reason {
                let t = reason.trim();
                if !t.is_empty() {
                    return Some(t.to_string());
                }
            }
            if let Some(ref out) = trace.output {
                if let Some(text) = extract_display_text_from_value(out) {
                    return Some(text);
                }
            }
        }
    }
    None
}

fn extract_last_meaningful_output(report: &WorkflowRunReport) -> Option<String> {
    for trace in report.traces.iter().rev() {
        if trace.node_kind == "trigger" || trace.status == "skipped" {
            continue;
        }
        if let Some(ref out) = trace.output {
            if let Some(text) = extract_display_text_from_value(out) {
                return Some(text);
            }
        }
        if let Some(ref stdout) = trace.stdout_preview {
            if !stdout.trim().is_empty() {
                return Some(stdout.trim().to_string());
            }
        }
    }
    for (node_id, val) in report.step_outputs.iter().rev() {
        if node_id == "trigger" {
            continue;
        }
        if let Some(text) = extract_display_text_from_value(val) {
            return Some(text);
        }
    }
    None
}

fn extract_display_text_from_value(val: &Value) -> Option<String> {
    match val {
        Value::Null => None,
        Value::String(s) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        Value::Object(map) => {
            for key in [
                "markdown",
                "response_text",
                "response",
                "text",
                "answer",
                "summary",
                "reason",
                "message",
                "stdout",
            ] {
                if let Some(Value::String(s)) = map.get(key) {
                    let t = s.trim();
                    if !t.is_empty() {
                        return Some(t.to_string());
                    }
                }
            }
            for nested_key in [
                "script",
                "wasm",
                "plugin",
                "browser",
                "computer",
                "extracted",
                "outputs",
                "output",
                "result",
            ] {
                if let Some(nested) = map.get(nested_key) {
                    if let Some(found) = extract_display_text_from_value(nested) {
                        return Some(found);
                    }
                }
            }
            serde_json::to_string(val).ok().filter(|s| s != "{}")
        }
        other => serde_json::to_string(other).ok(),
    }
}

pub(crate) fn emit_report_event(
    sink: &dyn WorkflowEventSink,
    meta: &WorkflowEventMeta,
    report: &WorkflowRunReport,
) {
    let output_summary = summarize_workflow_report(report);
    match report.status {
        WorkflowRunStatus::Completed => sink.on_event(WorkflowRuntimeEvent::RunCompleted {
            workflow_id: report.workflow_id.clone(),
            workflow_name: meta.workflow_name.clone(),
            owner_bot_id: meta.owner_bot_id.clone(),
            owner_user_id: meta.owner_user_id.clone(),
            target_chat_id: meta.target_chat_id,
            deliver_to_chat: meta.deliver_to_chat && report.should_deliver_notification(),
            trigger_source: report.trigger_source.clone(),
            output_summary,
            report: report.clone(),
        }),
        WorkflowRunStatus::Skipped => {
            // Exit 10 (`NO_OP`): intentionally skip downstream notification/chat delivery cleanly.
        }
        WorkflowRunStatus::Failed => sink.on_event(WorkflowRuntimeEvent::RunFailed {
            workflow_id: report.workflow_id.clone(),
            workflow_name: meta.workflow_name.clone(),
            owner_bot_id: meta.owner_bot_id.clone(),
            owner_user_id: meta.owner_user_id.clone(),
            target_chat_id: meta.target_chat_id,
            deliver_to_chat: meta.deliver_to_chat,
            trigger_source: report.trigger_source.clone(),
            output_summary,
            report: report.clone(),
        }),
        WorkflowRunStatus::PausedForApproval => {
            let reason = report
                .pending_approval_reason
                .clone()
                .unwrap_or_else(|| "Workflow approval required".to_string());
            sink.on_event(WorkflowRuntimeEvent::CheckpointRequired {
                workflow_id: report.workflow_id.clone(),
                workflow_name: meta.workflow_name.clone(),
                owner_bot_id: meta.owner_bot_id.clone(),
                owner_user_id: meta.owner_user_id.clone(),
                target_chat_id: meta.target_chat_id,
                deliver_to_chat: meta.deliver_to_chat,
                trigger_source: report.trigger_source.clone(),
                output_summary: reason.clone(),
                run_id: report.run_id.clone(),
                status: report.status,
                reason,
                page_url: None,
                screenshot_path: None,
            })
        }
        WorkflowRunStatus::PausedForTakeover => {
            let req = report.pending_takeover.as_ref();
            let reason = req
                .map(|r| r.reason.clone())
                .unwrap_or_else(|| "Human takeover checkpoint required".to_string());
            sink.on_event(WorkflowRuntimeEvent::CheckpointRequired {
                workflow_id: report.workflow_id.clone(),
                workflow_name: meta.workflow_name.clone(),
                owner_bot_id: meta.owner_bot_id.clone(),
                owner_user_id: meta.owner_user_id.clone(),
                target_chat_id: meta.target_chat_id,
                deliver_to_chat: meta.deliver_to_chat,
                trigger_source: report.trigger_source.clone(),
                output_summary: reason.clone(),
                run_id: report.run_id.clone(),
                status: report.status,
                reason,
                page_url: req.and_then(|r| r.page_url.clone()),
                screenshot_path: req.and_then(|r| r.screenshot_path.clone()),
            })
        }
        _ => {}
    }
}

pub(crate) fn materialize_workflow_scripts(
    workflows_root: &Path,
    workflow: &DurableWorkflow,
) -> Result<(), WorkflowServiceError> {
    let mut needs_workdir = false;
    for node in &workflow.nodes {
        if let FlowNodeKind::Run { ops, .. } = &node.kind {
            materialize_ops_scripts(
                workflows_root,
                &workflow.workflow_id,
                &node.id,
                ops,
                &mut needs_workdir,
            )?;
        }
    }
    if needs_workdir {
        ensure_workflow_workdir(workflows_root, &workflow.workflow_id)
            .map_err(WorkflowServiceError::ScriptMaterialization)?;
    }
    Ok(())
}

fn materialize_ops_scripts(
    workflows_root: &Path,
    workflow_id: &str,
    node_id: &str,
    ops: &[RunOp],
    needs_workdir: &mut bool,
) -> Result<(), WorkflowServiceError> {
    for op in ops {
        match op {
            RunOp::ShellScript {
                program,
                interpreter,
                inline_script,
                ..
            } => {
                *needs_workdir = true;
                if let Some(code) = inline_script {
                    let interp = interpreter
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            let p = program.trim();
                            (!p.is_empty()).then_some(p)
                        })
                        .unwrap_or("sh");
                    materialize_inline_script(workflows_root, workflow_id, node_id, interp, code)
                        .map_err(WorkflowServiceError::ScriptMaterialization)?;
                }
            }
            RunOp::ForEach { body, .. } => {
                materialize_ops_scripts(workflows_root, workflow_id, node_id, body, needs_workdir)?;
            }
            _ => {}
        }
    }
    Ok(())
}
