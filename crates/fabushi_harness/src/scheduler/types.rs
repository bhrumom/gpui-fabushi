//! Public data types, error taxonomy, and [`JobExecutor`] trait for [`crate::scheduler::FabushiScheduler`].

use std::path::PathBuf;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use uuid::Uuid;

use super::cron::{compute_next_cron_run_ms, validate_schedule_spec};
use crate::storage::StorageError;

pub(crate) const DEFAULT_LEASE_TTL_MS: i64 = 60_000;
pub(crate) const DEFAULT_MAX_CONCURRENT_JOBS: usize = 8;

/// Errors returned by [`crate::scheduler::FabushiScheduler`].
#[derive(Debug, Error)]
pub enum SchedulerError {
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("JSON error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("invalid schedule configuration: {0}")]
    InvalidSchedule(String),
    #[error("scheduled job `{0}` not found")]
    JobNotFound(String),
    #[error("scheduler has no JobExecutor registered; call set_executor() or start() first")]
    ExecutorUnavailable,
    #[error("OS file watcher error: {0}")]
    FileWatch(String),
}

/// Misfire catch-up policy when a scheduled fire time passed while the host was offline or asleep.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MisfirePolicy {
    /// Drop missed occurrences older than the misfire threshold and jump to the next future fire.
    Skip,
    /// Fire exactly once upon waking (optionally bounded by `misfire_grace_secs`), then resume
    /// normal future cadence without firing duplicates for multiple missed periods.
    RunOnceOnWake {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        misfire_grace_secs: Option<u64>,
    },
}

impl Default for MisfirePolicy {
    fn default() -> Self {
        Self::RunOnceOnWake {
            misfire_grace_secs: None,
        }
    }
}

/// Schedule cadence for a durable job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleSpec {
    /// Fires once at `run_at_ms` (Unix epoch milliseconds).
    OnceAt { run_at_ms: i64 },
    /// Repeats every `every_ms` milliseconds starting at `first_run_at_ms`.
    Interval { every_ms: i64, first_run_at_ms: i64 },
    /// Standard 5-field cron (`min hour dom month dow`), macro (`@monthly`, `@daily`, etc.),
    /// or `@every <dur>`, with optional IANA timezone (`Asia/Shanghai`, `UTC`, etc.).
    Cron {
        expression: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timezone: Option<String>,
    },
}

impl ScheduleSpec {
    /// Builds a one-shot [`ScheduleSpec::OnceAt`] firing `secs` seconds from the current UTC time.
    pub fn after_secs(secs: u64) -> Self {
        Self::after_secs_from(chrono::Utc::now().timestamp_millis(), secs)
    }

    /// Builds a one-shot [`ScheduleSpec::OnceAt`] firing `secs` seconds after `base_ms`.
    pub fn after_secs_from(base_ms: i64, secs: u64) -> Self {
        let delta_ms = i64::try_from(secs)
            .unwrap_or(i64::MAX / 1_000)
            .saturating_mul(1_000);
        Self::OnceAt {
            run_at_ms: base_ms.saturating_add(delta_ms),
        }
    }

    /// Validates this schedule and computes the first fire timestamp relative to `now_ms`.
    pub fn initial_next_run_ms_from(&self, now_ms: i64) -> Result<i64, SchedulerError> {
        validate_schedule_spec(self)?;
        match self {
            Self::OnceAt { run_at_ms } => Ok(*run_at_ms),
            Self::Interval {
                first_run_at_ms, ..
            } => Ok(*first_run_at_ms),
            Self::Cron {
                expression,
                timezone,
            } => compute_next_cron_run_ms(expression, timezone.as_deref(), now_ms),
        }
    }

    pub(crate) fn compute_following_run_ms(&self, now_ms: i64) -> Option<i64> {
        match self {
            Self::OnceAt { .. } => None,
            Self::Interval { every_ms, .. } => Some(now_ms.saturating_add((*every_ms).max(10))),
            Self::Cron {
                expression,
                timezone,
            } => compute_next_cron_run_ms(expression, timezone.as_deref(), now_ms).ok(),
        }
    }
}

/// Durable scheduled job persisted in `scheduled_jobs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledJob {
    pub job_id: String,
    pub name: String,
    pub schedule: ScheduleSpec,
    pub payload_json: String,
    #[serde(default)]
    pub misfire_policy: MisfirePolicy,
    pub enabled: bool,
    pub next_run_at_ms: Option<i64>,
    pub lease_owner: Option<String>,
    pub lease_until_ms: Option<i64>,
}

/// Lifecycle state of an individual execution recorded in `job_runs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobRunStatus {
    Running,
    Completed,
    Failed,
    InterruptedRecovered,
}

impl JobRunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::InterruptedRecovered => "interrupted_recovered",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "running" => Self::Running,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "interrupted_recovered" => Self::InterruptedRecovered,
            _ => Self::Failed,
        }
    }
}

/// Persisted execution history row from `job_runs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRunRecord {
    pub run_id: String,
    pub job_id: String,
    pub status: JobRunStatus,
    pub started_at_ms: i64,
    pub finished_at_ms: Option<i64>,
    pub error: Option<String>,
    pub output_json: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default = "default_trigger_source")]
    pub trigger_source: String,
}

fn default_trigger_source() -> String {
    "schedule".to_string()
}

/// Execution metadata passed to [`JobExecutor::execute_with_context`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobExecutionContext {
    pub run_id: String,
    pub dry_run: bool,
    pub trigger_source: String,
    pub inputs: Value,
}

/// Native OS filesystem event emitted by [`crate::scheduler::FabushiScheduler::watch_path`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileWatchEvent {
    pub watch_id: String,
    pub kind: String,
    pub paths: Vec<PathBuf>,
    pub observed_at_ms: i64,
}

/// Async job handler invoked concurrently when a scheduled job becomes due or via `trigger_now`.
#[async_trait]
pub trait JobExecutor: Send + Sync + 'static {
    async fn execute(&self, job: &ScheduledJob, run_id: &str) -> Result<Value, String>;

    async fn execute_with_context(
        &self,
        job: &ScheduledJob,
        ctx: &JobExecutionContext,
    ) -> Result<Value, String> {
        self.execute(job, &ctx.run_id).await
    }
}

/// Runtime settings for [`crate::scheduler::FabushiScheduler`].
#[derive(Debug, Clone)]
pub struct SchedulerConfig {
    pub instance_id: String,
    pub lease_ttl_ms: i64,
    pub max_concurrent_jobs: usize,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            instance_id: format!("sched_{}", Uuid::new_v4().simple()),
            lease_ttl_ms: DEFAULT_LEASE_TTL_MS,
            max_concurrent_jobs: DEFAULT_MAX_CONCURRENT_JOBS,
        }
    }
}
