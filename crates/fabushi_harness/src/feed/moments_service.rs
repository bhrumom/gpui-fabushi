//! High-level Social Moments operations on [`FabushiFeedService`]:
//! validation, SSRF sanitization, 10-minute autonomous bot deduplication,
//! multi-actor likes/comments, profile management, and remote sync merge.

use std::collections::HashSet;

use chrono::Utc;
use uuid::Uuid;

use crate::feed::FabushiFeedService;
use crate::feed::generator::{
    sanitize_manual_links, sanitize_manual_preview_cards, validate_and_normalize_public_url,
};
use crate::feed::moments_quality::{
    AutonomousRateLimitBlock, evaluate_autonomous_pacing, find_semantic_duplicate,
};
use crate::feed::moments_store::normalize_dedup;
use crate::feed::moments_types::{
    AddMomentCommentInput, BOT_AUTONOMOUS_DEDUP_WINDOW_MS,
    BOT_AUTONOMOUS_SEMANTIC_DEDUP_WINDOW_MS, DEFAULT_COVER_PRESET, FeedAuthorKind,
    FeedMomentComment, FeedMomentLike, FeedMomentMedia, FeedMomentProfile, FeedPostOrigin,
    MAX_MOMENT_BODY_CHARS, MAX_MOMENT_COMMENT_CHARS, MAX_MOMENT_MEDIA_ITEMS, MAX_MOMENT_TAGS,
    MAX_MOMENT_TITLE_CHARS, MomentActorIdentity, MomentsListFilter, PublishMomentInput,
};
use crate::feed::reco_engine::{
    AutonomousCandidateHints, AutonomousPostCandidate, evaluate_autonomous_baseline_hygiene,
};
use crate::feed::reco_profile::UserContentSignalKind;
use crate::feed::types::{FeedEngagementKind, FeedError, FeedPost, FeedTriggerKind};

impl FabushiFeedService {
    /// Publishes a Human or Bot Moment post with strict validation, SSRF URL sanitization,
    /// domain-agnostic safety/substance hygiene, recommendation value gating, pacing/daily caps,
    /// 7-day semantic dedup, audit logging, and `FeedEvent::PostsChanged` emission.
    pub fn publish_moment(&self, input: PublishMomentInput) -> Result<FeedPost, FeedError> {
        self.publish_moment_with_hints(input, None)
    }

    /// Variant of [`Self::publish_moment`] accepting optional Stage-1 [`AutonomousCandidateHints`]
    /// so reflection Stage-2 evaluation and persistence enforce identical scoring without drift.
    pub fn publish_moment_with_hints(
        &self,
        input: PublishMomentInput,
        hints: Option<&AutonomousCandidateHints>,
    ) -> Result<FeedPost, FeedError> {
        let body = input.body.trim();
        if body.is_empty() {
            return Err(FeedError::InvalidArgument(
                "moment body cannot be empty".to_string(),
            ));
        }
        if body.chars().count() > MAX_MOMENT_BODY_CHARS {
            return Err(FeedError::InvalidArgument(format!(
                "moment body exceeds maximum length of {MAX_MOMENT_BODY_CHARS} characters"
            )));
        }

        let author = sanitize_actor_identity(input.author)?;
        let title = input
            .title
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .chars()
            .take(MAX_MOMENT_TITLE_CHARS)
            .collect::<String>();

        let media = sanitize_moment_media_list(input.media)?;
        let mut tags = sanitize_moment_tags(input.tags);
        let now_ms = Utc::now().timestamp_millis();
        let mut value_why_shown: Option<String> = None;

        if input.moment_origin == FeedPostOrigin::BotAutonomous {
            // 1. Idempotent retry of an already-accepted identical autonomous post within 10m.
            let since_ms = now_ms.saturating_sub(BOT_AUTONOMOUS_DEDUP_WINDOW_MS);
            if let Some(existing) = self.store().find_recent_bot_autonomous_duplicate(
                &author.actor_id,
                &normalize_dedup(&title),
                &normalize_dedup(body),
                since_ms,
            )? {
                return Ok(existing);
            }

            // 2. Domain-agnostic safety & substance baseline (secret redaction, length, structure, anti-padding).
            //    Operational plumbing vs user value is governed by Step 5 (`evaluate_autonomous_value_gate`).
            match evaluate_autonomous_baseline_hygiene(&title, body, &tags) {
                Ok((_, cleaned_tags)) => {
                    tags = cleaned_tags;
                }
                Err(reason) => {
                    self.record_autonomous_gate_reject_audit(
                        &author.actor_id,
                        author.bot_id,
                        &title,
                        body,
                        &tags,
                        reason.clone(),
                        now_ms,
                    );
                    return Err(FeedError::QualityRejected(reason));
                }
            }

            // 3. Per-bot 4h cooldown, per-bot 2/24h cap, global 45m pacing, global 5/24h cap.
            if let Err(block) = self.check_autonomous_moment_budget_at(
                &author.actor_id,
                author.bot_id,
                now_ms,
            )? {
                let reason = block.describe();
                self.record_autonomous_gate_reject_audit(
                    &author.actor_id,
                    author.bot_id,
                    &title,
                    body,
                    &tags,
                    reason.clone(),
                    now_ms,
                );
                return Err(FeedError::RateLimited(reason));
            }

            // 4. 7-day semantic/topic similarity dedup across recent autonomous posts.
            let recent_autonomous = self.store().list_recent_autonomous_moments_since(
                now_ms.saturating_sub(BOT_AUTONOMOUS_SEMANTIC_DEDUP_WINDOW_MS),
                60,
            )?;
            if let Some(dup) = find_semantic_duplicate(
                &author.actor_id,
                &title,
                body,
                &tags,
                &recent_autonomous,
                now_ms,
            ) {
                self.record_autonomous_gate_reject_audit(
                    &author.actor_id,
                    author.bot_id,
                    &title,
                    body,
                    &tags,
                    dup.reason.clone(),
                    now_ms,
                );
                return Err(FeedError::RateLimited(dup.reason));
            }

            // 5. Recommendation-driven Multi-Objective Value Gate (Silent-by-Default + Audit).
            let recent_14d = self.store().list_recent_autonomous_moments_since(
                now_ms.saturating_sub(14 * 24 * 60 * 60 * 1_000),
                80,
            )?;
            let candidate = AutonomousPostCandidate {
                author_id: author.actor_id.clone(),
                bot_id: author.bot_id,
                title: title.clone(),
                body: body.to_string(),
                tags: tags.clone(),
                archetype_hint: hints.and_then(|h| h.archetype_hint.clone()),
                llm_value_score: hints.and_then(|h| h.llm_value_score),
                llm_info_gain: hints.and_then(|h| h.llm_info_gain),
                llm_user_relevance: hints.and_then(|h| h.llm_user_relevance),
            };
            let decision =
                self.evaluate_and_audit_autonomous_post(&candidate, &recent_14d, now_ms)?;
            if !decision.accepted {
                let reason = decision
                    .reject_reason
                    .unwrap_or_else(|| "below_value_threshold".to_string());
                return Err(FeedError::QualityRejected(reason));
            }
            if !decision.recommendation_reason.trim().is_empty() {
                value_why_shown = Some(decision.recommendation_reason);
            }
        }

        let default_icon = match author.actor_kind {
            FeedAuthorKind::Human => "💬",
            FeedAuthorKind::Bot => "🤖",
            FeedAuthorKind::SystemEditorial => "✨",
        };
        let icon = input
            .icon
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_icon)
            .to_string();
        let category = input
            .category
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(match input.moment_origin {
                FeedPostOrigin::BotAutonomous => "insight",
                FeedPostOrigin::BotUserRequested => "moment",
                FeedPostOrigin::Manual => "moment",
                FeedPostOrigin::EditorialCurated => "general",
            })
            .to_string();
        let action_label = input
            .action_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| input.action_kind.default_label())
            .to_string();
        let trigger_kind = match input.moment_origin {
            FeedPostOrigin::Manual => FeedTriggerKind::UserCreated,
            FeedPostOrigin::BotAutonomous | FeedPostOrigin::BotUserRequested => {
                FeedTriggerKind::AgentCreated
            }
            FeedPostOrigin::EditorialCurated => FeedTriggerKind::OnDemand,
        };
        let why_shown = input
            .why_shown
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or(value_why_shown)
            .unwrap_or_default();

        let post = FeedPost {
            id: format!("fpost_{}", Uuid::new_v4().simple()),
            title,
            body: body.to_string(),
            icon,
            category,
            why_shown,
            source_links: sanitize_manual_links(input.source_links),
            preview_cards: sanitize_manual_preview_cards(input.preview_cards),
            action_kind: input.action_kind,
            action_label,
            action_prompt: input
                .action_prompt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            is_read: author.actor_kind == FeedAuthorKind::Human,
            author_id: Some(author.actor_id),
            author_kind: author.actor_kind,
            author_bot_id: author.bot_id,
            author_name: author.display_name.clone(),
            author_avatar_shape: author.avatar_shape,
            author_avatar_color: author.avatar_color,
            author_avatar_url: author.avatar_url,
            media,
            tags,
            moment_origin: input.moment_origin,
            trigger_kind,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            ..Default::default()
        };

        self.store().insert_post(&post)?;
        if post.moment_origin == FeedPostOrigin::Manual && post.author_kind == FeedAuthorKind::Human
        {
            self.record_post_signal_best_effort(
                &post,
                UserContentSignalKind::UserAuthoredPost,
                None,
                now_ms,
            );
        }
        self.emit_posts_changed("moment_published", Some(post.id.clone()));
        Ok(post)
    }

    /// Lists Moments filtered by author/bot/editorial scope with batch-hydrated likes & comments.
    pub fn list_moments(&self, filter: MomentsListFilter) -> Result<Vec<FeedPost>, FeedError> {
        self.store().list_moments(&filter)
    }

    /// Toggles a multi-actor like on a Moment post, syncing `is_liked` and updating
    /// `UserInterestProfile` + `feed_engagements` for Human actors.
    pub fn toggle_moment_like(
        &self,
        post_id: &str,
        actor: MomentActorIdentity,
    ) -> Result<(bool, Vec<FeedMomentLike>), FeedError> {
        let post_id = post_id.trim();
        if post_id.is_empty() {
            return Err(FeedError::InvalidArgument(
                "post_id cannot be empty".to_string(),
            ));
        }
        let clean_actor = sanitize_actor_identity(actor)?;
        let now_ms = Utc::now().timestamp_millis();
        let (liked, likes) = self
            .store()
            .toggle_moment_like(post_id, &clean_actor, now_ms)?;
        if clean_actor.actor_kind == FeedAuthorKind::Human {
            if let Ok(Some(post)) = self.store().get_post(post_id) {
                let (eng_kind, sig_kind) = if liked {
                    (FeedEngagementKind::Like, UserContentSignalKind::Like)
                } else {
                    (FeedEngagementKind::Unlike, UserContentSignalKind::Unlike)
                };
                let _ = self.store().record_engagement(post_id, eng_kind, None, now_ms);
                let _ = self.update_taste_from_engagement(&post, eng_kind, None, now_ms);
                self.record_post_signal_best_effort(&post, sig_kind, None, now_ms);
            }
        }
        self.emit_posts_changed("moment_liked", Some(post_id.to_string()));
        Ok((liked, likes))
    }

    /// Adds a validated inline comment or reply to a Moment post (1..=1500 chars) and
    /// feeds Human comments into `UserInterestProfile` + `feed_engagements`.
    pub fn add_moment_comment(
        &self,
        input: AddMomentCommentInput,
    ) -> Result<FeedMomentComment, FeedError> {
        let post_id = input.post_id.trim();
        if post_id.is_empty() {
            return Err(FeedError::InvalidArgument(
                "post_id cannot be empty".to_string(),
            ));
        }
        let body = input.body.trim();
        if body.is_empty() {
            return Err(FeedError::InvalidArgument(
                "comment body cannot be empty".to_string(),
            ));
        }
        if body.chars().count() > MAX_MOMENT_COMMENT_CHARS {
            return Err(FeedError::InvalidArgument(format!(
                "comment body exceeds maximum length of {MAX_MOMENT_COMMENT_CHARS} characters"
            )));
        }
        let author = sanitize_actor_identity(input.author)?;
        let is_human = author.actor_kind == FeedAuthorKind::Human;
        let clean_input = AddMomentCommentInput {
            post_id: post_id.to_string(),
            author,
            body: body.to_string(),
            reply_to_comment_id: input.reply_to_comment_id,
            reply_to_author_name: input.reply_to_author_name,
        };
        let now_ms = Utc::now().timestamp_millis();
        let comment = self.store().add_moment_comment(&clean_input, now_ms)?;
        if is_human {
            if let Ok(Some(post)) = self.store().get_post(post_id) {
                let _ = self.store().record_engagement(
                    post_id,
                    FeedEngagementKind::Discuss,
                    Some(body),
                    now_ms,
                );
                let _ = self.update_taste_from_engagement(
                    &post,
                    FeedEngagementKind::Discuss,
                    Some(body),
                    now_ms,
                );
                self.record_post_signal_best_effort(
                    &post,
                    UserContentSignalKind::Comment,
                    Some(body),
                    now_ms,
                );
            }
        }
        self.emit_posts_changed("moment_commented", Some(post_id.to_string()));
        Ok(comment)
    }

    /// Soft-deletes a Moment comment with optional actor ownership check.
    pub fn delete_moment_comment(
        &self,
        comment_id: &str,
        requester_actor_id: Option<&str>,
    ) -> Result<bool, FeedError> {
        let cid = comment_id.trim();
        if cid.is_empty() {
            return Err(FeedError::InvalidArgument(
                "comment_id cannot be empty".to_string(),
            ));
        }
        let now_ms = Utc::now().timestamp_millis();
        let Some(post_id) = self
            .store()
            .delete_moment_comment(cid, requester_actor_id, now_ms)?
        else {
            return Ok(false);
        };
        self.emit_posts_changed("moment_comment_deleted", Some(post_id));
        Ok(true)
    }

    /// Soft-deletes a Moment post. Deleting a `BotAutonomous` post records a strong
    /// `DeleteAutonomous` negative signal in `UserInterestProfile` & `feed_engagements`;
    /// deleting a human `Manual` post stays neutral.
    pub fn delete_moment_post(&self, post_id: &str) -> Result<bool, FeedError> {
        let pid = post_id.trim();
        if pid.is_empty() {
            return Err(FeedError::InvalidArgument(
                "post_id cannot be empty".to_string(),
            ));
        }
        let now_ms = Utc::now().timestamp_millis();
        let Some(deleted_post) = self.store().soft_delete_post(pid, now_ms)? else {
            return Ok(false);
        };
        if deleted_post.moment_origin == FeedPostOrigin::BotAutonomous {
            let _ = self
                .store()
                .record_engagement(pid, FeedEngagementKind::Delete, Some("delete_autonomous"), now_ms);
            let _ = self.update_taste_from_engagement(
                &deleted_post,
                FeedEngagementKind::Delete,
                None,
                now_ms,
            );
            self.record_post_signal_best_effort(
                &deleted_post,
                UserContentSignalKind::DeleteAutonomous,
                None,
                now_ms,
            );
        }
        self.emit_posts_changed("moment_deleted", Some(pid.to_string()));
        Ok(true)
    }

    pub fn get_moment_profile(
        &self,
        actor_id: &str,
    ) -> Result<Option<FeedMomentProfile>, FeedError> {
        let aid = actor_id.trim();
        if aid.is_empty() {
            return Ok(None);
        }
        self.store().get_moment_profile(aid)
    }

    pub fn list_moment_profiles(&self) -> Result<Vec<FeedMomentProfile>, FeedError> {
        self.store().list_moment_profiles()
    }

    pub fn upsert_moment_profile(
        &self,
        mut profile: FeedMomentProfile,
    ) -> Result<FeedMomentProfile, FeedError> {
        profile.actor_id = profile.actor_id.trim().to_string();
        profile.display_name = profile.display_name.trim().to_string();
        if profile.actor_id.is_empty() || profile.display_name.is_empty() {
            return Err(FeedError::InvalidArgument(
                "profile actor_id and display_name must be non-empty".to_string(),
            ));
        }
        profile.bio = profile.bio.trim().chars().take(300).collect();
        if profile.cover_preset.trim().is_empty() {
            profile.cover_preset = DEFAULT_COVER_PRESET.to_string();
        } else {
            profile.cover_preset = profile.cover_preset.trim().to_string();
        }
        profile.cover_image_url =
            sanitize_optional_media_ref(profile.cover_image_url, "cover_image_url")?;
        profile.avatar_url = sanitize_optional_media_ref(profile.avatar_url, "avatar_url")?;
        profile.avatar_shape = profile
            .avatar_shape
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        profile.avatar_color = profile
            .avatar_color
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        profile.updated_at_ms = Utc::now().timestamp_millis();

        let saved = self.store().upsert_moment_profile(&profile)?;
        self.emit_posts_changed("moment_profile_updated", None);
        Ok(saved)
    }

    /// Idempotently merges remote server posts, likes, and comments into local storage.
    pub fn upsert_remote_moments(&self, posts: Vec<FeedPost>) -> Result<usize, FeedError> {
        let mut sanitized = Vec::with_capacity(posts.len());
        for mut post in posts {
            if post.id.trim().is_empty() || post.body.trim().is_empty() {
                continue;
            }
            post.id = post.id.trim().to_string();
            post.title = post.title.trim().to_string();
            post.body = post.body.trim().to_string();
            post.source_links = sanitize_manual_links(post.source_links);
            post.preview_cards = sanitize_manual_preview_cards(post.preview_cards);
            post.author_avatar_url = sanitize_optional_media_ref_lenient(post.author_avatar_url);
            post.media = sanitize_remote_media_list(post.media);
            post.tags = sanitize_moment_tags(post.tags);
            sanitized.push(post);
        }
        let changed = self.store().upsert_remote_moments(&sanitized)?;
        if changed > 0 {
            self.emit_posts_changed("remote_moments_synced", None);
        }
        Ok(changed)
    }

    /// Returns `true` if `bot_id` has published any active Moment within `within_ms`.
    pub fn has_recent_bot_moment(&self, bot_id: i64, within_ms: i64) -> Result<bool, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        self.store()
            .has_recent_bot_moment_at(bot_id, within_ms, now_ms)
    }

    /// Evaluates per-bot (4h cooldown, 2/24h cap) and global (45m spacing, 5/24h cap)
    /// autonomous Moment pacing budgets at the current wall-clock timestamp.
    pub fn check_autonomous_moment_budget(
        &self,
        author_id: &str,
        bot_id: Option<i64>,
    ) -> Result<Result<(), AutonomousRateLimitBlock>, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        self.check_autonomous_moment_budget_at(author_id, bot_id, now_ms)
    }

    /// Deterministic timestamp-parameterized autonomous Moment pacing budget check.
    pub fn check_autonomous_moment_budget_at(
        &self,
        author_id: &str,
        bot_id: Option<i64>,
        now_ms: i64,
    ) -> Result<Result<(), AutonomousRateLimitBlock>, FeedError> {
        let stats = self
            .store()
            .autonomous_pacing_stats_at(author_id, bot_id, now_ms)?;
        Ok(evaluate_autonomous_pacing(stats, now_ms))
    }

    /// Lists active `BotAutonomous` posts published within `within_ms` (newest first).
    pub fn list_recent_autonomous_moments(
        &self,
        within_ms: i64,
        limit: usize,
    ) -> Result<Vec<FeedPost>, FeedError> {
        let since_ms = Utc::now()
            .timestamp_millis()
            .saturating_sub(within_ms.max(0));
        self.store()
            .list_recent_autonomous_moments_since(since_ms, limit)
    }
}

fn sanitize_actor_identity(mut actor: MomentActorIdentity) -> Result<MomentActorIdentity, FeedError> {
    actor.actor_id = actor.actor_id.trim().to_string();
    actor.display_name = actor.display_name.trim().to_string();
    if actor.actor_id.is_empty() || actor.display_name.is_empty() {
        return Err(FeedError::InvalidArgument(
            "actor_id and display_name must be non-empty".to_string(),
        ));
    }
    actor.avatar_shape = actor
        .avatar_shape
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    actor.avatar_color = actor
        .avatar_color
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    actor.avatar_url = sanitize_optional_media_ref(actor.avatar_url, "avatar_url")?;
    Ok(actor)
}

fn sanitize_moment_media_list(
    media: Vec<FeedMomentMedia>,
) -> Result<Vec<FeedMomentMedia>, FeedError> {
    if media.len() > MAX_MOMENT_MEDIA_ITEMS {
        return Err(FeedError::InvalidArgument(format!(
            "at most {MAX_MOMENT_MEDIA_ITEMS} media attachments are allowed per moment"
        )));
    }
    let mut out = Vec::with_capacity(media.len());
    for item in media {
        let url = sanitize_optional_media_ref(item.url, "media.url")?;
        let local_path = sanitize_local_media_path(item.local_path)?;
        if url.is_none() && local_path.is_none() {
            return Err(FeedError::InvalidArgument(
                "each moment media item must specify a valid url or local_path".to_string(),
            ));
        }
        let id = if item.id.trim().is_empty() {
            format!("fmedia_{}", Uuid::new_v4().simple())
        } else {
            item.id.trim().to_string()
        };
        out.push(FeedMomentMedia {
            id,
            url,
            local_path,
            caption: item
                .caption
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().take(240).collect()),
            width: item.width,
            height: item.height,
            mime_type: item
                .mime_type
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        });
    }
    Ok(out)
}

fn sanitize_remote_media_list(media: Vec<FeedMomentMedia>) -> Vec<FeedMomentMedia> {
    let mut out = Vec::new();
    for item in media.into_iter().take(MAX_MOMENT_MEDIA_ITEMS) {
        let url = sanitize_optional_media_ref_lenient(item.url);
        let local_path = sanitize_local_media_path(item.local_path).ok().flatten();
        if url.is_none() && local_path.is_none() {
            continue;
        }
        let id = if item.id.trim().is_empty() {
            format!("fmedia_{}", Uuid::new_v4().simple())
        } else {
            item.id.trim().to_string()
        };
        out.push(FeedMomentMedia {
            id,
            url,
            local_path,
            caption: item.caption,
            width: item.width,
            height: item.height,
            mime_type: item.mime_type,
        });
    }
    out
}

/// Validates a media URL strictly:
/// - External `http://` or `https://` URLs MUST pass [`validate_and_normalize_public_url`] (SSRF check).
/// - Relative server media refs (`/api/v1/media/<id>`) without traversal are allowed.
/// - Safe `data:image/` URIs are allowed for avatars/covers; other schemes (e.g. `javascript:`, `file://`) are rejected.
pub(crate) fn sanitize_optional_media_ref(
    raw: Option<String>,
    field_name: &str,
) -> Result<Option<String>, FeedError> {
    let Some(text) = raw.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return validate_and_normalize_public_url(text)
            .map(Some)
            .ok_or_else(|| {
                FeedError::InvalidArgument(format!(
                    "{field_name} rejected by public HTTP(S) SSRF policy"
                ))
            });
    }
    if text.starts_with("/api/v1/media/") && !text.contains("..") && !text.contains('\0') {
        return Ok(Some(text.to_string()));
    }
    if lower.starts_with("data:image/") && !text.contains('\0') {
        return Ok(Some(text.to_string()));
    }
    if !text.contains("://")
        && !lower.starts_with("javascript:")
        && !lower.starts_with("vbscript:")
        && !lower.starts_with("data:")
        && !text.contains("..")
        && !text.contains('\0')
    {
        return Ok(Some(text.to_string()));
    }
    Err(FeedError::InvalidArgument(format!(
        "{field_name} must be a valid public http(s) URL or verified media reference"
    )))
}

fn sanitize_optional_media_ref_lenient(raw: Option<String>) -> Option<String> {
    sanitize_optional_media_ref(raw, "media_ref").ok().flatten()
}

fn sanitize_local_media_path(raw: Option<String>) -> Result<Option<String>, FeedError> {
    let Some(path) = raw.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if path.contains('\0') || path.split(['/', '\\']).any(|seg| seg == "..") {
        return Err(FeedError::InvalidArgument(
            "local_path contains unsafe traversal or NUL byte".to_string(),
        ));
    }
    Ok(Some(path.to_string()))
}

pub(crate) fn sanitize_moment_tags(tags: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in tags {
        let cleaned = raw
            .trim()
            .trim_start_matches('#')
            .trim()
            .chars()
            .take(40)
            .collect::<String>();
        if cleaned.is_empty() {
            continue;
        }
        let key = cleaned.to_lowercase();
        if seen.insert(key) {
            out.push(cleaned);
            if out.len() >= MAX_MOMENT_TAGS {
                break;
            }
        }
    }
    out
}
