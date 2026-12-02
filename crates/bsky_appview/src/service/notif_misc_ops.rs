//! Notifications, Bookmarks, Drafts, Labeler Services, Unspecced, and Video operations on [`AppViewService`].

use std::collections::{HashMap, HashSet};

use chrono::Utc;

use atproto_core::cid::CidV1;
use atproto_core::lexicon::app_bsky::bookmark::{
    CreateBookmarkInput, DeleteBookmarkInput, GetBookmarksOutput,
};
use atproto_core::lexicon::app_bsky::draft::{Draft, DraftView, GetDraftsOutput};
use atproto_core::lexicon::app_bsky::labeler::{LabelerView, LabelerViewDetailed};
use atproto_core::lexicon::app_bsky::notification::{
    GetUnreadCountOutput, GroupedNotification, ListNotificationsOutput, Notification,
};
use atproto_core::lexicon::app_bsky::unspecced::{
    GetConfigOutput, GetTrendsOutput, TrendView, TrendingTopic,
};
use atproto_core::lexicon::app_bsky::video::{GetJobStatusOutput, JobStatus, UploadLimits};
use atproto_core::repo::BlobRef;
use atproto_core::syntax::{AtUri, Datetime, Did};
use bsky_ozone::default_labeler_policies;

use crate::error::{AppViewError, AppViewResult};
use crate::labelers::AcceptedLabeler;
use crate::service::AppViewService;
use crate::store::parse_offset_cursor;
use crate::trending::{TrendingEngine, WINDOW_24H_MS};
use crate::types::{
    CreateDraftInput, CreateDraftOutput, DeleteDraftInput, GetGroupedNotificationsOutput,
    GetPopularFeedGeneratorsOutput, GetServicesOutput, GetTaggedSuggestionsOutput,
    GetTrendingTopicsOutput, LabelerServiceViewUnion, TaggedSuggestion, UpdateDraftInput,
};

const MAX_DAILY_VIDEO_UPLOADS: u64 = 25;
const MAX_DAILY_VIDEO_BYTES: u64 = 500 * 1024 * 1024;
const MAX_SINGLE_VIDEO_BYTES: usize = 100 * 1024 * 1024;

impl AppViewService {
    // -----------------------------------------------------------------------
    // Notifications (4 endpoints)
    // -----------------------------------------------------------------------

    pub async fn list_notifications(
        &self,
        viewer: &Did,
        reasons: &[String],
        limit: Option<i64>,
        cursor: Option<&str>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<ListNotificationsOutput> {
        let limit = Self::validate_limit(limit, 50, 100)?;
        let seen_pair = self.inner.store.get_notification_seen(viewer)?;
        let seen_ms = seen_pair.as_ref().map(|(_, ms)| *ms).unwrap_or(i64::MIN);
        let (rows, next_cursor) = self
            .inner
            .store
            .list_notifications(viewer, reasons, limit, cursor)?;
        let subjects: Vec<String> = rows
            .iter()
            .flat_map(|r| {
                let mut v = vec![r.uri.clone(), r.author_did.clone()];
                if let Some(ref subj) = r.reason_subject {
                    v.push(subj.clone());
                }
                v
            })
            .collect();
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let ctx = self.hydration_ctx(Some(viewer), &label_ctx);

        let mut notifications = Vec::new();
        for row in &rows {
            if let Some(n) = ctx.hydrate_notification(row, seen_ms)? {
                notifications.push(n);
            }
        }
        Ok(ListNotificationsOutput {
            cursor: next_cursor,
            notifications,
            priority: Some(false),
            seen_at: seen_pair.map(|(dt, _)| dt),
        })
    }

    pub async fn get_grouped_notifications(
        &self,
        viewer: &Did,
        reasons: &[String],
        limit: Option<i64>,
        cursor: Option<&str>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetGroupedNotificationsOutput> {
        let flat = self
            .list_notifications(viewer, reasons, limit, cursor, accepted_labelers)
            .await?;

        let mut order: Vec<String> = Vec::new();
        let mut buckets: HashMap<String, Vec<Notification>> = HashMap::new();
        for notif in flat.notifications {
            let groupable = matches!(
                notif.reason.as_str(),
                "like" | "repost" | "follow" | "like-via-repost" | "repost-via-repost"
            );
            let key = if groupable {
                format!(
                    "{}::{}",
                    notif.reason.as_str(),
                    notif
                        .reason_subject
                        .as_ref()
                        .map(|u| u.as_str())
                        .unwrap_or("actor")
                )
            } else {
                format!("{}::{}", notif.reason.as_str(), notif.uri)
            };
            if !buckets.contains_key(&key) {
                order.push(key.clone());
            }
            buckets.entry(key).or_default().push(notif);
        }

        let mut grouped = Vec::with_capacity(order.len());
        for key in order {
            if let Some(items) = buckets.remove(&key)
                && let Some(first) = items.first()
            {
                let is_read = items.iter().all(|n| n.is_read);
                grouped.push(GroupedNotification {
                    key,
                    reason: first.reason.clone(),
                    reason_subject: first.reason_subject.clone(),
                    indexed_at: first.indexed_at.clone(),
                    notifications: items,
                    is_read,
                });
            }
        }
        Ok(GetGroupedNotificationsOutput {
            cursor: flat.cursor,
            notifications: grouped,
            priority: flat.priority,
            seen_at: flat.seen_at,
        })
    }

    pub async fn get_unread_count(
        &self,
        viewer: &Did,
        seen_at: Option<&str>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetUnreadCountOutput> {
        let override_ms = match seen_at.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => {
                let dt = Datetime::parse(raw).map_err(|_| {
                    AppViewError::InvalidRequest(format!("invalid seenAt RFC3339 '{raw}'"))
                })?;
                let base_ms = dt.to_utc_chrono().timestamp_millis();
                let now_ms = Utc::now().timestamp_millis();
                let clamped_ms = if base_ms.rem_euclid(1000) == 0 {
                    base_ms.saturating_add(999).min(now_ms.max(base_ms))
                } else {
                    base_ms
                };
                Some(clamped_ms)
            }
            None => None,
        };
        let rows = self
            .inner
            .store
            .list_unread_notifications(viewer, override_ms)?;
        if rows.is_empty() {
            return Ok(GetUnreadCountOutput { count: 0 });
        }
        let subjects: Vec<String> = rows
            .iter()
            .flat_map(|r| {
                let mut v = vec![r.uri.clone(), r.author_did.clone()];
                if let Some(ref subj) = r.reason_subject {
                    v.push(subj.clone());
                }
                v
            })
            .collect();
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let mut count: u64 = 0;
        for row in &rows {
            if label_ctx.is_redacted(&row.uri)
                || label_ctx.is_redacted(&row.author_did)
                || row
                    .reason_subject
                    .as_deref()
                    .is_some_and(|s| label_ctx.is_redacted(s))
            {
                continue;
            }
            if crate::safety::resolve_block_status(&self.inner.store, viewer, &row.author_did)?
                .is_blocked()
            {
                continue;
            }
            if let Ok(author_did) = Did::parse(&row.author_did)
                && crate::safety::resolve_mute_status(&self.inner.store, viewer, &author_did)?
                    .is_muted_any()
            {
                continue;
            }
            if let Some(ref subj) = row.reason_subject {
                let root = self
                    .inner
                    .store
                    .get_post(subj)?
                    .and_then(|p| p.reply_root_uri)
                    .unwrap_or_else(|| subj.clone());
                if self.inner.store.is_thread_muted(viewer, &root)? {
                    continue;
                }
            }
            count += 1;
        }
        Ok(GetUnreadCountOutput { count })
    }

    pub fn update_seen(&self, viewer: &Did, seen_at_raw: &str) -> AppViewResult<()> {
        let dt = Datetime::parse(seen_at_raw).map_err(|_| {
            AppViewError::InvalidRequest(format!("invalid seenAt RFC3339 '{seen_at_raw}'"))
        })?;
        self.inner.store.update_notification_seen(viewer, &dt)
    }

    // -----------------------------------------------------------------------
    // Bookmarks (3 endpoints)
    // -----------------------------------------------------------------------

    pub fn create_bookmark(&self, viewer: &Did, input: &CreateBookmarkInput) -> AppViewResult<()> {
        self.inner
            .store
            .create_bookmark(viewer, &input.uri, &input.cid)
    }

    pub fn delete_bookmark(&self, viewer: &Did, input: &DeleteBookmarkInput) -> AppViewResult<()> {
        self.inner.store.delete_bookmark(viewer, &input.uri)
    }

    pub async fn get_bookmarks(
        &self,
        viewer: &Did,
        limit: Option<i64>,
        cursor: Option<&str>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetBookmarksOutput> {
        let limit = Self::validate_limit(limit, 50, 100)?;
        let (rows, next_cursor) = self.inner.store.get_bookmarks(viewer, limit, cursor)?;
        let post_uris: Vec<String> = rows.iter().map(|r| r.post_uri.clone()).collect();
        let subjects = self.collect_post_label_subjects(&post_uris)?;
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let ctx = self.hydration_ctx(Some(viewer), &label_ctx);

        let mut bookmarks = Vec::with_capacity(rows.len());
        for row in &rows {
            bookmarks.push(ctx.hydrate_bookmark(row)?);
        }
        Ok(GetBookmarksOutput {
            cursor: next_cursor,
            bookmarks,
        })
    }

    // -----------------------------------------------------------------------
    // Drafts (4 endpoints)
    // -----------------------------------------------------------------------

    pub fn create_draft(
        &self,
        viewer: &Did,
        input: &CreateDraftInput,
    ) -> AppViewResult<CreateDraftOutput> {
        let id = self.inner.store.create_draft(viewer, &input.draft)?;
        Ok(CreateDraftOutput { id })
    }

    pub fn update_draft(&self, viewer: &Did, input: &UpdateDraftInput) -> AppViewResult<()> {
        self.inner
            .store
            .update_draft(viewer, &input.draft.id, &input.draft.draft)
    }

    pub fn delete_draft(&self, viewer: &Did, input: &DeleteDraftInput) -> AppViewResult<()> {
        self.inner.store.delete_draft(viewer, &input.id)
    }

    pub fn get_drafts(
        &self,
        viewer: &Did,
        limit: Option<i64>,
        cursor: Option<&str>,
    ) -> AppViewResult<GetDraftsOutput> {
        let limit = Self::validate_limit(limit, 50, 100)?;
        let (rows, next_cursor) = self.inner.store.get_drafts(viewer, limit, cursor)?;
        let mut drafts = Vec::with_capacity(rows.len());
        for r in rows {
            let draft: Draft = serde_json::from_str(&r.draft_json)?;
            let created_at = Datetime::parse(&r.created_at).unwrap_or_else(|_| Datetime::now());
            let updated_at = Datetime::parse(&r.updated_at).unwrap_or_else(|_| Datetime::now());
            drafts.push(DraftView {
                id: r.id,
                draft,
                created_at,
                updated_at,
            });
        }
        Ok(GetDraftsOutput {
            cursor: next_cursor,
            drafts,
        })
    }

    // -----------------------------------------------------------------------
    // Labeler Services (`app.bsky.labeler.getServices`)
    // -----------------------------------------------------------------------

    pub async fn get_labeler_services(
        &self,
        dids: &[Did],
        detailed: bool,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetServicesOutput> {
        if dids.is_empty() || dids.len() > 20 {
            return Err(AppViewError::InvalidRequest(format!(
                "dids count {} must be in 1..=20",
                dids.len()
            )));
        }
        let subjects: Vec<String> = dids.iter().map(ToString::to_string).collect();
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);

        let mut views = Vec::new();
        for did in dids {
            if let Some(row) = self.inner.store.get_labeler_service(did.as_str())? {
                views.push(ctx.hydrate_labeler_service(&row, detailed)?);
            } else if let Some(_ozone) = self.find_in_process_ozone(did) {
                let uri = AtUri::parse(&format!("at://{did}/app.bsky.labeler.service/self"))?;
                let cid = CidV1::cid_for_raw(uri.as_str().as_bytes());
                let creator = ctx.hydrate_profile_or_stub(did.as_str())?;
                let indexed_at = Datetime::now();
                if detailed {
                    views.push(LabelerServiceViewUnion::LabelerViewDetailed(Box::new(
                        LabelerViewDetailed {
                            uri,
                            cid,
                            creator,
                            policies: default_labeler_policies(),
                            like_count: Some(0),
                            viewer: None,
                            indexed_at,
                            labels: Some(Vec::new()),
                            reason_types: None,
                            subject_types: Some(vec!["account".to_owned(), "record".to_owned()]),
                            subject_collections: None,
                        },
                    )));
                } else {
                    views.push(LabelerServiceViewUnion::LabelerView(Box::new(LabelerView {
                        uri,
                        cid,
                        creator,
                        like_count: Some(0),
                        viewer: None,
                        indexed_at,
                        labels: Some(Vec::new()),
                    })));
                }
            }
        }
        Ok(GetServicesOutput { views })
    }

    // -----------------------------------------------------------------------
    // Unspecced (5 endpoints)
    // -----------------------------------------------------------------------

    pub async fn get_trends(
        &self,
        limit: Option<i64>,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetTrendsOutput> {
        let limit = Self::validate_limit(limit, 10, 25)?;
        let now_ms = Utc::now().timestamp_millis();
        let samples = self
            .inner
            .store
            .load_trending_samples(now_ms.saturating_sub(WINDOW_24H_MS))?;
        let computed = TrendingEngine::compute(&samples, now_ms, limit);

        let actor_dids: Vec<String> = computed
            .iter()
            .flat_map(|t| t.actors.iter().map(ToString::to_string))
            .collect();
        let label_ctx = self.build_label_context(accepted_labelers, &actor_dids).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);

        let mut trends = Vec::with_capacity(computed.len());
        for item in computed {
            let mut actors = Vec::new();
            for d in &item.actors {
                actors.push(ctx.hydrate_profile_basic_or_stub(d.as_str())?);
            }
            trends.push(TrendView {
                topic: item.topic.clone(),
                display_name: format!("#{}", item.display_name),
                link: format!("/search?q=%23{}", item.topic),
                started_at: item.started_at,
                post_count: item.post_count,
                status: if item.is_hot {
                    Some("hot".to_owned())
                } else {
                    None
                },
                category: Some("community".to_owned()),
                actors,
            });
        }
        Ok(GetTrendsOutput { trends })
    }

    pub fn get_trending_topics(
        &self,
        limit: Option<i64>,
    ) -> AppViewResult<GetTrendingTopicsOutput> {
        let limit = Self::validate_limit(limit, 10, 25)?;
        let now_ms = Utc::now().timestamp_millis();
        let samples = self
            .inner
            .store
            .load_trending_samples(now_ms.saturating_sub(WINDOW_24H_MS))?;
        let computed = TrendingEngine::compute(&samples, now_ms, limit);
        let topics: Vec<TrendingTopic> = computed
            .into_iter()
            .map(|t| TrendingTopic {
                topic: t.topic.clone(),
                display_name: Some(format!("#{}", t.display_name)),
                description: Some(format!("{} posts in the last 24h", t.post_count)),
                link: format!("/search?q=%23{}", t.topic),
            })
            .collect();
        Ok(GetTrendingTopicsOutput {
            topics,
            suggested: Some(Vec::new()),
        })
    }

    pub async fn get_popular_feed_generators(
        &self,
        query: Option<&str>,
        limit: Option<i64>,
        cursor: Option<&str>,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetPopularFeedGeneratorsOutput> {
        let limit = Self::validate_limit(limit, 50, 100)?;
        let offset = parse_offset_cursor(cursor)?;

        let mut rows = if let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) {
            let uris = self.inner.search.search_feed_generators(q, limit + 1, offset)?;
            let mut found = Vec::new();
            for u in uris {
                if let Some(r) = self.inner.store.get_feed_generator(&u)? {
                    found.push(r);
                }
            }
            found
        } else {
            let mut pop = self
                .inner
                .store
                .list_popular_feed_generators(limit + 1, offset)?;
            if offset == 0 {
                let existing: HashSet<String> = pop.iter().map(|r| r.uri.clone()).collect();
                for b in self.fallback_builtin_generators() {
                    if !existing.contains(&b.uri) {
                        pop.push(b);
                    }
                }
            }
            pop
        };

        let next_cursor = if rows.len() > limit {
            rows.truncate(limit);
            Some((offset + rows.len()).to_string())
        } else {
            None
        };
        let subjects: Vec<String> = rows
            .iter()
            .flat_map(|r| [r.uri.clone(), r.creator_did.clone()])
            .collect();
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);
        let mut feeds = Vec::with_capacity(rows.len());
        for r in &rows {
            feeds.push(ctx.hydrate_generator(r)?);
        }
        Ok(GetPopularFeedGeneratorsOutput {
            cursor: next_cursor,
            feeds,
        })
    }

    pub fn get_tagged_suggestions(&self) -> AppViewResult<GetTaggedSuggestionsOutput> {
        let mut suggestions = Vec::new();
        for fg in self.inner.store.list_popular_feed_generators(10, 0)? {
            suggestions.push(TaggedSuggestion {
                tag: "feeds".to_owned(),
                subject_type: "feed".to_owned(),
                subject: fg.uri,
            });
        }
        for actor in self.inner.store.list_actors_by_popularity(10, 0)? {
            suggestions.push(TaggedSuggestion {
                tag: if actor.is_bot { "ai-bots" } else { "community" }.to_owned(),
                subject_type: "user".to_owned(),
                subject: actor.did,
            });
        }
        Ok(GetTaggedSuggestionsOutput { suggestions })
    }

    pub fn get_config(&self) -> GetConfigOutput {
        GetConfigOutput {
            check_email_confirmed: Some(false),
            live_now: Some(Vec::new()),
        }
    }

    // -----------------------------------------------------------------------
    // Video (`app.bsky.video.*` — 3 endpoints)
    // -----------------------------------------------------------------------

    pub fn upload_video(
        &self,
        viewer: &Did,
        mime_type: &str,
        bytes: Vec<u8>,
    ) -> AppViewResult<GetJobStatusOutput> {
        if bytes.is_empty() {
            return Err(AppViewError::InvalidRequest(
                "video upload body must not be empty".to_owned(),
            ));
        }
        if bytes.len() > MAX_SINGLE_VIDEO_BYTES {
            return Err(AppViewError::InvalidRequest(format!(
                "video upload size {} exceeds max {} bytes",
                bytes.len(),
                MAX_SINGLE_VIDEO_BYTES
            )));
        }
        let (used_videos, used_bytes) = self.inner.store.daily_video_usage(viewer)?;
        if used_videos >= MAX_DAILY_VIDEO_UPLOADS
            || used_bytes.saturating_add(bytes.len() as u64) > MAX_DAILY_VIDEO_BYTES
        {
            return Err(AppViewError::InvalidRequest(
                "daily video upload limit exceeded".to_owned(),
            ));
        }
        let mime = if mime_type.trim().is_empty() {
            "video/mp4"
        } else {
            mime_type.trim()
        };
        let size = bytes.len() as u64;
        let blob = BlobRef::from_bytes(&bytes, mime)?;
        self.inner
            .memory_blobs
            .insert(viewer.clone(), blob.ref_cid.clone(), mime, bytes);
        let row = self
            .inner
            .store
            .create_completed_video_job(viewer, &blob, size)?;
        Ok(GetJobStatusOutput {
            job_status: JobStatus {
                job_id: row.job_id,
                did: viewer.clone(),
                state: row.state,
                progress: Some(row.progress),
                blob: Some(blob),
                error: row.error,
                message: row.message,
            },
        })
    }

    pub fn get_video_job_status(&self, job_id: &str) -> AppViewResult<GetJobStatusOutput> {
        if job_id.trim().is_empty() {
            return Err(AppViewError::InvalidRequest("jobId is required".to_owned()));
        }
        let row = self
            .inner
            .store
            .get_video_job(job_id)?
            .ok_or_else(|| AppViewError::NotFound(format!("video job '{job_id}' not found")))?;
        let did = Did::parse(&row.viewer_did)?;
        let blob: Option<BlobRef> = row
            .blob_json
            .as_deref()
            .and_then(|j| serde_json::from_str(j).ok());
        Ok(GetJobStatusOutput {
            job_status: JobStatus {
                job_id: row.job_id,
                did,
                state: row.state,
                progress: Some(row.progress),
                blob,
                error: row.error,
                message: row.message,
            },
        })
    }

    pub fn get_video_upload_limits(&self, viewer: &Did) -> AppViewResult<UploadLimits> {
        let (used_videos, used_bytes) = self.inner.store.daily_video_usage(viewer)?;
        let rem_videos = MAX_DAILY_VIDEO_UPLOADS.saturating_sub(used_videos);
        let rem_bytes = MAX_DAILY_VIDEO_BYTES.saturating_sub(used_bytes);
        let can_upload = rem_videos > 0 && rem_bytes > 0;
        Ok(UploadLimits {
            can_upload,
            remaining_daily_videos: Some(rem_videos),
            remaining_daily_bytes: Some(rem_bytes),
            message: if can_upload {
                None
            } else {
                Some("Daily upload quota reached".to_owned())
            },
            error: None,
        })
    }
}
