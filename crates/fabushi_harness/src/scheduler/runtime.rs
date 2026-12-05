//! Reactive event-driven scheduler runtime (`FabushiScheduler`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use notify::{Event as NotifyEvent, RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::Mutex;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::sync::{Notify, Semaphore, mpsc};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::storage::{FabushiStateDb, StorageError};

const DEFAULT_LEASE_TTL_MS: i64 = 60_000;
const DEFAULT_MAX_CONCURRENT_JOBS: usize = 8;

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

    fn compute_following_run_ms(&self, now_ms: i64) -> Option<i64> {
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

/// Reactive scheduler combining a single `Notify + sleep_until` timing wheel,
/// native OS `notify` file watchers, durable leases, and concurrent job dispatch.
pub struct FabushiScheduler {
    state_db: Arc<FabushiStateDb>,
    config: SchedulerConfig,
    wake_notify: Arc<Notify>,
    concurrency: Arc<Semaphore>,
    watchers: Mutex<HashMap<String, RecommendedWatcher>>,
    cancel: CancellationToken,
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
            cancel: CancellationToken::new(),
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
        if job_id.trim().is_empty() || name.trim().is_empty() {
            return Err(SchedulerError::InvalidSchedule(
                "job_id and name must be non-empty".to_string(),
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
            if let Ok(event) = res {
                if event.paths.is_empty() {
                    return;
                }
                let _ = tx.try_send(FileWatchEvent {
                    watch_id: id_for_cb.clone(),
                    kind: format!("{:?}", event.kind),
                    paths: event.paths,
                    observed_at_ms: Utc::now().timestamp_millis(),
                });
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

        let state_db = Arc::clone(&self.state_db);
        let config = self.config.clone();
        let wake = Arc::clone(&self.wake_notify);
        let sem = Arc::clone(&self.concurrency);
        let cancel = self.cancel.clone();

        let task = tokio::spawn(async move {
            loop {
                if cancel.is_cancelled() {
                    break;
                }

                // 1. Only claim up to currently available concurrency permits so claimed jobs
                //    begin executing immediately and never burn their lease waiting on the semaphore.
                let available = sem.available_permits();
                let mut claimed_any = false;
                let mut claim_errored = false;
                if available > 0 {
                    let now_ms = Utc::now().timestamp_millis();
                    match claim_due_jobs_limited(&state_db, &config, now_ms, available) {
                        Ok(claimed) => {
                            claimed_any = !claimed.is_empty();
                            for (job, run_id) in claimed {
                                let Ok(permit) = Arc::clone(&sem).try_acquire_owned() else {
                                    // Should not occur because we capped SQL LIMIT to `available`,
                                    // but guard cleanly if another permit was acquired concurrently.
                                    let _ = finalize_job_run(
                                        &state_db,
                                        &job,
                                        &run_id,
                                        Utc::now().timestamp_millis(),
                                        Err("concurrency permit unavailable".to_string()),
                                    );
                                    continue;
                                };
                                let db_c = Arc::clone(&state_db);
                                let exec_c = Arc::clone(&executor);
                                let wake_c = Arc::clone(&wake);
                                tokio::spawn(async move {
                                    let outcome = exec_c.execute(&job, &run_id).await;
                                    let finished_ms = Utc::now().timestamp_millis();
                                    let _ = finalize_job_run(
                                        &db_c,
                                        &job,
                                        &run_id,
                                        finished_ms,
                                        outcome,
                                    );
                                    // Release permit BEFORE waking the wheel so the next claim sees it.
                                    drop(permit);
                                    wake_c.notify_one();
                                });
                            }
                        }
                        Err(_) => {
                            claim_errored = true;
                        }
                    }
                }

                // 2. If all concurrency slots are busy, wait reactively for a job completion/cancel.
                if sem.available_permits() == 0 {
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = wake.notified() => continue,
                    }
                }

                // 3. Sleep until the earliest pending deadline OR earliest active lease expiry
                //    (so crashed/abandoned leases automatically recover without polling).
                let earliest_ms = next_earliest_deadline_ms(&state_db).ok().flatten();
                match earliest_ms {
                    Some(deadline_ms) => {
                        let now_after = Utc::now().timestamp_millis();
                        let wait_ms = (deadline_ms - now_after).max(0) as u64;
                        if wait_ms == 0 {
                            if !claimed_any || claim_errored {
                                // Prevent 100% CPU spin when a due row failed claiming or has bad JSON.
                                tokio::select! {
                                    _ = cancel.cancelled() => break,
                                    _ = wake.notified() => {},
                                    _ = tokio::time::sleep(Duration::from_millis(50)) => {},
                                }
                            } else {
                                tokio::task::yield_now().await;
                            }
                            continue;
                        }
                        let target = tokio::time::Instant::now() + Duration::from_millis(wait_ms);
                        tokio::select! {
                            _ = cancel.cancelled() => break,
                            _ = wake.notified() => {},
                            _ = tokio::time::sleep_until(target) => {},
                        }
                    }
                    None => {
                        tokio::select! {
                            _ = cancel.cancelled() => break,
                            _ = wake.notified() => {},
                        }
                    }
                }
            }
        });

        *handle_guard = Some(task);
    }

    /// Gracefully stops the timing wheel and drops all active OS file watchers.
    pub async fn stop(&self) {
        self.cancel.cancel();
        self.wake_notify.notify_waiters();
        self.watchers.lock().clear();
        let handle = self.loop_handle.lock().take();
        if let Some(h) = handle {
            let _ = h.await;
        }
    }
}

fn next_earliest_deadline_ms(state_db: &FabushiStateDb) -> Result<Option<i64>, SchedulerError> {
    let now_ms = Utc::now().timestamp_millis();
    let res = state_db.with_reader(|conn| {
        let mut stmt = conn.prepare_cached(
            "SELECT MIN(
                CASE
                    WHEN lease_until_ms IS NOT NULL AND lease_until_ms > ?1 THEN lease_until_ms
                    ELSE next_run_at_ms
                END
             )
             FROM scheduled_jobs
             WHERE enabled = 1
               AND next_run_at_ms IS NOT NULL",
        )?;
        let next: Option<i64> = stmt
            .query_row(params![now_ms], |row| row.get::<_, Option<i64>>(0))
            .optional()?
            .flatten();
        Ok(next)
    })?;
    Ok(res)
}

#[cfg(test)]
fn claim_due_jobs(
    state_db: &FabushiStateDb,
    config: &SchedulerConfig,
    now_ms: i64,
) -> Result<Vec<(ScheduledJob, String)>, SchedulerError> {
    claim_due_jobs_limited(state_db, config, now_ms, config.max_concurrent_jobs.max(1))
}

fn claim_due_jobs_limited(
    state_db: &FabushiStateDb,
    config: &SchedulerConfig,
    now_ms: i64,
    limit: usize,
) -> Result<Vec<(ScheduledJob, String)>, SchedulerError> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let lease_until_ms = now_ms.saturating_add(config.lease_ttl_ms.max(1_000));
    let now_iso = Utc::now().to_rfc3339();

    let claimed = state_db.with_conn_mut(|conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut raw_due = Vec::new();
        {
            let mut stmt = tx.prepare_cached(
                "SELECT job_id, name, schedule_json, payload_json, next_run_at_ms
                 FROM scheduled_jobs
                 WHERE enabled = 1
                   AND next_run_at_ms IS NOT NULL
                   AND next_run_at_ms <= ?1
                   AND (lease_until_ms IS NULL OR lease_until_ms <= ?1)
                 ORDER BY next_run_at_ms ASC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![now_ms, limit as i64], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                ))
            })?;
            for row in rows {
                raw_due.push(row?);
            }
        }

        let mut claimed = Vec::with_capacity(raw_due.len());
        for (job_id, name, schedule_json, payload_json, next_run_at_ms) in raw_due {
            let Ok(schedule) = serde_json::from_str::<ScheduleSpec>(&schedule_json) else {
                continue;
            };
            let run_id = format!("jrun_{}", Uuid::new_v4().simple());
            {
                let mut upd = tx.prepare_cached(
                    "UPDATE scheduled_jobs
                     SET lease_owner = ?2, lease_until_ms = ?3, updated_at = ?4
                     WHERE job_id = ?1",
                )?;
                upd.execute(params![job_id, config.instance_id, lease_until_ms, now_iso])?;
            }
            {
                let mut ins = tx.prepare_cached(
                    "INSERT INTO job_runs (run_id, job_id, status, started_at_ms, finished_at_ms, error, output_json)
                     VALUES (?1, ?2, 'running', ?3, NULL, NULL, NULL)",
                )?;
                ins.execute(params![run_id, job_id, now_ms])?;
            }
            claimed.push((
                ScheduledJob {
                    job_id,
                    name,
                    schedule,
                    payload_json,
                    enabled: true,
                    next_run_at_ms,
                    lease_owner: Some(config.instance_id.clone()),
                    lease_until_ms: Some(lease_until_ms),
                },
                run_id,
            ));
        }
        tx.commit()?;
        Ok(claimed)
    })?;

    Ok(claimed)
}

fn finalize_job_run(
    state_db: &FabushiStateDb,
    job: &ScheduledJob,
    run_id: &str,
    finished_ms: i64,
    outcome: Result<Value, String>,
) -> Result<(), SchedulerError> {
    let now_iso = Utc::now().to_rfc3339();
    let following_run = job.schedule.compute_following_run_ms(finished_ms);
    let enabled_after: i64 = if following_run.is_some() { 1 } else { 0 };

    let (status_str, error_opt, output_opt) = match outcome {
        Ok(val) => (
            JobRunStatus::Completed.as_str(),
            None,
            Some(serde_json::to_string(&val)?),
        ),
        Err(err) => (JobRunStatus::Failed.as_str(), Some(err), None),
    };

    state_db.with_conn_mut(|conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            let mut upd_run = tx.prepare_cached(
                "UPDATE job_runs
                 SET status = ?2, finished_at_ms = ?3, error = ?4, output_json = ?5
                 WHERE run_id = ?1",
            )?;
            upd_run.execute(params![run_id, status_str, finished_ms, error_opt, output_opt])?;
        }
        {
            let mut upd_job = tx.prepare_cached(
                "UPDATE scheduled_jobs
                 SET enabled = ?2, next_run_at_ms = ?3, lease_owner = NULL, lease_until_ms = NULL, updated_at = ?4
                 WHERE job_id = ?1",
            )?;
            upd_job.execute(params![job.job_id, enabled_after, following_run, now_iso])?;
        }
        tx.commit()?;
        Ok(())
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct ConcurrentTestExecutor {
        events: Arc<Mutex<Vec<String>>>,
        completed_count: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl JobExecutor for ConcurrentTestExecutor {
        async fn execute(&self, job: &ScheduledJob, _run_id: &str) -> Result<Value, String> {
            if job.job_id == "slow-job" {
                tokio::time::sleep(Duration::from_millis(180)).await;
            } else {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            self.events.lock().push(job.job_id.clone());
            self.completed_count.fetch_add(1, Ordering::SeqCst);
            Ok(json!({"job": job.job_id}))
        }
    }

    #[tokio::test]
    async fn due_jobs_execute_concurrently_so_slow_job_never_blocks_fast_job() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Arc::new(FabushiStateDb::open(dir.path().join("sched.db")).expect("db"));
        let sched = FabushiScheduler::new(Arc::clone(&db), SchedulerConfig::default());

        let events = Arc::new(Mutex::new(Vec::new()));
        let completed = Arc::new(AtomicUsize::new(0));
        sched.start(Arc::new(ConcurrentTestExecutor {
            events: Arc::clone(&events),
            completed_count: Arc::clone(&completed),
        }));

        let now_ms = Utc::now().timestamp_millis();
        // Schedule slow-job slightly earlier than fast-job, both due now.
        sched
            .schedule_job(
                "slow-job",
                "Slow",
                ScheduleSpec::OnceAt { run_at_ms: now_ms },
                &json!({}),
            )
            .expect("sched slow");
        sched
            .schedule_job(
                "fast-job",
                "Fast",
                ScheduleSpec::OnceAt {
                    run_at_ms: now_ms + 5,
                },
                &json!({}),
            )
            .expect("sched fast");

        for _ in 0..40 {
            if completed.load(Ordering::SeqCst) >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        sched.stop().await;

        let order = events.lock().clone();
        assert_eq!(order, vec!["fast-job".to_string(), "slow-job".to_string()]);
        assert_eq!(
            sched.list_job_runs("fast-job").expect("runs")[0].status,
            JobRunStatus::Completed
        );
    }

    #[test]
    fn startup_crash_recovery_reclaims_running_job_runs_and_stale_leases() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("sched_crash.db");
        {
            let db = Arc::new(FabushiStateDb::open(&db_path).expect("open"));
            let sched = FabushiScheduler::new(Arc::clone(&db), SchedulerConfig::default());
            let now_ms = Utc::now().timestamp_millis();
            sched
                .schedule_job(
                    "job-1",
                    "Job 1",
                    ScheduleSpec::OnceAt { run_at_ms: now_ms },
                    &json!({}),
                )
                .expect("schedule");
            // Claim without finalizing to simulate a mid-execution crash.
            let claimed = claim_due_jobs(&db, &SchedulerConfig::default(), now_ms).expect("claim");
            assert_eq!(claimed.len(), 1);
        }

        let (reopened, report) = FabushiStateDb::open_with_recovery(&db_path).expect("reopen");
        assert_eq!(report.recovered_job_runs, 1);
        assert_eq!(report.released_job_leases, 1);

        let sched = FabushiScheduler::new(Arc::new(reopened), SchedulerConfig::default());
        let runs = sched.list_job_runs("job-1").expect("runs");
        assert_eq!(runs[0].status, JobRunStatus::InterruptedRecovered);
    }

    #[tokio::test]
    async fn native_os_file_watcher_delivers_file_creation_event() {
        let dir = tempfile::tempdir().expect("watch dir");
        let db = Arc::new(FabushiStateDb::open(dir.path().join("watch.db")).expect("db"));
        let sched = FabushiScheduler::new(db, SchedulerConfig::default());

        let watched_dir = dir.path().join("inbox");
        std::fs::create_dir_all(&watched_dir).expect("mkdir inbox");
        let mut rx = sched
            .watch_path("inbox-watch", &watched_dir, false)
            .expect("watch");

        // Give OS kqueue/inotify a brief moment to register before writing.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let target_file = watched_dir.join("trigger.txt");
        std::fs::write(&target_file, "event-driven").expect("write trigger");

        let ev = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("watch event timely")
            .expect("event present");
        assert_eq!(ev.watch_id, "inbox-watch");
        assert!(!ev.paths.is_empty());
        assert!(sched.unwatch_path("inbox-watch"));
    }
}
