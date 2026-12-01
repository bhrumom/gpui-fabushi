//! SQLite WAL persistence layer (`PdsStore`) for accounts, sessions, repositories, blobs, and sequencer events.

pub mod accounts;
pub mod repo;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::{Mutex, MutexGuard};
use rusqlite::Connection;

use crate::error::{PdsError, PdsResult};

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS accounts (
    did TEXT PRIMARY KEY,
    handle TEXT NOT NULL UNIQUE COLLATE NOCASE,
    email TEXT,
    email_confirmed INTEGER NOT NULL DEFAULT 0,
    password_hash TEXT NOT NULL,
    signing_key_enc BLOB NOT NULL,
    signing_key_multikey TEXT NOT NULL,
    did_doc_json TEXT NOT NULL,
    active INTEGER NOT NULL DEFAULT 1,
    status TEXT,
    invite_code TEXT,
    invites_disabled INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    deactivated_at TEXT,
    user_id TEXT UNIQUE
);

CREATE TABLE IF NOT EXISTS sessions (
    jti TEXT PRIMARY KEY,
    did TEXT NOT NULL,
    app_password_name TEXT,
    scope TEXT NOT NULL,
    revoked INTEGER NOT NULL DEFAULT 0,
    expires_at INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    FOREIGN KEY (did) REFERENCES accounts(did) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_sessions_did ON sessions(did);

CREATE TABLE IF NOT EXISTS app_passwords (
    did TEXT NOT NULL,
    name TEXT NOT NULL,
    password_hash TEXT NOT NULL,
    privileged INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    PRIMARY KEY (did, name),
    FOREIGN KEY (did) REFERENCES accounts(did) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS invite_codes (
    code TEXT PRIMARY KEY,
    available INTEGER NOT NULL,
    disabled INTEGER NOT NULL DEFAULT 0,
    for_account TEXT NOT NULL,
    created_by TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS invite_code_uses (
    code TEXT NOT NULL,
    used_by TEXT NOT NULL,
    used_at TEXT NOT NULL,
    FOREIGN KEY (code) REFERENCES invite_codes(code) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_invite_code_uses_code ON invite_code_uses(code);

CREATE TABLE IF NOT EXISTS reserved_signing_keys (
    did_key TEXT PRIMARY KEY,
    signing_key_enc BLOB NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS repo_blocks (
    did TEXT NOT NULL,
    cid TEXT NOT NULL,
    bytes BLOB NOT NULL,
    PRIMARY KEY (did, cid),
    FOREIGN KEY (did) REFERENCES accounts(did) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS repo_roots (
    did TEXT PRIMARY KEY,
    rev TEXT NOT NULL,
    commit_cid TEXT NOT NULL,
    data_cid TEXT NOT NULL,
    FOREIGN KEY (did) REFERENCES accounts(did) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS repo_records (
    did TEXT NOT NULL,
    collection TEXT NOT NULL,
    rkey TEXT NOT NULL,
    cid TEXT NOT NULL,
    record_json TEXT NOT NULL,
    indexed_at TEXT NOT NULL,
    PRIMARY KEY (did, collection, rkey),
    FOREIGN KEY (did) REFERENCES accounts(did) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_repo_records_did_col ON repo_records(did, collection);

CREATE TABLE IF NOT EXISTS blobs (
    did TEXT NOT NULL,
    cid TEXT NOT NULL,
    mime_type TEXT NOT NULL,
    size INTEGER NOT NULL,
    data BLOB,
    disk_path TEXT,
    temp_uploaded_at INTEGER,
    ref_count INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    PRIMARY KEY (did, cid),
    FOREIGN KEY (did) REFERENCES accounts(did) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_blobs_gc ON blobs(ref_count, temp_uploaded_at);

CREATE TABLE IF NOT EXISTS record_blobs (
    did TEXT NOT NULL,
    record_uri TEXT NOT NULL,
    cid TEXT NOT NULL,
    PRIMARY KEY (did, record_uri, cid),
    FOREIGN KEY (did) REFERENCES accounts(did) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_record_blobs_did_cid ON record_blobs(did, cid);

CREATE TABLE IF NOT EXISTS preferences (
    did TEXT PRIMARY KEY,
    prefs_json TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    FOREIGN KEY (did) REFERENCES accounts(did) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS sequencer_events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    event_type TEXT NOT NULL,
    did TEXT NOT NULL,
    rev TEXT,
    payload_cbor BLOB NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS bot_account_links (
    bot_user_id TEXT PRIMARY KEY,
    owner_did TEXT NOT NULL,
    did TEXT NOT NULL UNIQUE,
    created_at TEXT NOT NULL,
    FOREIGN KEY (did) REFERENCES accounts(did) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS moderation_reports (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    reason_type TEXT NOT NULL,
    reason TEXT,
    subject_json TEXT NOT NULL,
    reported_by TEXT NOT NULL,
    created_at TEXT NOT NULL
);
"#;

/// Thread-safe SQLite WAL storage handle for the PDS.
#[derive(Clone)]
pub struct PdsStore {
    conn: Arc<Mutex<Connection>>,
    blobstore_dir: Option<PathBuf>,
}

impl PdsStore {
    /// Opens or creates the PDS SQLite database at `db_path` and initializes WAL + schema.
    pub fn open(db_path: &Path, blobstore_dir: Option<PathBuf>) -> PdsResult<Self> {
        let is_memory = db_path.as_os_str() == ":memory:";
        let conn = if is_memory {
            Connection::open_in_memory()?
        } else {
            if let Some(parent) = db_path.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent).map_err(|e| {
                    PdsError::Internal(format!(
                        "failed to create DB directory '{}': {e}",
                        parent.display()
                    ))
                })?;
            }
            Connection::open(db_path)?
        };

        if let Some(dir) = &blobstore_dir {
            std::fs::create_dir_all(dir).map_err(|e| {
                PdsError::Internal(format!(
                    "failed to create blobstore directory '{}': {e}",
                    dir.display()
                ))
            })?;
        }

        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;
        conn.execute_batch(SCHEMA_SQL)?;

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            blobstore_dir,
        })
    }

    /// Acquires the underlying SQLite connection lock.
    pub(crate) fn lock_conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock()
    }

    /// Returns the optional on-disk blobstore directory.
    pub fn blobstore_dir(&self) -> Option<&Path> {
        self.blobstore_dir.as_deref()
    }

    /// Verifies database liveliness (`SELECT 1`) for `GET /xrpc/_health`.
    pub fn health_check(&self) -> PdsResult<()> {
        let conn = self.lock_conn();
        let val: i64 = conn
            .query_row("SELECT 1", [], |row| row.get(0))
            .map_err(|e| PdsError::ServiceUnavailable(format!("database unhealthy: {e}")))?;
        if val != 1 {
            return Err(PdsError::ServiceUnavailable(
                "unexpected health query result".to_owned(),
            ));
        }
        Ok(())
    }
}
