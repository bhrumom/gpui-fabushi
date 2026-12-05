//! Reactive event-driven scheduler runtime (`FabushiScheduler`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use notify::{Event as NotifyEvent, RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::Mutex;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::store::{claim_due_jobs_limited, finalize_job_run, next_earliest_deadline_ms};
use crate::storage::{FabushiStateDb, StorageError};

const DEFAULT_LEASE_TTL_MS: i64 = 60_000;
const DEFAULT_MAX_CONCURRENT_JOBS: usize = 8;
const MAX_SLEEP_SLICE_MS: u64 = 3_600_000;
const DB_ERROR_BACKOFF_MS: u64 = 50;

/// Errors returned by [`FabushiScheduler`].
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
    #[error("OS file watcher error: {0}")]
    FileWatch(String),
}

/// Schedule cadence for a durable job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleSpec {
    /// Fires once at `run_at_ms` (Unix epoch milliseconds).
    OnceAt { run_at_ms: i64 },
    /// Repeats every `every_ms` milliseconds starting at `first_run_at_ms`.
    Interval { every_ms: i64, first_run_at_ms: i64 },
}

impl ScheduleSpec {
    fn initial_next_run_ms(&self) -> Result<i64, SchedulerError> {
        match *self {
            Self::OnceAt { run_at_ms } => Ok(run_at_ms),
            Self::Interval {
                every_ms,
                first_run_at_ms,
            } => {
                if every_ms < 10 {
                    return Err(SchedulerError::InvalidSchedule(
                        "interval `every_ms` must be >= 10ms".to_string(),
                    ));
                }
                Ok(first_run_at_ms)
            }
        }
    }

    pub(crate) fn compute_following_run_ms(&self, now_ms: i64) -> Option<i64> {
        match *self {
            Self::OnceAt { .. } => None,
            Self::Interval { every_ms, .. } => Some(now_ms.saturating_add(every_ms.max(10))),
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
}

/// Native OS filesystem event emitted by [`FabushiScheduler::watch_path`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileWatchEvent {
    pub watch_id: String,
    pub kind: String,
    pub paths: Vec<PathBuf>,
    pub observed_at_ms: i64,
}

/// Async job handler invoked concurrently when a scheduled job becomes due.
#[async_trait]
pub trait JobExecutor: Send + Sync + 'static {
    async fn execute(&self, job: &ScheduledJob, run_id: &str) -> Result<Value, String>;
}

/// Runtime settings for [`FabushiScheduler`].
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

/// RAII guard guaranteeing semaphore permit release happens BEFORE waking the timing wheel,
/// even if the supervised job task panics or is cancelled.
struct PermitWakeGuard {
    permit: Option<OwnedSemaphorePermit>,
    wake: Arc<Notify>,
}

impl Drop for PermitWakeGuard {
    fn drop(&mut self) {
        drop(self.permit.take());
        self.wake.notify_one();
    }
}

/// Reactive scheduler combining a single `Notify + sleep_until` timing wheel,
/// native OS `notify` file watchers, durable fenced leases, and concurrent job dispatch.
pub struct FabushiScheduler {
    state_db: Arc<FabushiStateDb>,
    config: SchedulerConfig,
    wake_notify: Arc<Notify>,
    concurrency: Arc<Semaphore>,
    watchers: Mutex<HashMap<String, RecommendedWatcher>>,
    cancel: Mutex<CancellationToken>,
    loop_handle: Mutex<Option<JoinHandle<()>>>,
}

impl FabushiScheduler {
    pub fn new(state_db: Arc<FabushiStateDb>, config: SchedulerConfig) -> Self {
        let concurrency = Arc::new(Semaphore::new(config.max_concurrent_jobs.max(1)));
        Self {
            state_db,
            config,
            wake_notify: Arc::new(Notify::new()),
            concurrency,
            watchers: Mutex::new(HashMap::new()),
            cancel: Mutex::new(CancellationToken::new()),
            loop_handle: Mutex::new(None),
        }
    }

    /// Persists a new scheduled job and immediately wakes the timing wheel so the new
    /// earliest deadline takes effect without polling delay.
    pub fn schedule_job(
        &self,
        job_id: impl Into<String>,
        name: impl Into<String>,
        schedule: ScheduleSpec,
        payload: &Value,
    ) -> Result<ScheduledJob, SchedulerError> {
        let job_id = job_id.into();
        let name = name.into();
        if job_id.trim().is_empty()
            || name.trim().is_empty()
            || job_id.chars().any(char::is_control)
        {
            return Err(SchedulerError::InvalidSchedule(
                "job_id and name must be non-empty and free of control characters".to_string(),
            ));
        }
        let next_run = schedule.initial_next_run_ms()?;
        let schedule_json = serde_json::to_string(&schedule)?;
        let payload_json = serde_json::to_string(payload)?;
        let now = Utc::now().to_rfc3339();

        self.state_db.with_conn_mut(|conn| {
            conn.execute(
                "INSERT INTO scheduled_jobs
                 (job_id, name, schedule_json, payload_json, enabled, next_run_at_ms, lease_owner, lease_until_ms, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 1, ?5, NULL, NULL, ?6, ?6)
                 ON CONFLICT(job_id) DO UPDATE SET
                   name = excluded.name,
                   schedule_json = excluded.schedule_json,
                   payload_json = excluded.payload_json,
                   enabled = 1,
                   next_run_at_ms = excluded.next_run_at_ms,
                   lease_owner = NULL,
                   lease_until_ms = NULL,
                   updated_at = excluded.updated_at",
                params![job_id, name, schedule_json, payload_json, next_run, now],
            )?;
            Ok(())
        })?;

        self.wake_notify.notify_one();

        Ok(ScheduledJob {
            job_id,
            name,
            schedule,
            payload_json,
            enabled: true,
            next_run_at_ms: Some(next_run),
            lease_owner: None,
            lease_until_ms: None,
        })
    }

    /// Disables a scheduled job and wakes the timing wheel.
    pub fn cancel_job(&self, job_id: &str) -> Result<bool, SchedulerError> {
        let now = Utc::now().to_rfc3339();
        let updated = self.state_db.with_conn_mut(|conn| {
            let n = conn.execute(
                "UPDATE scheduled_jobs
                 SET enabled = 0, next_run_at_ms = NULL, lease_owner = NULL, lease_until_ms = NULL, updated_at = ?2
                 WHERE job_id = ?1",
                params![job_id, now],
            )?;
            Ok(n > 0)
        })?;
        if updated {
            self.wake_notify.notify_one();
        }
        Ok(updated)
    }

    /// Lists recorded runs for `job_id` ordered newest first.
    pub fn list_job_runs(&self, job_id: &str) -> Result<Vec<JobRunRecord>, SchedulerError> {
        let rows = self.state_db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT run_id, job_id, status, started_at_ms, finished_at_ms, error, output_json
                 FROM job_runs WHERE job_id = ?1 ORDER BY started_at_ms DESC",
            )?;
            let mapped = stmt.query_map(params![job_id], |r| {
                let status_raw: String = r.get(2)?;
                Ok(JobRunRecord {
                    run_id: r.get(0)?,
                    job_id: r.get(1)?,
                    status: JobRunStatus::parse(&status_raw),
                    started_at_ms: r.get(3)?,
                    finished_at_ms: r.get(4)?,
                    error: r.get(5)?,
                    output_json: r.get(6)?,
                })
            })?;
            let mut out = Vec::new();
            for item in mapped {
                out.push(item?);
            }
            Ok(out)
        })?;
        Ok(rows)
    }

    /// Registers a native OS filesystem watcher (`kqueue`/`inotify`/Win32) forwarding
    /// events into an async `mpsc::Receiver<FileWatchEvent>` with zero polling.
    pub fn watch_path(
        &self,
        watch_id: impl Into<String>,
        path: &Path,
        recursive: bool,
    ) -> Result<mpsc::Receiver<FileWatchEvent>, SchedulerError> {
        let watch_id = watch_id.into();
        let (tx, rx) = mpsc::channel(128);
        let id_for_cb = watch_id.clone();

        let mut watcher = notify::recommended_watcher(move |res: notify::Result<NotifyEvent>| {
            match res {
                Ok(event) => {
                    if event.paths.is_empty() {
                        return;
                    }
                    if let Err(err) = tx.try_send(FileWatchEvent {
                        watch_id: id_for_cb.clone(),
                        kind: format!("{:?}", event.kind),
                        paths: event.paths,
                        observed_at_ms: Utc::now().timestamp_millis(),
                    }) {
                        tracing::warn!(
                            watch_id = %id_for_cb,
                            error = %err,
                            "dropping scheduler file watch event due to backpressure or closed receiver"
                        );
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        watch_id = %id_for_cb,
                        error = %err,
                        "scheduler file watcher reported backend error"
                    );
                }
            }
        })
        .map_err(|e| SchedulerError::FileWatch(e.to_string()))?;

        let mode = if recursive {
            RecursiveMode::Recursive
        } else {
            RecursiveMode::NonRecursive
        };
        watcher
            .watch(path, mode)
            .map_err(|e| SchedulerError::FileWatch(e.to_string()))?;

        self.watchers.lock().insert(watch_id, watcher);
        Ok(rx)
    }

    /// Stops and drops a registered OS file watcher.
    pub fn unwatch_path(&self, watch_id: &str) -> bool {
        self.watchers.lock().remove(watch_id).is_some()
    }

    /// Starts the reactive `Notify + sleep_until` timing loop dispatching due jobs concurrently.
    pub fn start(&self, executor: Arc<dyn JobExecutor>) {
        let mut handle_guard = self.loop_handle.lock();
        if handle_guard.is_some() {
            return;
        }

        let cancel = {
            let mut token_guard = self.cancel.lock();
            if token_guard.is_cancelled() {
                *token_guard = CancellationToken::new();
            }
            token_guard.clone()
        };

        let state_db = Arc::clone(&self.state_db);
        let config = self.config.clone();
        let wake = Arc::clone(&self.wake_notify);
        let sem = Arc::clone(&self.concurrency);

        let task = tokio::spawn(async move {
            loop {
                if cancel.is_cancelled() {
                    break;
                }

                // Register wakeup interest BEFORE inspecting permits or querying SQLite so no
                // concurrent `schedule_job` or worker completion can slip between check and sleep.
                let notified = wake.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();

                // 1. Acquire concurrency permits BEFORE claiming rows so we never claim a job we
                //    cannot immediately dispatch (and never erroneously fail an unexecuted job).
                let mut permits = Vec::new();
                while let Ok(permit) = Arc::clone(&sem).try_acquire_owned() {
                    permits.push(permit);
                }

                let mut claimed_any = false;
                let mut claim_errored = false;
                if permits.is_empty() {
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = &mut notified => continue,
                    }
                } else {
                    let now_ms = Utc::now().timestamp_millis();
                    match claim_due_jobs_limited(&state_db, &config, now_ms, permits.len()) {
                        Ok(claimed) => {
                            claimed_any = !claimed.is_empty();
                            for (job, run_id) in claimed {
                                let Some(permit) = permits.pop() else {
                                    break;
                                };
                                let db_c = Arc::clone(&state_db);
                                let exec_c = Arc::clone(&executor);
                                let wake_c = Arc::clone(&wake);
                                tokio::spawn(async move {
                                    let _guard = PermitWakeGuard {
                                        permit: Some(permit),
                                        wake: wake_c,
                                    };
                                    let job_for_exec = job.clone();
                                    let run_id_for_exec = run_id.clone();
                                    let outcome = match tokio::spawn(async move {
                                        exec_c.execute(&job_for_exec, &run_id_for_exec).await
                                    })
                                    .await
                                    {
                                        Ok(res) => res,
                                        Err(join_err) => {
                                            let reason = if join_err.is_panic() {
                                                format!("job executor panicked: {join_err}")
                                            } else {
                                                format!("job executor cancelled: {join_err}")
                                            };
                                            tracing::error!(
                                                job_id = %job.job_id,
                                                run_id = %run_id,
                                                error = %reason,
                                                "scheduled job task terminated abnormally"
                                            );
                                            Err(reason)
                                        }
                                    };
                                    let finished_ms = Utc::now().timestamp_millis();
                                    if let Err(err) = finalize_job_run(
                                        &db_c,
                                        &job,
                                        &run_id,
                                        finished_ms,
                                        outcome,
                                    ) {
                                        tracing::error!(
                                            job_id = %job.job_id,
                                            run_id = %run_id,
                                            error = %err,
                                            "failed finalizing scheduled job run in SQLite"
                                        );
                                    }
                                });
                            }
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "scheduler failed claiming due jobs");
                            claim_errored = true;
                        }
                    }
                    // Release any unused permits immediately.
                    drop(permits);
                }

                // 2. If all concurrency slots are now busy, wait reactively for completion/cancel.
                if sem.available_permits() == 0 {
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = &mut notified => continue,
                    }
                }

                // 3. Sleep until the earliest pending deadline OR earliest active lease expiry.
                //    NEVER collapse a transient DB error into `None` (which would sleep forever).
                match next_earliest_deadline_ms(&state_db) {
                    Ok(Some(deadline_ms)) => {
                        let now_after = Utc::now().timestamp_millis();
                        let wait_ms = compute_bounded_sleep_ms(deadline_ms, now_after);
                        if wait_ms == 0 {
                            if !claimed_any || claim_errored {
                                tokio::select! {
                                    _ = cancel.cancelled() => break,
                                    _ = &mut notified => {},
                                    _ = tokio::time::sleep(Duration::from_millis(DB_ERROR_BACKOFF_MS)) => {},
                                }
                            } else {
                                tokio::task::yield_now().await;
                            }
                            continue;
                        }
                        let target = tokio::time::Instant::now() + Duration::from_millis(wait_ms);
                        tokio::select! {
                            _ = cancel.cancelled() => break,
                            _ = &mut notified => {},
                            _ = tokio::time::sleep_until(target) => {},
                        }
                    }
                    Ok(None) => {
                        if claim_errored {
                            tokio::select! {
                                _ = cancel.cancelled() => break,
                                _ = &mut notified => {},
                                _ = tokio::time::sleep(Duration::from_millis(DB_ERROR_BACKOFF_MS)) => {},
                            }
                        } else {
                            tokio::select! {
                                _ = cancel.cancelled() => break,
                                _ = &mut notified => {},
                            }
                        }
                    }
                    Err(err) => {
                        tracing::warn!(
                            error = %err,
                            "scheduler failed querying next deadline; backing off before retry"
                        );
                        tokio::select! {
                            _ = cancel.cancelled() => break,
                            _ = &mut notified => {},
                            _ = tokio::time::sleep(Duration::from_millis(DB_ERROR_BACKOFF_MS)) => {},
                        }
                    }
                }
            }
        });

        *handle_guard = Some(task);
    }

    /// Gracefully stops the timing wheel and drops all active OS file watchers.
    pub async fn stop(&self) {
        self.cancel.lock().cancel();
        self.wake_notify.notify_waiters();
        self.watchers.lock().clear();
        let handle = self.loop_handle.lock().take();
        if let Some(h) = handle {
            if let Err(err) = h.await {
                tracing::warn!(error = %err, "scheduler timing loop terminated abnormally on stop");
            }
        }
    }
}

/// Computes overflow-safe bounded sleep milliseconds from `(deadline_ms, now_ms)`.
/// Caps each sleep slice to `MAX_SLEEP_SLICE_MS` so extreme timestamps (`i64::MIN`/`i64::MAX`)
/// never panic `tokio::time::Instant` addition and clock jumps re-evaluate cleanly.
fn compute_bounded_sleep_ms(deadline_ms: i64, now_ms: i64) -> u64 {
    let delta = deadline_ms.saturating_sub(now_ms);
    if delta <= 0 {
        0
    } else {
        (delta as u64).min(MAX_SLEEP_SLICE_MS)
    }
}

#[cfg(test)]
fn claim_due_jobs(
    state_db: &FabushiStateDb,
    config: &SchedulerConfig,
    now_ms: i64,
) -> Result<Vec<(ScheduledJob, String)>, SchedulerError> {
    claim_due_jobs_limited(state_db, config, now_ms, config.max_concurrent_jobs.max(1))
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
