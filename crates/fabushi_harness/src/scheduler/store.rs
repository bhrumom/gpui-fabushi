//! Durable SQLite job CRUD, claiming, misfire handling, poison-pill quarantine,
//! manual trigger persistence, and lease-fenced finalization.

use std::sync::Arc;

use chrono::Utc;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use uuid::Uuid;

use crate::scheduler::runtime::{
    JobRunRecord, JobRunStatus, MisfirePolicy, ScheduleSpec, ScheduledJob, SchedulerConfig,
    SchedulerError,
};
use crate::storage::FabushiStateDb;

/// Lateness past this threshold triggers [`MisfirePolicy::Skip`] for recurring schedules.
const MISFIRE_SKIP_THRESHOLD_MS: i64 = 60_000;

/// Thin durable SQLite store wrapper for `scheduled_jobs` and `job_runs`.
#[derive(Clone)]
pub struct SchedulerStore {
    state_db: Arc<FabushiStateDb>,
}

impl SchedulerStore {
    pub fn new(state_db: Arc<FabushiStateDb>) -> Self {
        Self { state_db }
    }

    pub fn upsert_job(
        &self,
        job_id: &str,
        name: &str,
        schedule: &ScheduleSpec,
        payload_json: &str,
        misfire_policy: &MisfirePolicy,
        enabled: bool,
        now_ms: i64,
    ) -> Result<ScheduledJob, SchedulerError> {
        let next_run = if enabled {
            Some(schedule.initial_next_run_ms_from(now_ms)?)
        } else {
            // Still validate schedule even when initially paused.
            let _ = schedule.initial_next_run_ms_from(now_ms)?;
            None
        };
        let schedule_json = serde_json::to_string(schedule)?;
        let misfire_json = serde_json::to_string(misfire_policy)?;
        let now_iso = Utc::now().to_rfc3339();
        let enabled_int: i64 = if enabled { 1 } else { 0 };

        self.state_db.with_conn_mut(|conn| {
            conn.execute(
                "INSERT INTO scheduled_jobs
                 (job_id, name, schedule_json, payload_json, misfire_policy_json, enabled, next_run_at_ms, lease_owner, lease_until_ms, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, NULL, ?8, ?8)
                 ON CONFLICT(job_id) DO UPDATE SET
                   name = excluded.name,
                   schedule_json = excluded.schedule_json,
                   payload_json = excluded.payload_json,
                   misfire_policy_json = excluded.misfire_policy_json,
                   enabled = excluded.enabled,
                   next_run_at_ms = excluded.next_run_at_ms,
                   lease_owner = NULL,
                   lease_until_ms = NULL,
                   updated_at = excluded.updated_at",
                params![
                    job_id,
                    name,
                    schedule_json,
                    payload_json,
                    misfire_json,
                    enabled_int,
                    next_run,
                    now_iso
                ],
            )?;
            Ok(())
        })?;

        Ok(ScheduledJob {
            job_id: job_id.to_string(),
            name: name.to_string(),
            schedule: schedule.clone(),
            payload_json: payload_json.to_string(),
            misfire_policy: misfire_policy.clone(),
            enabled,
            next_run_at_ms: next_run,
            lease_owner: None,
            lease_until_ms: None,
        })
    }

    pub fn get_job(&self, job_id: &str) -> Result<Option<ScheduledJob>, SchedulerError> {
        let row_opt = self.state_db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT job_id, name, schedule_json, payload_json, misfire_policy_json, enabled, next_run_at_ms, lease_owner, lease_until_ms
                 FROM scheduled_jobs WHERE job_id = ?1",
            )?;
            let row = stmt
                .query_row(params![job_id], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, i64>(5)?,
                        r.get::<_, Option<i64>>(6)?,
                        r.get::<_, Option<String>>(7)?,
                        r.get::<_, Option<i64>>(8)?,
                    ))
                })
                .optional()?;
            Ok(row)
        })?;
        match row_opt {
            Some(raw) => Ok(Some(decode_scheduled_job_row(raw)?)),
            None => Ok(None),
        }
    }

    pub fn list_jobs(&self, enabled_only: bool) -> Result<Vec<ScheduledJob>, SchedulerError> {
        let raw_rows = self.state_db.with_reader(|conn| {
            let sql = if enabled_only {
                "SELECT job_id, name, schedule_json, payload_json, misfire_policy_json, enabled, next_run_at_ms, lease_owner, lease_until_ms
                 FROM scheduled_jobs WHERE enabled = 1 ORDER BY created_at DESC"
            } else {
                "SELECT job_id, name, schedule_json, payload_json, misfire_policy_json, enabled, next_run_at_ms, lease_owner, lease_until_ms
                 FROM scheduled_jobs ORDER BY created_at DESC"
            };
            let mut stmt = conn.prepare_cached(sql)?;
            let mapped = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, Option<i64>>(8)?,
                ))
            })?;
            let mut out = Vec::new();
            for item in mapped {
                out.push(item?);
            }
            Ok(out)
        })?;
        let mut jobs = Vec::with_capacity(raw_rows.len());
        for raw in raw_rows {
            jobs.push(decode_scheduled_job_row(raw)?);
        }
        Ok(jobs)
    }

    pub fn pause_job(&self, job_id: &str) -> Result<bool, SchedulerError> {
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
        Ok(updated)
    }

    pub fn resume_job(
        &self,
        job_id: &str,
        now_ms: i64,
    ) -> Result<Option<ScheduledJob>, SchedulerError> {
        let Some(mut job) = self.get_job(job_id)? else {
            return Ok(None);
        };
        let next_run = job.schedule.initial_next_run_ms_from(now_ms)?;
        let now_iso = Utc::now().to_rfc3339();
        self.state_db.with_conn_mut(|conn| {
            conn.execute(
                "UPDATE scheduled_jobs
                 SET enabled = 1, next_run_at_ms = ?2, lease_owner = NULL, lease_until_ms = NULL, updated_at = ?3
                 WHERE job_id = ?1",
                params![job_id, next_run, now_iso],
            )?;
            Ok(())
        })?;
        job.enabled = true;
        job.next_run_at_ms = Some(next_run);
        job.lease_owner = None;
        job.lease_until_ms = None;
        Ok(Some(job))
    }

    pub fn delete_job(&self, job_id: &str) -> Result<bool, SchedulerError> {
        let deleted = self.state_db.with_conn_mut(|conn| {
            let n = conn.execute(
                "DELETE FROM scheduled_jobs WHERE job_id = ?1",
                params![job_id],
            )?;
            Ok(n > 0)
        })?;
        Ok(deleted)
    }

    pub fn list_job_runs_limited(
        &self,
        job_id: &str,
        limit: usize,
    ) -> Result<Vec<JobRunRecord>, SchedulerError> {
        let sql_limit = i64::try_from(limit.max(1)).unwrap_or(i64::MAX);
        let rows = self.state_db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT run_id, job_id, status, started_at_ms, finished_at_ms, error, output_json, dry_run, trigger_source
                 FROM job_runs WHERE job_id = ?1 ORDER BY started_at_ms DESC LIMIT ?2",
            )?;
            let mapped = stmt.query_map(params![job_id, sql_limit], |r| {
                let status_raw: String = r.get(2)?;
                Ok(JobRunRecord {
                    run_id: r.get(0)?,
                    job_id: r.get(1)?,
                    status: JobRunStatus::parse(&status_raw),
                    started_at_ms: r.get(3)?,
                    finished_at_ms: r.get(4)?,
                    error: r.get(5)?,
                    output_json: r.get(6)?,
                    dry_run: r.get::<_, i64>(7)? != 0,
                    trigger_source: r.get(8)?,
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

    /// Returns the most recent `started_at_ms` of a finished (`completed` or `failed`)
    /// scheduled run for `job_id`, or `None` if no scheduled run has finished yet.
    pub fn latest_finished_scheduled_run_ms(
        &self,
        job_id: &str,
    ) -> Result<Option<i64>, SchedulerError> {
        let latest = self.state_db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT MAX(started_at_ms) FROM job_runs
                 WHERE job_id = ?1
                   AND trigger_source = 'schedule'
                   AND status IN ('completed', 'failed')",
            )?;
            let row: Option<i64> = stmt
                .query_row(params![job_id], |r| r.get::<_, Option<i64>>(0))
                .optional()?
                .flatten();
            Ok(row)
        })?;
        Ok(latest)
    }
}

type RawScheduledJobRow = (
    String,
    String,
    String,
    String,
    String,
    i64,
    Option<i64>,
    Option<String>,
    Option<i64>,
);

fn decode_scheduled_job_row(raw: RawScheduledJobRow) -> Result<ScheduledJob, SchedulerError> {
    let (
        job_id,
        name,
        schedule_json,
        payload_json,
        misfire_json,
        enabled_int,
        next_run_at_ms,
        lease_owner,
        lease_until_ms,
    ) = raw;
    let schedule: ScheduleSpec = serde_json::from_str(&schedule_json)?;
    let misfire_policy: MisfirePolicy =
        serde_json::from_str(&misfire_json).unwrap_or_default();
    Ok(ScheduledJob {
        job_id,
        name,
        schedule,
        payload_json,
        misfire_policy,
        enabled: enabled_int != 0,
        next_run_at_ms,
        lease_owner,
        lease_until_ms,
    })
}

pub(crate) fn next_earliest_deadline_ms(
    state_db: &FabushiStateDb,
    now_ms: i64,
) -> Result<Option<i64>, SchedulerError> {
    let res = state_db.with_reader(|conn| {
        let mut stmt = conn.prepare_cached(
            "SELECT MIN(
                CASE
                    WHEN lease_until_ms IS NOT NULL AND lease_until_ms > ?1
                        THEN MAX(lease_until_ms, next_run_at_ms)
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

pub(crate) fn claim_due_jobs_limited(
    state_db: &FabushiStateDb,
    config: &SchedulerConfig,
    now_ms: i64,
    limit: usize,
) -> Result<Vec<(ScheduledJob, String)>, SchedulerError> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let sql_limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let lease_until_ms = now_ms.saturating_add(config.lease_ttl_ms.max(1_000));
    let now_iso = Utc::now().to_rfc3339();

    let claimed = state_db.with_conn_mut(|conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut raw_due = Vec::new();
        {
            let mut stmt = tx.prepare_cached(
                "SELECT job_id, name, schedule_json, payload_json, misfire_policy_json, next_run_at_ms, lease_owner
                 FROM scheduled_jobs
                 WHERE enabled = 1
                   AND next_run_at_ms IS NOT NULL
                   AND next_run_at_ms <= ?1
                   AND (lease_until_ms IS NULL OR lease_until_ms <= ?1)
                 ORDER BY next_run_at_ms ASC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![now_ms, sql_limit], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<i64>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                ))
            })?;
            for row in rows {
                raw_due.push(row?);
            }
        }

        let mut claimed = Vec::with_capacity(raw_due.len());
        for (
            job_id,
            name,
            schedule_json,
            payload_json,
            misfire_json,
            next_run_at_ms,
            prev_lease_owner,
        ) in raw_due
        {
            let schedule = match serde_json::from_str::<ScheduleSpec>(&schedule_json) {
                Ok(parsed) => parsed,
                Err(parse_err) => {
                    // Quarantine corrupt poison-pill row so it can NEVER starve healthy jobs.
                    let quarantine_run_id = format!("jrun_{}", Uuid::new_v4().simple());
                    let err_msg = format!("corrupt schedule_json quarantined: {parse_err}");
                    tracing::error!(
                        job_id = %job_id,
                        error = %err_msg,
                        "quarantining corrupt scheduled job"
                    );
                    {
                        let mut dis = tx.prepare_cached(
                            "UPDATE scheduled_jobs
                             SET enabled = 0, next_run_at_ms = NULL, lease_owner = NULL, lease_until_ms = NULL, updated_at = ?2
                             WHERE job_id = ?1",
                        )?;
                        dis.execute(params![job_id, now_iso])?;
                    }
                    {
                        let mut ins = tx.prepare_cached(
                            "INSERT INTO job_runs (run_id, job_id, status, started_at_ms, finished_at_ms, error, output_json, dry_run, trigger_source)
                             VALUES (?1, ?2, 'failed', ?3, ?3, ?4, NULL, 0, 'schedule')",
                        )?;
                        ins.execute(params![quarantine_run_id, job_id, now_ms, err_msg])?;
                    }
                    continue;
                }
            };
            let misfire_policy: MisfirePolicy =
                serde_json::from_str(&misfire_json).unwrap_or_default();

            // Evaluate misfire policy when a job's scheduled time was missed while offline/asleep.
            if prev_lease_owner.is_none() {
                if let Some(due_ms) = next_run_at_ms {
                    let lateness_ms = now_ms.saturating_sub(due_ms);
                    if should_skip_misfire(&schedule, &misfire_policy, lateness_ms) {
                        let following = schedule.compute_following_run_ms(now_ms);
                        let enabled_after: i64 = if following.is_some() { 1 } else { 0 };
                        let mut adv = tx.prepare_cached(
                            "UPDATE scheduled_jobs
                             SET enabled = ?2, next_run_at_ms = ?3, lease_owner = NULL, lease_until_ms = NULL, updated_at = ?4
                             WHERE job_id = ?1",
                        )?;
                        adv.execute(params![job_id, enabled_after, following, now_iso])?;
                        tracing::info!(
                            job_id = %job_id,
                            lateness_ms,
                            next_run_at_ms = ?following,
                            "skipped missed scheduled fire per MisfirePolicy"
                        );
                        continue;
                    }
                }
            }

            if prev_lease_owner.is_some() {
                // Reclaim orphaned `'running'` history rows left by an expired in-flight lease.
                let mut rec = tx.prepare_cached(
                    "UPDATE job_runs
                     SET status = 'interrupted_recovered', finished_at_ms = ?2,
                         error = COALESCE(error, 'lease expired before completion')
                     WHERE job_id = ?1 AND status = 'running'",
                )?;
                rec.execute(params![job_id, now_ms])?;
            }

            let run_id = format!("jrun_{}", Uuid::new_v4().simple());
            let lease_token = format!("{}:{run_id}", config.instance_id);
            {
                let mut upd = tx.prepare_cached(
                    "UPDATE scheduled_jobs
                     SET lease_owner = ?2, lease_until_ms = ?3, updated_at = ?4
                     WHERE job_id = ?1",
                )?;
                upd.execute(params![job_id, lease_token, lease_until_ms, now_iso])?;
            }
            {
                let mut ins = tx.prepare_cached(
                    "INSERT INTO job_runs (run_id, job_id, status, started_at_ms, finished_at_ms, error, output_json, dry_run, trigger_source)
                     VALUES (?1, ?2, 'running', ?3, NULL, NULL, NULL, 0, 'schedule')",
                )?;
                ins.execute(params![run_id, job_id, now_ms])?;
            }
            claimed.push((
                ScheduledJob {
                    job_id,
                    name,
                    schedule,
                    payload_json,
                    misfire_policy,
                    enabled: true,
                    next_run_at_ms,
                    lease_owner: Some(lease_token),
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

fn should_skip_misfire(
    schedule: &ScheduleSpec,
    policy: &MisfirePolicy,
    lateness_ms: i64,
) -> bool {
    if lateness_ms <= 0 {
        return false;
    }
    match policy {
        MisfirePolicy::Skip => {
            !matches!(schedule, ScheduleSpec::OnceAt { .. })
                && lateness_ms > MISFIRE_SKIP_THRESHOLD_MS
        }
        MisfirePolicy::RunOnceOnWake { misfire_grace_secs } => {
            if let Some(grace_secs) = misfire_grace_secs {
                let grace_ms = i64::try_from(*grace_secs)
                    .unwrap_or(i64::MAX)
                    .saturating_mul(1_000);
                lateness_ms > grace_ms
            } else {
                false
            }
        }
    }
}

/// Inserts a `'running'` row for an immediate manual `trigger_now` run without mutating
/// the job's regular schedule lease or `next_run_at_ms`.
pub(crate) fn insert_manual_run_start(
    state_db: &FabushiStateDb,
    job_id: &str,
    run_id: &str,
    started_at_ms: i64,
    dry_run: bool,
    trigger_source: &str,
) -> Result<(), SchedulerError> {
    let dry_int: i64 = if dry_run { 1 } else { 0 };
    state_db.with_conn_mut(|conn| {
        conn.execute(
            "INSERT INTO job_runs (run_id, job_id, status, started_at_ms, finished_at_ms, error, output_json, dry_run, trigger_source)
             VALUES (?1, ?2, 'running', ?3, NULL, NULL, NULL, ?4, ?5)",
            params![run_id, job_id, started_at_ms, dry_int, trigger_source],
        )?;
        Ok(())
    })?;
    Ok(())
}

/// Finalizes a manual `trigger_now` run row and returns the persisted [`JobRunRecord`].
pub(crate) fn finalize_manual_run(
    state_db: &FabushiStateDb,
    job_id: &str,
    run_id: &str,
    started_at_ms: i64,
    finished_at_ms: i64,
    dry_run: bool,
    trigger_source: &str,
    outcome: Result<Value, String>,
) -> Result<JobRunRecord, SchedulerError> {
    let (status, error_opt, output_opt) = match outcome {
        Ok(val) => (
            JobRunStatus::Completed,
            None,
            Some(serde_json::to_string(&val)?),
        ),
        Err(err) => (JobRunStatus::Failed, Some(err), None),
    };
    let status_str = status.as_str();
    state_db.with_conn_mut(|conn| {
        conn.execute(
            "UPDATE job_runs
             SET status = ?2, finished_at_ms = ?3, error = ?4, output_json = ?5
             WHERE run_id = ?1",
            params![run_id, status_str, finished_at_ms, error_opt, output_opt],
        )?;
        Ok(())
    })?;
    Ok(JobRunRecord {
        run_id: run_id.to_string(),
        job_id: job_id.to_string(),
        status,
        started_at_ms,
        finished_at_ms: Some(finished_at_ms),
        error: error_opt,
        output_json: output_opt,
        dry_run,
        trigger_source: trigger_source.to_string(),
    })
}

/// Finalizes a job run using strict lease-token fencing so a stale/late worker can NEVER
/// resurrect a cancelled job, overwrite a rescheduled job, or release another worker's active lease.
pub(crate) fn finalize_job_run(
    state_db: &FabushiStateDb,
    job: &ScheduledJob,
    run_id: &str,
    finished_ms: i64,
    outcome: Result<Value, String>,
) -> Result<bool, SchedulerError> {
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

    let fenced_updated = state_db.with_conn_mut(|conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            let mut upd_run = tx.prepare_cached(
                "UPDATE job_runs
                 SET status = ?2, finished_at_ms = ?3, error = ?4, output_json = ?5
                 WHERE run_id = ?1 AND status = 'running'",
            )?;
            upd_run.execute(params![run_id, status_str, finished_ms, error_opt, output_opt])?;
        }
        let rows_affected = match (&job.lease_owner, job.lease_until_ms) {
            (Some(expected_owner), Some(expected_until)) => {
                let mut upd_job = tx.prepare_cached(
                    "UPDATE scheduled_jobs
                     SET enabled = ?2, next_run_at_ms = ?3, lease_owner = NULL, lease_until_ms = NULL, updated_at = ?4
                     WHERE job_id = ?1
                       AND enabled = 1
                       AND lease_owner = ?5
                       AND lease_until_ms = ?6",
                )?;
                upd_job.execute(params![
                    job.job_id,
                    enabled_after,
                    following_run,
                    now_iso,
                    expected_owner,
                    expected_until
                ])?
            }
            _ => 0,
        };
        tx.commit()?;
        Ok(rows_affected > 0)
    })?;

    if !fenced_updated {
        tracing::warn!(
            job_id = %job.job_id,
            run_id = %run_id,
            "skipped updating scheduled_jobs during finalize_job_run because lease was cancelled, rescheduled, or reclaimed"
        );
    }
    Ok(fenced_updated)
}
