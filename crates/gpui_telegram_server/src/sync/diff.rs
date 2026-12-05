use crate::db::ServerDatabase;
use gpui_telegram_core::error::{Result, TelegramError};
use gpui_telegram_proto::message::MessageItem;
use gpui_telegram_proto::sync::{
    PtsUpdate, SyncGetDifferenceRequest, SyncGetDifferenceResponse, UpdateEvent,
};
use rusqlite::params;
use std::sync::Arc;

/// Service responsible for calculating catch-up updates (SyncGetDifference).
#[derive(Debug, Clone)]
pub struct SyncDifferenceService {
    db: Arc<ServerDatabase>,
}

impl SyncDifferenceService {
    pub fn new(db: Arc<ServerDatabase>) -> Self {
        Self { db }
    }

    /// Evaluates difference between client's requested PTS and current server journal state.
    pub fn get_difference(
        &self,
        req: &SyncGetDifferenceRequest,
    ) -> Result<SyncGetDifferenceResponse> {
        self.get_difference_impl(req, None)
    }

    /// Evaluates difference filtered for `viewer_id`, excluding per-user hidden messages.
    pub fn get_difference_for_user(
        &self,
        req: &SyncGetDifferenceRequest,
        viewer_id: gpui_telegram_core::types::UserId,
    ) -> Result<SyncGetDifferenceResponse> {
        self.get_difference_impl(req, Some(viewer_id))
    }

    fn get_difference_impl(
        &self,
        req: &SyncGetDifferenceRequest,
        viewer_id: Option<gpui_telegram_core::types::UserId>,
    ) -> Result<SyncGetDifferenceResponse> {
        let current_pts = self.db.get_current_pts(req.chat_id)?;

        // Case 1: Client is fully caught up or ahead
        if req.pts >= current_pts {
            return Ok(SyncGetDifferenceResponse {
                chat_id: req.chat_id,
                new_messages: Vec::new(),
                other_updates: Vec::new(),
                pts: current_pts,
                current_pts,
                updates: Vec::new(),
                has_more: false,
                snapshot_required: false,
            });
        }

        // Case 2: Client's requested PTS is behind the journal floor (updates pruned)
        let floor_pts = self.db.get_journal_floor_pts(req.chat_id)?;
        if req.pts + 1 < floor_pts {
            return Ok(SyncGetDifferenceResponse {
                chat_id: req.chat_id,
                new_messages: Vec::new(),
                other_updates: Vec::new(),
                pts: current_pts,
                current_pts,
                updates: Vec::new(),
                has_more: true,
                snapshot_required: true,
            });
        }

        // Case 3: Fetch updates window
        let limit = if req.limit == 0 {
            req.pts_total_limit.unwrap_or(100).clamp(1, 100)
        } else {
            req.limit.clamp(1, 100)
        };

        let raw_rows = self.db.pool().with_reader(|conn| {
            let mut stmt = conn
                .prepare(
                    r#"
                    SELECT pts, pts_count, date_ms, event_type, payload_json
                    FROM pts_updates
                    WHERE chat_id = ?1 AND pts > ?2
                    ORDER BY pts ASC
                    LIMIT ?3
                    "#,
                )
                .map_err(|e| TelegramError::Database(e.to_string()))?;

            let rows = stmt
                .query_map(
                    params![req.chat_id.0, req.pts as i64, limit as i64],
                    |row| {
                        let pts: i64 = row.get(0)?;
                        let pts_count: i64 = row.get(1)?;
                        let date_ms: i64 = row.get(2)?;
                        let _event_type: String = row.get(3)?;
                        let payload_json: String = row.get(4)?;
                        Ok((pts as u64, pts_count as u32, date_ms, payload_json))
                    },
                )
                .map_err(|e| TelegramError::Database(e.to_string()))?;

            let mut list = Vec::new();
            for r in rows {
                list.push(r.map_err(|e| TelegramError::Database(e.to_string()))?);
            }
            Ok(list)
        })?;

        let mut new_messages: Vec<MessageItem> = Vec::new();
        let mut other_updates: Vec<UpdateEvent> = Vec::new();
        let mut pts_updates: Vec<PtsUpdate> = Vec::new();
        let mut last_seen_pts = req.pts;

        for (pts, pts_count, date_ms, payload_json) in raw_rows {
            last_seen_pts = pts;
            let event: UpdateEvent = serde_json::from_str(&payload_json)
                .map_err(|e| TelegramError::Serialization(e.to_string()))?;

            if let Some(vid) = viewer_id {
                let maybe_mid = match &event {
                    UpdateEvent::NewMessage(msg) | UpdateEvent::EditMessage(msg) => Some(msg.id),
                    _ => None,
                };
                if let Some(mid) = maybe_mid {
                    if self
                        .db
                        .is_message_hidden_for_user(vid, req.chat_id, mid)
                        .unwrap_or(false)
                    {
                        continue;
                    }
                }
            }

            match &event {
                UpdateEvent::NewMessage(msg) => {
                    new_messages.push(msg.clone());
                }
                other => {
                    other_updates.push(other.clone());
                }
            }

            pts_updates.push(PtsUpdate {
                chat_id: req.chat_id,
                pts,
                pts_count,
                event,
                timestamp_ms: date_ms,
            });
        }

        let new_pts = last_seen_pts;
        let has_more = new_pts < current_pts;

        Ok(SyncGetDifferenceResponse {
            chat_id: req.chat_id,
            new_messages,
            other_updates,
            pts: new_pts,
            current_pts,
            updates: pts_updates,
            has_more,
            snapshot_required: false,
        })
    }
}
