//! Host and repository SQLite queries for [`RelayStore`].

use std::str::FromStr;

use rusqlite::{OptionalExtension, Row, params};

use atproto_core::cid::CidV1;
use atproto_core::lexicon::com_atproto::server::AccountStatus;
use atproto_core::lexicon::com_atproto::sync::HostStatus;
use atproto_core::syntax::{Datetime, Did, Handle, Tid};

use crate::config::HostRateLimits;
use crate::error::RelayResult;

use super::{
    HostRecord, RelayStore, RepoRecord, account_status_to_str, host_status_to_str,
    parse_account_status, parse_host_status,
};

impl RelayStore {
    /// Registers or refreshes an upstream PDS host without clobbering `banned` status or `last_seq`.
    pub fn upsert_host(
        &self,
        hostname: &str,
        status: HostStatus,
        trusted: bool,
        limits: HostRateLimits,
    ) -> RelayResult<HostRecord> {
        let now = Datetime::now().as_str().to_owned();
        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO hosts (
                hostname, status, trusted, last_seq, per_sec_limit, per_hour_limit, per_day_limit,
                account_count, created_at, updated_at
             ) VALUES (?1, ?2, ?3, 0, ?4, ?5, ?6, 0, ?7, ?7)
             ON CONFLICT(hostname) DO UPDATE SET
                status = CASE WHEN hosts.status = 'banned' THEN 'banned' ELSE excluded.status END,
                updated_at = excluded.updated_at",
            params![
                hostname,
                host_status_to_str(status),
                i64::from(trusted),
                limits.per_sec as i64,
                limits.per_hour as i64,
                limits.per_day as i64,
                now
            ],
        )?;
        let record = conn.query_row(
            "SELECT hostname, status, trusted, last_seq, per_sec_limit, per_hour_limit, per_day_limit,
                    account_count, created_at, updated_at
             FROM hosts WHERE hostname = ?1",
            params![hostname],
            row_to_host,
        )?;
        Ok(record)
    }

    /// Fetches a single upstream PDS host record by normalized hostname.
    pub fn get_host(&self, hostname: &str) -> RelayResult<Option<HostRecord>> {
        self.with_reader(|conn| {
            let row = conn
                .query_row(
                    "SELECT hostname, status, trusted, last_seq, per_sec_limit, per_hour_limit, per_day_limit,
                            account_count, created_at, updated_at
                     FROM hosts WHERE hostname = ?1",
                    params![hostname],
                    row_to_host,
                )
                .optional()?;
            Ok(row)
        })
    }

    /// Lists hosts with optional cursor pagination (`hostname > cursor`).
    pub fn list_hosts(
        &self,
        limit: usize,
        cursor: Option<&str>,
    ) -> RelayResult<(Vec<HostRecord>, Option<String>)> {
        let page_limit = limit.clamp(1, 1000);
        let fetch = (page_limit + 1) as i64;
        self.with_reader(|conn| {
            let mut out = Vec::new();
            if let Some(cur) = cursor {
                let mut stmt = conn.prepare_cached(
                    "SELECT hostname, status, trusted, last_seq, per_sec_limit, per_hour_limit, per_day_limit,
                            account_count, created_at, updated_at
                     FROM hosts WHERE hostname > ?1 ORDER BY hostname ASC LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![cur, fetch], row_to_host)?;
                for r in rows {
                    out.push(r?);
                }
            } else {
                let mut stmt = conn.prepare_cached(
                    "SELECT hostname, status, trusted, last_seq, per_sec_limit, per_hour_limit, per_day_limit,
                            account_count, created_at, updated_at
                     FROM hosts ORDER BY hostname ASC LIMIT ?1",
                )?;
                let rows = stmt.query_map(params![fetch], row_to_host)?;
                for r in rows {
                    out.push(r?);
                }
            }
            let next_cursor = if out.len() > page_limit {
                out.truncate(page_limit);
                out.last().map(|h| h.hostname.clone())
            } else {
                None
            };
            Ok((out, next_cursor))
        })
    }

    /// Updates host status (`active`, `idle`, `offline`, `throttled`, `banned`).
    pub fn update_host_status(&self, hostname: &str, status: HostStatus) -> RelayResult<bool> {
        let now = Datetime::now().as_str().to_owned();
        let conn = self.lock_conn();
        let changed = conn.execute(
            "UPDATE hosts SET status = ?1, updated_at = ?2 WHERE hostname = ?3",
            params![host_status_to_str(status), now, hostname],
        )?;
        Ok(changed > 0)
    }

    /// Updates a host's trusted flag and sliding-window rate limits.
    pub fn update_host_limits(
        &self,
        hostname: &str,
        trusted: bool,
        limits: HostRateLimits,
    ) -> RelayResult<bool> {
        let now = Datetime::now().as_str().to_owned();
        let conn = self.lock_conn();
        let changed = conn.execute(
            "UPDATE hosts
             SET trusted = ?1, per_sec_limit = ?2, per_hour_limit = ?3, per_day_limit = ?4, updated_at = ?5
             WHERE hostname = ?6",
            params![
                i64::from(trusted),
                limits.per_sec as i64,
                limits.per_hour as i64,
                limits.per_day as i64,
                now,
                hostname
            ],
        )?;
        Ok(changed > 0)
    }

    /// Persists the latest upstream firehose sequence cursor processed for `hostname`.
    pub fn update_host_last_seq(&self, hostname: &str, last_seq: i64) -> RelayResult<()> {
        let now = Datetime::now().as_str().to_owned();
        let conn = self.lock_conn();
        conn.execute(
            "UPDATE hosts SET last_seq = ?1, updated_at = ?2 WHERE hostname = ?3",
            params![last_seq, now, hostname],
        )?;
        Ok(())
    }

    /// Counts all registered hosts for Prometheus metrics.
    pub fn count_hosts(&self) -> RelayResult<u64> {
        self.with_reader(|conn| {
            let count: i64 = conn.query_row("SELECT COUNT(*) FROM hosts", [], |r| r.get(0))?;
            Ok(count.max(0) as u64)
        })
    }

    /// Fetches a tracked repository record by DID.
    pub fn get_repo(&self, did: &Did) -> RelayResult<Option<RepoRecord>> {
        self.with_reader(|conn| {
            let row = conn
                .query_row(
                    "SELECT did, host, handle, active, status, rev, commit_cid, data_cid, did_doc_json, updated_at
                     FROM repos WHERE did = ?1",
                    params![did.as_str()],
                    row_to_repo,
                )
                .optional()?;
            Ok(row)
        })
    }

    /// Upserts repo commit head (`rev`, `commit_cid`, `data_cid`, `did_doc_json`) and updates host `account_count`.
    pub fn upsert_repo_commit(
        &self,
        did: &Did,
        host: &str,
        handle: Option<&Handle>,
        rev: &Tid,
        commit_cid: CidV1,
        data_cid: CidV1,
        did_doc_json: Option<&str>,
    ) -> RelayResult<()> {
        let now = Datetime::now().as_str().to_owned();
        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO repos (did, host, handle, active, status, rev, commit_cid, data_cid, did_doc_json, updated_at)
             VALUES (?1, ?2, ?3, 1, NULL, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(did) DO UPDATE SET
                host = excluded.host,
                handle = COALESCE(excluded.handle, repos.handle),
                rev = excluded.rev,
                commit_cid = excluded.commit_cid,
                data_cid = excluded.data_cid,
                did_doc_json = COALESCE(excluded.did_doc_json, repos.did_doc_json),
                updated_at = excluded.updated_at",
            params![
                did.as_str(),
                host,
                handle.map(Handle::as_str),
                rev.as_str(),
                commit_cid.to_string(),
                data_cid.to_string(),
                did_doc_json,
                now
            ],
        )?;
        recompute_host_account_count(&conn, host)?;
        Ok(())
    }

    /// Upserts repo identity metadata (`handle`, `did_doc_json`).
    pub fn upsert_repo_identity(
        &self,
        did: &Did,
        host: &str,
        handle: Option<&Handle>,
        did_doc_json: Option<&str>,
    ) -> RelayResult<()> {
        let now = Datetime::now().as_str().to_owned();
        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO repos (did, host, handle, active, status, updated_at, did_doc_json)
             VALUES (?1, ?2, ?3, 1, NULL, ?4, ?5)
             ON CONFLICT(did) DO UPDATE SET
                host = excluded.host,
                handle = COALESCE(excluded.handle, repos.handle),
                did_doc_json = COALESCE(excluded.did_doc_json, repos.did_doc_json),
                updated_at = excluded.updated_at",
            params![
                did.as_str(),
                host,
                handle.map(Handle::as_str),
                now,
                did_doc_json
            ],
        )?;
        recompute_host_account_count(&conn, host)?;
        Ok(())
    }

    /// Upserts repo account activation/status state (`#account` event or admin takedown).
    pub fn upsert_repo_account(
        &self,
        did: &Did,
        host: &str,
        active: bool,
        status: Option<AccountStatus>,
    ) -> RelayResult<()> {
        let now = Datetime::now().as_str().to_owned();
        let status_str = status.map(account_status_to_str);
        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO repos (did, host, active, status, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(did) DO UPDATE SET
                host = CASE WHEN excluded.host != '' THEN excluded.host ELSE repos.host END,
                active = excluded.active,
                status = excluded.status,
                updated_at = excluded.updated_at",
            params![did.as_str(), host, i64::from(active), status_str, now],
        )?;
        if !host.is_empty() {
            recompute_host_account_count(&conn, host)?;
        }
        Ok(())
    }

    /// Lists tracked repositories with a committed head (`did > cursor`).
    pub fn list_repos(
        &self,
        limit: usize,
        cursor: Option<&str>,
    ) -> RelayResult<(Vec<RepoRecord>, Option<String>)> {
        let page_limit = limit.clamp(1, 1000);
        let fetch = (page_limit + 1) as i64;
        self.with_reader(|conn| {
            let mut out = Vec::new();
            if let Some(cur) = cursor {
                let mut stmt = conn.prepare_cached(
                    "SELECT did, host, handle, active, status, rev, commit_cid, data_cid, did_doc_json, updated_at
                     FROM repos WHERE rev IS NOT NULL AND commit_cid IS NOT NULL AND did > ?1
                     ORDER BY did ASC LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![cur, fetch], row_to_repo)?;
                for r in rows {
                    out.push(r?);
                }
            } else {
                let mut stmt = conn.prepare_cached(
                    "SELECT did, host, handle, active, status, rev, commit_cid, data_cid, did_doc_json, updated_at
                     FROM repos WHERE rev IS NOT NULL AND commit_cid IS NOT NULL
                     ORDER BY did ASC LIMIT ?1",
                )?;
                let rows = stmt.query_map(params![fetch], row_to_repo)?;
                for r in rows {
                    out.push(r?);
                }
            }
            let next_cursor = if out.len() > page_limit {
                out.truncate(page_limit);
                out.last().map(|r| r.did.as_str().to_owned())
            } else {
                None
            };
            Ok((out, next_cursor))
        })
    }

    /// Persists a cached DID document JSON string on an existing repo row if present.
    pub fn save_cached_did_doc(&self, did: &Did, did_doc_json: &str) -> RelayResult<()> {
        let now = Datetime::now().as_str().to_owned();
        let conn = self.lock_conn();
        conn.execute(
            "UPDATE repos SET did_doc_json = ?1, updated_at = ?2 WHERE did = ?3",
            params![did_doc_json, now, did.as_str()],
        )?;
        Ok(())
    }

    /// Counts all tracked repositories for Prometheus metrics.
    pub fn count_repos(&self) -> RelayResult<u64> {
        self.with_reader(|conn| {
            let count: i64 = conn.query_row("SELECT COUNT(*) FROM repos", [], |r| r.get(0))?;
            Ok(count.max(0) as u64)
        })
    }
}

fn recompute_host_account_count(conn: &rusqlite::Connection, host: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE hosts SET account_count = (SELECT COUNT(*) FROM repos WHERE host = ?1) WHERE hostname = ?1",
        params![host],
    )?;
    Ok(())
}

fn row_to_host(row: &Row<'_>) -> rusqlite::Result<HostRecord> {
    let status_raw: String = row.get(1)?;
    let trusted_raw: i64 = row.get(2)?;
    Ok(HostRecord {
        hostname: row.get(0)?,
        status: parse_host_status(&status_raw),
        trusted: trusted_raw != 0,
        last_seq: row.get(3)?,
        per_sec_limit: row.get::<_, i64>(4)?.max(0) as u64,
        per_hour_limit: row.get::<_, i64>(5)?.max(0) as u64,
        per_day_limit: row.get::<_, i64>(6)?.max(0) as u64,
        account_count: row.get::<_, i64>(7)?.max(0) as u64,
        created_at: row.get(8)?,
        updated_at: row.get(9)?,
    })
}

fn row_to_repo(row: &Row<'_>) -> rusqlite::Result<RepoRecord> {
    let did_raw: String = row.get(0)?;
    let did = Did::parse(&did_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let handle_raw: Option<String> = row.get(2)?;
    let handle = handle_raw.and_then(|h| Handle::parse(&h).ok());
    let active_raw: i64 = row.get(3)?;
    let status_raw: Option<String> = row.get(4)?;
    let rev_raw: Option<String> = row.get(5)?;
    let rev = rev_raw.and_then(|r| Tid::parse(&r).ok());
    let commit_raw: Option<String> = row.get(6)?;
    let commit_cid = commit_raw.and_then(|c| CidV1::from_str(&c).ok());
    let data_raw: Option<String> = row.get(7)?;
    let data_cid = data_raw.and_then(|c| CidV1::from_str(&c).ok());
    Ok(RepoRecord {
        did,
        host: row.get(1)?,
        handle,
        active: active_raw != 0,
        status: status_raw.as_deref().and_then(parse_account_status),
        rev,
        commit_cid,
        data_cid,
        did_doc_json: row.get(8)?,
        updated_at: row.get(9)?,
    })
}
