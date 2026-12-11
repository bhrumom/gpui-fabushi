//! Dry-run verification, permission inspection, plugin-workflow lookup, WASM backend wiring,
//! and scheduler sync helpers extending [`super::service::FabushiWorkflowService`].

use std::collections::BTreeSet;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::scheduler::{MisfirePolicy, ScheduleSpec, SchedulerError};
use crate::storage::StorageError;
use crate::workflows::model::{
    DurableWorkflow, FlowNodeKind, RunOp, WorkflowExecutionMode, WorkflowRunReport,
    WorkflowRunStatus,
};
use crate::workflows::scheduler_bridge::RegistryWorkflowJobPayload;
use crate::workflows::script_store::parse_pep723_metadata;
use crate::workflows::service::FabushiWorkflowService;
use crate::workflows::service_types::{WorkflowServiceError, scheduler_job_id};
use crate::workflows::store::WorkflowRecord;
use crate::workflows::validator::{ValidationReport, validate_workflow};
use crate::workflows::wasm_bridge::WorkflowWasmBackend;

/// Static & dry-run permission summary recorded for user audit before enabling unattended schedules.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WorkflowPermissionSummary {
    pub strictly_zero_token: bool,
    pub requires_desktop_local_script: bool,
    pub requires_workspace_write: bool,
    pub requires_browser: bool,
    pub requires_computer_use: bool,
    pub requires_wasm_plugin: bool,
    pub requires_ai_step: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub http_hosts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_names: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wasm_app_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugin_app_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pep723_dependencies: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_plugin_app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_plugin_automation_id: Option<String>,
    #[serde(default)]
    pub has_plugin_ui: bool,
    pub delivers_to_chat: bool,
}

/// Complete verification result returned by [`FabushiWorkflowService::dry_run_and_verify`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DryRunVerificationReport {
    pub workflow_id: String,
    pub verified: bool,
    pub validation: ValidationReport,
    pub permissions: WorkflowPermissionSummary,
    pub protocol_contract_valid: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contract_notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_report: Option<WorkflowRunReport>,
}

impl FabushiWorkflowService {
    /// Builder hook attaching a [`WorkflowWasmBackend`] for cross-platform `RunOp::WasmAutomation`.
    pub fn with_wasm_backend(self, backend: Arc<dyn WorkflowWasmBackend>) -> Self {
        self.set_wasm_backend(backend);
        self
    }

    /// Late-binds or replaces the live [`WorkflowWasmBackend`] post-init without restarting scheduler.
    pub fn set_wasm_backend(&self, backend: Arc<dyn WorkflowWasmBackend>) {
        self.engine.set_wasm_backend(backend);
    }

    pub fn has_wasm_backend(&self) -> bool {
        self.engine.has_wasm_backend()
    }

    /// Lists all workflows owned by an installed `.zip` plugin (`source_plugin_app_id`).
    pub fn list_workflows_by_plugin(
        &self,
        plugin_app_id: &str,
    ) -> Result<Vec<WorkflowRecord>, WorkflowServiceError> {
        Ok(self.registry.list_by_plugin_app_id(plugin_app_id)?)
    }

    /// Extracts a deterministic, auditable [`WorkflowPermissionSummary`] for a workflow definition.
    pub fn inspect_workflow_permissions(
        &self,
        workflow: &DurableWorkflow,
        mode: WorkflowExecutionMode,
        deliver_to_chat: bool,
        source_plugin_app_id: Option<&str>,
        source_plugin_automation_id: Option<&str>,
        has_plugin_ui: bool,
    ) -> WorkflowPermissionSummary {
        collect_workflow_permissions(
            workflow,
            mode,
            deliver_to_chat,
            source_plugin_app_id,
            source_plugin_automation_id,
            has_plugin_ui,
        )
    }

    /// Validates schema, static script safety, permissions, and executes a non-mutating `dry_run`
    /// verifying the `fabushi.automation/v1` output contract before enabling an unattended schedule.
    pub async fn dry_run_and_verify(
        &self,
        workflow_id: &str,
        inputs: Value,
    ) -> Result<DryRunVerificationReport, WorkflowServiceError> {
        let record = self
            .registry
            .get(workflow_id)?
            .ok_or_else(|| WorkflowServiceError::NotFound(workflow_id.to_string()))?;

        let validation = validate_workflow(
            &record.workflow,
            record.mode,
            record.schedule.as_ref(),
        );
        let permissions = collect_workflow_permissions(
            &record.workflow,
            record.mode,
            record.deliver_to_chat,
            record.source_plugin_app_id.as_deref(),
            record.source_plugin_automation_id.as_deref(),
            record.has_plugin_ui,
        );

        if !validation.valid {
            return Ok(DryRunVerificationReport {
                workflow_id: record.workflow_id,
                verified: false,
                validation,
                permissions,
                protocol_contract_valid: false,
                contract_notes: vec![
                    "Static workflow validation failed; skipped live dry-run execution".to_string(),
                ],
                run_report: None,
            });
        }

        let report = self.run_workflow_now(workflow_id, true, inputs).await?;
        let (protocol_contract_valid, contract_notes) =
            evaluate_dry_run_contract(&record, &report);
        let verified = validation.valid && protocol_contract_valid;

        Ok(DryRunVerificationReport {
            workflow_id: record.workflow_id,
            verified,
            validation,
            permissions,
            protocol_contract_valid,
            contract_notes,
            run_report: Some(report),
        })
    }

    /// Startup schedule synchronization that preserves pending overdue deadlines (for misfire
    /// catch-up) and strictly prevents completed `OnceAt` timers from ever re-firing on restart.
    pub(super) fn sync_schedule_on_boot(
        &self,
        record: &WorkflowRecord,
    ) -> Result<(), WorkflowServiceError> {
        let Some(ref spec) = record.schedule else {
            return Ok(());
        };
        let job_id = scheduler_job_id(&record.workflow_id);
        let existing = self.scheduler.get_job(&job_id)?;

        if let ScheduleSpec::OnceAt { run_at_ms } = spec {
            let already_finished = self
                .scheduler
                .store()
                .latest_finished_scheduled_run_ms(&job_id)?
                .is_some_and(|ran_ms| ran_ms >= *run_at_ms);
            let already_disarmed = existing
                .as_ref()
                .is_some_and(|j| !j.enabled && j.next_run_at_ms.is_none());
            if already_finished || already_disarmed {
                if record.enabled {
                    let _ = self.registry.set_enabled(&record.workflow_id, false);
                }
                if existing.as_ref().is_some_and(|j| j.enabled) {
                    let _ = self.scheduler.pause_job(&job_id)?;
                }
                return Ok(());
            }
        }

        if let Some(job) = existing {
            let matches_cfg = job.schedule == *spec
                && job.misfire_policy == record.misfire_policy
                && job.enabled == record.enabled
                && (!record.enabled || job.next_run_at_ms.is_some());
            if matches_cfg {
                return Ok(());
            }
        }

        self.sync_schedule_for_record(record)
    }

    pub(super) fn sync_schedule_for_record(
        &self,
        record: &WorkflowRecord,
    ) -> Result<(), WorkflowServiceError> {
        let job_id = scheduler_job_id(&record.workflow_id);
        match &record.schedule {
            Some(spec) => {
                let payload = serde_json::to_value(RegistryWorkflowJobPayload {
                    kind: "workflow_ref".to_string(),
                    workflow_id: record.workflow_id.clone(),
                    run_id: None,
                    surface: self.default_surface,
                })
                .map_err(StorageError::Serde)?;
                self.scheduler.upsert_job(
                    job_id,
                    record.name.clone(),
                    spec.clone(),
                    &payload,
                    record.misfire_policy.clone(),
                    record.enabled,
                )?;
            }
            None => {
                let _ = self.scheduler.delete_job(&job_id)?;
            }
        }
        Ok(())
    }

    pub(super) fn schedule_sleep_resume(
        &self,
        workflow_id: &str,
        run_id: &str,
        resume_after_ms: i64,
    ) -> Result<(), SchedulerError> {
        let payload = serde_json::to_value(RegistryWorkflowJobPayload {
            kind: "sleep_resume".to_string(),
            workflow_id: workflow_id.to_string(),
            run_id: Some(run_id.to_string()),
            surface: self.default_surface,
        })?;
        self.scheduler.upsert_job(
            format!("sleep_{run_id}"),
            format!("Resume sleep for {workflow_id}"),
            ScheduleSpec::OnceAt {
                run_at_ms: resume_after_ms,
            },
            &payload,
            MisfirePolicy::RunOnceOnWake {
                misfire_grace_secs: None,
            },
            true,
        )?;
        Ok(())
    }
}

fn evaluate_dry_run_contract(
    record: &WorkflowRecord,
    report: &WorkflowRunReport,
) -> (bool, Vec<String>) {
    let mut ok = true;
    let mut notes = Vec::new();

    if record.mode.is_strictly_zero_token() && report.llm_tokens_used > 0 {
        ok = false;
        notes.push(format!(
            "Strict zero-token mode violated: dry-run consumed {} LLM tokens",
            report.llm_tokens_used
        ));
    }

    match report.status {
        WorkflowRunStatus::Completed => {
            if !report.should_deliver_notification() {
                notes.push("Dry-run completed with `notify: false` (quiet completion)".to_string());
            }
        }
        WorkflowRunStatus::Skipped => {
            notes.push("Dry-run exited cleanly with NO_OP skip (`exit 10`)".to_string());
        }
        WorkflowRunStatus::PausedForTakeover => {
            let reason = report
                .pending_takeover
                .as_ref()
                .map(|t| t.reason.as_str())
                .unwrap_or("human takeover required");
            notes.push(format!(
                "Dry-run paused cleanly at human checkpoint (`exit 20` / takeover): {reason}"
            ));
        }
        WorkflowRunStatus::PausedForApproval | WorkflowRunStatus::PausedForSleep | WorkflowRunStatus::PausedForEvent => {
            notes.push(format!(
                "Dry-run reached durable pause state `{}` cleanly",
                report.status.as_str()
            ));
        }
        other => {
            ok = false;
            notes.push(format!(
                "Dry-run ended in non-passing status `{}`: {}",
                other.as_str(),
                report.error.as_deref().unwrap_or("unknown error")
            ));
        }
    }

    for trace in &report.traces {
        if let Some(ref out) = trace.output {
            if let Some(note) = find_nested_str(out, "pep723_note") {
                notes.push(note);
            }
        }
    }

    (ok, notes)
}

fn find_nested_str(val: &Value, key: &str) -> Option<String> {
    let obj = val.as_object()?;
    if let Some(s) = obj.get(key).and_then(Value::as_str) {
        return Some(s.to_string());
    }
    for sub in ["script", "wasm", "plugin", "output", "result"] {
        if let Some(nested) = obj.get(sub) {
            if let Some(found) = find_nested_str(nested, key) {
                return Some(found);
            }
        }
    }
    None
}

fn collect_workflow_permissions(
    workflow: &DurableWorkflow,
    mode: WorkflowExecutionMode,
    deliver_to_chat: bool,
    source_plugin_app_id: Option<&str>,
    source_plugin_automation_id: Option<&str>,
    has_plugin_ui: bool,
) -> WorkflowPermissionSummary {
    let mut summary = WorkflowPermissionSummary {
        strictly_zero_token: mode.is_strictly_zero_token(),
        source_plugin_app_id: source_plugin_app_id.map(str::to_string),
        source_plugin_automation_id: source_plugin_automation_id.map(str::to_string),
        has_plugin_ui,
        delivers_to_chat: deliver_to_chat,
        ..WorkflowPermissionSummary::default()
    };

    let mut secrets = BTreeSet::new();
    let mut http_hosts = BTreeSet::new();
    let mut tool_names = BTreeSet::new();
    let mut wasm_apps = BTreeSet::new();
    let mut plugin_apps = BTreeSet::new();
    let mut pep_deps = BTreeSet::new();

    if let Ok(serialized) = serde_json::to_string(workflow) {
        extract_secret_template_keys(&serialized, &mut secrets);
    }

    for node in &workflow.nodes {
        match &node.kind {
            FlowNodeKind::AiStep {
                bound_plugin_app_ids,
                ..
            } => {
                summary.requires_ai_step = true;
                for app_id in bound_plugin_app_ids {
                    let trimmed = app_id.trim();
                    if !trimmed.is_empty() {
                        plugin_apps.insert(trimmed.to_string());
                    }
                }
            }
            FlowNodeKind::Run { ops, .. } => {
                collect_ops_permissions(
                    ops,
                    &mut summary,
                    &mut http_hosts,
                    &mut tool_names,
                    &mut wasm_apps,
                    &mut plugin_apps,
                    &mut pep_deps,
                );
            }
            FlowNodeKind::Trigger { .. } | FlowNodeKind::Approval { .. } => {}
        }
    }

    summary.secret_keys = secrets.into_iter().collect();
    summary.http_hosts = http_hosts.into_iter().collect();
    summary.tool_names = tool_names.into_iter().collect();
    summary.wasm_app_ids = wasm_apps.into_iter().collect();
    summary.plugin_app_ids = plugin_apps.into_iter().collect();
    summary.pep723_dependencies = pep_deps.into_iter().collect();
    summary
}

fn collect_ops_permissions(
    ops: &[RunOp],
    summary: &mut WorkflowPermissionSummary,
    http_hosts: &mut BTreeSet<String>,
    tool_names: &mut BTreeSet<String>,
    wasm_apps: &mut BTreeSet<String>,
    plugin_apps: &mut BTreeSet<String>,
    pep_deps: &mut BTreeSet<String>,
) {
    for op in ops {
        match op {
            RunOp::ShellScript {
                inline_script,
                allow_workspace_write,
                ..
            } => {
                summary.requires_desktop_local_script = true;
                if *allow_workspace_write {
                    summary.requires_workspace_write = true;
                }
                if let Some(code) = inline_script {
                    if let Ok(Some(meta)) = parse_pep723_metadata(code) {
                        for dep in meta.dependencies {
                            pep_deps.insert(dep);
                        }
                    }
                }
            }
            RunOp::BrowserScript { .. } => {
                summary.requires_browser = true;
            }
            RunOp::ComputerScript { .. } => {
                summary.requires_computer_use = true;
                summary.requires_desktop_local_script = true;
            }
            RunOp::WasmAutomation { app_id, .. } => {
                summary.requires_wasm_plugin = true;
                if !app_id.trim().is_empty() {
                    wasm_apps.insert(app_id.clone());
                }
            }
            RunOp::PluginInvoke { app_id, .. } => {
                let trimmed = app_id.trim();
                if !trimmed.is_empty() {
                    plugin_apps.insert(trimmed.to_string());
                }
            }
            RunOp::HttpFetch { url, .. } => {
                if let Ok(parsed) = url::Url::parse(url.trim()) {
                    if let Some(host) = parsed.host_str() {
                        http_hosts.insert(host.to_string());
                    }
                }
            }
            RunOp::ToolCall { tool_name, .. } => {
                if !tool_name.trim().is_empty() {
                    tool_names.insert(tool_name.clone());
                }
            }
            RunOp::ForEach { body, .. } => {
                collect_ops_permissions(
                    body,
                    summary,
                    http_hosts,
                    tool_names,
                    wasm_apps,
                    plugin_apps,
                    pep_deps,
                );
            }
            RunOp::Transform { .. }
            | RunOp::KvGet { .. }
            | RunOp::KvSet { .. }
            | RunOp::KvDedupe { .. }
            | RunOp::Sleep { .. }
            | RunOp::WaitEvent { .. } => {}
        }
    }
}

fn extract_secret_template_keys(text: &str, out: &mut BTreeSet<String>) {
    let mut rest = text;
    while let Some(idx) = rest.find("$secrets.") {
        let after = &rest[idx + "$secrets.".len()..];
        let key: String = after
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
            .collect();
        if !key.is_empty() {
            out.insert(key);
        }
        rest = after;
    }
}
