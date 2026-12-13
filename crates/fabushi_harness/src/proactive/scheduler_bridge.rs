//! Reactive bridge connecting [`crate::proactive::FabushiProactiveService`] onto the single
//! shared [`crate::scheduler::FabushiScheduler`] with zero polling busy-loops.

use std::sync::{Arc, Weak};

use async_trait::async_trait;
use chrono::Utc;
use serde_json::{Value, json};

use crate::proactive::FabushiProactiveService;
use crate::proactive::store::ProactiveStore;
use crate::proactive::types::ProactiveError;
use crate::scheduler::{FabushiScheduler, JobExecutor, MisfirePolicy, ScheduleSpec, ScheduledJob};

/// Prefix registered on [`FabushiScheduler`] for all proactive butler wake & dreaming jobs.
pub const PROACTIVE_JOB_PREFIX: &str = "proactive:";
/// Adaptive one-shot wake job armed strictly to the earliest active commitment `next_check_at_ms`.
pub const PROACTIVE_TICK_JOB_ID: &str = "proactive:tick";
/// Nightly idle consolidation ("dreaming") cron job.
pub const PROACTIVE_DREAMING_JOB_ID: &str = "proactive:dreaming";

/// [`JobExecutor`] registered under prefix `"proactive:"` using a [`Weak`] reference so the
/// scheduler never leaks or cycles [`FabushiProactiveService`].
pub struct ProactiveSchedulerExecutor {
    service: Weak<FabushiProactiveService>,
}

impl ProactiveSchedulerExecutor {
    pub fn new(service: Weak<FabushiProactiveService>) -> Self {
        Self { service }
    }
}

#[async_trait]
impl JobExecutor for ProactiveSchedulerExecutor {
    async fn execute(&self, job: &ScheduledJob, _run_id: &str) -> Result<Value, String> {
        let Some(svc) = self.service.upgrade() else {
            return Ok(json!({ "status": "service_dropped" }));
        };
        if job.job_id == PROACTIVE_DREAMING_JOB_ID {
            let report = svc
                .run_dreaming_now(None)
                .await
                .map_err(|e| e.to_string())?;
            return serde_json::to_value(report).map_err(|e| e.to_string());
        }
        let reports = svc
            .run_due_commitments()
            .await
            .map_err(|e| e.to_string())?;
        let next_ms = svc.sync_next_wake_job().map_err(|e| e.to_string())?;
        Ok(json!({
            "evaluated": reports.len(),
            "next_wake_at_ms": next_ms,
        }))
    }
}

/// Registers the `"proactive:"` prefix executor on the shared `FabushiScheduler`, schedules the
/// nightly dreaming job, arms `proactive:tick` to the earliest due commitment, and starts the wheel.
pub fn register_and_start(service: &Arc<FabushiProactiveService>) -> Result<(), ProactiveError> {
    let scheduler = service.scheduler();
    let executor = Arc::new(ProactiveSchedulerExecutor::new(Arc::downgrade(service)));
    scheduler.register_job_executor_prefix(PROACTIVE_JOB_PREFIX, executor);

    scheduler.upsert_job(
        PROACTIVE_DREAMING_JOB_ID,
        "Fabushi Proactive Sleep-Time Dreaming",
        ScheduleSpec::Cron {
            expression: "30 3 * * *".to_string(),
            timezone: Some("UTC".to_string()),
        },
        &json!({ "kind": "proactive_dreaming" }),
        MisfirePolicy::Skip,
        true,
    )?;

    let _ = sync_next_wake_job(scheduler, service.store())?;
    scheduler.ensure_started();
    Ok(())
}

/// Arms `proactive:tick` strictly to the earliest `next_check_at_ms` across active commitments,
/// or pauses it when the agenda is empty (zero idle wakeups).
pub fn sync_next_wake_job(
    scheduler: &FabushiScheduler,
    store: &ProactiveStore,
) -> Result<Option<i64>, ProactiveError> {
    let earliest = store.earliest_next_check_ms()?;
    let Some(next_ms) = earliest else {
        let _ = scheduler.pause_job(PROACTIVE_TICK_JOB_ID);
        return Ok(None);
    };
    let now_ms = Utc::now().timestamp_millis();
    let fire_at_ms = next_ms.max(now_ms);
    scheduler.upsert_job(
        PROACTIVE_TICK_JOB_ID,
        "Fabushi Proactive Commitment Wake",
        ScheduleSpec::OnceAt {
            run_at_ms: fire_at_ms,
        },
        &json!({ "kind": "proactive_tick", "earliest_due_ms": next_ms }),
        MisfirePolicy::RunOnceOnWake {
            misfire_grace_secs: Some(3_600),
        },
        true,
    )?;
    Ok(Some(fire_at_ms))
}
