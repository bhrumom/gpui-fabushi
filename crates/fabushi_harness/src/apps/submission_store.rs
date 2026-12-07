//! SQLite-backed persistence store for [`super::submission::SubmissionDraft`] records inside
//! `FabushiStateDb`.

use std::sync::Arc;

use rusqlite::{OptionalExtension, params};

use super::submission::{SubmissionDraft, SubmissionError, SubmissionStatus};
use crate::storage::{FabushiStateDb, StorageError};

/// SQLite-backed store for [`SubmissionDraft`] records inside `FabushiStateDb`.
#[derive(Clone)]
pub struct SubmissionDraftStore {
    db: Arc<FabushiStateDb>,
}

impl SubmissionDraftStore {
    pub fn new(db: Arc<FabushiStateDb>) -> Self {
        Self { db }
    }

    pub fn upsert(&self, draft: &SubmissionDraft) -> Result<(), SubmissionError> {
        let payload_json = serde_json::to_string(draft)?;
        self.db.with_conn_mut(|conn| {
            conn.execute(
                "INSERT INTO fabushi_app_submission_drafts (
                    draft_id, app_id, slug, distribution_kind, source_track,
                    status, content_sha256, payload_json, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(draft_id) DO UPDATE SET
                    app_id = excluded.app_id,
                    slug = excluded.slug,
                    distribution_kind = excluded.distribution_kind,
                    source_track = excluded.source_track,
                    status = excluded.status,
                    content_sha256 = excluded.content_sha256,
                    payload_json = excluded.payload_json,
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    draft.draft_id,
                    draft.app_id,
                    draft.slug,
                    draft.distribution_kind.as_str(),
                    draft.source_track.as_str(),
                    draft.status.as_str(),
                    draft.content_sha256,
                    payload_json,
                    draft.created_at_ms,
                    draft.updated_at_ms,
                ],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    pub fn get(&self, draft_id: &str) -> Result<Option<SubmissionDraft>, SubmissionError> {
        let raw: Option<String> = self.db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT payload_json FROM fabushi_app_submission_drafts WHERE draft_id = ?1",
            )?;
            stmt.query_row(params![draft_id], |row| row.get(0))
                .optional()
                .map_err(StorageError::from)
        })?;
        raw.map(|json| serde_json::from_str::<SubmissionDraft>(&json))
            .transpose()
            .map_err(SubmissionError::from)
    }

    pub fn list(
        &self,
        status: Option<SubmissionStatus>,
    ) -> Result<Vec<SubmissionDraft>, SubmissionError> {
        let rows: Vec<String> = self.db.with_reader(|conn| {
            if let Some(st) = status {
                let mut stmt = conn.prepare_cached(
                    "SELECT payload_json FROM fabushi_app_submission_drafts
                     WHERE status = ?1 ORDER BY updated_at_ms DESC",
                )?;
                let iter = stmt.query_map(params![st.as_str()], |row| row.get::<_, String>(0))?;
                let mut out = Vec::new();
                for r in iter {
                    out.push(r?);
                }
                Ok(out)
            } else {
                let mut stmt = conn.prepare_cached(
                    "SELECT payload_json FROM fabushi_app_submission_drafts
                     ORDER BY updated_at_ms DESC",
                )?;
                let iter = stmt.query_map([], |row| row.get::<_, String>(0))?;
                let mut out = Vec::new();
                for r in iter {
                    out.push(r?);
                }
                Ok(out)
            }
        })?;

        let mut drafts = Vec::with_capacity(rows.len());
        for json in rows {
            drafts.push(serde_json::from_str::<SubmissionDraft>(&json)?);
        }
        Ok(drafts)
    }

    pub fn delete(&self, draft_id: &str) -> Result<bool, SubmissionError> {
        let affected = self.db.with_conn_mut(|conn| {
            let n = conn.execute(
                "DELETE FROM fabushi_app_submission_drafts WHERE draft_id = ?1",
                params![draft_id],
            )?;
            Ok(n)
        })?;
        Ok(affected > 0)
    }
}
