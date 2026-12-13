//! Post CRUD, operational signal ingestion, dismissal, engagement recording, bot identity sync,
//! and main-chat taste ingestion methods on [`FabushiFeedService`].

use chrono::Utc;
use uuid::Uuid;

use crate::feed::FabushiFeedService;
use crate::feed::author::{clean_opt_str, normalize_author_handle, sanitize_author_avatar_url};
use crate::feed::cards::{FeedIconKind, FeedSignalKind, sanitize_attachment_cards};
use crate::feed::generator::{sanitize_manual_links, sanitize_manual_preview_cards};
use crate::feed::pipeline::surface_eligible_operational_signals;
use crate::feed::quality::normalize_and_enrich_post;
use crate::feed::signals::{FeedSignalItem, contains_cjk};
use crate::feed::taste::apply_main_chat_signal;
use crate::feed::types::{
    CreateFeedPostInput, FeedAuthorIdentity, FeedEngagementKind, FeedError, FeedEvent,
    FeedMainChatTurn, FeedPost, FeedRankedItem, FeedTriggerKind, UpdateFeedPostPatch,
};

impl FabushiFeedService {
    /// Deterministically upserts `direct_surface_eligible` operational signals by `dedup_key`,
    /// emitting `FeedEvent::PostsChanged` for each newly created or updated alert while never
    /// resurrecting user-dismissed items or emitting identical duplicates.
    pub fn ingest_operational_signals(
        &self,
        signals: &[FeedSignalItem],
    ) -> Result<Vec<FeedPost>, String> {
        let now_ms = Utc::now().timestamp_millis();
        let brief_zh = self
            .store
            .get_brief()
            .map(|b| contains_cjk(&b.brief_text))
            .unwrap_or(false);
        let sig_zh = signals
            .iter()
            .any(|s| contains_cjk(&s.title) || contains_cjk(&s.summary));
        let prefers_zh = sig_zh || brief_zh;
        let driver_author = self
            .driver
            .read()
            .as_ref()
            .and_then(|d| d.author_identity());
        Ok(surface_eligible_operational_signals(
            &self.store,
            &self.events_tx,
            signals,
            driver_author.as_ref(),
            prefers_zh,
            now_ms,
        ))
    }

    /// Marks `post_id` as dismissed (`dismissed = true`), records negative taste feedback on its
    /// topics, prevents `dedup_key` resurrection, and emits `FeedEvent::PostDismissed`.
    pub fn dismiss_post(&self, post_id: &str) -> Result<Option<FeedPost>, String> {
        let now_ms = Utc::now().timestamp_millis();
        let Some(dismissed_post) = self
            .store
            .dismiss_post(post_id, now_ms)
            .map_err(|e| e.to_string())?
        else {
            return Ok(None);
        };
        let _ = self
            .store
            .record_engagement(post_id, FeedEngagementKind::Dismiss, None, now_ms);
        self.update_taste_from_engagement(
            &dismissed_post,
            FeedEngagementKind::Dismiss,
            None,
            now_ms,
        )
        .map_err(|e| e.to_string())?;
        self.mirror_engagement_to_user_profile(
            &dismissed_post,
            FeedEngagementKind::Dismiss,
            None,
            now_ms,
        );
        let _ = self.events_tx.send(FeedEvent::PostDismissed {
            post_id: dismissed_post.id.clone(),
        });
        let _ = self.events_tx.send(FeedEvent::PostsChanged {
            reason: "post_dismissed".to_string(),
            post_id: Some(dismissed_post.id.clone()),
        });
        Ok(Some(dismissed_post))
    }

    /// Creates a post directly (user or agent CRUD) with author, link, & attachment card sanitization.
    pub fn create_post(&self, input: CreateFeedPostInput) -> Result<FeedPost, FeedError> {
        let title = input.title.trim();
        let body = input.body.trim();
        if title.is_empty() || body.is_empty() {
            return Err(FeedError::InvalidArgument(
                "title and body must be non-empty".to_string(),
            ));
        }
        let now_ms = Utc::now().timestamp_millis();
        let zh = contains_cjk(title)
            || contains_cjk(body)
            || input.action_label.as_deref().is_some_and(contains_cjk);
        let signal_kind = input.signal_kind.unwrap_or_else(|| {
            if input.deadline_at_ms.is_some() {
                FeedSignalKind::Deadline
            } else {
                FeedSignalKind::DigestBriefing
            }
        });
        let severity = input.severity.unwrap_or_default();
        let raw_icon = clean_opt_str(input.icon.as_deref()).unwrap_or_default();
        let icon_kind = input
            .icon_kind
            .unwrap_or_else(|| FeedIconKind::infer_from_legacy_icon_and_kind(&raw_icon, signal_kind));
        let icon = if raw_icon.is_empty() {
            icon_kind.default_emoji().to_string()
        } else {
            raw_icon
        };
        let trigger_kind = input.trigger_kind.unwrap_or(FeedTriggerKind::UserCreated);
        let moment_origin = match trigger_kind {
            FeedTriggerKind::UserCreated => crate::feed::moments_types::FeedPostOrigin::Manual,
            _ => crate::feed::moments_types::FeedPostOrigin::EditorialCurated,
        };
        let mut post = FeedPost {
            id: format!("fpost_{}", Uuid::new_v4().simple()),
            title: title.to_string(),
            body: body.to_string(),
            icon,
            category: clean_opt_str(input.category.as_deref())
                .unwrap_or_else(|| "general".to_string()),
            why_shown: clean_opt_str(input.why_shown.as_deref()).unwrap_or_default(),
            source_links: sanitize_manual_links(input.source_links),
            preview_cards: sanitize_manual_preview_cards(input.preview_cards),
            action_kind: input.action_kind,
            action_label: String::new(),
            action_prompt: clean_opt_str(input.action_prompt.as_deref()),
            deadline_at_ms: input.deadline_at_ms.filter(|&ms| ms > 0),
            manual_rank: input.manual_rank,
            author_bot_id: input.author_bot_id.filter(|&id| id > 0),
            author_agent_id: clean_opt_str(input.author_agent_id.as_deref()),
            author_name: clean_opt_str(input.author_name.as_deref())
                .unwrap_or_else(|| "Fabushi".to_string()),
            author_handle: normalize_author_handle(input.author_handle.as_deref()),
            author_avatar_shape: clean_opt_str(input.author_avatar_shape.as_deref()),
            author_avatar_color: clean_opt_str(input.author_avatar_color.as_deref()),
            author_avatar_url: sanitize_author_avatar_url(input.author_avatar_url.as_deref()),
            moment_origin,
            trigger_kind,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            signal_kind,
            severity,
            icon_kind,
            attachment_cards: input.attachment_cards,
            source_origin: clean_opt_str(input.source_origin.as_deref()),
            dedup_key: clean_opt_str(input.dedup_key.as_deref()),
            dismissed: input.dismissed,
            target_chat_hint: clean_opt_str(input.target_chat_hint.as_deref()),
            ..Default::default()
        };
        normalize_and_enrich_post(&mut post, zh, None, now_ms);
        self.store.insert_post(&post)?;
        let _ = self.events_tx.send(FeedEvent::PostsChanged {
            reason: "post_created".to_string(),
            post_id: Some(post.id.clone()),
        });
        Ok(post)
    }

    /// Updates an existing feed post with link and attachment card sanitization.
    pub fn update_post(
        &self,
        post_id: &str,
        mut patch: UpdateFeedPostPatch,
    ) -> Result<FeedPost, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        if let Some(links) = patch.source_links.take() {
            patch.source_links = Some(sanitize_manual_links(links));
        }
        if let Some(cards) = patch.preview_cards.take() {
            patch.preview_cards = Some(sanitize_manual_preview_cards(cards));
        }
        if let Some(att) = patch.attachment_cards.take() {
            patch.attachment_cards = Some(sanitize_attachment_cards(att, None, now_ms));
        }
        let updated = self.store.update_post(post_id, &patch, now_ms)?;
        let _ = self.events_tx.send(FeedEvent::PostsChanged {
            reason: "post_updated".to_string(),
            post_id: Some(updated.id.clone()),
        });
        Ok(updated)
    }

    /// Soft-deletes a post and distills an avoid signal into the taste profile.
    pub fn delete_post(&self, post_id: &str, reason: Option<&str>) -> Result<bool, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        let Some(deleted_post) = self.store.soft_delete_post(post_id, now_ms)? else {
            return Ok(false);
        };
        let _ = self
            .store
            .record_engagement(post_id, FeedEngagementKind::Delete, reason, now_ms);
        self.update_taste_from_engagement(&deleted_post, FeedEngagementKind::Delete, reason, now_ms)?;
        self.mirror_engagement_to_user_profile(
            &deleted_post,
            FeedEngagementKind::Delete,
            reason,
            now_ms,
        );
        let _ = self.events_tx.send(FeedEvent::PostsChanged {
            reason: "post_deleted".to_string(),
            post_id: Some(post_id.to_string()),
        });
        Ok(true)
    }

    /// Reorders posts explicitly via `manual_rank` and returns the newly ranked list.
    pub fn reorder_posts(&self, ordered_post_ids: &[String]) -> Result<Vec<FeedRankedItem>, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        self.store.reorder_posts(ordered_post_ids, now_ms)?;
        let _ = self.events_tx.send(FeedEvent::PostsChanged {
            reason: "posts_reordered".to_string(),
            post_id: ordered_post_ids.first().cloned(),
        });
        self.list_ranked_posts_at(100, now_ms)
    }

    /// Moves a single post up (`delta < 0`) or down (`delta > 0`) in the current ranked order.
    pub fn move_post(&self, post_id: &str, delta: isize) -> Result<Vec<FeedRankedItem>, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        let ranked = self.list_ranked_posts_at(100, now_ms)?;
        let mut ids: Vec<String> = ranked
            .iter()
            .filter(|i| i.is_recent_bucket)
            .map(|i| i.post.id.clone())
            .collect();
        let Some(pos) = ids.iter().position(|id| id == post_id) else {
            return Err(FeedError::NotFound(post_id.to_string()));
        };
        let target = (pos as isize + delta).clamp(0, ids.len().saturating_sub(1) as isize) as usize;
        if target != pos {
            let item = ids.remove(pos);
            ids.insert(target, item);
            return self.reorder_posts(&ids);
        }
        Ok(ranked)
    }

    pub fn mark_read(&self, post_id: &str, is_read: bool) -> Result<FeedPost, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        let updated = self.store.set_post_read(post_id, is_read, now_ms)?;
        let kind = if is_read {
            FeedEngagementKind::Read
        } else {
            FeedEngagementKind::Unread
        };
        let _ = self.store.record_engagement(post_id, kind, None, now_ms);
        if is_read {
            let _ = self.update_taste_from_engagement(&updated, kind, None, now_ms);
            self.mirror_engagement_to_user_profile(&updated, kind, None, now_ms);
        }
        let _ = self.events_tx.send(FeedEvent::PostsChanged {
            reason: "post_read_toggled".to_string(),
            post_id: Some(updated.id.clone()),
        });
        Ok(updated)
    }

    pub fn mark_all_read(&self) -> Result<usize, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        let count = self.store.mark_all_read(now_ms)?;
        if count > 0 {
            let _ = self.events_tx.send(FeedEvent::PostsChanged {
                reason: "mark_all_read".to_string(),
                post_id: None,
            });
        }
        Ok(count)
    }

    /// Toggles like on a post, updates taste profile, and gently nudges adaptive schedule cadence.
    pub fn toggle_like(&self, post_id: &str) -> Result<FeedPost, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        let (updated, now_liked) = self.store.toggle_like(post_id, now_ms)?;
        let kind = if now_liked {
            FeedEngagementKind::Like
        } else {
            FeedEngagementKind::Unlike
        };
        self.finish_toggle_engagement(&updated, kind, "post_liked", now_ms)?;
        Ok(updated)
    }

    /// Toggles bookmark/save state on a post and updates taste profile.
    pub fn toggle_bookmark(&self, post_id: &str) -> Result<FeedPost, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        let (updated, now_saved) = self.store.toggle_bookmark(post_id, now_ms)?;
        let kind = if now_saved {
            FeedEngagementKind::Bookmark
        } else {
            FeedEngagementKind::Unbookmark
        };
        self.finish_toggle_engagement(&updated, kind, "post_bookmarked", now_ms)?;
        Ok(updated)
    }

    /// Toggles repost/boost state on a post, keeps `repost_count` in sync, and updates taste profile.
    pub fn toggle_repost(&self, post_id: &str) -> Result<FeedPost, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        let (updated, now_reposted) = self.store.toggle_repost(post_id, now_ms)?;
        let kind = if now_reposted {
            FeedEngagementKind::Repost
        } else {
            FeedEngagementKind::Unrepost
        };
        self.finish_toggle_engagement(&updated, kind, "post_reposted", now_ms)?;
        Ok(updated)
    }

    /// Propagates a Bot's renamed display name, handle, and avatar across active persisted posts.
    pub fn sync_author_bot_identity(
        &self,
        identity: &FeedAuthorIdentity,
        claim_unattributed_official: bool,
    ) -> Result<usize, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        let updated = self
            .store
            .sync_author_bot_identity(identity, claim_unattributed_official, now_ms)?;
        if updated > 0 {
            let _ = self.events_tx.send(FeedEvent::PostsChanged {
                reason: "bot_identity_synced".to_string(),
                post_id: None,
            });
        }
        Ok(updated)
    }

    /// Records a discussion engagement (`讨论`), marks the post read, increments `reply_count`,
    /// updates taste, and nudges cadence.
    pub fn record_discussion(&self, post_id: &str, note: Option<&str>) -> Result<FeedPost, FeedError> {
        self.record_positive_cta(post_id, FeedEngagementKind::Discuss, note)
    }

    /// Records an action engagement (`立即开始`), marks the post read, increments `reply_count`,
    /// updates taste, and nudges cadence.
    pub fn record_action(&self, post_id: &str, note: Option<&str>) -> Result<FeedPost, FeedError> {
        self.record_positive_cta(post_id, FeedEngagementKind::Act, note)
    }

    /// Distills a completed **main chat** turn into both the legacy Taste Profile and the
    /// multi-horizon `UserInterestProfile` (strictly ignoring side chats, threads, topics, and groups).
    pub fn ingest_main_chat_signal(&self, turn: FeedMainChatTurn) -> Result<bool, FeedError> {
        let mut profile = self.store.get_taste_profile()?;
        if !apply_main_chat_signal(&mut profile, &turn) {
            return Ok(false);
        }
        self.store.save_taste_profile(&profile)?;
        let mut chat_text = String::new();
        if let Some(ref title) = turn.thread_title {
            if !title.trim().is_empty() {
                chat_text.push_str(title.trim());
                chat_text.push(' ');
            }
        }
        chat_text.push_str(turn.user_message.trim());
        let topics = crate::feed::reco_embed::extract_interest_topics(&chat_text, &[], 6);
        if !topics.is_empty() {
            let sig = crate::feed::reco_profile::UserContentSignal {
                kind: crate::feed::reco_profile::UserContentSignalKind::UserChatIntent,
                post_id: None,
                author_id: turn.bot_id.clone(),
                archetype: None,
                text: chat_text,
                topics,
                weight_override: None,
                is_autonomous_post: false,
                occurred_at_ms: turn.occurred_at_ms,
            };
            let _ = self.store.record_user_content_signal(&sig);
        }
        let _ = self.events_tx.send(FeedEvent::TasteUpdated {
            activity_score: profile.activity_score,
        });
        self.nudge_adaptive_schedule(turn.occurred_at_ms);
        Ok(true)
    }

    fn finish_toggle_engagement(
        &self,
        updated: &FeedPost,
        kind: FeedEngagementKind,
        event_reason: &str,
        now_ms: i64,
    ) -> Result<(), FeedError> {
        let _ = self.store.record_engagement(&updated.id, kind, None, now_ms);
        self.update_taste_from_engagement(updated, kind, None, now_ms)?;
        self.mirror_engagement_to_user_profile(updated, kind, None, now_ms);
        self.nudge_adaptive_schedule(now_ms);
        let _ = self.events_tx.send(FeedEvent::PostsChanged {
            reason: event_reason.to_string(),
            post_id: Some(updated.id.clone()),
        });
        Ok(())
    }

    fn record_positive_cta(
        &self,
        post_id: &str,
        kind: FeedEngagementKind,
        note: Option<&str>,
    ) -> Result<FeedPost, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        let updated = self.store.increment_reply_count(post_id, now_ms)?;
        let _ = self.store.record_engagement(post_id, kind, note, now_ms);
        self.update_taste_from_engagement(&updated, kind, note, now_ms)?;
        self.mirror_engagement_to_user_profile(&updated, kind, note, now_ms);
        self.nudge_adaptive_schedule(now_ms);
        let _ = self.events_tx.send(FeedEvent::PostsChanged {
            reason: kind.as_str().to_string(),
            post_id: Some(updated.id.clone()),
        });
        Ok(updated)
    }

    /// Publishes or coalesces a proactive butler Moment onto a single living card.
    /// Rejects raw plumbing via `assess_internal_plumbing`, respects dismissals, coalesces
    /// updates on the same `dedup_key` within 24h (preserving likes/comments), audits to
    /// `autonomous_publish_audit`, and broadcasts `FeedEvent::PostsChanged`.
    pub fn upsert_butler_moment(
        &self,
        draft: crate::proactive::types::ButlerMomentDraft,
    ) -> Result<crate::proactive::types::ButlerMomentUpsertOutcome, FeedError> {
        use crate::feed::cards::canonical_action_label;
        use crate::feed::moments_service::{sanitize_moment_tags, sanitize_optional_media_ref};
        use crate::feed::moments_types::{
            FeedAuthorKind, FeedMomentMedia, FeedPostOrigin, MAX_MOMENT_BODY_CHARS,
            MAX_MOMENT_MEDIA_ITEMS, MAX_MOMENT_TITLE_CHARS,
        };
        use crate::feed::reco_plumbing::assess_internal_plumbing;
        use crate::feed::types::FeedActionKind;
        use crate::proactive::types::{ButlerMomentArchetype, ButlerMomentUpsertOutcome};

        const COALESCE_WINDOW_MS: i64 = 24 * 60 * 60 * 1_000;
        let now_ms = Utc::now().timestamp_millis();
        let title: String = draft.title.trim().chars().take(MAX_MOMENT_TITLE_CHARS).collect();
        let body: String = draft.body.trim().chars().take(MAX_MOMENT_BODY_CHARS).collect();
        if title.is_empty() || body.is_empty() {
            return Err(FeedError::InvalidArgument(
                "butler moment title and body must be non-empty".to_string(),
            ));
        }

        let bot_clean = draft.bot_id.trim();
        let bot_num = bot_clean.parse::<i64>().ok().filter(|&id| id > 0);
        let author_id = match (bot_num, bot_clean.is_empty()) {
            (Some(n), _) => format!("bot:{n}"),
            (None, false) => format!("bot:{bot_clean}"),
            (None, true) => "bot:fabushi".to_string(),
        };
        let tags = sanitize_moment_tags(draft.tags);
        let archetype = draft.archetype.as_str();
        let plumbing = assess_internal_plumbing(&title, &body, &tags, Some(archetype));
        if plumbing.is_plumbing {
            let reason = format!("butler_moment_plumbing_rejected: {}", plumbing.matched_signals.join(","));
            self.record_autonomous_gate_reject_audit(&author_id, bot_num, &title, &body, &tags, reason.clone(), now_ms);
            return Err(FeedError::QualityRejected(reason));
        }

        let zh = contains_cjk(&title) || contains_cjk(&body);
        let dedup_key = clean_opt_str(draft.dedup_key.as_deref());
        let action_kind = match draft.archetype {
            ButlerMomentArchetype::SoftProposal | ButlerMomentArchetype::InterventionNotice => FeedActionKind::StartNow,
            _ => FeedActionKind::Discuss,
        };
        let action_label = canonical_action_label(action_kind, zh).to_string();
        let action_prompt = clean_opt_str(draft.action_prompt.as_deref());
        let why_shown = clean_opt_str(draft.why_shown.as_deref()).unwrap_or_else(|| {
            match clean_opt_str(draft.commitment_id.as_deref()) {
                Some(cid) => format!("butler:{archetype} ({cid})"),
                None => format!("butler:{archetype}"),
            }
        });

        if let Some(ref key) = dedup_key {
            if let Some(existing) = self.store.find_by_dedup_key(key)? {
                if existing.dismissed {
                    return Err(FeedError::RateLimited("butler_moment_dismissed_by_user".to_string()));
                }
                if now_ms.saturating_sub(existing.created_at_ms) <= COALESCE_WINDOW_MS {
                    let merged = crate::proactive::moments_bridge::coalesce_butler_body(&existing.body, &body, zh);
                    let changed = merged != existing.body || title != existing.title;
                    let patch = UpdateFeedPostPatch {
                        title: Some(title),
                        body: Some(merged),
                        why_shown: Some(why_shown),
                        action_kind: Some(action_kind),
                        action_label: Some(action_label),
                        action_prompt: Some(action_prompt),
                        is_read: changed.then_some(false),
                        severity: Some(existing.severity.max(draft.severity)),
                        source_origin: Some(Some("butler_proactive".to_string())),
                        dedup_key: Some(Some(key.clone())),
                        target_chat_hint: Some(clean_opt_str(draft.target_chat_hint.as_deref())),
                        ..Default::default()
                    };
                    let updated = self.store.update_post(&existing.id, &patch, now_ms)?;
                    crate::proactive::moments_bridge::record_butler_audit(&self.store, &author_id, bot_num, &updated.title, archetype, &tags, plumbing.score, now_ms);
                    let _ = self.events_tx.send(FeedEvent::PostsChanged {
                        reason: "butler_moment_coalesced".to_string(),
                        post_id: Some(updated.id.clone()),
                    });
                    return Ok(ButlerMomentUpsertOutcome { post: updated, coalesced: true });
                }
            }
        }

        let media = draft
            .media_urls
            .into_iter()
            .take(MAX_MOMENT_MEDIA_ITEMS)
            .filter_map(|u| sanitize_optional_media_ref(Some(u), "media_url").ok().flatten())
            .map(|url| FeedMomentMedia {
                id: format!("fmedia_{}", Uuid::new_v4().simple()),
                url: Some(url),
                ..Default::default()
            })
            .collect();
        let signal_kind = draft.signal_kind.unwrap_or(match draft.archetype {
            ButlerMomentArchetype::InterventionNotice => FeedSignalKind::ActionRequired,
            ButlerMomentArchetype::MilestoneArtifact => FeedSignalKind::WorkflowAlert,
            ButlerMomentArchetype::SoftProposal => FeedSignalKind::ThreadFollowup,
            _ => FeedSignalKind::DigestBriefing,
        });
        let icon_kind = draft.icon_kind.unwrap_or(match draft.archetype {
            ButlerMomentArchetype::MilestoneArtifact => FeedIconKind::ChecklistTask,
            ButlerMomentArchetype::InterventionNotice => FeedIconKind::SecurityKey,
            ButlerMomentArchetype::SleepReflection => FeedIconKind::SparkleInsight,
            ButlerMomentArchetype::SoftProposal => FeedIconKind::BotThread,
            ButlerMomentArchetype::QuietObservation => FeedIconKind::MarketNews,
        });
        let author_name = clean_opt_str(draft.bot_display_name.as_deref())
            .or_else(|| {
                self.driver
                    .read()
                    .as_ref()
                    .and_then(|d| d.author_identity())
                    .map(|a| a.display_name)
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| "Fabushi".to_string());

        let post = FeedPost {
            id: format!("fpost_{}", Uuid::new_v4().simple()),
            title: title.clone(),
            body,
            icon: icon_kind.default_emoji().to_string(),
            category: archetype.to_string(),
            why_shown,
            action_kind,
            action_label,
            action_prompt,
            is_read: false,
            author_id: Some(author_id.clone()),
            author_kind: FeedAuthorKind::Bot,
            author_bot_id: bot_num,
            author_name,
            media,
            tags: tags.clone(),
            moment_origin: FeedPostOrigin::BotAutonomous,
            trigger_kind: FeedTriggerKind::AgentCreated,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            signal_kind,
            severity: draft.severity,
            icon_kind,
            source_origin: Some("butler_proactive".to_string()),
            dedup_key,
            target_chat_hint: clean_opt_str(draft.target_chat_hint.as_deref()),
            ..Default::default()
        };
        self.store.insert_post(&post)?;
        crate::proactive::moments_bridge::record_butler_audit(&self.store, &author_id, bot_num, &title, archetype, &tags, plumbing.score, now_ms);
        let _ = self.events_tx.send(FeedEvent::PostsChanged {
            reason: "butler_moment_published".to_string(),
            post_id: Some(post.id.clone()),
        });
        Ok(ButlerMomentUpsertOutcome { post, coalesced: false })
    }
}
