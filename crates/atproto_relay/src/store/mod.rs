//! SQLite WAL persistence layer for `atproto_relay` (hosts, repos, sequenced events, Jetstream, domain bans).

mod events;
mod hosts_repos;

pub use events::NewJetstreamEventRow;

use std::path::Path;
use std::sync::Arc;

use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use atproto_core::cid::CidV1;
use atproto_core::lexicon::com_atproto::server::AccountStatus;
use atproto_core::lexicon::com_atproto::sync::{HostInfo, HostStatus, RepoRef};
use atproto_core::syntax::{Datetime, Did, Handle, Tid};

use crate::config::HostRateLimits;
use crate::error::{RelayError, RelayResult};

/// Persisted upstream PDS host metadata and rate limits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostRecord {
    pub hostname: String,
    pub status: HostStatus,
    pub trusted: bool,
    pub last_seq: i64,
    pub per_sec_limit: u64,
    pub per_hour_limit: u64,
    pub per_day_limit: u64,
    pub account_count: u64,
    pub created_at: String,
    pub updated_at: String,
}

impl HostRecord {
    /// Converts this host record into a public XRPC [`HostInfo`].
    pub fn to_host_info(&self) -> HostInfo {
        HostInfo {
            hostname: self.hostname.clone(),
            seq: Some(self.last_seq),
            account_count: Some(self.account_count),
            status: Some(self.status),
        }
    }

    /// Returns the effective sliding-window rate limits configured for this host.
    pub fn rate_limits(&self) -> HostRateLimits {
        HostRateLimits {
            per_sec: self.per_sec_limit,
            per_hour: self.per_hour_limit,
            per_day: self.per_day_limit,
        }
    }
}

/// Persisted AT Protocol repository tracking state in the Relay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoRecord {
    pub did: Did,
    pub host: String,
    pub handle: Option<Handle>,
    pub active: bool,
    pub status: Option<AccountStatus>,
    pub rev: Option<Tid>,
    pub commit_cid: Option<CidV1>,
    pub data_cid: Option<CidV1>,
    pub did_doc_json: Option<String>,
    pub updated_at: String,
}

impl RepoRecord {
    /// Converts into a [`RepoRef`] when the repo has an established commit head and revision.
    pub fn to_repo_ref(&self) -> Option<RepoRef> {
        Some(RepoRef {
            did: self.did.clone(),
            head: self.commit_cid?,
            rev: self.rev.clone()?,
            active: Some(self.active),
            status: self.status,
        })
    }
}

/// Sequenced global firehose event row stored for backfill.
#[derive(Clone, Debug)]
pub struct SequencedEventRow {
    pub seq: i64,
    pub event_type: String,
    pub did: Did,
    pub host: String,
    pub rev: Option<Tid>,
    pub cbor_frame: Vec<u8>,
    pub time_us: i64,
    pub created_at: String,
}

/// Persisted Jetstream JSON event row indexed by microsecond `time_us`.
#[derive(Clone, Debug)]
pub struct JetstreamEventRow {
    pub id: i64,
    pub seq: i64,
    pub time_us: i64,
    pub did: Did,
    pub kind: String,
    pub collection: Option<String>,
    pub payload_json: String,
}

/// Persisted banned domain entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DomainBanRecord {
    pub domain: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub created_at: String,
}

/// Thread-safe SQLite WAL storage engine for `atproto_relay`.
#[derive(Clone)]
pub struct RelayStore {
    conn: Arc<Mutex<Connection>>,
}

impl RelayStore {
    /// Opens (or initializes) the Relay SQLite WAL database at `db_path`.
    pub fn open(db_path: &Path) -> RelayResult<Self> {
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| {
                RelayError::Internal(format!(
                    "failed to create relay DB directory '{}': {e}",
                    parent.display()
                ))
            })?;
        }
        let conn = Connection::open(db_path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;
        conn.execute_batch(SCHEMA_SQL)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Executes `SELECT 1` to verify database liveness for `/xrpc/_health` and `/_health`.
    pub fn health_check(&self) -> RelayResult<()> {
        let conn = self.conn.lock();
        let val: i64 = conn
            .query_row("SELECT 1", [], |row| row.get(0))
            .map_err(|e| RelayError::ServiceUnavailable(format!("database check failed: {e}")))?;
        if val == 1 {
            Ok(())
        } else {
            Err(RelayError::ServiceUnavailable(
                "unexpected health check result".to_owned(),
            ))
        }
    }

    /// Inserts or updates a domain ban rule.
    pub fn add_domain_ban(&self, domain: &str, reason: Option<&str>) -> RelayResult<DomainBanRecord> {
        let clean = crate::security::strip_port_lowercase(domain);
        if clean.is_empty() {
            return Err(RelayError::InvalidRequest("domain must not be empty".to_owned()));
        }
        let now = Datetime::now().as_str().to_owned();
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO domain_bans (domain, reason, created_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(domain) DO UPDATE SET reason = excluded.reason",
            params![clean, reason, now],
        )?;
        Ok(DomainBanRecord {
            domain: clean,
            reason: reason.map(ToOwned::to_owned),
            created_at: now,
        })
    }

    /// Removes a domain ban rule; returns `true` if a row was deleted.
    pub fn remove_domain_ban(&self, domain: &str) -> RelayResult<bool> {
        let clean = crate::security::strip_port_lowercase(domain);
        let conn = self.conn.lock();
        let changed = conn.execute("DELETE FROM domain_bans WHERE domain = ?1", params![clean])?;
        Ok(changed > 0)
    }

    /// Lists all banned domains sorted alphabetically.
    pub fn list_domain_bans(&self) -> RelayResult<Vec<DomainBanRecord>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT domain, reason, created_at FROM domain_bans ORDER BY domain ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(DomainBanRecord {
                domain: row.get(0)?,
                reason: row.get(1)?,
                created_at: row.get(2)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Returns all banned domain strings for fast ban checks.
    pub fn banned_domain_names(&self) -> RelayResult<Vec<String>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT domain FROM domain_bans")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Looks up a single cached DID document JSON string from the `repos` table.
    pub fn get_cached_did_doc(&self, did: &Did) -> RelayResult<Option<String>> {
        let conn = self.conn.lock();
        let raw: Option<Option<String>> = conn
            .query_row(
                "SELECT did_doc_json FROM repos WHERE did = ?1",
                params![did.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(raw.flatten())
    }
}

pub(super) fn host_status_to_str(status: HostStatus) -> &'static str {
    match status {
        HostStatus::Active => "active",
        HostStatus::Idle => "idle",
        HostStatus::Offline => "offline",
        HostStatus::Throttled => "throttled",
        HostStatus::Banned => "banned",
    }
}

pub(super) fn parse_host_status(raw: &str) -> HostStatus {
    match raw {
        "active" => HostStatus::Active,
        "idle" => HostStatus::Idle,
        "offline" => HostStatus::Offline,
        "throttled" => HostStatus::Throttled,
        "banned" => HostStatus::Banned,
        _ => HostStatus::Offline,
    }
}

pub(super) fn account_status_to_str(status: AccountStatus) -> &'static str {
    match status {
        AccountStatus::Takendown => "takendown",
        AccountStatus::Suspended => "suspended",
        AccountStatus::Deactivated => "deactivated",
        AccountStatus::Throttled => "throttled",
        AccountStatus::Deleted => "deleted",
    }
}

pub(super) fn parse_account_status(raw: &str) -> Option<AccountStatus> {
    match raw {
        "takendown" => Some(AccountStatus::Takendown),
        "suspended" => Some(AccountStatus::Suspended),
        "deactivated" => Some(AccountStatus::Deactivated),
        "throttled" => Some(AccountStatus::Throttled),
        "deleted" => Some(AccountStatus::Deleted),
        _ => None,
    }
}

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS hosts (
    hostname TEXT PRIMARY KEY,
    status TEXT NOT NULL,
    trusted INTEGER NOT NULL DEFAULT 0,
    last_seq INTEGER NOT NULL DEFAULT 0,
    per_sec_limit INTEGER NOT NULL,
    per_hour_limit INTEGER NOT NULL,
    per_day_limit INTEGER NOT NULL,
    account_count INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS repos (
    did TEXT PRIMARY KEY,
    host TEXT NOT NULL,
    handle TEXT,
    active INTEGER NOT NULL DEFAULT 1,
    status TEXT,
    rev TEXT,
    commit_cid TEXT,
    data_cid TEXT,
    did_doc_json TEXT,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_repos_host ON repos(host);

CREATE TABLE IF NOT EXISTS sequenced_events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    event_type TEXT NOT NULL,
    did TEXT NOT NULL,
    host TEXT NOT NULL,
    rev TEXT,
    cbor_frame BLOB NOT NULL,
    time_us INTEGER NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS jetstream_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    seq INTEGER NOT NULL,
    time_us INTEGER NOT NULL,
    did TEXT NOT NULL,
    kind TEXT NOT NULL,
    collection TEXT,
    payload_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_jetstream_events_time_us ON jetstream_events(time_us, id);

CREATE TABLE IF NOT EXISTS domain_bans (
    domain TEXT PRIMARY KEY,
    reason TEXT,
    created_at TEXT NOT NULL
);
"#;
