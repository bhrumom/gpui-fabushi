//! Unified reactive event-driven scheduler (`FabushiScheduler`).
//!
//! Replaces blind `sleep` polling with:
//! - A single `tokio::sync::Notify` + `sleep_until(earliest_deadline)` timing wheel.
//! - Native OS filesystem watching via `notify` (`kqueue`/`inotify`/`ReadDirectoryChangesW`).
//! - Durable `scheduled_jobs` & `job_runs` persisted in [`crate::storage::FabushiStateDb`]
//!   with explicit execution leases and startup crash recovery.
//! - Concurrent dispatch of due jobs via bounded `tokio::sync::Semaphore` so one slow job
//!   never blocks the rest of the queue.

pub mod runtime;
mod store;

use std::path::Path;

use chrono::Utc;
use notify::{Event as NotifyEvent, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;

pub use runtime::{
    FabushiScheduler, FileWatchEvent, JobExecutor, JobRunRecord, JobRunStatus, ScheduleSpec,
    ScheduledJob, SchedulerConfig, SchedulerError,
};

/// Creates a standalone native OS filesystem watcher (`kqueue`/`inotify`/Win32) delivering
/// events to an async `mpsc::Receiver<FileWatchEvent>` with zero sleep polling.
pub fn watch_single_path(
    watch_id: impl Into<String>,
    path: &Path,
    recursive: bool,
) -> Result<(RecommendedWatcher, mpsc::Receiver<FileWatchEvent>), SchedulerError> {
    let watch_id = watch_id.into();
    let (tx, rx) = mpsc::channel(64);
    let watch_id_cb = watch_id.clone();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<NotifyEvent>| {
        match res {
            Ok(event) => {
                if event.paths.is_empty() {
                    return;
                }
                if let Err(err) = tx.try_send(FileWatchEvent {
                    watch_id: watch_id_cb.clone(),
                    kind: format!("{:?}", event.kind),
                    paths: event.paths,
                    observed_at_ms: Utc::now().timestamp_millis(),
                }) {
                    tracing::warn!(
                        watch_id = %watch_id_cb,
                        error = %err,
                        "dropping OS file watch event due to channel backpressure or closed receiver"
                    );
                }
            }
            Err(err) => {
                tracing::warn!(
                    watch_id = %watch_id_cb,
                    error = %err,
                    "OS file watcher reported backend error"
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
    Ok((watcher, rx))
}
