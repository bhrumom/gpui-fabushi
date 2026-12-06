//! System-managed local morning/evening autonomous feed scheduling wired into
//! [`crate::scheduler::FabushiScheduler`] with zero-polling `Notify + sleep_until`.
//!
//! Cadence adapts gently to the user's rolling `activity_score` and `consecutive_empty` runs:
//! - Active (`activity_score >= 0.55`, `consecutive_empty < 2`): both morning (08:00–10:30)
//!   and evening (20:00–22:30) local windows (~2/day).
//! - Moderate (`0.25..0.55`): morning + evening if not already run twice today (~1–2/day).
//! - Quiet (`< 0.25` or `consecutive_empty >= 2`): backs off to ~1/day (next morning window).

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Datelike, Duration as ChronoDuration, Local, NaiveDate, TimeZone, Timelike};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::feed::FabushiFeedService;
use crate::feed::types::{
    FEED_SCHEDULER_JOB_ID, FeedError, FeedScheduleState, FeedTriggerKind,
};
use crate::scheduler::{FabushiScheduler, JobExecutor, ScheduleSpec, ScheduledJob};

const MORNING_START_MINUTE: u32 = 8 * 60; // 08:00
const EVENING_START_MINUTE: u32 = 20 * 60; // 20:00
const WINDOW_JITTER_SPAN_MINUTES: u32 = 150; // 2h 30m -> 08:00..10:30 and 20:00..22:30
const MIN_NEXT_DELAY_MS: i64 = 15 * 60 * 1000; // avoid tight immediate re-fires

/// Named local schedule window for autonomous editorial generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditorialWindow {
    Morning,
    Evening,
}

impl EditorialWindow {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Morning => "morning",
            Self::Evening => "evening",
        }
    }

    pub fn trigger_kind(self) -> FeedTriggerKind {
        match self {
            Self::Morning => FeedTriggerKind::ScheduledMorning,
            Self::Evening => FeedTriggerKind::ScheduledEvening,
        }
    }
}

/// Planned next execution slot computed in the user's local timezone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlannedEditorialSlot {
    pub window: EditorialWindow,
    pub run_at_ms: i64,
}

/// Computes the next adaptive local morning/evening slot using the host's local timezone.
pub fn compute_next_local_slot(
    now_ms: i64,
    activity_score: f64,
    consecutive_empty: i64,
    runs_today: i64,
) -> PlannedEditorialSlot {
    let local_now = Local
        .timestamp_millis_opt(now_ms)
        .single()
        .unwrap_or_else(Local::now);
    compute_next_slot_in_tz(&local_now, activity_score, consecutive_empty, runs_today)
}

/// Deterministic timezone-parameterized slot planner (directly unit-testable).
pub fn compute_next_slot_in_tz<Tz: TimeZone>(
    now_local: &DateTime<Tz>,
    activity_score: f64,
    consecutive_empty: i64,
    runs_today: i64,
) -> PlannedEditorialSlot {
    let now_ms = now_local.timestamp_millis();
    let score = activity_score.clamp(0.05, 1.0);
    let quiet_mode = score < 0.25 || consecutive_empty >= 2;
    let moderate_capped = !quiet_mode && score < 0.55 && runs_today >= 1;

    let today = now_local.date_naive();
    let tz = now_local.timezone();

    let mut candidates = Vec::new();
    let day_offsets: &[i64] = if quiet_mode && consecutive_empty >= 4 {
        &[1, 2]
    } else {
        &[0, 1, 2]
    };

    for &day_offset in day_offsets {
        let Some(date) = today.checked_add_days(chrono::Days::new(day_offset as u64)) else {
            continue;
        };
        let morning_ms = slot_timestamp_ms(&tz, date, EditorialWindow::Morning);
        candidates.push(PlannedEditorialSlot {
            window: EditorialWindow::Morning,
            run_at_ms: morning_ms,
        });

        let include_evening = !quiet_mode && !(day_offset == 0 && moderate_capped);
        if include_evening {
            let evening_ms = slot_timestamp_ms(&tz, date, EditorialWindow::Evening);
            candidates.push(PlannedEditorialSlot {
                window: EditorialWindow::Evening,
                run_at_ms: evening_ms,
            });
        }
    }

    let min_allowed_ms = now_ms.saturating_add(MIN_NEXT_DELAY_MS);
    candidates
        .into_iter()
        .filter(|slot| slot.run_at_ms >= min_allowed_ms)
        .min_by_key(|slot| slot.run_at_ms)
        .unwrap_or(PlannedEditorialSlot {
            window: EditorialWindow::Morning,
            run_at_ms: now_ms.saturating_add(ChronoDuration::hours(12).num_milliseconds()),
        })
}

fn slot_timestamp_ms<Tz: TimeZone>(
    tz: &Tz,
    date: NaiveDate,
    window: EditorialWindow,
) -> i64 {
    let jitter_min = deterministic_window_jitter(date, window);
    let total_min = match window {
        EditorialWindow::Morning => MORNING_START_MINUTE + jitter_min,
        EditorialWindow::Evening => EVENING_START_MINUTE + jitter_min,
    };
    let hour = (total_min / 60).min(23);
    let minute = total_min % 60;
    let Some(naive_dt) = date.and_hms_opt(hour, minute, 0) else {
        return 0;
    };
    match tz.from_local_datetime(&naive_dt) {
        chrono::LocalResult::Single(dt) => dt.timestamp_millis(),
        chrono::LocalResult::Ambiguous(earliest, _) => earliest.timestamp_millis(),
        chrono::LocalResult::None => {
            // DST spring-forward gap: nudge forward 1 hour cleanly.
            let fallback = naive_dt + ChronoDuration::hours(1);
            tz.from_local_datetime(&fallback)
                .earliest()
                .map(|dt| dt.timestamp_millis())
                .unwrap_or(0)
        }
    }
}

fn deterministic_window_jitter(date: NaiveDate, window: EditorialWindow) -> u32 {
    let mut hasher = Sha256::new();
    hasher.update(format!(
        "fabushi-feed-{:04}-{:02}-{:02}-{}",
        date.year(),
        date.month(),
        date.day(),
        window.as_str()
    ));
    let digest = hasher.finalize();
    let raw = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
    raw % WINDOW_JITTER_SPAN_MINUTES
}

/// Checks whether two timestamps fall on the same local calendar day.
pub(crate) fn is_same_local_day(a_ms: i64, b_ms: i64) -> bool {
    match (
        Local.timestamp_millis_opt(a_ms).single(),
        Local.timestamp_millis_opt(b_ms).single(),
    ) {
        (Some(a), Some(b)) => a.date_naive() == b.date_naive(),
        _ => false,
    }
}

/// Returns whether the current local hour is closer to morning or evening.
pub(crate) fn current_local_window(now_ms: i64) -> EditorialWindow {
    let hour = Local
        .timestamp_millis_opt(now_ms)
        .single()
        .map(|dt| dt.hour())
        .unwrap_or(9);
    if hour < 15 {
        EditorialWindow::Morning
    } else {
        EditorialWindow::Evening
    }
}

/// Persists the next planned slot and upserts `FEED_SCHEDULER_JOB_ID` into [`FabushiScheduler`].
pub(crate) fn arm_next_scheduled_slot(
    service: &FabushiFeedService,
    scheduler: &FabushiScheduler,
    now_ms: i64,
) -> Result<FeedScheduleState, FeedError> {
    let mut sched_state = service.get_schedule_state()?;
    let taste = service.get_taste_profile()?;
    let eff_activity =
        crate::feed::taste::decayed_activity_score(taste.activity_score, taste.updated_at_ms, now_ms);
    let runs_today = match sched_state.last_run_at_ms {
        Some(last_ms) if is_same_local_day(last_ms, now_ms) => sched_state.runs_today,
        _ => 0,
    };

    let slot = compute_next_local_slot(now_ms, eff_activity, sched_state.consecutive_empty, runs_today);
    let payload = json!({
        "kind": "fabushi_editorial_feed",
        "window": slot.window.as_str(),
    });
    scheduler.schedule_job(
        FEED_SCHEDULER_JOB_ID,
        "Fabushi Autonomous Editorial Feed",
        ScheduleSpec::OnceAt {
            run_at_ms: slot.run_at_ms,
        },
        &payload,
    )?;

    sched_state.next_run_at_ms = Some(slot.run_at_ms);
    sched_state.activity_score = eff_activity;
    sched_state.runs_today = runs_today;
    sched_state.updated_at_ms = now_ms;
    service.save_schedule_state_and_notify(&sched_state)?;
    Ok(sched_state)
}

/// [`JobExecutor`] implementation bridging [`FabushiScheduler`] into [`FabushiFeedService`].
pub struct FeedSchedulerJobExecutor {
    service: Arc<FabushiFeedService>,
    scheduler: Arc<FabushiScheduler>,
}

impl FeedSchedulerJobExecutor {
    pub fn new(service: Arc<FabushiFeedService>, scheduler: Arc<FabushiScheduler>) -> Self {
        Self { service, scheduler }
    }
}

#[async_trait]
impl JobExecutor for FeedSchedulerJobExecutor {
    async fn execute(&self, job: &ScheduledJob, _run_id: &str) -> Result<Value, String> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let window = serde_json::from_str::<Value>(&job.payload_json)
            .ok()
            .and_then(|v| {
                v.get("window")
                    .and_then(Value::as_str)
                    .map(|w| match w {
                        "evening" => EditorialWindow::Evening,
                        _ => EditorialWindow::Morning,
                    })
            })
            .unwrap_or_else(|| current_local_window(now_ms));

        let res = self
            .service
            .generate_now(None, window.trigger_kind())
            .await;

        let after_ms = chrono::Utc::now().timestamp_millis();
        let _ = arm_next_scheduled_slot(&self.service, &self.scheduler, after_ms);

        match res {
            Ok(outcome) => serde_json::to_value(outcome).map_err(|e| e.to_string()),
            Err(err) => Err(err.to_string()),
        }
    }
}

pub(crate) fn nudge_schedule_state(
    service: &FabushiFeedService,
    scheduler: Option<&FabushiScheduler>,
    now_ms: i64,
) {
    if let Some(sched) = scheduler {
        let _ = arm_next_scheduled_slot(service, sched, now_ms);
    } else if let Ok(mut state) = service.store().get_schedule_state() {
        if let Ok(taste) = service.store().get_taste_profile() {
            let slot = compute_next_local_slot(
                now_ms,
                taste.activity_score,
                state.consecutive_empty,
                state.runs_today,
            );
            state.activity_score = taste.activity_score;
            state.next_run_at_ms = Some(slot.run_at_ms);
            state.updated_at_ms = now_ms;
            let _ = service.save_schedule_state_and_notify(&state);
        }
    }
}

pub(crate) fn record_run_success(
    service: &FabushiFeedService,
    trigger: FeedTriggerKind,
    now_ms: i64,
) {
    if let Ok(mut state) = service.store().get_schedule_state() {
        let runs_today = match state.last_run_at_ms {
            Some(prev) if is_same_local_day(prev, now_ms) => state.runs_today.saturating_add(1),
            _ => 1,
        };
        state.last_run_at_ms = Some(now_ms);
        state.last_window = trigger.as_str().to_string();
        state.last_status = "ok".to_string();
        state.last_error = None;
        state.consecutive_empty = 0;
        state.runs_today = runs_today;
        state.updated_at_ms = now_ms;
        let _ = service.save_schedule_state_and_notify(&state);
    }
}

pub(crate) fn record_run_skipped(
    service: &FabushiFeedService,
    trigger: FeedTriggerKind,
    reason: &str,
    now_ms: i64,
) {
    if let Ok(mut state) = service.store().get_schedule_state() {
        state.last_run_at_ms = Some(now_ms);
        state.last_window = trigger.as_str().to_string();
        state.last_status = "skipped_duplicate".to_string();
        state.last_error = Some(reason.to_string());
        state.consecutive_empty = state.consecutive_empty.saturating_add(1);
        state.updated_at_ms = now_ms;
        let _ = service.save_schedule_state_and_notify(&state);
    }
}

pub(crate) fn record_run_failure(
    service: &FabushiFeedService,
    trigger: FeedTriggerKind,
    unavailable: bool,
    message: &str,
    now_ms: i64,
) {
    if let Ok(mut state) = service.store().get_schedule_state() {
        state.last_run_at_ms = Some(now_ms);
        state.last_window = trigger.as_str().to_string();
        state.last_status = if unavailable {
            "unavailable".to_string()
        } else {
            "error".to_string()
        };
        state.last_error = Some(message.to_string());
        state.updated_at_ms = now_ms;
        let _ = service.save_schedule_state_and_notify(&state);
    }
}
