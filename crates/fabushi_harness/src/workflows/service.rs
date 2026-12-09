//! Unified high-level Workflow & Scheduler Service (`FabushiWorkflowService`).
//!
//! Single authoritative Layer-1 facade used by Agent tools, Desktop, Server, and CLI:
//! - Owns `FabushiStateDb`, `WorkflowRegistry`, `DurableWorkflowEngine`, `FabushiScheduler`,
//!   managed internal scripts root (`<fabushi_root>/workflows`), and optional `WorkflowEventSink`.
//! - Guarantees fail-closed validation (forbids external OS schedulers like `launchctl`/`crontab`),
//!   0-LLM-token execution for pure-script/browser workflows, real `run_workflow_now` execution
//!   (never fake stubs), durable checkpoint pause/resume, and boot crash recovery.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::engine::runner::ToolExecutor;
use crate::scheduler::{
    FabushiScheduler, MisfirePolicy, ScheduleSpec, ScheduledFirePreview, SchedulerConfig,
    SchedulerError,
};
use crate::storage::{FabushiStateDb, StorageError};
use crate::workflows::backends::SafeWorkflowHttpClient;
use crate::workflows::browser_bridge::{ExecutionSurface, WorkflowBrowserBackend};
use crate::workflows::durable::WorkflowBootRecoveryReport;
use crate::workflows::model::{
    DurableWorkflow, ResumeDecision, WorkflowExecutionMode, WorkflowRunOptions, WorkflowRunReport,
    WorkflowRunState, WorkflowRunStatus,
};
use crate::workflows::runtime::{
    DurableWorkflowEngine, WorkflowAiDriver, WorkflowHttpClient, WorkflowSecretResolver,
};
use crate::workflows::scheduler_bridge::{RegistryWorkflowJobPayload, WorkflowSchedulerAdapter};
use crate::workflows::script_store::cleanup_workflow_dir;
pub use crate::workflows::service_types::{
    CreateWorkflowInput, QuickBrowserWorkflowRequest, QuickScriptWorkflowRequest,
    UpdateWorkflowInput, WorkflowEventSink, WorkflowRuntimeEvent, WorkflowServiceError,
};
use crate::workflows::service_types::{
    emit_report_event, materialize_workflow_scripts, scheduler_job_id,
};
use crate::workflows::store::{WorkflowRecord, WorkflowRegistry};
use crate::workflows::validator::{ValidationReport, validate_workflow};

/// Unified Layer-1 Workflow & Scheduler Service mounted by Desktop, Server, Agent, and CLI.
pub struct FabushiWorkflowService {
    state_db: Arc<FabushiStateDb>,
    registry: Arc<WorkflowRegistry>,
    engine: Arc<DurableWorkflowEngine>,
    scheduler: Arc<FabushiScheduler>,
    workflows_root: PathBuf,
    default_surface: ExecutionSurface,
    event_sink: Option<Arc<dyn WorkflowEventSink>>,
}

impl FabushiWorkflowService {
    /// Creates a new [`FabushiWorkflowService`] wired to `state_db`, managed scripts directory
    /// `workflows_root`, and a default SSRF-hardened [`SafeWorkflowHttpClient`].
    pub fn new(state_db: Arc<FabushiStateDb>, workflows_root: impl Into<PathBuf>) -> Self {
        let root = workflows_root.into();
        let registry = Arc::new(WorkflowRegistry::new(Arc::clone(&state_db)));
        let mut engine = DurableWorkflowEngine::new(Arc::clone(&state_db))
            .with_managed_scripts_root(root.clone());
        if let Ok(http) = SafeWorkflowHttpClient::default_client() {
            engine = engine.with_http_client(Arc::new(http));
        }
        let engine = Arc::new(engine);
        let scheduler = Arc::new(FabushiScheduler::new(
            Arc::clone(&state_db),
            SchedulerConfig::default(),
        ));
        let svc = Self {
            state_db,
            registry,
            engine,
            scheduler,
            workflows_root: root,
            default_surface: ExecutionSurface::Desktop,
            event_sink: None,
        };
        svc.sync_scheduler_executor();
        svc
    }

    pub fn with_default_surface(mut self, surface: ExecutionSurface) -> Self {
        self.default_surface = surface;
        self
    }

    pub fn with_browser_backend(mut self, backend: Arc<dyn WorkflowBrowserBackend>) -> Self {
        self.rebuild_engine(|e| e.with_browser_backend(backend));
        self
    }

    pub fn with_tool_executor(mut self, exec: Arc<dyn ToolExecutor>) -> Self {
        self.rebuild_engine(|e| e.with_tool_executor(exec));
        self
    }

    pub fn with_http_client(mut self, client: Arc<dyn WorkflowHttpClient>) -> Self {
        self.rebuild_engine(|e| e.with_http_client(client));
        self
    }

    pub fn with_secret_resolver(mut self, resolver: Arc<dyn WorkflowSecretResolver>) -> Self {
        self.rebuild_engine(|e| e.with_secret_resolver(resolver));
        self
    }

    pub fn with_ai_driver(mut self, driver: Arc<dyn WorkflowAiDriver>) -> Self {
        self.rebuild_engine(|e| e.with_ai_driver(driver));
        self
    }

    pub fn with_remote_daemon_available(mut self, available: bool) -> Self {
        self.rebuild_engine(|e| e.with_remote_daemon_available(available));
        self
    }

    pub fn with_event_sink(mut self, sink: Arc<dyn WorkflowEventSink>) -> Self {
        self.event_sink = Some(sink);
        self.sync_scheduler_executor();
        self
    }

    /// Clones the current [`DurableWorkflowEngine`] configuration, applies `update`, and re-wires
    /// the scheduler adapter without ever losing previously registered backends.
    fn rebuild_engine<F>(&mut self, update: F)
    where
        F: FnOnce(DurableWorkflowEngine) -> DurableWorkflowEngine,
    {
        let next = update((*self.engine).clone());
        self.engine = Arc::new(next);
        self.sync_scheduler_executor();
    }

    fn build_adapter(&self) -> Arc<WorkflowSchedulerAdapter> {
        let mut adapter = WorkflowSchedulerAdapter::new(Arc::clone(&self.engine))
            .with_registry(Arc::clone(&self.registry))
            .with_scheduler(Arc::downgrade(&self.scheduler));
        if let Some(ref sink) = self.event_sink {
            adapter = adapter.with_event_sink(Arc::clone(sink));
        }
        Arc::new(adapter)
    }

    fn sync_scheduler_executor(&self) {
        self.scheduler.set_executor(self.build_adapter());
    }

    pub fn state_db(&self) -> &Arc<FabushiStateDb> {
        &self.state_db
    }

    pub fn registry(&self) -> &Arc<WorkflowRegistry> {
        &self.registry
    }

    pub fn engine(&self) -> &Arc<DurableWorkflowEngine> {
        &self.engine
    }

    pub fn scheduler(&self) -> &Arc<FabushiScheduler> {
        &self.scheduler
    }

    pub fn workflows_root(&self) -> &Path {
        &self.workflows_root
    }

    /// Validates a workflow definition, execution mode, and optional schedule fail-closed.
    pub fn validate_workflow(
        &self,
        workflow: &DurableWorkflow,
        mode: WorkflowExecutionMode,
        schedule: Option<&ScheduleSpec>,
    ) -> ValidationReport {
        validate_workflow(workflow, mode, schedule)
    }

    /// Previews the next `count` fire times formatted in RFC 3339 in the schedule's timezone.
    pub fn preview_schedule(
        &self,
        spec: &ScheduleSpec,
        count: usize,
    ) -> Result<Vec<ScheduledFirePreview>, WorkflowServiceError> {
        let now_ms = Utc::now().timestamp_millis();
        Ok(FabushiScheduler::preview_next_runs_formatted(spec, now_ms, count)?)
    }

    /// Creates, validates, materializes scripts, persists, and schedules a new internal workflow.
    pub fn create_workflow(
        &self,
        input: CreateWorkflowInput,
    ) -> Result<WorkflowRecord, WorkflowServiceError> {
        validate_workflow(&input.workflow, input.mode, input.schedule.as_ref())
            .into_result()
            .map_err(WorkflowServiceError::Validation)?;

        if self.registry.get(&input.workflow.workflow_id)?.is_some() {
            return Err(WorkflowServiceError::AlreadyExists(
                input.workflow.workflow_id,
            ));
        }

        materialize_workflow_scripts(&self.workflows_root, &input.workflow)?;

        let now_ms = Utc::now().timestamp_millis();
        let record = WorkflowRecord {
            workflow_id: input.workflow.workflow_id.clone(),
            name: input.workflow.name.clone(),
            description: input.workflow.description.clone(),
            owner_bot_id: input.owner_bot_id,
            owner_user_id: input.owner_user_id,
            mode: input.mode,
            workflow: input.workflow,
            schedule: input.schedule,
            misfire_policy: input.misfire_policy,
            enabled: input.enabled,
            version: 1,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            last_run_id: None,
            last_run_status: None,
            last_run_at_ms: None,
        };
        self.registry.insert(&record)?;
        self.sync_schedule_for_record(&record)?;
        Ok(record)
    }

    /// Ergonomic 1-call creator for a pure-script (zero-token) scheduled workflow.
    pub fn create_quick_script_workflow(
        &self,
        req: QuickScriptWorkflowRequest,
    ) -> Result<WorkflowRecord, WorkflowServiceError> {
        let workflow_id = req
            .workflow_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("wf_{}", Uuid::new_v4().simple()));
        let trigger_src = if req.schedule.is_some() {
            "schedule"
        } else {
            "manual"
        };
        let mut wf = if let Some(inline_code) = req.inline_script {
            let interp = req
                .interpreter
                .or(req.program)
                .unwrap_or_else(|| "sh".to_string());
            DurableWorkflow::inline_script(
                workflow_id,
                req.name,
                trigger_src,
                interp,
                inline_code,
                req.args,
                req.env,
                req.timeout_secs,
            )
        } else {
            let prog = req.program.or(req.interpreter).unwrap_or_default();
            DurableWorkflow::single_script(
                workflow_id,
                req.name,
                trigger_src,
                prog,
                req.args,
                req.cwd,
                req.env,
                req.timeout_secs,
            )
        };
        if !req.description.trim().is_empty() {
            wf.description = req.description;
        }
        self.create_workflow(CreateWorkflowInput {
            owner_bot_id: req.owner_bot_id,
            owner_user_id: req.owner_user_id,
            mode: WorkflowExecutionMode::ZeroTokenScript,
            workflow: wf,
            schedule: req.schedule,
            misfire_policy: req.misfire_policy,
            enabled: req.enabled,
        })
    }

    /// Ergonomic 1-call creator for a pure-browser-script (zero-token) scheduled workflow.
    pub fn create_browser_script_workflow(
        &self,
        req: QuickBrowserWorkflowRequest,
    ) -> Result<WorkflowRecord, WorkflowServiceError> {
        let workflow_id = req
            .workflow_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("wf_{}", Uuid::new_v4().simple()));
        let trigger_src = if req.schedule.is_some() {
            "schedule"
        } else {
            "manual"
        };
        let mut wf = DurableWorkflow::browser_script(
            workflow_id,
            req.name,
            trigger_src,
            req.app,
            req.params,
            req.session_namespace,
        );
        if !req.description.trim().is_empty() {
            wf.description = req.description;
        }
        self.create_workflow(CreateWorkflowInput {
            owner_bot_id: req.owner_bot_id,
            owner_user_id: req.owner_user_id,
            mode: WorkflowExecutionMode::ZeroTokenWorkflow,
            workflow: wf,
            schedule: req.schedule,
            misfire_policy: req.misfire_policy,
            enabled: req.enabled,
        })
    }

    /// Updates a persisted workflow, increments its version, re-materializes scripts, and syncs schedule.
    pub fn update_workflow(
        &self,
        workflow_id: &str,
        patch: UpdateWorkflowInput,
    ) -> Result<WorkflowRecord, WorkflowServiceError> {
        let mut record = self
            .registry
            .get(workflow_id)?
            .ok_or_else(|| WorkflowServiceError::NotFound(workflow_id.to_string()))?;

        if let Some(wf) = patch.workflow {
            record.workflow = wf;
            record.workflow.workflow_id = workflow_id.to_string();
        }
        if let Some(name) = patch.name {
            record.name = name.clone();
            record.workflow.name = name;
        } else {
            record.name = record.workflow.name.clone();
        }
        if let Some(desc) = patch.description {
            record.description = desc.clone();
            record.workflow.description = desc;
        } else {
            record.description = record.workflow.description.clone();
        }
        if let Some(mode) = patch.mode {
            record.mode = mode;
        }
        if let Some(sched_opt) = patch.schedule {
            record.schedule = sched_opt;
        }
        if let Some(misfire) = patch.misfire_policy {
            record.misfire_policy = misfire;
        }
        if let Some(enabled) = patch.enabled {
            record.enabled = enabled;
        }

        validate_workflow(&record.workflow, record.mode, record.schedule.as_ref())
            .into_result()
            .map_err(WorkflowServiceError::Validation)?;

        materialize_workflow_scripts(&self.workflows_root, &record.workflow)?;

        record.version = record.version.saturating_add(1);
        record.workflow.version = u32::try_from(record.version).unwrap_or(u32::MAX);
        record.updated_at_ms = Utc::now().timestamp_millis();

        self.registry.update(&record)?;
        self.sync_schedule_for_record(&record)?;
        Ok(record)
    }

    pub fn get_workflow(
        &self,
        workflow_id: &str,
    ) -> Result<Option<WorkflowRecord>, WorkflowServiceError> {
        Ok(self.registry.get(workflow_id)?)
    }

    pub fn list_workflows(
        &self,
        owner_bot_id: Option<&str>,
        owner_user_id: Option<&str>,
        enabled_only: bool,
    ) -> Result<Vec<WorkflowRecord>, WorkflowServiceError> {
        Ok(self
            .registry
            .list(owner_bot_id, owner_user_id, enabled_only)?)
    }

    pub fn delete_workflow(&self, workflow_id: &str) -> Result<bool, WorkflowServiceError> {
        let _ = self.scheduler.delete_job(&scheduler_job_id(workflow_id))?;
        let deleted = self.registry.delete(workflow_id)?;
        if deleted {
            cleanup_workflow_dir(&self.workflows_root, workflow_id);
        }
        Ok(deleted)
    }

    pub fn pause_workflow(
        &self,
        workflow_id: &str,
    ) -> Result<WorkflowRecord, WorkflowServiceError> {
        let mut record = self
            .registry
            .get(workflow_id)?
            .ok_or_else(|| WorkflowServiceError::NotFound(workflow_id.to_string()))?;
        record.enabled = false;
        record.updated_at_ms = Utc::now().timestamp_millis();
        self.registry.set_enabled(workflow_id, false)?;
        let _ = self.scheduler.pause_job(&scheduler_job_id(workflow_id))?;
        Ok(record)
    }

    pub fn resume_workflow(
        &self,
        workflow_id: &str,
    ) -> Result<WorkflowRecord, WorkflowServiceError> {
        let mut record = self
            .registry
            .get(workflow_id)?
            .ok_or_else(|| WorkflowServiceError::NotFound(workflow_id.to_string()))?;
        record.enabled = true;
        record.updated_at_ms = Utc::now().timestamp_millis();
        self.registry.set_enabled(workflow_id, true)?;
        self.sync_schedule_for_record(&record)?;
        Ok(record)
    }

    /// Immediately executes `workflow_id` inside Fabushi's internal [`DurableWorkflowEngine`]
    /// (NEVER a fake stub!), persists run traces, updates `last_run_*`, and returns the full report.
    pub async fn run_workflow_now(
        &self,
        workflow_id: &str,
        dry_run: bool,
        inputs: Value,
    ) -> Result<WorkflowRunReport, WorkflowServiceError> {
        let record = self
            .registry
            .get(workflow_id)?
            .ok_or_else(|| WorkflowServiceError::NotFound(workflow_id.to_string()))?;

        let trigger_source = if dry_run { "dry_run" } else { "manual" }.to_string();
        let mut effective_inputs = if inputs.is_null() {
            json!({
                "workflow_id": record.workflow_id,
                "workflow_name": record.name,
                "trigger_source": trigger_source,
                "dry_run": dry_run,
            })
        } else {
            inputs
        };
        if let (Some(bot_id), Some(obj)) = (
            record.owner_bot_id.as_deref(),
            effective_inputs.as_object_mut(),
        ) {
            obj.entry("owner_bot_id".to_string())
                .or_insert_with(|| Value::String(bot_id.to_string()));
        }

        let mut report = self
            .engine
            .run_with_options(
                &record.workflow,
                WorkflowRunOptions {
                    dry_run,
                    trigger_source,
                    inputs: effective_inputs,
                    surface: self.default_surface,
                    strict_zero_token: record.mode.is_strictly_zero_token(),
                },
            )
            .await?;

        self.finalize_service_run(&record, &mut report)?;
        Ok(report)
    }

    pub fn list_runs(
        &self,
        workflow_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<WorkflowRunState>, WorkflowServiceError> {
        Ok(self.engine.state_store().list_runs(workflow_id, limit)?)
    }

    pub fn get_run(&self, run_id: &str) -> Result<Option<WorkflowRunState>, WorkflowServiceError> {
        Ok(self.engine.state_store().load_run(run_id)?)
    }

    /// Resumes (or rejects) a paused workflow run (`PausedForApproval`, `PausedForTakeover`,
    /// `PausedForSleep`, `PausedForEvent`) from its durable checkpoint.
    pub async fn resume_checkpoint(
        &self,
        run_id: &str,
        decision: ResumeDecision,
    ) -> Result<WorkflowRunReport, WorkflowServiceError> {
        let existing = self
            .engine
            .state_store()
            .load_run(run_id)?
            .ok_or_else(|| WorkflowServiceError::RunNotFound(run_id.to_string()))?;
        let record = self
            .registry
            .get(&existing.workflow_id)?
            .ok_or_else(|| WorkflowServiceError::NotFound(existing.workflow_id.clone()))?;

        let mut report = self
            .engine
            .resume_with_decision(&record.workflow, run_id, decision, self.default_surface)
            .await?;
        self.finalize_service_run(&record, &mut report)?;
        Ok(report)
    }

    /// Performs startup boot recovery (marking interrupted `Running` runs as `InterruptedRecovered`,
    /// re-arming `PausedForSleep` timers, and syncing all enabled scheduled workflows) and starts
    /// the reactive `FabushiScheduler` background loop.
    pub fn start_scheduler_background(
        &self,
    ) -> Result<WorkflowBootRecoveryReport, WorkflowServiceError> {
        let recovery = self.engine.recover_on_boot()?;

        for record in self.registry.list(None, None, false)? {
            if record.schedule.is_some() {
                if let Err(err) = self.sync_schedule_for_record(&record) {
                    tracing::warn!(
                        workflow_id = %record.workflow_id,
                        error = %err,
                        "skipping invalid persisted workflow schedule during startup sync"
                    );
                }
            }
        }

        for (run_id, workflow_id, resume_after_ms) in &recovery.paused_sleep_runs {
            let _ = self.schedule_sleep_resume(workflow_id, run_id, *resume_after_ms);
        }

        self.scheduler.start(self.build_adapter());
        Ok(recovery)
    }

    /// Gracefully stops the background scheduler timing wheel and file watchers.
    pub async fn shutdown(&self) {
        self.scheduler.stop().await;
    }

    fn finalize_service_run(
        &self,
        record: &WorkflowRecord,
        report: &mut WorkflowRunReport,
    ) -> Result<(), WorkflowServiceError> {
        let now_ms = Utc::now().timestamp_millis();
        let _ = self
            .registry
            .record_last_run(&record.workflow_id, &report.run_id, report.status, now_ms);

        if report.status == WorkflowRunStatus::PausedForSleep {
            if let Some(resume_ms) = report.resume_after_ms {
                let _ = self.schedule_sleep_resume(&record.workflow_id, &report.run_id, resume_ms);
            }
        }

        report.next_run_at_ms = self
            .scheduler
            .get_job(&scheduler_job_id(&record.workflow_id))?
            .and_then(|j| j.next_run_at_ms);

        if let Some(ref sink) = self.event_sink {
            emit_report_event(
                sink.as_ref(),
                &record.name,
                record.owner_bot_id.as_deref(),
                report,
            );
        }
        Ok(())
    }

    fn sync_schedule_for_record(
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

    fn schedule_sleep_resume(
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
