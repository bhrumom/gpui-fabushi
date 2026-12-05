#![cfg(test)]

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

/// Top-5 Corner #1a regression: a panicking job executor when `max_concurrent_jobs == 1` MUST
/// record a `Failed` run, release its semaphore permit AND wake the timing wheel so subsequent
/// jobs NEVER hang in a permanent lost-wakeup deadlock.
#[tokio::test]
async fn panicking_executor_under_saturated_permits_does_not_deadlock_scheduler() {
    struct PanicThenHealthyExecutor {
        healthy_done: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl JobExecutor for PanicThenHealthyExecutor {
        async fn execute(&self, job: &ScheduledJob, _run_id: &str) -> Result<Value, String> {
            if job.job_id == "panic-job" {
                panic!("boom inside user job executor");
            }
            self.healthy_done.fetch_add(1, Ordering::SeqCst);
            Ok(json!({"healthy": true}))
        }
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("panic_sched.db")).expect("db"));
    let cfg = SchedulerConfig {
        max_concurrent_jobs: 1,
        ..Default::default()
    };
    let sched = FabushiScheduler::new(Arc::clone(&db), cfg);
    let healthy_done = Arc::new(AtomicUsize::new(0));

    sched.start(Arc::new(PanicThenHealthyExecutor {
        healthy_done: Arc::clone(&healthy_done),
    }));

    let now_ms = Utc::now().timestamp_millis();
    sched
        .schedule_job(
            "panic-job",
            "Panic Job",
            ScheduleSpec::OnceAt {
                run_at_ms: now_ms - 10,
            },
            &json!({}),
        )
        .expect("sched panic");
    sched
        .schedule_job(
            "healthy-after-panic",
            "Healthy Job",
            ScheduleSpec::OnceAt { run_at_ms: now_ms },
            &json!({}),
        )
        .expect("sched healthy");

    for _ in 0..80 {
        if healthy_done.load(Ordering::SeqCst) >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    sched.stop().await;

    assert_eq!(
        healthy_done.load(Ordering::SeqCst),
        1,
        "scheduler deadlocked after panicking job saturated the sole concurrency permit"
    );
    let panic_runs = sched.list_job_runs("panic-job").expect("panic runs");
    assert_eq!(panic_runs.len(), 1);
    assert_eq!(panic_runs[0].status, JobRunStatus::Failed);
    assert!(
        panic_runs[0]
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("panicked")
    );
}

/// Top-5 Corner #1b regression: fenced `finalize_job_run` MUST NOT resurrect a cancelled job,
/// overwrite a rescheduled job, or wipe out another worker's newly claimed lease after expiry.
#[test]
fn fenced_finalize_prevents_cancelled_resurrection_and_split_brain_lease_clobber() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("fence.db")).expect("db"));
    let cfg_w1 = SchedulerConfig {
        instance_id: "worker-1".to_string(),
        lease_ttl_ms: 1_000,
        max_concurrent_jobs: 4,
    };
    let cfg_w2 = SchedulerConfig {
        instance_id: "worker-2".to_string(),
        lease_ttl_ms: 60_000,
        max_concurrent_jobs: 4,
    };
    let sched = FabushiScheduler::new(Arc::clone(&db), cfg_w1.clone());
    let t0 = 1_700_000_000_000i64;

    // Scenario 1: Interval job cancelled while in-flight MUST stay disabled when stale worker finishes.
    sched
        .schedule_job(
            "interval-cancel",
            "Interval",
            ScheduleSpec::Interval {
                every_ms: 5_000,
                first_run_at_ms: t0,
            },
            &json!({}),
        )
        .expect("schedule interval");
    let (stale_job, stale_run_id) = claim_due_jobs(&db, &cfg_w1, t0)
        .expect("claim")
        .pop()
        .expect("claimed");
    assert!(sched.cancel_job("interval-cancel").expect("cancel"));

    let updated = finalize_job_run(&db, &stale_job, &stale_run_id, t0 + 50, Ok(json!({})))
        .expect("finalize stale");
    assert!(!updated, "fenced finalize must refuse updating cancelled job");
    let enabled: i64 = db
        .with_reader(|c| {
            Ok(c.query_row(
                "SELECT enabled FROM scheduled_jobs WHERE job_id = 'interval-cancel'",
                [],
                |r| r.get(0),
            )?)
        })
        .expect("query enabled");
    assert_eq!(enabled, 0, "cancelled job was silently resurrected!");

    // Scenario 2: Lease expires -> worker-2 claims job -> stale worker-1 finishes -> worker-2's
    // live lease MUST remain untouched AND worker-1's orphaned run is marked interrupted_recovered!
    sched
        .schedule_job(
            "split-brain-job",
            "Split Brain",
            ScheduleSpec::Interval {
                every_ms: 10_000,
                first_run_at_ms: t0,
            },
            &json!({}),
        )
        .expect("schedule split");
    let (w1_job, w1_run_id) = claim_due_jobs(&db, &cfg_w1, t0)
        .expect("claim w1")
        .pop()
        .expect("w1");
    // Advance past worker-1's 1000ms lease so worker-2 legally reclaims.
    let (w2_job, _w2_run_id) = claim_due_jobs(&db, &cfg_w2, t0 + 2_000)
        .expect("claim w2")
        .pop()
        .expect("w2");
    assert_ne!(w1_job.lease_owner, w2_job.lease_owner);

    // Late worker-1 calls finalize_job_run -> MUST be fenced out!
    let clobbered = finalize_job_run(&db, &w1_job, &w1_run_id, t0 + 2_500, Ok(json!({})))
        .expect("finalize late w1");
    assert!(!clobbered, "late worker-1 must not clobber worker-2's lease");

    let active_owner: Option<String> = db
        .with_reader(|c| {
            Ok(c.query_row(
                "SELECT lease_owner FROM scheduled_jobs WHERE job_id = 'split-brain-job'",
                [],
                |r| r.get(0),
            )?)
        })
        .expect("query owner");
    assert_eq!(active_owner, w2_job.lease_owner);

    let w1_status: String = db
        .with_reader(|c| {
            Ok(c.query_row(
                "SELECT status FROM job_runs WHERE run_id = ?1",
                params![w1_run_id],
                |r| r.get(0),
            )?)
        })
        .expect("w1 run status");
    assert_eq!(w1_status, JobRunStatus::InterruptedRecovered.as_str());
}

/// Top-5 Corner #1c regression: a single poison-pill row with corrupt `schedule_json` MUST be
/// quarantined (disabled + failed audit row) instead of starving all healthy jobs behind it,
/// and extreme `i64::MIN` / `i64::MAX` timestamps MUST NEVER panic on arithmetic/sleep overflow.
#[test]
fn poison_pill_corrupt_schedule_is_quarantined_and_extreme_timestamps_never_overflow() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("poison.db")).expect("db"));
    let cfg = SchedulerConfig {
        max_concurrent_jobs: 1,
        ..Default::default()
    };
    let sched = FabushiScheduler::new(Arc::clone(&db), cfg.clone());
    let now_ms = 1_700_000_000_000i64;

    // Inject a corrupt due row earlier than the healthy row.
    db.with_conn_mut(|conn| {
        conn.execute(
            "INSERT INTO scheduled_jobs
             (job_id, name, schedule_json, payload_json, enabled, next_run_at_ms, lease_owner, lease_until_ms, created_at, updated_at)
             VALUES ('poison-row', 'Poison', '{not-valid-json', '{}', 1, ?1, NULL, NULL, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            params![now_ms - 1_000],
        )?;
        Ok(())
    })
    .expect("inject poison");

    sched
        .schedule_job(
            "healthy-row",
            "Healthy",
            ScheduleSpec::OnceAt { run_at_ms: now_ms },
            &json!({}),
        )
        .expect("schedule healthy");

    // Tick 1 (limit=1): encounters poison-row and quarantines it cleanly.
    let first = claim_due_jobs_limited(&db, &cfg, now_ms, 1).expect("tick 1");
    assert!(first.is_empty());
    let poison_runs = sched.list_job_runs("poison-row").expect("poison runs");
    assert_eq!(poison_runs.len(), 1);
    assert_eq!(poison_runs[0].status, JobRunStatus::Failed);

    // Tick 2 (limit=1): healthy-row is immediately claimed (NOT starved!).
    let second = claim_due_jobs_limited(&db, &cfg, now_ms, 1).expect("tick 2");
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].0.job_id, "healthy-row");

    // Extreme timestamp overflow checks (i64::MIN / i64::MAX must never panic or wrap).
    assert_eq!(compute_bounded_sleep_ms(i64::MIN, now_ms), 0);
    assert_eq!(compute_bounded_sleep_ms(i64::MAX, now_ms), MAX_SLEEP_SLICE_MS);
    assert_eq!(compute_bounded_sleep_ms(i64::MAX, i64::MIN), MAX_SLEEP_SLICE_MS);
    assert_eq!(compute_bounded_sleep_ms(now_ms + 250, now_ms), 250);
}

#[tokio::test]
async fn scheduler_can_restart_cleanly_after_stop() {
    struct CountingExecutor(Arc<AtomicUsize>);
    #[async_trait]
    impl JobExecutor for CountingExecutor {
        async fn execute(&self, _job: &ScheduledJob, _run_id: &str) -> Result<Value, String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(json!({"ok": true}))
        }
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("restart.db")).expect("db"));
    let sched = FabushiScheduler::new(db, SchedulerConfig::default());
    let count = Arc::new(AtomicUsize::new(0));
    let exec = Arc::new(CountingExecutor(Arc::clone(&count)));

    sched.start(exec.clone());
    sched.stop().await;

    // Restart after stop and schedule a due job: must execute instead of exiting immediately!
    sched.start(exec);
    sched
        .schedule_job(
            "after-restart",
            "After Restart",
            ScheduleSpec::OnceAt {
                run_at_ms: Utc::now().timestamp_millis() - 5,
            },
            &json!({}),
        )
        .expect("schedule");

    for _ in 0..50 {
        if count.load(Ordering::SeqCst) >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    sched.stop().await;
    assert_eq!(count.load(Ordering::SeqCst), 1);
}
