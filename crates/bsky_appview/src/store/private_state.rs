//! Viewer-isolated private state storage: mutes, bookmarks, drafts, notifications, and video jobs.

use chrono::Utc;
use rusqlite::{OptionalExtension, params};

use atproto_core::cid::CidV1;
use atproto_core::encoding::uuid_v4_string;
use atproto_core::lexicon::app_bsky::draft::Draft;
use atproto_core::repo::BlobRef;
use atproto_core::syntax::{AtUri, Datetime, Did};

use crate::error::{AppViewError, AppViewResult};
use crate::store::{
    AppViewStore, BookmarkRow, DraftRow, MuteActorRow, NotificationRow, VideoJobRow,
    format_time_cursor, parse_time_cursor,
};

impl AppViewStore {
    // -----------------------------------------------------------------------
    // Private Mutes (unilateral, strictly per-viewer)
    // -----------------------------------------------------------------------

    pub fn mute_actor(
        &self,
        viewer: &Did,
        target: &Did,
        only_reposts: bool,
        only_quoteposts: bool,
    ) -> AppViewResult<()> {
        let now = Datetime::now().to_string();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO mutes_actor (viewer_did, target_did, only_reposts, only_quoteposts, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(viewer_did, target_did) DO UPDATE SET
                   only_reposts = excluded.only_reposts,
                   only_quoteposts = excluded.only_quoteposts,
                   created_at = excluded.created_at",
                params![
                    viewer.as_str(),
                    target.as_str(),
                    i64::from(only_reposts),
                    i64::from(only_quoteposts),
                    now
                ],
            )?;
            Ok(())
        })
    }

    pub fn unmute_actor(&self, viewer: &Did, target: &Did) -> AppViewResult<()> {
        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM mutes_actor WHERE viewer_did = ?1 AND target_did = ?2",
                params![viewer.as_str(), target.as_str()],
            )?;
            Ok(())
        })
    }

    pub fn get_actor_mute(&self, viewer: &Did, target: &Did) -> AppViewResult<Option<MuteActorRow>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT viewer_did, target_did, only_reposts, only_quoteposts, created_at
                 FROM mutes_actor WHERE viewer_did = ?1 AND target_did = ?2",
                params![viewer.as_str(), target.as_str()],
                |row| {
                    Ok(MuteActorRow {
                        viewer_did: row.get(0)?,
                        target_did: row.get(1)?,
                        only_reposts: row.get::<_, i64>(2)? != 0,
                        only_quoteposts: row.get::<_, i64>(3)? != 0,
                        created_at: row.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(AppViewError::from)
        })
    }

    pub fn list_muted_actors(
        &self,
        viewer: &Did,
        limit: usize,
        cursor: Option<&str>,
    ) -> AppViewResult<(Vec<String>, Option<String>)> {
        let parsed = parse_time_cursor(cursor)?;
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT target_did, created_at FROM mutes_actor
                 WHERE viewer_did = ?1
                 ORDER BY created_at DESC, target_did DESC",
            )?;
            let rows = stmt
                .query_map(params![viewer.as_str()], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let mut filtered: Vec<(i64, String)> = rows
                .into_iter()
                .map(|(did, ts)| {
                    let ms = Datetime::parse(&ts)
                        .map(|d| d.to_utc_chrono().timestamp_millis())
                        .unwrap_or(0);
                    (ms, did)
                })
                .filter(|(ms, did)| match &parsed {
                    Some((c_ms, c_key)) => (*ms < *c_ms) || (*ms == *c_ms && did.as_str() < c_key.as_str()),
                    None => true,
                })
                .collect();
            filtered.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
            let next_cursor = if filtered.len() > limit {
                filtered.truncate(limit);
                filtered.last().map(|(ms, did)| format_time_cursor(*ms, did))
            } else {
                None
            };
            Ok((filtered.into_iter().map(|(_, d)| d).collect(), next_cursor))
        })
    }

    pub fn mute_list(&self, viewer: &Did, list_uri: &AtUri) -> AppViewResult<()> {
        let now = Datetime::now().to_string();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO mutes_list (viewer_did, list_uri, created_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(viewer_did, list_uri) DO UPDATE SET created_at = excluded.created_at",
                params![viewer.as_str(), list_uri.as_str(), now],
            )?;
            Ok(())
        })
    }

    pub fn unmute_list(&self, viewer: &Did, list_uri: &AtUri) -> AppViewResult<()> {
        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM mutes_list WHERE viewer_did = ?1 AND list_uri = ?2",
                params![viewer.as_str(), list_uri.as_str()],
            )?;
            Ok(())
        })
    }

    pub fn is_list_muted(&self, viewer: &Did, list_uri: &str) -> AppViewResult<bool> {
        self.with_conn(|conn| {
            let exists: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM mutes_list WHERE viewer_did = ?1 AND list_uri = ?2 LIMIT 1",
                    params![viewer.as_str(), list_uri],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(exists.is_some())
        })
    }

    /// Returns the first muted list URI containing `target_did` for `viewer`, if any.
    pub fn find_muted_list_for_actor(
        &self,
        viewer: &Did,
        target: &Did,
    ) -> AppViewResult<Option<String>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT ml.list_uri
                 FROM mutes_list ml
                 INNER JOIN list_items li ON li.list_uri = ml.list_uri
                 WHERE ml.viewer_did = ?1 AND li.subject_did = ?2
                 LIMIT 1",
                params![viewer.as_str(), target.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(AppViewError::from)
        })
    }

    pub fn list_muted_lists(
        &self,
        viewer: &Did,
        limit: usize,
        cursor: Option<&str>,
    ) -> AppViewResult<(Vec<String>, Option<String>)> {
        let parsed = parse_time_cursor(cursor)?;
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT list_uri, created_at FROM mutes_list
                 WHERE viewer_did = ?1
                 ORDER BY created_at DESC, list_uri DESC",
            )?;
            let rows = stmt
                .query_map(params![viewer.as_str()], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let mut items: Vec<(i64, String)> = rows
                .into_iter()
                .map(|(uri, ts)| {
                    let ms = Datetime::parse(&ts)
                        .map(|d| d.to_utc_chrono().timestamp_millis())
                        .unwrap_or(0);
                    (ms, uri)
                })
                .filter(|(ms, uri)| match &parsed {
                    Some((c_ms, c_key)) => (*ms < *c_ms) || (*ms == *c_ms && uri.as_str() < c_key.as_str()),
                    None => true,
                })
                .collect();
            items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
            let next_cursor = if items.len() > limit {
                items.truncate(limit);
                items.last().map(|(ms, uri)| format_time_cursor(*ms, uri))
            } else {
                None
            };
            Ok((items.into_iter().map(|(_, u)| u).collect(), next_cursor))
        })
    }

    pub fn mute_thread(&self, viewer: &Did, root_uri: &AtUri) -> AppViewResult<()> {
        let now = Datetime::now().to_string();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO mutes_thread (viewer_did, root_uri, created_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(viewer_did, root_uri) DO UPDATE SET created_at = excluded.created_at",
                params![viewer.as_str(), root_uri.as_str(), now],
            )?;
            Ok(())
        })
    }

    pub fn unmute_thread(&self, viewer: &Did, root_uri: &AtUri) -> AppViewResult<()> {
        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM mutes_thread WHERE viewer_did = ?1 AND root_uri = ?2",
                params![viewer.as_str(), root_uri.as_str()],
            )?;
            Ok(())
        })
    }

    pub fn is_thread_muted(&self, viewer: &Did, root_uri: &str) -> AppViewResult<bool> {
        self.with_conn(|conn| {
            let exists: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM mutes_thread WHERE viewer_did = ?1 AND root_uri = ?2 LIMIT 1",
                    params![viewer.as_str(), root_uri],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(exists.is_some())
        })
    }

    // -----------------------------------------------------------------------
    // Private Bookmarks (strictly per-viewer, zero-underflow bookmark_count)
    // -----------------------------------------------------------------------

    pub fn create_bookmark(&self, viewer: &Did, uri: &AtUri, cid: &CidV1) -> AppViewResult<()> {
        let now = Utc::now();
        let now_iso = Datetime::from_utc(now).to_string();
        let now_ms = now.timestamp_millis();
        self.with_conn(|conn| {
            let tx = conn.transaction()?;
            let existed: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM bookmarks WHERE viewer_did = ?1 AND post_uri = ?2",
                    params![viewer.as_str(), uri.as_str()],
                    |row| row.get(0),
                )
                .optional()?;
            tx.execute(
                "INSERT INTO bookmarks (viewer_did, post_uri, post_cid, created_at, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(viewer_did, post_uri) DO UPDATE SET
                   post_cid = excluded.post_cid,
                   created_at = excluded.created_at,
                   created_at_ms = excluded.created_at_ms",
                params![viewer.as_str(), uri.as_str(), cid.to_string(), now_iso, now_ms],
            )?;
            if existed.is_none() {
                tx.execute(
                    "UPDATE posts SET bookmark_count = bookmark_count + 1 WHERE uri = ?1",
                    params![uri.as_str()],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub fn delete_bookmark(&self, viewer: &Did, uri: &AtUri) -> AppViewResult<()> {
        self.with_conn(|conn| {
            let tx = conn.transaction()?;
            let deleted = tx.execute(
                "DELETE FROM bookmarks WHERE viewer_did = ?1 AND post_uri = ?2",
                params![viewer.as_str(), uri.as_str()],
            )?;
            if deleted > 0 {
                tx.execute(
                    "UPDATE posts SET bookmark_count = MAX(0, bookmark_count - 1) WHERE uri = ?1",
                    params![uri.as_str()],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub fn is_bookmarked(&self, viewer: &Did, post_uri: &str) -> AppViewResult<bool> {
        self.with_conn(|conn| {
            let exists: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM bookmarks WHERE viewer_did = ?1 AND post_uri = ?2 LIMIT 1",
                    params![viewer.as_str(), post_uri],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(exists.is_some())
        })
    }

    pub fn get_bookmarks(
        &self,
        viewer: &Did,
        limit: usize,
        cursor: Option<&str>,
    ) -> AppViewResult<(Vec<BookmarkRow>, Option<String>)> {
        let parsed = parse_time_cursor(cursor)?;
        self.with_conn(|conn| {
            let mut rows = Vec::new();
            let fetch = (limit + 1) as i64;
            if let Some((c_ms, c_uri)) = parsed {
                let mut stmt = conn.prepare(
                    "SELECT viewer_did, post_uri, post_cid, created_at, created_at_ms
                     FROM bookmarks
                     WHERE viewer_did = ?1
                       AND (created_at_ms < ?2 OR (created_at_ms = ?2 AND post_uri < ?3))
                     ORDER BY created_at_ms DESC, post_uri DESC
                     LIMIT ?4",
                )?;
                let mapped = stmt.query_map(params![viewer.as_str(), c_ms, c_uri, fetch], map_bookmark_row)?;
                for r in mapped {
                    rows.push(r?);
                }
            } else {
                let mut stmt = conn.prepare(
                    "SELECT viewer_did, post_uri, post_cid, created_at, created_at_ms
                     FROM bookmarks
                     WHERE viewer_did = ?1
                     ORDER BY created_at_ms DESC, post_uri DESC
                     LIMIT ?2",
                )?;
                let mapped = stmt.query_map(params![viewer.as_str(), fetch], map_bookmark_row)?;
                for r in mapped {
                    rows.push(r?);
                }
            }
            let next_cursor = if rows.len() > limit {
                rows.truncate(limit);
                rows.last()
                    .map(|r| format_time_cursor(r.created_at_ms, &r.post_uri))
            } else {
                None
            };
            Ok((rows, next_cursor))
        })
    }

    // -----------------------------------------------------------------------
    // Private Drafts (strictly per-viewer isolation)
    // -----------------------------------------------------------------------

    pub fn create_draft(&self, viewer: &Did, draft: &Draft) -> AppViewResult<String> {
        draft
            .validate()
            .map_err(|e| AppViewError::InvalidRequest(e.to_string()))?;
        let id = uuid_v4_string()?;
        let now = Utc::now();
        let now_iso = Datetime::from_utc(now).to_string();
        let now_ms = now.timestamp_millis();
        let json = serde_json::to_string(draft)?;
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO drafts (id, viewer_did, draft_json, created_at, updated_at, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![id, viewer.as_str(), json, now_iso, now_iso, now_ms],
            )?;
            Ok(id)
        })
    }

    pub fn update_draft(&self, viewer: &Did, id: &str, draft: &Draft) -> AppViewResult<()> {
        draft
            .validate()
            .map_err(|e| AppViewError::InvalidRequest(e.to_string()))?;
        let now = Utc::now();
        let now_iso = Datetime::from_utc(now).to_string();
        let now_ms = now.timestamp_millis();
        let json = serde_json::to_string(draft)?;
        self.with_conn(|conn| {
            let owner: Option<String> = conn
                .query_row("SELECT viewer_did FROM drafts WHERE id = ?1", params![id], |r| r.get(0))
                .optional()?;
            match owner {
                None => Err(AppViewError::NotFound(format!("draft '{id}' not found"))),
                Some(did) if did != viewer.as_str() => Err(AppViewError::Forbidden(
                    "cannot update another user's draft".to_owned(),
                )),
                Some(_) => {
                    conn.execute(
                        "UPDATE drafts SET draft_json = ?1, updated_at = ?2, updated_at_ms = ?3
                         WHERE id = ?4 AND viewer_did = ?5",
                        params![json, now_iso, now_ms, id, viewer.as_str()],
                    )?;
                    Ok(())
                }
            }
        })
    }

    pub fn delete_draft(&self, viewer: &Did, id: &str) -> AppViewResult<()> {
        self.with_conn(|conn| {
            let owner: Option<String> = conn
                .query_row("SELECT viewer_did FROM drafts WHERE id = ?1", params![id], |r| r.get(0))
                .optional()?;
            match owner {
                None => Err(AppViewError::NotFound(format!("draft '{id}' not found"))),
                Some(did) if did != viewer.as_str() => Err(AppViewError::Forbidden(
                    "cannot delete another user's draft".to_owned(),
                )),
                Some(_) => {
                    conn.execute(
                        "DELETE FROM drafts WHERE id = ?1 AND viewer_did = ?2",
                        params![id, viewer.as_str()],
                    )?;
                    Ok(())
                }
            }
        })
    }

    pub fn get_drafts(
        &self,
        viewer: &Did,
        limit: usize,
        cursor: Option<&str>,
    ) -> AppViewResult<(Vec<DraftRow>, Option<String>)> {
        let parsed = parse_time_cursor(cursor)?;
        self.with_conn(|conn| {
            let mut rows = Vec::new();
            let fetch = (limit + 1) as i64;
            if let Some((c_ms, c_id)) = parsed {
                let mut stmt = conn.prepare(
                    "SELECT id, viewer_did, draft_json, created_at, updated_at, updated_at_ms
                     FROM drafts
                     WHERE viewer_did = ?1
                       AND (updated_at_ms < ?2 OR (updated_at_ms = ?2 AND id < ?3))
                     ORDER BY updated_at_ms DESC, id DESC
                     LIMIT ?4",
                )?;
                let mapped = stmt.query_map(params![viewer.as_str(), c_ms, c_id, fetch], map_draft_row)?;
                for r in mapped {
                    rows.push(r?);
                }
            } else {
                let mut stmt = conn.prepare(
                    "SELECT id, viewer_did, draft_json, created_at, updated_at, updated_at_ms
                     FROM drafts
                     WHERE viewer_did = ?1
                     ORDER BY updated_at_ms DESC, id DESC
                     LIMIT ?2",
                )?;
                let mapped = stmt.query_map(params![viewer.as_str(), fetch], map_draft_row)?;
                for r in mapped {
                    rows.push(r?);
                }
            }
            let next_cursor = if rows.len() > limit {
                rows.truncate(limit);
                rows.last()
                    .map(|r| format_time_cursor(r.updated_at_ms, &r.id))
            } else {
                None
            };
            Ok((rows, next_cursor))
        })
    }

    // -----------------------------------------------------------------------
    // Notifications & Seen Watermark
    // -----------------------------------------------------------------------

    pub fn update_notification_seen(&self, viewer: &Did, seen_at: &Datetime) -> AppViewResult<()> {
        let base_ms = seen_at.to_utc_chrono().timestamp_millis();
        let now_ms = Utc::now().timestamp_millis();
        // Whole-second RFC 3339 timestamps (`...Z` or `....000Z`) truncate sub-second
        // milliseconds; advance within that second up to `now_ms` so notifications already
        // indexed in the same second are marked seen without pre-marking future ones.
        let seen_ms = if base_ms.rem_euclid(1000) == 0 {
            base_ms.saturating_add(999).min(now_ms.max(base_ms))
        } else {
            base_ms
        };
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO notification_seen (viewer_did, seen_at, seen_at_ms)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(viewer_did) DO UPDATE SET
                   seen_at = CASE WHEN excluded.seen_at_ms >= notification_seen.seen_at_ms THEN excluded.seen_at ELSE notification_seen.seen_at END,
                   seen_at_ms = MAX(notification_seen.seen_at_ms, excluded.seen_at_ms)",
                params![viewer.as_str(), seen_at.as_str(), seen_ms],
            )?;
            Ok(())
        })
    }

    pub fn get_notification_seen(&self, viewer: &Did) -> AppViewResult<Option<(Datetime, i64)>> {
        self.with_conn(|conn| {
            let row: Option<(String, i64)> = conn
                .query_row(
                    "SELECT seen_at, seen_at_ms FROM notification_seen WHERE viewer_did = ?1",
                    params![viewer.as_str()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            match row {
                None => Ok(None),
                Some((iso, ms)) => {
                    let dt = Datetime::parse(&iso).unwrap_or_else(|_| Datetime::now());
                    Ok(Some((dt, ms)))
                }
            }
        })
    }

    pub fn list_notifications(
        &self,
        viewer: &Did,
        reasons: &[String],
        limit: usize,
        cursor: Option<&str>,
    ) -> AppViewResult<(Vec<NotificationRow>, Option<String>)> {
        let parsed = parse_time_cursor(cursor)?;
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, recipient_did, uri, cid, author_did, reason, reason_subject, record_json, indexed_at, indexed_at_ms
                 FROM notifications
                 WHERE recipient_did = ?1
                 ORDER BY indexed_at_ms DESC, id DESC",
            )?;
            let all = stmt
                .query_map(params![viewer.as_str()], map_notif_row)?
                .collect::<Result<Vec<_>, _>>()?;
            let mut filtered: Vec<NotificationRow> = all
                .into_iter()
                .filter(|n| {
                    if !reasons.is_empty() && !reasons.iter().any(|r| r == &n.reason) {
                        return false;
                    }
                    if let Some((c_ms, c_id_str)) = &parsed {
                        let c_id = c_id_str.parse::<i64>().unwrap_or(i64::MAX);
                        return n.indexed_at_ms < *c_ms
                            || (n.indexed_at_ms == *c_ms && n.id < c_id);
                    }
                    true
                })
                .collect();
            let next_cursor = if filtered.len() > limit {
                filtered.truncate(limit);
                filtered
                    .last()
                    .map(|n| format_time_cursor(n.indexed_at_ms, &n.id.to_string()))
            } else {
                None
            };
            Ok((filtered, next_cursor))
        })
    }

    pub fn list_unread_notifications(
        &self,
        viewer: &Did,
        seen_at_ms_override: Option<i64>,
    ) -> AppViewResult<Vec<NotificationRow>> {
        let seen_ms = match seen_at_ms_override {
            Some(ms) => ms,
            None => self
                .get_notification_seen(viewer)?
                .map(|(_, ms)| ms)
                .unwrap_or(i64::MIN),
        };
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, recipient_did, uri, cid, author_did, reason, reason_subject, record_json, indexed_at, indexed_at_ms
                 FROM notifications
                 WHERE recipient_did = ?1 AND indexed_at_ms > ?2
                 ORDER BY indexed_at_ms DESC, id DESC",
            )?;
            let rows = stmt
                .query_map(params![viewer.as_str(), seen_ms], map_notif_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    pub fn count_unread_notifications(
        &self,
        viewer: &Did,
        seen_at_ms_override: Option<i64>,
    ) -> AppViewResult<u64> {
        let seen_ms = match seen_at_ms_override {
            Some(ms) => ms,
            None => self
                .get_notification_seen(viewer)?
                .map(|(_, ms)| ms)
                .unwrap_or(i64::MIN),
        };
        self.with_conn(|conn| {
            let cnt: i64 = conn.query_row(
                "SELECT COUNT(*) FROM notifications WHERE recipient_did = ?1 AND indexed_at_ms > ?2",
                params![viewer.as_str(), seen_ms],
                |r| r.get(0),
            )?;
            Ok(cnt.max(0) as u64)
        })
    }

    // -----------------------------------------------------------------------
    // Video Jobs (`app.bsky.video.*`)
    // -----------------------------------------------------------------------

    pub fn create_completed_video_job(
        &self,
        viewer: &Did,
        blob: &BlobRef,
        size_bytes: u64,
    ) -> AppViewResult<VideoJobRow> {
        let job_id = format!("vid-{}", uuid_v4_string()?);
        let now = Utc::now();
        let now_iso = Datetime::from_utc(now).to_string();
        let now_ms = now.timestamp_millis();
        let blob_json = serde_json::to_string(blob)?;
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO video_jobs (job_id, viewer_did, state, progress, blob_json, error, message, size_bytes, created_at, created_at_ms)
                 VALUES (?1, ?2, 'JOB_STATE_COMPLETED', 100, ?3, NULL, 'Video processed', ?4, ?5, ?6)",
                params![job_id, viewer.as_str(), blob_json, size_bytes as i64, now_iso, now_ms],
            )?;
            Ok(VideoJobRow {
                job_id,
                viewer_did: viewer.to_string(),
                state: "JOB_STATE_COMPLETED".to_owned(),
                progress: 100,
                blob_json: Some(blob_json),
                error: None,
                message: Some("Video processed".to_owned()),
                size_bytes: size_bytes as i64,
                created_at: now_iso,
                created_at_ms: now_ms,
            })
        })
    }

    pub fn get_video_job(&self, job_id: &str) -> AppViewResult<Option<VideoJobRow>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT job_id, viewer_did, state, progress, blob_json, error, message, size_bytes, created_at, created_at_ms
                 FROM video_jobs WHERE job_id = ?1",
                params![job_id],
                |r| {
                    Ok(VideoJobRow {
                        job_id: r.get(0)?,
                        viewer_did: r.get(1)?,
                        state: r.get(2)?,
                        progress: r.get::<_, i64>(3)?.max(0) as u32,
                        blob_json: r.get(4)?,
                        error: r.get(5)?,
                        message: r.get(6)?,
                        size_bytes: r.get(7)?,
                        created_at: r.get(8)?,
                        created_at_ms: r.get(9)?,
                    })
                },
            )
            .optional()
            .map_err(AppViewError::from)
        })
    }

    pub fn daily_video_usage(&self, viewer: &Did) -> AppViewResult<(u64, u64)> {
        let cutoff = Utc::now().timestamp_millis().saturating_sub(86_400_000);
        self.with_conn(|conn| {
            let (cnt, bytes): (i64, i64) = conn.query_row(
                "SELECT COUNT(*), COALESCE(SUM(size_bytes), 0)
                 FROM video_jobs WHERE viewer_did = ?1 AND created_at_ms >= ?2",
                params![viewer.as_str(), cutoff],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok((cnt.max(0) as u64, bytes.max(0) as u64))
        })
    }
}

fn map_bookmark_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<BookmarkRow> {
    Ok(BookmarkRow {
        viewer_did: r.get(0)?,
        post_uri: r.get(1)?,
        post_cid: r.get(2)?,
        created_at: r.get(3)?,
        created_at_ms: r.get(4)?,
    })
}

fn map_draft_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<DraftRow> {
    Ok(DraftRow {
        id: r.get(0)?,
        viewer_did: r.get(1)?,
        draft_json: r.get(2)?,
        created_at: r.get(3)?,
        updated_at: r.get(4)?,
        updated_at_ms: r.get(5)?,
    })
}

fn map_notif_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<NotificationRow> {
    Ok(NotificationRow {
        id: r.get(0)?,
        recipient_did: r.get(1)?,
        uri: r.get(2)?,
        cid: r.get(3)?,
        author_did: r.get(4)?,
        reason: r.get(5)?,
        reason_subject: r.get(6)?,
        record_json: r.get(7)?,
        indexed_at: r.get(8)?,
        indexed_at_ms: r.get(9)?,
    })
}
