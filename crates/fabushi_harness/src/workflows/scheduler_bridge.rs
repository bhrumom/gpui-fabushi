//! `FabushiScheduler` (`JobExecutor`) adapter for zero-token scheduled workflow runs
//! and durable `PausedForSleep` wake-ups.
//!
//! Bridges durable SQLite scheduled jobs (`scheduled_jobs`) directly into
//! [`DurableWorkflowEngine`] + [`WorkflowRegistry`] so scheduled pure-script, HTTP,
//! MCP, and browser automations execute with **0 LLM tokens** and never wake an AI model.

use std::sync::{Arc, Weak};

use async_trait::async_trait;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::scheduler::{
    FabushiScheduler, JobExecutionContext, JobExecutor, MisfirePolicy, ScheduleSpec, ScheduledJob,
};
use crate::workflows::browser_bridge::ExecutionSurface;
use crate::workflows::model::{
    DurableWorkflow, ResumeDecision, WorkflowRunOptions, WorkflowRunReport, WorkflowRunStatus,
};
use crate::workflows::runtime::DurableWorkflowEngine;
use crate::workflows::service_types::{WorkflowEventMeta, WorkflowEventSink, emit_report_event};
use crate::workflows::store::WorkflowRegistry;

/// JSON payload stored inside [`ScheduledJob::payload_json`] for standalone zero-token workflow jobs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduledWorkflowPayload {
    pub workflow: DurableWorkflow,
    #[serde(default)]
    pub trigger_payload: Value,
    #[serde(default)]
    pub surface: ExecutionSurface,
}

/// Lightweight scheduled job payload referencing a versioned workflow in [`WorkflowRegistry`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegistryWorkflowJobPayload {
    pub kind: String, // "workflow_ref" | "sleep_resume"
    pub workflow_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default)]
    pub surface: ExecutionSurface,
}

/// Implements [`JobExecutor`] so [`crate::scheduler::FabushiScheduler`] can fire
/// registered [`WorkflowRegistry`] workflows, sleep-resume timers, or inline
/// [`ScheduledWorkflowPayload`]s directly via [`DurableWorkflowEngine`].
pub struct WorkflowSchedulerAdapter {
    engine: Arc<DurableWorkflowEngine>,
    registry: Option<Arc<WorkflowRegistry>>,
    scheduler: Option<Weak<FabushiScheduler>>,
    event_sink: Option<Arc<dyn WorkflowEventSink>>,
}

impl WorkflowSchedulerAdapter {
    pub fn new(engine: Arc<DurableWorkflowEngine>) -> Self {
        Self {
            engine,
            registry: None,
            scheduler: None,
            event_sink: None,
        }
    }

    pub fn with_registry(mut self, registry: Arc<WorkflowRegistry>) -> Self {
        self.registry = Some(registry);
        self
    }

    pub fn with_scheduler(mut self, scheduler: Weak<FabushiScheduler>) -> Self {
        self.scheduler = Some(scheduler);
        self
    }

    pub fn with_event_sink(mut self, sink: Arc<dyn WorkflowEventSink>) -> Self {
        self.event_sink = Some(sink);
        self
    }

    fn resolve_event_sink(&self) -> Option<Arc<dyn WorkflowEventSink>> {
        self.event_sink
            .clone()
            .or_else(|| self.engine.event_sink())
    }

    async fn dispatch(
        &self,
        job: &ScheduledJob,
        ctx: &JobExecutionContext,
    ) -> Result<Value, String> {
        // 1. Registry-backed workflow reference or sleep-resume trigger.
        if let Ok(ref_payload) =
            serde_json::from_str::<RegistryWorkflowJobPayload>(&job.payload_json)
        {
            if ref_payload.kind == "workflow_ref" || ref_payload.kind == "sleep_resume" {
                let registry = self.registry.as_ref().ok_or_else(|| {
                    "WorkflowSchedulerAdapter missing WorkflowRegistry for workflow_ref job"
                        .to_string()
                })?;
                let record = registry
                    .get(&ref_payload.workflow_id)
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| {
                        format!(
                            "scheduled workflow `{}` not found in WorkflowRegistry",
                            ref_payload.workflow_id
                        )
                    })?;

                let report = if ref_payload.kind == "sleep_resume" {
                    let run_id = ref_payload.run_id.as_deref().ok_or_else(|| {
                        "sleep_resume payload missing run_id".to_string()
                    })?;
                    self.engine
                        .resume_with_decision(
                            &record.workflow,
                            run_id,
                            ResumeDecision::SleepElapsed,
                            ref_payload.surface,
                        )
                        .await
                        .map_err(|e| e.to_string())?
                } else {
                    let mut trigger_inputs = if ctx.inputs.is_null() {
                        json!({
                            "scheduled_job_id": job.job_id,
                            "scheduled_job_name": job.name,
                            "scheduler_run_id": ctx.run_id,
                            "workflow_id": record.workflow_id,
                            "trigger_source": ctx.trigger_source,
                        })
                    } else {
                        ctx.inputs.clone()
                    };
                    if let (Some(bot_id), Some(obj)) = (
                        record.owner_bot_id.as_deref(),
                        trigger_inputs.as_object_mut(),
                    ) {
                        obj.insert("owner_bot_id".to_string(), Value::String(bot_id.to_string()));
                    }
                    self.engine
                        .run_with_options(
                            &record.workflow,
                            WorkflowRunOptions {
                                dry_run: ctx.dry_run,
                                trigger_source: ctx.trigger_source.clone(),
                                inputs: trigger_inputs,
                                surface: ref_payload.surface,
                                strict_zero_token: record.mode.is_strictly_zero_token(),
                                owner_bot_id: record.owner_bot_id.clone(),
                                owner_user_id: record.owner_user_id.clone(),
                                target_chat_id: record.target_chat_id,
                            },
                        )
                        .await
                        .map_err(|e| e.to_string())?
                };

                let now_ms = Utc::now().timestamp_millis();
                let _ = registry.record_last_run(
                    &record.workflow_id,
                    &report.run_id,
                    report.status,
                    now_ms,
                );
                // Keep one-shot `OnceAt` workflow records marked disabled once fired by the
                // scheduler so restarts never re-arm or spuriously re-fire completed timers.
                if ref_payload.kind == "workflow_ref"
                    && !ctx.dry_run
                    && ctx.trigger_source == "schedule"
                    && matches!(record.schedule, Some(ScheduleSpec::OnceAt { .. }))
                {
                    let _ = registry.set_enabled(&record.workflow_id, false);
                }

                if report.status == WorkflowRunStatus::PausedForSleep {
                    if let (Some(resume_ms), Some(sched)) = (
                        report.resume_after_ms,
                        self.scheduler.as_ref().and_then(Weak::upgrade),
                    ) {
                        if let Ok(sleep_payload) = serde_json::to_value(RegistryWorkflowJobPayload {
                            kind: "sleep_resume".to_string(),
                            workflow_id: record.workflow_id.clone(),
                            run_id: Some(report.run_id.clone()),
                            surface: ref_payload.surface,
                        }) {
                            let _ = sched.upsert_job(
                                format!("sleep_{}", report.run_id),
                                format!("Resume sleep for {}", record.workflow_id),
                                ScheduleSpec::OnceAt {
                                    run_at_ms: resume_ms,
                                },
                                &sleep_payload,
                                MisfirePolicy::RunOnceOnWake {
                                    misfire_grace_secs: None,
                                },
                                true,
                            );
                        }
                    }
                }
                if let Some(sink) = self.resolve_event_sink() {
                    let meta = WorkflowEventMeta::from_record(&record);
                    emit_report_event(sink.as_ref(), &meta, &report);
                }
                return finalize_report_value(report);
            }
        }

        // 2. Legacy inline `ScheduledWorkflowPayload`.
        let mut payload: ScheduledWorkflowPayload = serde_json::from_str(&job.payload_json)
            .map_err(|e| format!("invalid ScheduledWorkflowPayload for job `{}`: {e}", job.job_id))?;

        let trigger_payload = if !ctx.inputs.is_null() {
            ctx.inputs.clone()
        } else if payload.trigger_payload.is_null() {
            json!({
                "scheduled_job_id": job.job_id,
                "scheduled_job_name": job.name,
                "scheduler_run_id": ctx.run_id,
            })
        } else {
            std::mem::take(&mut payload.trigger_payload)
        };

        let report = self
            .engine
            .run_with_options(
                &payload.workflow,
                WorkflowRunOptions {
                    dry_run: ctx.dry_run,
                    trigger_source: ctx.trigger_source.clone(),
                    inputs: trigger_payload,
                    surface: payload.surface,
                    ..WorkflowRunOptions::default()
                },
            )
            .await
            .map_err(|e| e.to_string())?;

        if let Some(sink) = self.resolve_event_sink() {
            let meta = WorkflowEventMeta::anonymous(&payload.workflow.name);
            emit_report_event(sink.as_ref(), &meta, &report);
        }
        finalize_report_value(report)
    }
}

fn finalize_report_value(report: WorkflowRunReport) -> Result<Value, String> {
    match report.status {
        WorkflowRunStatus::Failed => Err(report
            .error
            .unwrap_or_else(|| "scheduled workflow failed".to_string())),
        _ => serde_json::to_value(&report).map_err(|e| e.to_string()),
    }
}

#[async_trait]
impl JobExecutor for WorkflowSchedulerAdapter {
    async fn execute(&self, job: &ScheduledJob, run_id: &str) -> Result<Value, String> {
        let ctx = JobExecutionContext {
            run_id: run_id.to_string(),
            dry_run: false,
            trigger_source: "schedule".to_string(),
            inputs: Value::Null,
        };
        self.dispatch(job, &ctx).await
    }

    async fn execute_with_context(
        &self,
        job: &ScheduledJob,
        ctx: &JobExecutionContext,
    ) -> Result<Value, String> {
        self.dispatch(job, ctx).await
    }
}
