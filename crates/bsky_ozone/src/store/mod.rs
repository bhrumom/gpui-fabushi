//! SQLite WAL persistence layer for `bsky_ozone` (labels, moderation ledger, statuses, team, snapshots).

mod moderation;

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};

use atproto_core::cbor::AtBytes;
use atproto_core::cid::CidV1;
use atproto_core::label::SignedLabel;
use atproto_core::lexicon::com_atproto::label::Label;
use atproto_core::lexicon::tools_ozone::team::{TeamMember, TeamRole};
use atproto_core::syntax::{AtUri, Datetime, Did, Handle};

use crate::error::{OzoneError, OzoneResult};
use crate::labels::uri_matches_pattern;
use crate::types::{RecordSnapshot, RepoSnapshot};

const MAX_WAL_READERS: usize = 4;

fn open_readonly_wal_connection(db_path: &Path) -> OzoneResult<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db_path, flags)?;
    conn.execute_batch(
        "PRAGMA query_only = ON;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;
         PRAGMA cache_size = -8000;
         PRAGMA temp_store = MEMORY;",
    )?;
    Ok(conn)
}

/// Thread-safe SQLite WAL store backing [`crate::OzoneService`] with exclusive writer and lazy WAL readers.
#[derive(Clone)]
pub struct OzoneStore {
    conn: Arc<Mutex<Connection>>,
    readers: Option<Arc<Mutex<Vec<Connection>>>>,
    db_path: Option<Arc<PathBuf>>,
}

impl OzoneStore {
    /// Opens (or creates) a WAL-enabled SQLite database at `path` and initializes all tables.
    pub fn open(path: &Path) -> OzoneResult<Self> {
        let is_memory = path.as_os_str() == ":memory:"
            || path.to_string_lossy().starts_with("file::memory:");
        if !is_memory
            && let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| OzoneError::Internal(format!("create db dir failed: {e}")))?;
        }
        let conn = if is_memory {
            Connection::open_in_memory()?
        } else {
            Connection::open(path)?
        };
        Self::from_connection(conn, (!is_memory).then(|| path.to_path_buf()))
    }

    /// Opens an ephemeral in-memory SQLite database initialized with all Ozone tables.
    pub fn open_in_memory() -> OzoneResult<Self> {
        let conn = Connection::open_in_memory()?;
        Self::from_connection(conn, None)
    }

    fn from_connection(conn: Connection, db_path: Option<PathBuf>) -> OzoneResult<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;
             PRAGMA cache_size = -8000;
             PRAGMA temp_store = MEMORY;

             CREATE TABLE IF NOT EXISTS labels (
                 seq INTEGER PRIMARY KEY AUTOINCREMENT,
                 src TEXT NOT NULL,
                 uri TEXT NOT NULL,
                 cid TEXT,
                 val TEXT NOT NULL,
                 neg INTEGER NOT NULL DEFAULT 0,
                 cts TEXT NOT NULL,
                 exp TEXT,
                 sig BLOB NOT NULL,
                 ver INTEGER NOT NULL DEFAULT 1
             );
             CREATE INDEX IF NOT EXISTS idx_labels_uri_seq ON labels(uri, seq);
             CREATE INDEX IF NOT EXISTS idx_labels_src_seq ON labels(src, seq);
             CREATE INDEX IF NOT EXISTS idx_labels_val_seq ON labels(val, seq);

             CREATE TABLE IF NOT EXISTS mod_events (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 event_type TEXT NOT NULL,
                 event_json TEXT NOT NULL,
                 subject_key TEXT NOT NULL,
                 subject_json TEXT NOT NULL,
                 subject_blob_cids_json TEXT NOT NULL,
                 created_by TEXT NOT NULL,
                 created_at TEXT NOT NULL,
                 creator_handle TEXT,
                 subject_handle TEXT,
                 mod_tool_json TEXT,
                 external_id TEXT UNIQUE
             );
             CREATE INDEX IF NOT EXISTS idx_mod_events_subject_id ON mod_events(subject_key, id);
             CREATE INDEX IF NOT EXISTS idx_mod_events_type_id ON mod_events(event_type, id);
             CREATE INDEX IF NOT EXISTS idx_mod_events_creator_id ON mod_events(created_by, id);

             CREATE TABLE IF NOT EXISTS subject_statuses (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 subject_key TEXT NOT NULL UNIQUE,
                 subject_json TEXT NOT NULL,
                 subject_repo_handle TEXT,
                 review_state TEXT NOT NULL,
                 comment TEXT,
                 priority_score INTEGER,
                 mute_until TEXT,
                 mute_reporting_until TEXT,
                 last_reviewed_by TEXT,
                 last_reviewed_at TEXT,
                 last_reported_at TEXT,
                 last_appealed_at TEXT,
                 takendown INTEGER NOT NULL DEFAULT 0,
                 appealed INTEGER NOT NULL DEFAULT 0,
                 suspend_until TEXT,
                 tags_json TEXT NOT NULL DEFAULT '[]',
                 created_at TEXT NOT NULL,
                 updated_at TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_subject_statuses_state ON subject_statuses(review_state, updated_at);
             CREATE INDEX IF NOT EXISTS idx_subject_statuses_takendown ON subject_statuses(takendown, updated_at);
             CREATE INDEX IF NOT EXISTS idx_subject_statuses_handle ON subject_statuses(subject_repo_handle);

             CREATE TABLE IF NOT EXISTS team_members (
                 did TEXT PRIMARY KEY,
                 role TEXT NOT NULL,
                 disabled INTEGER NOT NULL DEFAULT 0,
                 created_at TEXT NOT NULL,
                 updated_at TEXT NOT NULL,
                 last_updated_by TEXT
             );

             CREATE TABLE IF NOT EXISTS reports (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 reason_type TEXT NOT NULL,
                 reason TEXT,
                 subject_json TEXT NOT NULL,
                 reported_by TEXT NOT NULL,
                 created_at TEXT NOT NULL,
                 mod_event_id INTEGER
             );
             CREATE INDEX IF NOT EXISTS idx_reports_reporter ON reports(reported_by, id);
             CREATE INDEX IF NOT EXISTS idx_reports_mod_event ON reports(mod_event_id);

             CREATE TABLE IF NOT EXISTS repo_snapshots (
                 did TEXT PRIMARY KEY,
                 handle TEXT NOT NULL,
                 email TEXT,
                 indexed_at TEXT NOT NULL,
                 repo_json TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_repo_snapshots_handle ON repo_snapshots(handle COLLATE NOCASE);

             CREATE TABLE IF NOT EXISTS record_snapshots (
                 uri TEXT PRIMARY KEY,
                 cid TEXT NOT NULL,
                 did TEXT NOT NULL,
                 collection TEXT NOT NULL,
                 rkey TEXT NOT NULL,
                 record_json TEXT NOT NULL,
                 indexed_at TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_record_snapshots_did ON record_snapshots(did);
             CREATE INDEX IF NOT EXISTS idx_record_snapshots_did_col_rkey ON record_snapshots(did, collection, rkey);",
        )?;
        let (readers, stored_path) = match db_path {
            Some(path) => (
                Some(Arc::new(Mutex::new(Vec::with_capacity(MAX_WAL_READERS)))),
                Some(Arc::new(path)),
            ),
            None => (None, None),
        };
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            readers,
            db_path: stored_path,
        })
    }

    pub(crate) fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn with_reader<T>(
        &self,
        f: impl FnOnce(&Connection) -> OzoneResult<T>,
    ) -> OzoneResult<T> {
        let (Some(pool), Some(db_path)) = (&self.readers, &self.db_path) else {
            let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            return f(&conn);
        };
        let reader = pool.lock().unwrap_or_else(|e| e.into_inner()).pop();
        let conn = match reader {
            Some(c) => c,
            None => open_readonly_wal_connection(db_path)?,
        };
        let res = f(&conn);
        {
            let mut guard = pool.lock().unwrap_or_else(|e| e.into_inner());
            if guard.len() < MAX_WAL_READERS {
                guard.push(conn);
            }
        }
        res
    }

    /// Seeds the bootstrap admin DID with `#roleAdmin` if not already present.
    pub fn ensure_admin_member(&self, admin_did: &Did) -> OzoneResult<()> {
        let now = Datetime::now();
        let conn = self.conn();
        conn.execute(
            "INSERT OR IGNORE INTO team_members (did, role, disabled, created_at, updated_at, last_updated_by)
             VALUES (?1, ?2, 0, ?3, ?3, ?1)",
            params![admin_did.as_str(), TeamRole::RoleAdmin.as_str(), now.as_str()],
        )?;
        Ok(())
    }

    /// Atomically persists a batch of signed labels and returns their assigned `(seq, Label)` pairs.
    pub fn insert_signed_labels(&self, labels: &[SignedLabel]) -> OzoneResult<Vec<(i64, Label)>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut out = Vec::with_capacity(labels.len());
        for signed in labels {
            let cid_str = signed.label.cid.map(|c| c.to_string());
            let exp_str = signed.label.exp.as_ref().map(|e| e.as_str().to_owned());
            tx.execute(
                "INSERT INTO labels (src, uri, cid, val, neg, cts, exp, sig, ver)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    signed.label.src.as_str(),
                    signed.label.uri,
                    cid_str,
                    signed.label.val,
                    i64::from(signed.label.neg),
                    signed.label.cts.as_str(),
                    exp_str,
                    signed.sig.as_slice(),
                    signed.label.ver as i64,
                ],
            )?;
            let seq = tx.last_insert_rowid();
            out.push((seq, Label::from(signed)));
        }
        tx.commit()?;
        Ok(out)
    }

    /// Returns `(min_seq, max_seq)` currently persisted in the `labels` table.
    pub fn label_seq_bounds(&self) -> OzoneResult<(Option<i64>, Option<i64>)> {
        self.with_reader(|conn| {
            let row = conn.query_row("SELECT MIN(seq), MAX(seq) FROM labels", [], |r| {
                Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<i64>>(1)?))
            })?;
            Ok(row)
        })
    }

    /// Loads up to `limit` labels strictly after `after_seq` in ascending `seq` order.
    pub fn load_labels_after_seq(
        &self,
        after_seq: i64,
        limit: usize,
    ) -> OzoneResult<Vec<(i64, Label)>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT seq, src, uri, cid, val, neg, cts, exp, sig, ver
                 FROM labels WHERE seq > ?1 ORDER BY seq ASC LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![after_seq, limit as i64], decode_label_row)?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item??);
            }
            Ok(out)
        })
    }

    /// Queries labels matching `uri_patterns` and optional `sources` with ascending `seq` cursor pagination.
    pub fn query_labels(
        &self,
        uri_patterns: &[String],
        sources: &[Did],
        limit: usize,
        cursor: Option<i64>,
    ) -> OzoneResult<(Vec<Label>, Option<String>)> {
        self.with_reader(|conn| {
            let start_seq = cursor.unwrap_or(0);
            let mut stmt = conn.prepare_cached(
                "SELECT seq, src, uri, cid, val, neg, cts, exp, sig, ver
                 FROM labels WHERE seq > ?1 ORDER BY seq ASC",
            )?;
            let rows = stmt.query_map(params![start_seq], decode_label_row)?;

            let mut matched = Vec::new();
            let mut last_seq: Option<i64> = None;
            let mut has_more = false;
            for row in rows {
                let (seq, label) = row??;
                if !sources.is_empty() && !sources.iter().any(|s| s == &label.src) {
                    continue;
                }
                if !uri_patterns
                    .iter()
                    .any(|pat| uri_matches_pattern(&label.uri, pat))
                {
                    continue;
                }
                if matched.len() == limit {
                    has_more = true;
                    break;
                }
                last_seq = Some(seq);
                matched.push(label);
            }

            let next_cursor = if has_more {
                last_seq.map(|s| s.to_string())
            } else {
                None
            };
            Ok((matched, next_cursor))
        })
    }

    /// Loads all historical labels (ordered by `seq ASC`) for an exact set of subject URIs
    /// using indexed `WHERE uri IN (...)` lookups instead of scanning the full `labels` table.
    pub fn load_labels_for_uris(&self, uris: &[String], sources: &[Did]) -> OzoneResult<Vec<Label>> {
        if uris.is_empty() {
            return Ok(Vec::new());
        }
        self.with_reader(|conn| {
            let mut collected: Vec<(i64, Label)> = Vec::new();
            for chunk in uris.chunks(500) {
                let placeholders = (1..=chunk.len())
                    .map(|i| format!("?{i}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let sql = format!(
                    "SELECT seq, src, uri, cid, val, neg, cts, exp, sig, ver
                     FROM labels WHERE uri IN ({placeholders}) ORDER BY seq ASC"
                );
                let mut stmt = conn.prepare_cached(&sql)?;
                let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), decode_label_row)?;
                for row in rows {
                    let (seq, label) = row??;
                    if !sources.is_empty() && !sources.iter().any(|s| s == &label.src) {
                        continue;
                    }
                    collected.push((seq, label));
                }
            }
            if uris.len() > 500 {
                collected.sort_by_key(|(seq, _)| *seq);
                collected.dedup_by_key(|(seq, _)| *seq);
            }
            Ok(collected.into_iter().map(|(_, label)| label).collect())
        })
    }

    /// Inserts a new team member. Rejects duplicates with [`OzoneError::MemberAlreadyExists`].
    pub fn add_member(
        &self,
        did: &Did,
        role: TeamRole,
        updated_by: &Did,
    ) -> OzoneResult<TeamMember> {
        let now = Datetime::now();
        let conn = self.conn();
        let existing: Option<String> = conn
            .query_row(
                "SELECT did FROM team_members WHERE did = ?1",
                params![did.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        if existing.is_some() {
            return Err(OzoneError::MemberAlreadyExists(format!(
                "member '{}' already exists",
                did
            )));
        }
        conn.execute(
            "INSERT INTO team_members (did, role, disabled, created_at, updated_at, last_updated_by)
             VALUES (?1, ?2, 0, ?3, ?3, ?4)",
            params![did.as_str(), role.as_str(), now.as_str(), updated_by.as_str()],
        )?;
        Ok(TeamMember {
            did: did.clone(),
            disabled: Some(false),
            profile: None,
            created_at: Some(now.clone()),
            updated_at: Some(now),
            last_updated_by: Some(updated_by.clone()),
            role,
        })
    }

    /// Updates role and/or disabled status for an existing team member.
    pub fn update_member(
        &self,
        did: &Did,
        role: Option<TeamRole>,
        disabled: Option<bool>,
        updated_by: &Did,
    ) -> OzoneResult<TeamMember> {
        let mut existing = self
            .get_member(did)?
            .ok_or_else(|| OzoneError::MemberNotFound(format!("member '{did}' not found")))?;
        let new_role = role.unwrap_or(existing.role);
        let new_disabled = disabled.unwrap_or(existing.disabled.unwrap_or(false));
        let now = Datetime::now();
        let conn = self.conn();
        conn.execute(
            "UPDATE team_members SET role = ?2, disabled = ?3, updated_at = ?4, last_updated_by = ?5
             WHERE did = ?1",
            params![
                did.as_str(),
                new_role.as_str(),
                i64::from(new_disabled),
                now.as_str(),
                updated_by.as_str()
            ],
        )?;
        existing.role = new_role;
        existing.disabled = Some(new_disabled);
        existing.updated_at = Some(now);
        existing.last_updated_by = Some(updated_by.clone());
        Ok(existing)
    }

    /// Deletes a team member by DID. Returns `true` if a row was removed.
    pub fn delete_member(&self, did: &Did) -> OzoneResult<bool> {
        let conn = self.conn();
        let changed = conn.execute("DELETE FROM team_members WHERE did = ?1", params![did.as_str()])?;
        Ok(changed > 0)
    }

    /// Looks up a single team member by DID.
    pub fn get_member(&self, did: &Did) -> OzoneResult<Option<TeamMember>> {
        self.with_reader(|conn| {
            let row = conn
                .query_row(
                    "SELECT did, role, disabled, created_at, updated_at, last_updated_by
                     FROM team_members WHERE did = ?1",
                    params![did.as_str()],
                    decode_member_row,
                )
                .optional()?;
            match row {
                Some(parsed) => Ok(Some(parsed?)),
                None => Ok(None),
            }
        })
    }

    /// Lists team members ordered deterministically by `did ASC` with cursor pagination.
    pub fn list_members(
        &self,
        limit: usize,
        cursor: Option<&str>,
    ) -> OzoneResult<(Vec<TeamMember>, Option<String>)> {
        self.with_reader(|conn| {
            let fetch = (limit + 1) as i64;
            let mut members = Vec::new();
            if let Some(after_did) = cursor {
                let mut stmt = conn.prepare_cached(
                    "SELECT did, role, disabled, created_at, updated_at, last_updated_by
                     FROM team_members WHERE did > ?1 ORDER BY did ASC LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![after_did, fetch], decode_member_row)?;
                for item in rows {
                    members.push(item??);
                }
            } else {
                let mut stmt = conn.prepare_cached(
                    "SELECT did, role, disabled, created_at, updated_at, last_updated_by
                     FROM team_members ORDER BY did ASC LIMIT ?1",
                )?;
                let rows = stmt.query_map(params![fetch], decode_member_row)?;
                for item in rows {
                    members.push(item??);
                }
            }
            let next_cursor = if members.len() > limit {
                members.truncate(limit);
                members.last().map(|m| m.did.as_str().to_owned())
            } else {
                None
            };
            Ok((members, next_cursor))
        })
    }

    /// Inserts or updates a repository snapshot for `getRepo` / `searchRepos`.
    pub fn upsert_repo_snapshot(&self, snapshot: &RepoSnapshot) -> OzoneResult<()> {
        let json = serde_json::to_string(snapshot)?;
        let conn = self.conn();
        conn.execute(
            "INSERT INTO repo_snapshots (did, handle, email, indexed_at, repo_json)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(did) DO UPDATE SET
               handle = excluded.handle,
               email = COALESCE(excluded.email, repo_snapshots.email),
               indexed_at = excluded.indexed_at,
               repo_json = excluded.repo_json",
            params![
                snapshot.did.as_str(),
                snapshot.handle.as_str(),
                snapshot.email.as_deref(),
                snapshot.indexed_at.as_str(),
                json,
            ],
        )?;
        Ok(())
    }

    /// Retrieves a repository snapshot by DID.
    pub fn get_repo_snapshot(&self, did: &Did) -> OzoneResult<Option<RepoSnapshot>> {
        self.with_reader(|conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT repo_json FROM repo_snapshots WHERE did = ?1",
                    params![did.as_str()],
                    |r| r.get(0),
                )
                .optional()?;
            match raw {
                Some(s) => Ok(Some(serde_json::from_str(&s)?)),
                None => Ok(None),
            }
        })
    }

    /// Searches repository snapshots by DID or handle substring (case-insensitive).
    pub fn search_repo_snapshots(
        &self,
        q: Option<&str>,
        limit: usize,
        cursor: Option<&str>,
    ) -> OzoneResult<(Vec<RepoSnapshot>, Option<String>)> {
        self.with_reader(|conn| {
            let needle = q.unwrap_or("").trim().to_ascii_lowercase();
            let mut matched = Vec::new();
            let mut has_more = false;
            let collect = |rows: &mut rusqlite::Rows<'_>,
                           matched: &mut Vec<RepoSnapshot>,
                           has_more: &mut bool|
             -> OzoneResult<()> {
                while let Some(row) = rows.next()? {
                    let json: String = row.get(1)?;
                    let snap: RepoSnapshot = serde_json::from_str(&json)?;
                    if !needle.is_empty()
                        && !snap.did.as_str().to_ascii_lowercase().contains(&needle)
                        && !snap.handle.as_str().to_ascii_lowercase().contains(&needle)
                    {
                        continue;
                    }
                    if matched.len() == limit {
                        *has_more = true;
                        break;
                    }
                    matched.push(snap);
                }
                Ok(())
            };
            if let Some(after) = cursor {
                let mut stmt = conn.prepare_cached(
                    "SELECT did, repo_json FROM repo_snapshots WHERE did > ?1 ORDER BY did ASC",
                )?;
                let mut rows = stmt.query(params![after])?;
                collect(&mut rows, &mut matched, &mut has_more)?;
            } else {
                let mut stmt =
                    conn.prepare_cached("SELECT did, repo_json FROM repo_snapshots ORDER BY did ASC")?;
                let mut rows = stmt.query([])?;
                collect(&mut rows, &mut matched, &mut has_more)?;
            }
            let next_cursor = if has_more {
                matched.last().map(|r| r.did.as_str().to_owned())
            } else {
                None
            };
            Ok((matched, next_cursor))
        })
    }

    /// Inserts or updates a record snapshot for `getRecord`.
    pub fn upsert_record_snapshot(&self, snap: &RecordSnapshot) -> OzoneResult<()> {
        let json = serde_json::to_string(&snap.record)?;
        let conn = self.conn();
        conn.execute(
            "INSERT INTO record_snapshots (uri, cid, did, collection, rkey, record_json, indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(uri) DO UPDATE SET
               cid = excluded.cid,
               record_json = excluded.record_json,
               indexed_at = excluded.indexed_at",
            params![
                snap.uri.as_str(),
                snap.cid.to_string(),
                snap.did.as_str(),
                snap.collection,
                snap.rkey,
                json,
                snap.indexed_at.as_str(),
            ],
        )?;
        Ok(())
    }

    /// Removes a record snapshot by AT-URI.
    pub fn delete_record_snapshot(&self, uri: &str) -> OzoneResult<()> {
        let conn = self.conn();
        conn.execute("DELETE FROM record_snapshots WHERE uri = ?1", params![uri])?;
        Ok(())
    }

    /// Retrieves a record snapshot by AT-URI and optional CID check.
    pub fn get_record_snapshot(
        &self,
        uri: &AtUri,
        expected_cid: Option<CidV1>,
    ) -> OzoneResult<Option<RecordSnapshot>> {
        self.with_reader(|conn| {
            let row = conn
                .query_row(
                    "SELECT uri, cid, did, collection, rkey, record_json, indexed_at
                     FROM record_snapshots WHERE uri = ?1",
                    params![uri.as_str()],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, String>(5)?,
                            r.get::<_, String>(6)?,
                        ))
                    },
                )
                .optional()?;
            let Some((uri_s, cid_s, did_s, collection, rkey, record_json, indexed_s)) = row else {
                return Ok(None);
            };
            let cid = CidV1::from_str(&cid_s)?;
            if let Some(exp) = expected_cid
                && exp != cid
            {
                return Ok(None);
            }
            Ok(Some(RecordSnapshot {
                uri: AtUri::parse(&uri_s)?,
                cid,
                did: Did::parse(&did_s)?,
                collection,
                rkey,
                record: serde_json::from_str(&record_json)?,
                indexed_at: Datetime::parse(&indexed_s)?,
            }))
        })
    }

    /// Looks up the latest handle known for a DID from `repo_snapshots`.
    pub fn lookup_handle_for_did(&self, did: &Did) -> OzoneResult<Option<Handle>> {
        self.with_reader(|conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT handle FROM repo_snapshots WHERE did = ?1",
                    params![did.as_str()],
                    |r| r.get(0),
                )
                .optional()?;
            match raw {
                Some(h) => Ok(Handle::parse(&h).ok()),
                None => Ok(None),
            }
        })
    }
}

fn decode_label_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<OzoneResult<(i64, Label)>> {
    let seq: i64 = row.get(0)?;
    let src_s: String = row.get(1)?;
    let uri: String = row.get(2)?;
    let cid_s: Option<String> = row.get(3)?;
    let val: String = row.get(4)?;
    let neg_i: i64 = row.get(5)?;
    let cts_s: String = row.get(6)?;
    let exp_s: Option<String> = row.get(7)?;
    let sig: Vec<u8> = row.get(8)?;
    let ver: i64 = row.get(9)?;

    let parsed = (|| -> OzoneResult<(i64, Label)> {
        let src = Did::parse(&src_s)?;
        let cid = match cid_s {
            Some(s) if !s.is_empty() => Some(CidV1::from_str(&s)?),
            _ => None,
        };
        let cts = Datetime::parse(&cts_s)?;
        let exp = match exp_s {
            Some(s) if !s.is_empty() => Some(Datetime::parse(&s)?),
            _ => None,
        };
        Ok((
            seq,
            Label {
                ver: Some(ver as u64),
                src,
                uri,
                cid,
                val,
                neg: if neg_i != 0 { Some(true) } else { None },
                cts,
                exp,
                sig: Some(AtBytes(sig)),
            },
        ))
    })();
    Ok(parsed)
}

fn decode_member_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<OzoneResult<TeamMember>> {
    let did_s: String = row.get(0)?;
    let role_s: String = row.get(1)?;
    let disabled_i: i64 = row.get(2)?;
    let created_s: String = row.get(3)?;
    let updated_s: String = row.get(4)?;
    let updated_by_s: Option<String> = row.get(5)?;

    let parsed = (|| -> OzoneResult<TeamMember> {
        let role = match role_s.as_str() {
            "tools.ozone.team.defs#roleAdmin" => TeamRole::RoleAdmin,
            "tools.ozone.team.defs#roleModerator" => TeamRole::RoleModerator,
            "tools.ozone.team.defs#roleTriage" => TeamRole::RoleTriage,
            "tools.ozone.team.defs#roleVerifier" => TeamRole::RoleVerifier,
            other => {
                return Err(OzoneError::Internal(format!(
                    "unknown stored team role '{other}'"
                )));
            }
        };
        let last_updated_by = match updated_by_s {
            Some(s) => Some(Did::parse(&s)?),
            None => None,
        };
        Ok(TeamMember {
            did: Did::parse(&did_s)?,
            disabled: Some(disabled_i != 0),
            profile: None,
            created_at: Some(Datetime::parse(&created_s)?),
            updated_at: Some(Datetime::parse(&updated_s)?),
            last_updated_by,
            role,
        })
    })();
    Ok(parsed)
}
