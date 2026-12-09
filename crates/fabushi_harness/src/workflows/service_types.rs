//! Public request/response DTOs, error types, event sink, and script-materialization helpers
//! for [`super::service::FabushiWorkflowService`].

use std::collections::BTreeMap;
use std::path::Path;

use bot_browser::script_app::AutomationScriptApp;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::scheduler::{MisfirePolicy, ScheduleSpec, SchedulerError};
use crate::storage::StorageError;
use crate::workflows::model::{
    DurableWorkflow, FlowNodeKind, RunOp, WorkflowExecutionMode, WorkflowRunReport,
    WorkflowRunStatus,
};
use crate::workflows::runtime::WorkflowEngineError;
use crate::workflows::script_store::{ensure_workflow_workdir, materialize_inline_script};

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

/// Lifecycle event emitted by [`super::service::FabushiWorkflowService`] for Desktop/Server notifications.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum WorkflowRuntimeEvent {
    RunCompleted {
        workflow_id: String,
        workflow_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner_bot_id: Option<String>,
        report: WorkflowRunReport,
    },
    RunFailed {
        workflow_id: String,
        workflow_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner_bot_id: Option<String>,
        report: WorkflowRunReport,
    },
    CheckpointRequired {
        workflow_id: String,
        workflow_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner_bot_id: Option<String>,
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
    #[serde(default)]
    pub mode: WorkflowExecutionMode,
    pub workflow: DurableWorkflow,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<ScheduleSpec>,
    #[serde(default)]
    pub misfire_policy: MisfirePolicy,
    #[serde(default = "default_true")]
    pub enabled: bool,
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

pub(crate) fn scheduler_job_id(workflow_id: &str) -> String {
    format!("wfjob_{workflow_id}")
}

pub(crate) fn emit_report_event(
    sink: &dyn WorkflowEventSink,
    workflow_name: &str,
    owner_bot_id: Option<&str>,
    report: &WorkflowRunReport,
) {
    let owner_bot_id = owner_bot_id.map(ToString::to_string);
    match report.status {
        WorkflowRunStatus::Completed => sink.on_event(WorkflowRuntimeEvent::RunCompleted {
            workflow_id: report.workflow_id.clone(),
            workflow_name: workflow_name.to_string(),
            owner_bot_id,
            report: report.clone(),
        }),
        WorkflowRunStatus::Failed => sink.on_event(WorkflowRuntimeEvent::RunFailed {
            workflow_id: report.workflow_id.clone(),
            workflow_name: workflow_name.to_string(),
            owner_bot_id,
            report: report.clone(),
        }),
        WorkflowRunStatus::PausedForApproval => {
            sink.on_event(WorkflowRuntimeEvent::CheckpointRequired {
                workflow_id: report.workflow_id.clone(),
                workflow_name: workflow_name.to_string(),
                owner_bot_id,
                run_id: report.run_id.clone(),
                status: report.status,
                reason: report
                    .pending_approval_reason
                    .clone()
                    .unwrap_or_else(|| "Workflow approval required".to_string()),
                page_url: None,
                screenshot_path: None,
            })
        }
        WorkflowRunStatus::PausedForTakeover => {
            let req = report.pending_takeover.as_ref();
            sink.on_event(WorkflowRuntimeEvent::CheckpointRequired {
                workflow_id: report.workflow_id.clone(),
                workflow_name: workflow_name.to_string(),
                owner_bot_id,
                run_id: report.run_id.clone(),
                status: report.status,
                reason: req
                    .map(|r| r.reason.clone())
                    .unwrap_or_else(|| "Human browser takeover required".to_string()),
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
