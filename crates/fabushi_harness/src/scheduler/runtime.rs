//! Reactive event-driven scheduler runtime (`FabushiScheduler`).

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use notify::{Event as NotifyEvent, RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::Mutex;
use serde_json::Value;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::cron::{ScheduledFirePreview, preview_next_runs, preview_next_runs_formatted};
use super::store::{
    SchedulerStore, claim_due_jobs_limited, finalize_job_run, finalize_manual_run,
    insert_manual_run_start, next_earliest_deadline_ms,
};
pub use super::types::{
    FileWatchEvent, JobExecutionContext, JobExecutor, JobRunRecord, JobRunStatus, MisfirePolicy,
    ScheduleSpec, ScheduledJob, SchedulerConfig, SchedulerError,
};
use crate::storage::FabushiStateDb;

/// Cap sleep slices to 15 minutes so OS sleep-wake clock jumps promptly detect due jobs
/// while keeping zero idle wakeups (`wake_notify` wakes immediately on any job mutation).
const MAX_SLEEP_SLICE_MS: u64 = 900_000;
const DB_ERROR_BACKOFF_STEPS_MS: &[u64] = &[50, 200, 1_000, 5_000, 30_000];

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
    store: SchedulerStore,
    config: SchedulerConfig,
    wake_notify: Arc<Notify>,
    concurrency: Arc<Semaphore>,
    executor: Arc<Mutex<Option<Arc<dyn JobExecutor>>>>,
    job_executors: Arc<Mutex<HashMap<String, Arc<dyn JobExecutor>>>>,
    prefix_executors: Arc<Mutex<Vec<(String, Arc<dyn JobExecutor>)>>>,
    watchers: Mutex<HashMap<String, RecommendedWatcher>>,
    cancel: Mutex<CancellationToken>,
    loop_handle: Mutex<Option<JoinHandle<()>>>,
}

impl FabushiScheduler {
    pub fn new(state_db: Arc<FabushiStateDb>, config: SchedulerConfig) -> Self {
        let concurrency = Arc::new(Semaphore::new(config.max_concurrent_jobs.max(1)));
        let store = SchedulerStore::new(Arc::clone(&state_db));
        Self {
            state_db,
            store,
            config,
            wake_notify: Arc::new(Notify::new()),
            concurrency,
            executor: Arc::new(Mutex::new(None)),
            job_executors: Arc::new(Mutex::new(HashMap::new())),
            prefix_executors: Arc::new(Mutex::new(Vec::new())),
            watchers: Mutex::new(HashMap::new()),
            cancel: Mutex::new(CancellationToken::new()),
            loop_handle: Mutex::new(None),
        }
    }

    pub fn store(&self) -> &SchedulerStore {
        &self.store
    }

    /// Registers or replaces the default [`JobExecutor`] used by [`Self::trigger_now`] and [`Self::start`].
    pub fn set_executor(&self, executor: Arc<dyn JobExecutor>) {
        *self.executor.lock() = Some(executor);
    }

    /// Registers a job-specific [`JobExecutor`] routed strictly to `job_id`, taking precedence
    /// over prefix and default executors so independent subsystems share one `FabushiScheduler`.
    pub fn register_job_executor(
        &self,
        job_id: impl Into<String>,
        executor: Arc<dyn JobExecutor>,
    ) {
        self.job_executors.lock().insert(job_id.into(), executor);
    }

    /// Registers a prefix-matched [`JobExecutor`] invoked for any `job_id` starting with `prefix`
    /// when no exact `job_id` executor matches (longest registered prefix wins).
    pub fn register_job_executor_prefix(
        &self,
        prefix: impl Into<String>,
        executor: Arc<dyn JobExecutor>,
    ) {
        let prefix = prefix.into();
        if prefix.is_empty() {
            return;
        }
        let mut guard = self.prefix_executors.lock();
        if let Some(existing) = guard.iter_mut().find(|(p, _)| p == &prefix) {
            existing.1 = executor;
        } else {
            guard.push((prefix, executor));
            guard.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
        }
    }

    fn resolve_executor_for_job(&self, job_id: &str) -> Option<Arc<dyn JobExecutor>> {
        resolve_executor_from_maps(
            job_id,
            &self.job_executors,
            &self.prefix_executors,
            &self.executor,
        )
    }

    /// Persists or updates a scheduled job and wakes the timing wheel immediately.
    pub fn upsert_job(
        &self,
        job_id: impl Into<String>,
        name: impl Into<String>,
        schedule: ScheduleSpec,
        payload: &Value,
        misfire_policy: MisfirePolicy,
        enabled: bool,
    ) -> Result<ScheduledJob, SchedulerError> {
        let job_id = job_id.into();
        let name = name.into();
        validate_job_identity(&job_id, &name)?;
        let payload_json = serde_json::to_string(payload)?;
        let now_ms = Utc::now().timestamp_millis();
        let job = self.store.upsert_job(
            &job_id,
            &name,
            &schedule,
            &payload_json,
            &misfire_policy,
            enabled,
            now_ms,
        )?;
        self.wake_notify.notify_one();
        Ok(job)
    }

    /// Persists a new enabled scheduled job with default [`MisfirePolicy`] and wakes the timing wheel.
    pub fn schedule_job(
        &self,
        job_id: impl Into<String>,
        name: impl Into<String>,
        schedule: ScheduleSpec,
        payload: &Value,
    ) -> Result<ScheduledJob, SchedulerError> {
        self.upsert_job(
            job_id,
            name,
            schedule,
            payload,
            MisfirePolicy::default(),
            true,
        )
    }

    /// Updates an existing scheduled job; fails with [`SchedulerError::JobNotFound`] if absent.
    pub fn update_job(
        &self,
        job_id: &str,
        name: impl Into<String>,
        schedule: ScheduleSpec,
        payload: &Value,
        misfire_policy: MisfirePolicy,
        enabled: bool,
    ) -> Result<ScheduledJob, SchedulerError> {
        if self.store.get_job(job_id)?.is_none() {
            return Err(SchedulerError::JobNotFound(job_id.to_string()));
        }
        self.upsert_job(job_id, name, schedule, payload, misfire_policy, enabled)
    }

    /// Pauses (disables) a scheduled job and wakes the timing wheel.
    pub fn pause_job(&self, job_id: &str) -> Result<bool, SchedulerError> {
        let updated = self.store.pause_job(job_id)?;
        if updated {
            self.wake_notify.notify_one();
        }
        Ok(updated)
    }

    /// Resumes a paused scheduled job, recomputing its next fire from now and waking the wheel.
    pub fn resume_job(&self, job_id: &str) -> Result<Option<ScheduledJob>, SchedulerError> {
        let now_ms = Utc::now().timestamp_millis();
        let resumed = self.store.resume_job(job_id, now_ms)?;
        if resumed.is_some() {
            self.wake_notify.notify_one();
        }
        Ok(resumed)
    }

    /// Disables a scheduled job and wakes the timing wheel (alias for [`Self::pause_job`]).
    pub fn cancel_job(&self, job_id: &str) -> Result<bool, SchedulerError> {
        self.pause_job(job_id)
    }

    /// Permanently removes a scheduled job (and cascades its `job_runs`) from SQLite.
    pub fn delete_job(&self, job_id: &str) -> Result<bool, SchedulerError> {
        let deleted = self.store.delete_job(job_id)?;
        if deleted {
            self.wake_notify.notify_one();
        }
        Ok(deleted)
    }

    pub fn get_job(&self, job_id: &str) -> Result<Option<ScheduledJob>, SchedulerError> {
        self.store.get_job(job_id)
    }

    pub fn list_jobs(&self, enabled_only: bool) -> Result<Vec<ScheduledJob>, SchedulerError> {
        self.store.list_jobs(enabled_only)
    }

    /// Lists recorded runs for `job_id` ordered newest first (default cap 200).
    pub fn list_job_runs(&self, job_id: &str) -> Result<Vec<JobRunRecord>, SchedulerError> {
        self.store.list_job_runs_limited(job_id, 200)
    }

    /// Lists up to `limit` recorded runs for `job_id` ordered newest first.
    pub fn list_job_runs_limited(
        &self,
        job_id: &str,
        limit: usize,
    ) -> Result<Vec<JobRunRecord>, SchedulerError> {
        self.store.list_job_runs_limited(job_id, limit)
    }

    /// Previews the next `count` Unix epoch ms fire times for `spec`.
    pub fn preview_next_runs(
        spec: &ScheduleSpec,
        from_ms: i64,
        count: usize,
    ) -> Result<Vec<i64>, SchedulerError> {
        preview_next_runs(spec, from_ms, count)
    }

    /// Previews the next `count` fire times formatted in RFC 3339 with timezone metadata.
    pub fn preview_next_runs_formatted(
        spec: &ScheduleSpec,
        from_ms: i64,
        count: usize,
    ) -> Result<Vec<ScheduledFirePreview>, SchedulerError> {
        preview_next_runs_formatted(spec, from_ms, count)
    }

    /// Immediately executes `job_id` through the registered [`JobExecutor`] (never a fake stub),
    /// persists a real [`JobRunRecord`] in `job_runs`, and returns it.
    pub async fn trigger_now(
        &self,
        job_id: &str,
        dry_run: bool,
    ) -> Result<JobRunRecord, SchedulerError> {
        self.trigger_now_with_inputs(job_id, dry_run, Value::Null)
            .await
    }

    /// Immediately executes `job_id` with custom `inputs`, persisting and returning the real run record.
    pub async fn trigger_now_with_inputs(
        &self,
        job_id: &str,
        dry_run: bool,
        inputs: Value,
    ) -> Result<JobRunRecord, SchedulerError> {
        let executor = self
            .resolve_executor_for_job(job_id)
            .ok_or(SchedulerError::ExecutorUnavailable)?;
        let job = self
            .store
            .get_job(job_id)?
            .ok_or_else(|| SchedulerError::JobNotFound(job_id.to_string()))?;

        let run_id = format!("jrun_{}", Uuid::new_v4().simple());
        let trigger_source = if dry_run { "dry_run" } else { "manual" };
        let started_at_ms = Utc::now().timestamp_millis();
        insert_manual_run_start(
            &self.state_db,
            &job.job_id,
            &run_id,
            started_at_ms,
            dry_run,
            trigger_source,
        )?;

        let ctx = JobExecutionContext {
            run_id: run_id.clone(),
            dry_run,
            trigger_source: trigger_source.to_string(),
            inputs,
        };
        let job_for_exec = job.clone();
        let outcome = match tokio::spawn(async move {
            executor.execute_with_context(&job_for_exec, &ctx).await
        })
        .await
        {
            Ok(res) => res,
            Err(join_err) => Err(if join_err.is_panic() {
                format!("job executor panicked: {join_err}")
            } else {
                format!("job executor cancelled: {join_err}")
            }),
        };

        let finished_at_ms = Utc::now().timestamp_millis();
        finalize_manual_run(
            &self.state_db,
            &job.job_id,
            &run_id,
            started_at_ms,
            finished_at_ms,
            dry_run,
            trigger_source,
            outcome,
        )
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

    /// Sets the default [`JobExecutor`] and starts the reactive `Notify + sleep_until` timing loop
    /// dispatching due jobs concurrently.
    pub fn start(&self, executor: Arc<dyn JobExecutor>) {
        *self.executor.lock() = Some(executor);
        self.ensure_started();
    }

    /// Idempotently starts the reactive `Notify + sleep_until` timing loop if it is not already
    /// running, without overwriting any previously registered default executor.
    pub fn ensure_started(&self) {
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
        let default_executor = Arc::clone(&self.executor);
        let job_executors = Arc::clone(&self.job_executors);
        let prefix_executors = Arc::clone(&self.prefix_executors);

        let task = tokio::spawn(async move {
            let mut consecutive_db_errors: u32 = 0;
            loop {
                if cancel.is_cancelled() {
                    break;
                }

                let notified = wake.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();

                let mut permits = Vec::new();
                while let Ok(permit) = Arc::clone(&sem).try_acquire_owned() {
                    permits.push(permit);
                }

                if permits.is_empty() {
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = &mut notified => continue,
                    }
                }

                // Read-only deadline pre-check: skip `BEGIN IMMEDIATE` write-lock transactions
                // completely whenever no enabled job is due yet (zero idle SQLite writes).
                let now_ms = Utc::now().timestamp_millis();
                match next_earliest_deadline_ms(&state_db, now_ms) {
                    Ok(None) => {
                        consecutive_db_errors = 0;
                        drop(permits);
                        tokio::select! {
                            _ = cancel.cancelled() => break,
                            _ = &mut notified => {},
                        }
                        continue;
                    }
                    Ok(Some(deadline_ms)) if now_ms < deadline_ms => {
                        consecutive_db_errors = 0;
                        drop(permits);
                        let wait_ms = compute_bounded_sleep_ms(deadline_ms, now_ms);
                        let target = tokio::time::Instant::now() + Duration::from_millis(wait_ms);
                        tokio::select! {
                            _ = cancel.cancelled() => break,
                            _ = &mut notified => {},
                            _ = tokio::time::sleep_until(target) => {},
                        }
                        continue;
                    }
                    Ok(Some(_)) => {}
                    Err(err) => {
                        drop(permits);
                        consecutive_db_errors = consecutive_db_errors.saturating_add(1);
                        let backoff_ms = db_error_backoff_ms(consecutive_db_errors);
                        tracing::warn!(
                            error = %err,
                            consecutive_db_errors,
                            backoff_ms,
                            "scheduler failed querying next deadline; backing off before retry"
                        );
                        tokio::select! {
                            _ = cancel.cancelled() => break,
                            _ = &mut notified => {},
                            _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {},
                        }
                        continue;
                    }
                }

                let claimed_any = match claim_due_jobs_limited(&state_db, &config, now_ms, permits.len()) {
                    Ok(claimed) => {
                        consecutive_db_errors = 0;
                        let any = !claimed.is_empty();
                        for (job, run_id) in claimed {
                            let Some(permit) = permits.pop() else {
                                break;
                            };
                            let db_c = Arc::clone(&state_db);
                            let exec_opt = resolve_executor_from_maps(
                                &job.job_id,
                                &job_executors,
                                &prefix_executors,
                                &default_executor,
                            );
                            let wake_c = Arc::clone(&wake);
                            tokio::spawn(async move {
                                let _guard = PermitWakeGuard {
                                    permit: Some(permit),
                                    wake: wake_c,
                                };
                                let outcome = match exec_opt {
                                    Some(exec_c) => {
                                        let job_for_exec = job.clone();
                                        let ctx = JobExecutionContext {
                                            run_id: run_id.clone(),
                                            dry_run: false,
                                            trigger_source: "schedule".to_string(),
                                            inputs: Value::Null,
                                        };
                                        match tokio::spawn(async move {
                                            exec_c
                                                .execute_with_context(&job_for_exec, &ctx)
                                                .await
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
                                        }
                                    }
                                    None => Err(format!(
                                        "no job executor registered for scheduled job `{}`",
                                        job.job_id
                                    )),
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
                        any
                    }
                    Err(err) => {
                        drop(permits);
                        consecutive_db_errors = consecutive_db_errors.saturating_add(1);
                        let backoff_ms = db_error_backoff_ms(consecutive_db_errors);
                        tracing::warn!(
                            error = %err,
                            consecutive_db_errors,
                            backoff_ms,
                            "scheduler failed claiming due jobs; backing off"
                        );
                        tokio::select! {
                            _ = cancel.cancelled() => break,
                            _ = &mut notified => {},
                            _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {},
                        }
                        continue;
                    }
                };
                drop(permits);

                if sem.available_permits() == 0 {
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = &mut notified => continue,
                    }
                }

                let now_after = Utc::now().timestamp_millis();
                match next_earliest_deadline_ms(&state_db, now_after) {
                    Ok(Some(deadline_ms)) => {
                        consecutive_db_errors = 0;
                        let wait_ms = compute_bounded_sleep_ms(deadline_ms, now_after);
                        if wait_ms == 0 {
                            if !claimed_any {
                                let backoff_ms = DB_ERROR_BACKOFF_STEPS_MS[0];
                                tokio::select! {
                                    _ = cancel.cancelled() => break,
                                    _ = &mut notified => {},
                                    _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {},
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
                        consecutive_db_errors = 0;
                        tokio::select! {
                            _ = cancel.cancelled() => break,
                            _ = &mut notified => {},
                        }
                    }
                    Err(err) => {
                        consecutive_db_errors = consecutive_db_errors.saturating_add(1);
                        let backoff_ms = db_error_backoff_ms(consecutive_db_errors);
                        tracing::warn!(
                            error = %err,
                            consecutive_db_errors,
                            backoff_ms,
                            "scheduler failed querying next deadline; backing off before retry"
                        );
                        tokio::select! {
                            _ = cancel.cancelled() => break,
                            _ = &mut notified => {},
                            _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {},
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

fn resolve_executor_from_maps(
    job_id: &str,
    exact: &Mutex<HashMap<String, Arc<dyn JobExecutor>>>,
    prefixes: &Mutex<Vec<(String, Arc<dyn JobExecutor>)>>,
    default_exec: &Mutex<Option<Arc<dyn JobExecutor>>>,
) -> Option<Arc<dyn JobExecutor>> {
    if let Some(specific) = exact.lock().get(job_id).cloned() {
        return Some(specific);
    }
    if let Some((_, matched)) = prefixes
        .lock()
        .iter()
        .find(|(prefix, _)| job_id.starts_with(prefix.as_str()))
    {
        return Some(Arc::clone(matched));
    }
    default_exec.lock().clone()
}

fn validate_job_identity(job_id: &str, name: &str) -> Result<(), SchedulerError> {
    if job_id.trim().is_empty()
        || name.trim().is_empty()
        || job_id.chars().any(char::is_control)
    {
        return Err(SchedulerError::InvalidSchedule(
            "job_id and name must be non-empty and free of control characters".to_string(),
        ));
    }
    Ok(())
}

/// Computes exponential DB-error backoff (`50ms -> 200ms -> 1s -> 5s -> 30s`).
fn db_error_backoff_ms(consecutive_errors: u32) -> u64 {
    let idx = (consecutive_errors.saturating_sub(1) as usize)
        .min(DB_ERROR_BACKOFF_STEPS_MS.len() - 1);
    DB_ERROR_BACKOFF_STEPS_MS[idx]
}

/// Computes overflow-safe bounded sleep milliseconds from `(deadline_ms, now_ms)`.
/// Caps each sleep slice to `MAX_SLEEP_SLICE_MS` (15m) so extreme timestamps never panic
/// and OS sleep/wake clock jumps re-evaluate cleanly.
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
