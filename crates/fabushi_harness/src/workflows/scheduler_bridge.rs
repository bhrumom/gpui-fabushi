//! `FabushiScheduler` (`JobExecutor`) adapter for zero-token scheduled workflow runs.
//!
//! Bridges durable SQLite scheduled jobs (`scheduled_jobs`) directly into
//! [`DurableWorkflowEngine`] so scheduled pure-script, HTTP, MCP, and browser
//! automations execute with **0 LLM tokens** and never wake an AI model.

use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::scheduler::{JobExecutor, ScheduledJob};
use crate::workflows::browser_bridge::ExecutionSurface;
use crate::workflows::model::{DurableWorkflow, WorkflowRunStatus};
use crate::workflows::runtime::DurableWorkflowEngine;

/// JSON payload stored inside [`ScheduledJob::payload_json`] for zero-token workflow jobs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduledWorkflowPayload {
    pub workflow: DurableWorkflow,
    #[serde(default)]
    pub trigger_payload: Value,
    #[serde(default)]
    pub surface: ExecutionSurface,
}

/// Implements [`JobExecutor`] so [`crate::scheduler::FabushiScheduler`] can fire
/// [`DurableWorkflow`]s directly at 0 LLM tokens.
pub struct WorkflowSchedulerAdapter {
    engine: Arc<DurableWorkflowEngine>,
}

impl WorkflowSchedulerAdapter {
    pub fn new(engine: Arc<DurableWorkflowEngine>) -> Self {
        Self { engine }
    }
}

#[async_trait]
impl JobExecutor for WorkflowSchedulerAdapter {
    async fn execute(&self, job: &ScheduledJob, run_id: &str) -> Result<Value, String> {
        let mut payload: ScheduledWorkflowPayload = serde_json::from_str(&job.payload_json)
            .map_err(|e| format!("invalid ScheduledWorkflowPayload for job `{}`: {e}", job.job_id))?;

        if payload.trigger_payload.is_null() {
            payload.trigger_payload = json!({
                "scheduled_job_id": job.job_id,
                "scheduled_job_name": job.name,
                "scheduler_run_id": run_id,
            });
        }

        let report = self
            .engine
            .run(&payload.workflow, payload.trigger_payload, payload.surface)
            .await
            .map_err(|e| e.to_string())?;

        match report.status {
            WorkflowRunStatus::Failed => Err(report
                .error
                .unwrap_or_else(|| "scheduled workflow failed".to_string())),
            _ => serde_json::to_value(&report).map_err(|e| e.to_string()),
        }
    }
}
