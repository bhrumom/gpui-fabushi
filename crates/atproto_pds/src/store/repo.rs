//! Repository blockstore, roots, indexed records, blobs, and sequencer event persistence.

use std::collections::BTreeMap;
use std::str::FromStr;

use chrono::Utc;
use rusqlite::{OptionalExtension, params};

use atproto_core::cid::CidV1;
use atproto_core::syntax::{AtUri, Datetime, Did, Nsid, RecordKey, Tid};

use crate::error::{PdsError, PdsResult};
use crate::store::PdsStore;

/// Persisted repository head pointer (`repo_roots`).
#[derive(Clone, Debug)]
pub struct RepoRootRow {
    pub did: Did,
    pub rev: Tid,
    pub commit_cid: CidV1,
    pub data_cid: CidV1,
}

/// Persisted indexed repository record (`repo_records`).
#[derive(Clone, Debug)]
pub struct RepoRecordRow {
    pub did: Did,
    pub collection: Nsid,
    pub rkey: RecordKey,
    pub cid: CidV1,
    pub record_json: serde_json::Value,
    pub indexed_at: Datetime,
}

/// Persisted blob metadata and optional inline bytes (`blobs`).
#[derive(Clone, Debug)]
pub struct BlobRow {
    pub did: Did,
    pub cid: CidV1,
    pub mime_type: String,
    pub size: u64,
    pub data: Option<Vec<u8>>,
    pub disk_path: Option<String>,
    pub temp_uploaded_at: Option<i64>,
    pub ref_count: i64,
}

/// Persisted sequenced firehose event row (`sequencer_events`).
#[derive(Clone, Debug)]
pub struct SequencerEventRow {
    pub seq: i64,
    pub event_type: String,
    pub did: Did,
    pub rev: Option<Tid>,
    pub payload_cbor: Vec<u8>,
    pub created_at: Datetime,
}

/// Account repository summary row for `com.atproto.sync.listRepos`.
#[derive(Clone, Debug)]
pub struct RepoListRow {
    pub did: Did,
    pub commit_cid: CidV1,
    pub rev: Tid,
    pub active: bool,
    pub status: Option<atproto_core::lexicon::com_atproto::server::AccountStatus>,
}

impl PdsStore {
    /// Reads the current repository root pointer for `did`.
    pub fn get_repo_root(&self, did: &Did) -> PdsResult<Option<RepoRootRow>> {
        self.with_reader(|conn| {
            conn.query_row(
                "SELECT did, rev, commit_cid, data_cid FROM repo_roots WHERE did = ?1",
                params![did.as_str()],
                |row| {
                    let did_s: String = row.get(0)?;
                    let rev_s: String = row.get(1)?;
                    let commit_s: String = row.get(2)?;
                    let data_s: String = row.get(3)?;
                    let did = Did::parse(&did_s).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            0,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?;
                    let rev = Tid::parse(&rev_s).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            1,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?;
                    let commit_cid = CidV1::from_str(&commit_s).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            2,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?;
                    let data_cid = CidV1::from_str(&data_s).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            3,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?;
                    Ok(RepoRootRow {
                        did,
                        rev,
                        commit_cid,
                        data_cid,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
        })
    }

    /// Loads all persisted repository blocks for `did`.
    pub fn load_all_repo_blocks(&self, did: &Did) -> PdsResult<BTreeMap<CidV1, Vec<u8>>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare_cached("SELECT cid, bytes FROM repo_blocks WHERE did = ?1")?;
            let mut map = BTreeMap::new();
            let rows = stmt.query_map(params![did.as_str()], |row| {
                let cid_s: String = row.get(0)?;
                let bytes: Vec<u8> = row.get(1)?;
                Ok((cid_s, bytes))
            })?;
            for item in rows {
                let (cid_s, bytes) = item?;
                let cid = CidV1::from_str(&cid_s)?;
                map.insert(cid, bytes);
            }
            Ok(map)
        })
    }

    /// Fetches a specific repository block by `(did, cid)`.
    pub fn get_repo_block(&self, did: &Did, cid: &CidV1) -> PdsResult<Option<Vec<u8>>> {
        self.with_reader(|conn| {
            conn.query_row(
                "SELECT bytes FROM repo_blocks WHERE did = ?1 AND cid = ?2",
                params![did.as_str(), cid.to_string()],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
        })
    }

    /// Counts repository blocks, indexed records, preferences, and blobs for `checkAccountStatus`.
    pub fn get_account_repo_counts(&self, did: &Did) -> PdsResult<(u64, u64, u64, u64, u64)> {
        self.with_reader(|conn| {
            let repo_blocks: i64 = conn.query_row(
                "SELECT COUNT(*) FROM repo_blocks WHERE did = ?1",
                params![did.as_str()],
                |r| r.get(0),
            )?;
            let indexed_records: i64 = conn.query_row(
                "SELECT COUNT(*) FROM repo_records WHERE did = ?1",
                params![did.as_str()],
                |r| r.get(0),
            )?;
            let private_state: i64 = conn.query_row(
                "SELECT COUNT(*) FROM preferences WHERE did = ?1",
                params![did.as_str()],
                |r| r.get(0),
            )?;
            let expected_blobs: i64 = conn.query_row(
                "SELECT COUNT(DISTINCT cid) FROM record_blobs WHERE did = ?1",
                params![did.as_str()],
                |r| r.get(0),
            )?;
            let imported_blobs: i64 = conn.query_row(
                "SELECT COUNT(*) FROM blobs WHERE did = ?1 AND ref_count > 0",
                params![did.as_str()],
                |r| r.get(0),
            )?;
            Ok((
                repo_blocks as u64,
                indexed_records as u64,
                private_state as u64,
                expected_blobs as u64,
                imported_blobs as u64,
            ))
        })
    }

    /// Persists an initial empty repository root and its blocks atomically.
    pub fn init_repo_root(
        &self,
        did: &Did,
        rev: &Tid,
        commit_cid: &CidV1,
        data_cid: &CidV1,
        blocks: &BTreeMap<CidV1, Vec<u8>>,
    ) -> PdsResult<()> {
        let mut conn = self.lock_conn();
        let tx = conn.transaction()?;
        for (cid, bytes) in blocks {
            tx.execute(
                "INSERT OR REPLACE INTO repo_blocks (did, cid, bytes) VALUES (?1, ?2, ?3)",
                params![did.as_str(), cid.to_string(), bytes],
            )?;
        }
        tx.execute(
            "INSERT OR REPLACE INTO repo_roots (did, rev, commit_cid, data_cid) VALUES (?1, ?2, ?3, ?4)",
            params![
                did.as_str(),
                rev.as_str(),
                commit_cid.to_string(),
                data_cid.to_string()
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Reads a single indexed record by `(did, collection, rkey)`.
    pub fn get_record(
        &self,
        did: &Did,
        collection: &Nsid,
        rkey: &RecordKey,
    ) -> PdsResult<Option<RepoRecordRow>> {
        self.with_reader(|conn| {
            conn.query_row(
                "SELECT did, collection, rkey, cid, record_json, indexed_at
                 FROM repo_records WHERE did = ?1 AND collection = ?2 AND rkey = ?3",
                params![did.as_str(), collection.as_str(), rkey.as_str()],
                map_record_row,
            )
            .optional()
            .map_err(Into::into)
        })
    }

    /// Lists distinct collection NSIDs present in `did`'s repository.
    pub fn list_collections(&self, did: &Did) -> PdsResult<Vec<Nsid>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT DISTINCT collection FROM repo_records WHERE did = ?1 ORDER BY collection ASC",
            )?;
            let raw = stmt
                .query_map(params![did.as_str()], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            raw.into_iter()
                .map(|s| Nsid::parse(&s).map_err(Into::into))
                .collect()
        })
    }
}

fn map_record_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RepoRecordRow> {
    let did_s: String = row.get(0)?;
    let col_s: String = row.get(1)?;
    let rkey_s: String = row.get(2)?;
    let cid_s: String = row.get(3)?;
    let json_s: String = row.get(4)?;
    let indexed_s: String = row.get(5)?;

    let did = Did::parse(&did_s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let collection = Nsid::parse(&col_s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let rkey = RecordKey::parse(&rkey_s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let cid = CidV1::from_str(&cid_s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let record_json: serde_json::Value = serde_json::from_str(&json_s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let indexed_at = Datetime::parse(&indexed_s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(5, rusqlite::types::Type::Text, Box::new(e))
    })?;

    Ok(RepoRecordRow {
        did,
        collection,
        rkey,
        cid,
        record_json,
        indexed_at,
    })
}

/// Atomic record mutation descriptor persisted inside a single SQLite commit transaction.
#[derive(Clone, Debug)]
pub enum RecordWriteOp {
    Upsert {
        collection: Nsid,
        rkey: RecordKey,
        cid: CidV1,
        record_json: serde_json::Value,
        blob_cids: Vec<CidV1>,
    },
    Delete {
        collection: Nsid,
        rkey: RecordKey,
    },
}

impl PdsStore {
    /// Lists indexed records in `(did, collection)` with ATProto cursor pagination & ordering.
    pub fn list_records(
        &self,
        did: &Did,
        collection: &Nsid,
        limit: usize,
        cursor: Option<&str>,
        reverse: bool,
    ) -> PdsResult<(Vec<RepoRecordRow>, Option<String>)> {
        let capped = limit.clamp(1, 100);
        let fetch = capped + 1;
        let rows: Vec<RepoRecordRow> = self.with_reader(|conn| match (reverse, cursor) {
            (false, None) => {
                let mut stmt = conn.prepare_cached(
                    "SELECT did, collection, rkey, cid, record_json, indexed_at
                     FROM repo_records
                     WHERE did = ?1 AND collection = ?2
                     ORDER BY rkey DESC LIMIT ?3",
                )?;
                let mapped = stmt
                    .query_map(
                        params![did.as_str(), collection.as_str(), fetch as i64],
                        map_record_row,
                    )?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(mapped)
            }
            (false, Some(cur)) => {
                let mut stmt = conn.prepare_cached(
                    "SELECT did, collection, rkey, cid, record_json, indexed_at
                     FROM repo_records
                     WHERE did = ?1 AND collection = ?2 AND rkey < ?3
                     ORDER BY rkey DESC LIMIT ?4",
                )?;
                let mapped = stmt
                    .query_map(
                        params![did.as_str(), collection.as_str(), cur, fetch as i64],
                        map_record_row,
                    )?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(mapped)
            }
            (true, None) => {
                let mut stmt = conn.prepare_cached(
                    "SELECT did, collection, rkey, cid, record_json, indexed_at
                     FROM repo_records
                     WHERE did = ?1 AND collection = ?2
                     ORDER BY rkey ASC LIMIT ?3",
                )?;
                let mapped = stmt
                    .query_map(
                        params![did.as_str(), collection.as_str(), fetch as i64],
                        map_record_row,
                    )?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(mapped)
            }
            (true, Some(cur)) => {
                let mut stmt = conn.prepare_cached(
                    "SELECT did, collection, rkey, cid, record_json, indexed_at
                     FROM repo_records
                     WHERE did = ?1 AND collection = ?2 AND rkey > ?3
                     ORDER BY rkey ASC LIMIT ?4",
                )?;
                let mapped = stmt
                    .query_map(
                        params![did.as_str(), collection.as_str(), cur, fetch as i64],
                        map_record_row,
                    )?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(mapped)
            }
        })?;

        let mut records = rows;
        let next_cursor = if records.len() > capped {
            records.truncate(capped);
            records.last().map(|r| r.rkey.as_str().to_owned())
        } else {
            None
        };
        Ok((records, next_cursor))
    }

    /// Lists all indexed records for `did` across all collections (used for Read-After-Write overlay).
    pub fn list_all_records_for_did(&self, did: &Did) -> PdsResult<Vec<RepoRecordRow>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT did, collection, rkey, cid, record_json, indexed_at
                 FROM repo_records WHERE did = ?1 ORDER BY indexed_at DESC",
            )?;
            let rows = stmt
                .query_map(params![did.as_str()], map_record_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    /// Atomically applies repository blocks, root pointer update, record index changes, and blob ref-counting.
    pub fn apply_repo_commit_tx(
        &self,
        did: &Did,
        new_rev: &Tid,
        new_commit_cid: &CidV1,
        new_data_cid: &CidV1,
        new_blocks: &BTreeMap<CidV1, Vec<u8>>,
        writes: &[RecordWriteOp],
        indexed_at: &Datetime,
    ) -> PdsResult<()> {
        let mut conn = self.lock_conn();
        let tx = conn.transaction()?;

        for (cid, bytes) in new_blocks {
            tx.execute(
                "INSERT OR REPLACE INTO repo_blocks (did, cid, bytes) VALUES (?1, ?2, ?3)",
                params![did.as_str(), cid.to_string(), bytes],
            )?;
        }

        for write in writes {
            match write {
                RecordWriteOp::Upsert {
                    collection,
                    rkey,
                    cid,
                    record_json,
                    blob_cids,
                } => {
                    let record_uri = format!("at://{did}/{collection}/{rkey}");
                    let json_str = serde_json::to_string(record_json)?;
                    tx.execute(
                        "INSERT INTO repo_records (did, collection, rkey, cid, record_json, indexed_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                         ON CONFLICT(did, collection, rkey) DO UPDATE SET
                           cid = excluded.cid,
                           record_json = excluded.record_json,
                           indexed_at = excluded.indexed_at",
                        params![
                            did.as_str(),
                            collection.as_str(),
                            rkey.as_str(),
                            cid.to_string(),
                            json_str,
                            indexed_at.as_str()
                        ],
                    )?;
                    sync_record_blobs_tx(&tx, did, &record_uri, blob_cids)?;
                }
                RecordWriteOp::Delete { collection, rkey } => {
                    let record_uri = format!("at://{did}/{collection}/{rkey}");
                    tx.execute(
                        "DELETE FROM repo_records WHERE did = ?1 AND collection = ?2 AND rkey = ?3",
                        params![did.as_str(), collection.as_str(), rkey.as_str()],
                    )?;
                    sync_record_blobs_tx(&tx, did, &record_uri, &[])?;
                }
            }
        }

        tx.execute(
            "INSERT OR REPLACE INTO repo_roots (did, rev, commit_cid, data_cid)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                did.as_str(),
                new_rev.as_str(),
                new_commit_cid.to_string(),
                new_data_cid.to_string()
            ],
        )?;

        tx.commit()?;
        Ok(())
    }

    /// Replaces the entire repository blockstore & indexed records during `importRepo`.
    pub fn replace_repo_tx(
        &self,
        did: &Did,
        new_rev: &Tid,
        new_commit_cid: &CidV1,
        new_data_cid: &CidV1,
        blocks: &BTreeMap<CidV1, Vec<u8>>,
        records: &[RecordWriteOp],
        indexed_at: &Datetime,
    ) -> PdsResult<()> {
        let mut conn = self.lock_conn();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM repo_blocks WHERE did = ?1", params![did.as_str()])?;
        tx.execute("DELETE FROM repo_records WHERE did = ?1", params![did.as_str()])?;
        tx.execute("DELETE FROM record_blobs WHERE did = ?1", params![did.as_str()])?;
        tx.execute(
            "UPDATE blobs SET ref_count = 0, temp_uploaded_at = COALESCE(temp_uploaded_at, ?2) WHERE did = ?1",
            params![did.as_str(), Utc::now().timestamp()],
        )?;

        for (cid, bytes) in blocks {
            tx.execute(
                "INSERT OR REPLACE INTO repo_blocks (did, cid, bytes) VALUES (?1, ?2, ?3)",
                params![did.as_str(), cid.to_string(), bytes],
            )?;
        }
        for op in records {
            if let RecordWriteOp::Upsert {
                collection,
                rkey,
                cid,
                record_json,
                blob_cids,
            } = op
            {
                let record_uri = format!("at://{did}/{collection}/{rkey}");
                let json_str = serde_json::to_string(record_json)?;
                tx.execute(
                    "INSERT INTO repo_records (did, collection, rkey, cid, record_json, indexed_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        did.as_str(),
                        collection.as_str(),
                        rkey.as_str(),
                        cid.to_string(),
                        json_str,
                        indexed_at.as_str()
                    ],
                )?;
                sync_record_blobs_tx(&tx, did, &record_uri, blob_cids)?;
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO repo_roots (did, rev, commit_cid, data_cid) VALUES (?1, ?2, ?3, ?4)",
            params![
                did.as_str(),
                new_rev.as_str(),
                new_commit_cid.to_string(),
                new_data_cid.to_string()
            ],
        )?;
        tx.commit()?;
        Ok(())
    }
}

fn sync_record_blobs_tx(
    tx: &rusqlite::Transaction<'_>,
    did: &Did,
    record_uri: &str,
    new_cids: &[CidV1],
) -> PdsResult<()> {
    let old_cids: Vec<String> = {
        let mut stmt = tx.prepare_cached(
            "SELECT cid FROM record_blobs WHERE did = ?1 AND record_uri = ?2",
        )?;
        let rows = stmt
            .query_map(params![did.as_str(), record_uri], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    };

    let now_ts = Utc::now().timestamp();
    for old in &old_cids {
        tx.execute(
            "DELETE FROM record_blobs WHERE did = ?1 AND record_uri = ?2 AND cid = ?3",
            params![did.as_str(), record_uri, old],
        )?;
        tx.execute(
            "UPDATE blobs
             SET ref_count = MAX(ref_count - 1, 0),
                 temp_uploaded_at = CASE WHEN ref_count - 1 <= 0 THEN ?3 ELSE temp_uploaded_at END
             WHERE did = ?1 AND cid = ?2",
            params![did.as_str(), old, now_ts],
        )?;
    }

    let mut unique_new: Vec<String> = new_cids.iter().map(ToString::to_string).collect();
    unique_new.sort();
    unique_new.dedup();

    for cid_s in unique_new {
        tx.execute(
            "INSERT OR IGNORE INTO record_blobs (did, record_uri, cid) VALUES (?1, ?2, ?3)",
            params![did.as_str(), record_uri, cid_s],
        )?;
        tx.execute(
            "UPDATE blobs SET ref_count = ref_count + 1, temp_uploaded_at = NULL
             WHERE did = ?1 AND cid = ?2",
            params![did.as_str(), cid_s],
        )?;
    }
    Ok(())
}

impl PdsStore {
    /// Stores an uploaded blob in temporary unreferenced storage (`ref_count = 0`).
    ///
    /// If the blob is already referenced (`ref_count > 0`), preserves its referenced status.
    pub fn store_temp_blob(
        &self,
        did: &Did,
        cid: &CidV1,
        mime_type: &str,
        bytes: &[u8],
    ) -> PdsResult<()> {
        let now_ts = Utc::now().timestamp();
        let now_dt = Datetime::now();
        let cid_str = cid.to_string();

        let (inline_data, disk_path): (Option<&[u8]>, Option<String>) =
            if let Some(dir) = &self.blobstore_dir {
                let acct_dir = dir.join(sanitize_did_dir(did.as_str()));
                std::fs::create_dir_all(&acct_dir).map_err(|e| {
                    PdsError::Internal(format!("failed to create blob dir: {e}"))
                })?;
                let file_path = acct_dir.join(&cid_str);
                let tmp_path = acct_dir.join(format!(
                    ".{cid_str}.tmp.{}.{}",
                    std::process::id(),
                    now_ts
                ));
                let write_res = (|| -> std::io::Result<()> {
                    use std::io::Write as _;
                    let mut f = std::fs::File::create(&tmp_path)?;
                    f.write_all(bytes)?;
                    f.sync_all()?;
                    Ok(())
                })();
                if let Err(e) = write_res {
                    let _ = std::fs::remove_file(&tmp_path);
                    return Err(PdsError::Internal(format!("failed to write blob to disk: {e}")));
                }
                if let Err(e) = std::fs::rename(&tmp_path, &file_path) {
                    let _ = std::fs::remove_file(&tmp_path);
                    return Err(PdsError::Internal(format!(
                        "failed to persist blob atomically: {e}"
                    )));
                }
                (None, Some(file_path.to_string_lossy().into_owned()))
            } else {
                (Some(bytes), None)
            };

        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO blobs (did, cid, mime_type, size, data, disk_path, temp_uploaded_at, ref_count, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8)
             ON CONFLICT(did, cid) DO UPDATE SET
               mime_type = excluded.mime_type,
               size = excluded.size,
               data = excluded.data,
               disk_path = excluded.disk_path,
               temp_uploaded_at = CASE WHEN blobs.ref_count > 0 THEN NULL ELSE excluded.temp_uploaded_at END",
            params![
                did.as_str(),
                cid_str,
                mime_type,
                bytes.len() as i64,
                inline_data,
                disk_path,
                now_ts,
                now_dt.as_str(),
            ],
        )?;
        Ok(())
    }

    /// Reads a blob row and loads its bytes (from SQLite or disk).
    pub fn get_blob_with_bytes(
        &self,
        did: &Did,
        cid: &CidV1,
    ) -> PdsResult<Option<(BlobRow, Vec<u8>)>> {
        let row = self.with_reader(|conn| {
            conn.query_row(
                "SELECT did, cid, mime_type, size, data, disk_path, temp_uploaded_at, ref_count
                 FROM blobs WHERE did = ?1 AND cid = ?2",
                params![did.as_str(), cid.to_string()],
                |r| {
                    let did_s: String = r.get(0)?;
                    let cid_s: String = r.get(1)?;
                    let did = Did::parse(&did_s).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            0,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?;
                    let cid = CidV1::from_str(&cid_s).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            1,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?;
                    Ok(BlobRow {
                        did,
                        cid,
                        mime_type: r.get(2)?,
                        size: r.get::<_, i64>(3)?.max(0) as u64,
                        data: r.get(4)?,
                        disk_path: r.get(5)?,
                        temp_uploaded_at: r.get(6)?,
                        ref_count: r.get(7)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
        })?;

        let Some(blob) = row else {
            return Ok(None);
        };
        let bytes = if let Some(inline) = &blob.data {
            inline.clone()
        } else if let Some(path) = &blob.disk_path {
            std::fs::read(path).map_err(|e| {
                PdsError::BlobNotFound(format!("blob file missing on disk: {e}"))
            })?
        } else {
            return Err(PdsError::BlobNotFound("blob data unavailable".to_owned()));
        };
        Ok(Some((blob, bytes)))
    }

    /// Lists ONLY referenced (`ref_count > 0`) blob CIDs for `did` with cursor pagination.
    pub fn list_referenced_blobs(
        &self,
        did: &Did,
        limit: usize,
        cursor: Option<&str>,
    ) -> PdsResult<(Vec<CidV1>, Option<String>)> {
        let capped = limit.clamp(1, 1000);
        let fetch = capped + 1;
        let raw: Vec<String> = self.with_reader(|conn| match cursor {
            Some(cur) => {
                let mut stmt = conn.prepare_cached(
                    "SELECT cid FROM blobs WHERE did = ?1 AND ref_count > 0 AND cid > ?2
                     ORDER BY cid ASC LIMIT ?3",
                )?;
                let rows = stmt
                    .query_map(params![did.as_str(), cur, fetch as i64], |r| {
                        r.get::<_, String>(0)
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            }
            None => {
                let mut stmt = conn.prepare_cached(
                    "SELECT cid FROM blobs WHERE did = ?1 AND ref_count > 0
                     ORDER BY cid ASC LIMIT ?2",
                )?;
                let rows = stmt
                    .query_map(params![did.as_str(), fetch as i64], |r| {
                        r.get::<_, String>(0)
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            }
        })?;
        let mut cids: Vec<CidV1> = raw
            .into_iter()
            .map(|s| CidV1::from_str(&s).map_err(Into::into))
            .collect::<PdsResult<Vec<_>>>()?;
        let next_cursor = if cids.len() > capped {
            cids.truncate(capped);
            cids.last().map(ToString::to_string)
        } else {
            None
        };
        Ok((cids, next_cursor))
    }

    /// Lists record-referenced blobs that have not been uploaded into `blobs`.
    pub fn list_missing_blobs(
        &self,
        did: &Did,
        limit: usize,
        cursor: Option<&str>,
    ) -> PdsResult<(Vec<(CidV1, AtUri)>, Option<String>)> {
        let capped = limit.clamp(1, 1000);
        let fetch = capped + 1;
        let raw: Vec<(String, String)> = self.with_reader(|conn| match cursor {
            Some(cur) => {
                let mut stmt = conn.prepare_cached(
                    "SELECT rb.cid, rb.record_uri
                     FROM record_blobs rb
                     LEFT JOIN blobs b ON b.did = rb.did AND b.cid = rb.cid
                     WHERE rb.did = ?1 AND b.cid IS NULL AND rb.cid > ?2
                     ORDER BY rb.cid ASC, rb.record_uri ASC LIMIT ?3",
                )?;
                let rows = stmt
                    .query_map(params![did.as_str(), cur, fetch as i64], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            }
            None => {
                let mut stmt = conn.prepare_cached(
                    "SELECT rb.cid, rb.record_uri
                     FROM record_blobs rb
                     LEFT JOIN blobs b ON b.did = rb.did AND b.cid = rb.cid
                     WHERE rb.did = ?1 AND b.cid IS NULL
                     ORDER BY rb.cid ASC, rb.record_uri ASC LIMIT ?2",
                )?;
                let rows = stmt
                    .query_map(params![did.as_str(), fetch as i64], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            }
        })?;

        let mut out = Vec::with_capacity(raw.len());
        for (cid_s, uri_s) in raw {
            out.push((CidV1::from_str(&cid_s)?, AtUri::parse(&uri_s)?));
        }
        let next_cursor = if out.len() > capped {
            out.truncate(capped);
            out.last().map(|(c, _)| c.to_string())
        } else {
            None
        };
        Ok((out, next_cursor))
    }

    /// Garbage-collects unreferenced temporary blobs older than `max_age_secs`.
    pub fn gc_unreferenced_blobs(&self, max_age_secs: u64) -> PdsResult<usize> {
        let cutoff = Utc::now().timestamp().saturating_sub(max_age_secs as i64);
        let stale: Vec<(String, String, Option<String>)> = self.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT did, cid, disk_path FROM blobs
                 WHERE ref_count <= 0 AND temp_uploaded_at IS NOT NULL AND temp_uploaded_at <= ?1",
            )?;
            let rows = stmt
                .query_map(params![cutoff], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })?;

        let count = stale.len();
        if count > 0 {
            let mut conn = self.lock_conn();
            let tx = conn.transaction()?;
            for (did_s, cid_s, _) in &stale {
                tx.execute(
                    "DELETE FROM blobs WHERE did = ?1 AND cid = ?2 AND ref_count <= 0",
                    params![did_s, cid_s],
                )?;
            }
            tx.commit()?;
            for (_, _, path) in stale {
                if let Some(p) = path {
                    let _ = std::fs::remove_file(p);
                }
            }
        }
        Ok(count)
    }

    /// Lists hosted repositories (`com.atproto.sync.listRepos`).
    pub fn list_repos(
        &self,
        limit: usize,
        cursor: Option<&str>,
    ) -> PdsResult<(Vec<RepoListRow>, Option<String>)> {
        let capped = limit.clamp(1, 1000);
        let fetch = capped + 1;
        let raw: Vec<(String, String, String, i64, Option<String>)> =
            self.with_reader(|conn| match cursor {
                Some(cur) => {
                    let mut stmt = conn.prepare_cached(
                        "SELECT a.did, r.commit_cid, r.rev, a.active, a.status
                         FROM accounts a
                         JOIN repo_roots r ON r.did = a.did
                         WHERE a.did > ?1
                         ORDER BY a.did ASC LIMIT ?2",
                    )?;
                    let rows = stmt
                        .query_map(params![cur, fetch as i64], |r| {
                            Ok((
                                r.get(0)?,
                                r.get(1)?,
                                r.get(2)?,
                                r.get(3)?,
                                r.get(4)?,
                            ))
                        })?
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok(rows)
                }
                None => {
                    let mut stmt = conn.prepare_cached(
                        "SELECT a.did, r.commit_cid, r.rev, a.active, a.status
                         FROM accounts a
                         JOIN repo_roots r ON r.did = a.did
                         ORDER BY a.did ASC LIMIT ?1",
                    )?;
                    let rows = stmt
                        .query_map(params![fetch as i64], |r| {
                            Ok((
                                r.get(0)?,
                                r.get(1)?,
                                r.get(2)?,
                                r.get(3)?,
                                r.get(4)?,
                            ))
                        })?
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok(rows)
                }
            })?;

        let mut out = Vec::with_capacity(raw.len());
        for (did_s, commit_s, rev_s, active_i, status_s) in raw {
            out.push(RepoListRow {
                did: Did::parse(&did_s)?,
                commit_cid: CidV1::from_str(&commit_s)?,
                rev: Tid::parse(&rev_s)?,
                active: active_i != 0,
                status: crate::store::accounts::parse_account_status(status_s),
            });
        }
        let next_cursor = if out.len() > capped {
            out.truncate(capped);
            out.last().map(|r| r.did.as_str().to_owned())
        } else {
            None
        };
        Ok((out, next_cursor))
    }

    /// Allocates the next monotonic sequence number and inserts an encoded firehose event atomically.
    pub fn append_sequencer_event<F>(
        &self,
        did: &Did,
        rev: Option<&Tid>,
        created_at: &Datetime,
        build_frame: F,
    ) -> PdsResult<(i64, String, Vec<u8>)>
    where
        F: FnOnce(i64) -> PdsResult<(String, Vec<u8>)>,
    {
        let mut conn = self.lock_conn();
        let tx = conn.transaction()?;
        let max_table: i64 = tx
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM sequencer_events", [], |r| {
                r.get(0)
            })?;
        let max_sqlite_seq: i64 = tx
            .query_row(
                "SELECT COALESCE(seq, 0) FROM sqlite_sequence WHERE name = 'sequencer_events'",
                [],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        let next_seq = max_table.max(max_sqlite_seq) + 1;
        let (event_type, payload_cbor) = build_frame(next_seq)?;
        tx.execute(
            "INSERT INTO sequencer_events (seq, event_type, did, rev, payload_cbor, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                next_seq,
                &event_type,
                did.as_str(),
                rev.map(Tid::as_str),
                &payload_cbor,
                created_at.as_str(),
            ],
        )?;
        tx.commit()?;
        Ok((next_seq, event_type, payload_cbor))
    }

    /// Returns `(min_retained_seq, latest_seq)` across the sequencer log (both `None` if empty).
    pub fn sequencer_bounds(&self) -> PdsResult<(Option<i64>, Option<i64>)> {
        self.with_reader(|conn| {
            let (min_seq, max_seq): (Option<i64>, Option<i64>) = conn.query_row(
                "SELECT MIN(seq), MAX(seq) FROM sequencer_events",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok((min_seq, max_seq))
        })
    }

    /// Fetches up to `limit` sequencer events strictly after `after_seq`, ordered ascending.
    pub fn load_sequencer_events_after(
        &self,
        after_seq: i64,
        limit: usize,
    ) -> PdsResult<Vec<SequencerEventRow>> {
        let raw = self.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT seq, event_type, did, rev, payload_cbor, created_at
                 FROM sequencer_events
                 WHERE seq > ?1
                 ORDER BY seq ASC LIMIT ?2",
            )?;
            let rows = stmt
                .query_map(params![after_seq, limit as i64], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Vec<u8>>(4)?,
                        r.get::<_, String>(5)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })?;

        let mut out = Vec::with_capacity(raw.len());
        for (seq, event_type, did_s, rev_s, payload_cbor, created_s) in raw {
            let rev = match rev_s {
                Some(r) => Some(Tid::parse(&r)?),
                None => None,
            };
            out.push(SequencerEventRow {
                seq,
                event_type,
                did: Did::parse(&did_s)?,
                rev,
                payload_cbor,
                created_at: Datetime::parse(&created_s)?,
            });
        }
        Ok(out)
    }

    /// Deletes sequencer events with `seq < min_seq` (used for retention pruning & `OutdatedCursor` tests).
    pub fn prune_sequencer_before(&self, min_seq: i64) -> PdsResult<usize> {
        let conn = self.lock_conn();
        let deleted = conn.execute(
            "DELETE FROM sequencer_events WHERE seq < ?1",
            params![min_seq],
        )?;
        Ok(deleted)
    }
}

fn sanitize_did_dir(did: &str) -> String {
    did.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}
