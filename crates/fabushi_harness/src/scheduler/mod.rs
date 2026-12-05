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

pub use runtime::{
    FabushiScheduler, FileWatchEvent, JobExecutor, JobRunRecord, JobRunStatus, ScheduleSpec,
    ScheduledJob, SchedulerConfig, SchedulerError,
};
