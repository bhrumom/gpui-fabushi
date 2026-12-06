//! Sequenced firehose and Jetstream event SQLite queries for [`RelayStore`].

use rusqlite::{Row, params};

use atproto_core::lexicon::com_atproto::sync::JetstreamEventKind;
use atproto_core::syntax::{Datetime, Did, Tid};

use crate::error::RelayResult;

use super::{JetstreamEventRow, RelayStore, SequencedEventRow};

/// Input payload describing one Jetstream event to persist atomically alongside its firehose event.
pub struct NewJetstreamEventRow {
    pub time_us: i64,
    pub did: Did,
    pub kind: JetstreamEventKind,
    pub collection: Option<String>,
    pub payload_json: String,
}

impl RelayStore {
    /// Atomically allocates a monotonic global `seq`, persists the encoded DRISL-CBOR frame,
    /// and inserts all derived Jetstream JSON events in a single SQLite transaction.
    pub fn append_sequenced_with_jetstream<F>(
        &self,
        did: &Did,
        host: &str,
        rev: Option<&Tid>,
        time_us: i64,
        created_at: &Datetime,
        build: F,
    ) -> RelayResult<(i64, String, Vec<u8>, Vec<i64>)>
    where
        F: FnOnce(i64) -> RelayResult<(String, Vec<u8>, Vec<NewJetstreamEventRow>)>,
    {
        let mut conn = self.lock_conn();
        let tx = conn.transaction()?;

        // Reserve the next monotonic AUTOINCREMENT sequence number before encoding the frame.
        tx.execute(
            "INSERT INTO sequenced_events (event_type, did, host, rev, cbor_frame, time_us, created_at)
             VALUES ('', ?1, ?2, ?3, X'', ?4, ?5)",
            params![
                did.as_str(),
                host,
                rev.map(Tid::as_str),
                time_us,
                created_at.as_str()
            ],
        )?;
        let seq = tx.last_insert_rowid();

        let (event_type, cbor_frame, jetstream_rows) = build(seq)?;
        tx.execute(
            "UPDATE sequenced_events SET event_type = ?1, cbor_frame = ?2 WHERE seq = ?3",
            params![event_type, cbor_frame, seq],
        )?;

        let mut js_ids = Vec::with_capacity(jetstream_rows.len());
        for js in jetstream_rows {
            let kind_str = match js.kind {
                JetstreamEventKind::Commit => "commit",
                JetstreamEventKind::Identity => "identity",
                JetstreamEventKind::Account => "account",
            };
            tx.execute(
                "INSERT INTO jetstream_events (seq, time_us, did, kind, collection, payload_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    seq,
                    js.time_us,
                    js.did.as_str(),
                    kind_str,
                    js.collection,
                    js.payload_json
                ],
            )?;
            js_ids.push(tx.last_insert_rowid());
        }

        tx.commit()?;
        Ok((seq, event_type, cbor_frame, js_ids))
    }

    /// Returns `(min_seq, max_seq)` currently retained in `sequenced_events`.
    pub fn sequencer_bounds(&self) -> RelayResult<(Option<i64>, Option<i64>)> {
        self.with_reader(|conn| {
            let bounds = conn.query_row(
                "SELECT MIN(seq), MAX(seq) FROM sequenced_events",
                [],
                |row| Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, Option<i64>>(1)?)),
            )?;
            Ok(bounds)
        })
    }

    /// Loads up to `limit` firehose events strictly after `cursor_seq` in ascending `seq` order.
    pub fn load_sequenced_events_after(
        &self,
        cursor_seq: i64,
        limit: usize,
    ) -> RelayResult<Vec<SequencedEventRow>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT seq, event_type, did, host, rev, cbor_frame, time_us, created_at
                 FROM sequenced_events
                 WHERE seq > ?1
                 ORDER BY seq ASC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![cursor_seq, limit as i64], row_to_sequenced)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Deletes firehose events strictly older than `min_seq`; returns deleted count.
    pub fn prune_sequenced_before(&self, min_seq: i64) -> RelayResult<usize> {
        let conn = self.lock_conn();
        let deleted = conn.execute(
            "DELETE FROM sequenced_events WHERE seq < ?1",
            params![min_seq],
        )?;
        Ok(deleted)
    }

    /// Loads up to `limit` persisted Jetstream events with `time_us >= cursor_us` and `id > after_id`,
    /// ordered by `(time_us ASC, id ASC)` for exact microsecond cursor backfill.
    pub fn load_jetstream_events_from(
        &self,
        cursor_us: i64,
        after_id: i64,
        limit: usize,
    ) -> RelayResult<Vec<JetstreamEventRow>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT id, seq, time_us, did, kind, collection, payload_json
                 FROM jetstream_events
                 WHERE time_us >= ?1 AND id > ?2
                 ORDER BY time_us ASC, id ASC
                 LIMIT ?3",
            )?;
            let rows = stmt.query_map(
                params![cursor_us, after_id, limit as i64],
                row_to_jetstream,
            )?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Returns the maximum persisted Jetstream row `id` (or `0` if empty).
    pub fn latest_jetstream_id(&self) -> RelayResult<i64> {
        self.with_reader(|conn| {
            let max_id: Option<i64> =
                conn.query_row("SELECT MAX(id) FROM jetstream_events", [], |r| r.get(0))?;
            Ok(max_id.unwrap_or(0))
        })
    }
}

fn row_to_sequenced(row: &Row<'_>) -> rusqlite::Result<SequencedEventRow> {
    let did_raw: String = row.get(2)?;
    let did = Did::parse(&did_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let rev_raw: Option<String> = row.get(4)?;
    Ok(SequencedEventRow {
        seq: row.get(0)?,
        event_type: row.get(1)?,
        did,
        host: row.get(3)?,
        rev: rev_raw.and_then(|r| Tid::parse(&r).ok()),
        cbor_frame: row.get(5)?,
        time_us: row.get(6)?,
        created_at: row.get(7)?,
    })
}

fn row_to_jetstream(row: &Row<'_>) -> rusqlite::Result<JetstreamEventRow> {
    let did_raw: String = row.get(3)?;
    let did = Did::parse(&did_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(JetstreamEventRow {
        id: row.get(0)?,
        seq: row.get(1)?,
        time_us: row.get(2)?,
        did,
        kind: row.get(4)?,
        collection: row.get(5)?,
        payload_json: row.get(6)?,
    })
}
