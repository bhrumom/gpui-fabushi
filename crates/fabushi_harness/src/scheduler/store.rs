//! Durable SQLite job claiming, poison-pill quarantine, and lease-fenced finalization.

use chrono::Utc;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use uuid::Uuid;

use crate::scheduler::runtime::{
    JobRunStatus, ScheduleSpec, ScheduledJob, SchedulerConfig, SchedulerError,
};
use crate::storage::FabushiStateDb;

pub(crate) fn next_earliest_deadline_ms(
    state_db: &FabushiStateDb,
) -> Result<Option<i64>, SchedulerError> {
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
                "SELECT job_id, name, schedule_json, payload_json, next_run_at_ms, lease_owner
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
                    r.get::<_, Option<i64>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            })?;
            for row in rows {
                raw_due.push(row?);
            }
        }

        let mut claimed = Vec::with_capacity(raw_due.len());
        for (job_id, name, schedule_json, payload_json, next_run_at_ms, prev_lease_owner) in raw_due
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
                            "INSERT INTO job_runs (run_id, job_id, status, started_at_ms, finished_at_ms, error, output_json)
                             VALUES (?1, ?2, 'failed', ?3, ?3, ?4, NULL)",
                        )?;
                        ins.execute(params![quarantine_run_id, job_id, now_ms, err_msg])?;
                    }
                    continue;
                }
            };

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
