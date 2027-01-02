//! Wire-to-domain conversion and media upload helpers synchronizing local
//! `fabushi_harness::feed::FabushiFeedService` with `/api/v1/fabushi/moments/*`.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use fabushi_harness::feed::{
    AddMomentCommentInput, FabushiFeedService, FeedActionKind, FeedAuthorKind, FeedMomentComment,
    FeedMomentLike, FeedMomentMedia, FeedMomentProfile, FeedPost, FeedPostOrigin, FeedPreviewCard,
    FeedSourceLink, FeedTriggerKind, MomentActorIdentity, MomentFeedbackKind, MomentRankMode,
    assess_internal_plumbing,
};
use fabushi_client::TelegramClient;
use fabushi_proto::fabushi_moments_contracts::{
    FabushiMomentAddCommentRequest, FabushiMomentAuthorKindDto, FabushiMomentCandidateHintsDto,
    FabushiMomentCommentDto, FabushiMomentFeedbackKindDto, FabushiMomentFeedbackRequest,
    FabushiMomentLikeDto, FabushiMomentMediaDto, FabushiMomentOriginDto, FabushiMomentPostDto,
    FabushiMomentProfileDto, FabushiMomentProfileUpdateRequest, FabushiMomentPublishRequest,
    FabushiMomentRankModeDto, FabushiMomentToggleLikeRequest,
};

use super::moments_state::{
    guess_image_mime, infer_butler_archetype_from_post, infer_commitment_id_from_post,
    normalize_butler_archetype,
};

pub fn rank_mode_to_dto(mode: MomentRankMode) -> FabushiMomentRankModeDto {
    match mode {
        MomentRankMode::Recommended => FabushiMomentRankModeDto::Recommended,
        MomentRankMode::Latest => FabushiMomentRankModeDto::Latest,
    }
}

pub fn feedback_request_from_kind(
    feedback: &MomentFeedbackKind,
    reason: Option<String>,
) -> FabushiMomentFeedbackRequest {
    match feedback {
        MomentFeedbackKind::NotInterested => FabushiMomentFeedbackRequest {
            kind: FabushiMomentFeedbackKindDto::NotInterested,
            dwell_ms: None,
            topic: None,
            author_id: None,
            reason,
        },
        MomentFeedbackKind::Hide => FabushiMomentFeedbackRequest {
            kind: FabushiMomentFeedbackKindDto::Hide,
            dwell_ms: None,
            topic: None,
            author_id: None,
            reason,
        },
        MomentFeedbackKind::ShowMore => FabushiMomentFeedbackRequest {
            kind: FabushiMomentFeedbackKindDto::ShowMore,
            dwell_ms: None,
            topic: None,
            author_id: None,
            reason,
        },
        MomentFeedbackKind::Click => FabushiMomentFeedbackRequest {
            kind: FabushiMomentFeedbackKindDto::Click,
            dwell_ms: None,
            topic: None,
            author_id: None,
            reason,
        },
        MomentFeedbackKind::Dwell { dwell_ms } => FabushiMomentFeedbackRequest {
            kind: FabushiMomentFeedbackKindDto::Dwell,
            dwell_ms: Some(*dwell_ms),
            topic: None,
            author_id: None,
            reason,
        },
        MomentFeedbackKind::Impression => FabushiMomentFeedbackRequest {
            kind: FabushiMomentFeedbackKindDto::Impression,
            dwell_ms: None,
            topic: None,
            author_id: None,
            reason,
        },
        MomentFeedbackKind::MuteTopic { topic } => FabushiMomentFeedbackRequest {
            kind: FabushiMomentFeedbackKindDto::MuteTopic,
            dwell_ms: None,
            topic: Some(topic.clone()),
            author_id: None,
            reason,
        },
        MomentFeedbackKind::MuteAuthor { author_id } => FabushiMomentFeedbackRequest {
            kind: FabushiMomentFeedbackKindDto::MuteAuthor,
            dwell_ms: None,
            topic: None,
            author_id: Some(author_id.clone()),
            reason,
        },
    }
}

pub fn author_kind_to_dto(kind: FeedAuthorKind) -> FabushiMomentAuthorKindDto {
    match kind {
        FeedAuthorKind::Human => FabushiMomentAuthorKindDto::Human,
        FeedAuthorKind::Bot => FabushiMomentAuthorKindDto::Bot,
        FeedAuthorKind::SystemEditorial => FabushiMomentAuthorKindDto::SystemEditorial,
    }
}

pub fn author_kind_from_dto(dto: FabushiMomentAuthorKindDto) -> FeedAuthorKind {
    match dto {
        FabushiMomentAuthorKindDto::Human => FeedAuthorKind::Human,
        FabushiMomentAuthorKindDto::Bot => FeedAuthorKind::Bot,
        FabushiMomentAuthorKindDto::SystemEditorial => FeedAuthorKind::SystemEditorial,
    }
}

pub fn origin_to_dto(origin: FeedPostOrigin) -> FabushiMomentOriginDto {
    match origin {
        FeedPostOrigin::Manual => FabushiMomentOriginDto::Manual,
        FeedPostOrigin::BotAutonomous => FabushiMomentOriginDto::BotAutonomous,
        FeedPostOrigin::BotUserRequested => FabushiMomentOriginDto::BotUserRequested,
        FeedPostOrigin::EditorialCurated => FabushiMomentOriginDto::EditorialCurated,
    }
}

pub fn origin_from_dto(dto: FabushiMomentOriginDto) -> FeedPostOrigin {
    match dto {
        FabushiMomentOriginDto::Manual => FeedPostOrigin::Manual,
        FabushiMomentOriginDto::BotAutonomous => FeedPostOrigin::BotAutonomous,
        FabushiMomentOriginDto::BotUserRequested => FeedPostOrigin::BotUserRequested,
        FabushiMomentOriginDto::EditorialCurated => FeedPostOrigin::EditorialCurated,
    }
}

pub fn media_to_dto(item: &FeedMomentMedia) -> FabushiMomentMediaDto {
    FabushiMomentMediaDto {
        id: item.id.clone(),
        url: item.url.clone(),
        local_path: None,
        caption: item.caption.clone(),
        width: item.width,
        height: item.height,
        mime_type: item.mime_type.clone(),
    }
}

pub fn media_from_dto(dto: FabushiMomentMediaDto) -> FeedMomentMedia {
    FeedMomentMedia {
        id: dto.id,
        url: dto.url,
        local_path: dto.local_path,
        caption: dto.caption,
        width: dto.width,
        height: dto.height,
        mime_type: dto.mime_type,
    }
}

pub fn like_from_dto(dto: FabushiMomentLikeDto) -> FeedMomentLike {
    FeedMomentLike {
        post_id: dto.post_id,
        actor_id: dto.actor_id,
        actor_kind: author_kind_from_dto(dto.actor_kind),
        actor_name: dto.actor_name,
        actor_avatar_shape: dto.actor_avatar_shape,
        actor_avatar_color: dto.actor_avatar_color,
        actor_avatar_url: dto.actor_avatar_url,
        created_at_ms: dto.created_at_ms,
    }
}

pub fn comment_from_dto(dto: FabushiMomentCommentDto) -> FeedMomentComment {
    FeedMomentComment {
        id: dto.id,
        post_id: dto.post_id,
        author_id: dto.author_id,
        author_kind: author_kind_from_dto(dto.author_kind),
        author_name: dto.author_name,
        author_avatar_shape: dto.author_avatar_shape,
        author_avatar_color: dto.author_avatar_color,
        author_avatar_url: dto.author_avatar_url,
        reply_to_comment_id: dto.reply_to_comment_id,
        reply_to_author_name: dto.reply_to_author_name,
        body: dto.body,
        created_at_ms: dto.created_at_ms,
    }
}

pub fn feed_profile_from_moment_dto(dto: FabushiMomentProfileDto) -> FeedMomentProfile {
    FeedMomentProfile {
        actor_id: dto.actor_id,
        actor_kind: author_kind_from_dto(dto.actor_kind),
        display_name: dto.display_name,
        bio: dto.bio,
        cover_image_url: dto.cover_image_url,
        cover_preset: dto.cover_preset,
        avatar_shape: dto.avatar_shape,
        avatar_color: dto.avatar_color,
        avatar_url: dto.avatar_url,
        bot_id: dto.bot_id,
        updated_at_ms: dto.updated_at_ms,
    }
}

pub fn feed_post_from_moment_dto(dto: FabushiMomentPostDto) -> FeedPost {
    let likes: Vec<FeedMomentLike> = dto.likes.into_iter().map(like_from_dto).collect();
    let comments: Vec<FeedMomentComment> = dto.comments.into_iter().map(comment_from_dto).collect();
    let like_count = likes.len().min(u32::MAX as usize) as u32;
    let reply_count = comments.len().min(u32::MAX as usize) as u32;
    let normalized_archetype = dto
        .butler_archetype
        .as_deref()
        .and_then(normalize_butler_archetype);
    let category = if dto.category.trim().is_empty() {
        normalized_archetype.unwrap_or_default().to_string()
    } else {
        dto.category
    };
    let why_shown = if dto.why_shown.trim().is_empty() {
        match (normalized_archetype, dto.commitment_id.as_deref().map(str::trim).filter(|s| !s.is_empty())) {
            (Some(arch), Some(cid)) => format!("butler:{arch} ({cid})"),
            (Some(arch), None) => format!("butler:{arch}"),
            (None, Some(cid)) => format!("butler:quiet_observation ({cid})"),
            (None, None) => String::new(),
        }
    } else {
        dto.why_shown
    };
    let source_origin = normalized_archetype.map(|_| "butler_proactive".to_string());
    FeedPost {
        id: dto.id,
        title: dto.title,
        body: dto.body,
        icon: dto.icon,
        category,
        why_shown,
        source_links: dto
            .source_links
            .into_iter()
            .map(|l| FeedSourceLink {
                label: l.label,
                url: l.url,
                domain: l.domain,
            })
            .collect(),
        preview_cards: dto
            .preview_cards
            .into_iter()
            .map(|c| FeedPreviewCard {
                title: c.title,
                excerpt: c.excerpt,
                url: c.url,
                site_name: c.site_name,
                domain: c.domain,
                image_url: c.image_url,
            })
            .collect(),
        action_kind: FeedActionKind::parse(&dto.action_kind),
        action_label: dto.action_label,
        action_prompt: dto.action_prompt,
        deadline_at_ms: dto.deadline_at_ms,
        is_read: dto.is_read,
        is_liked: dto.is_liked,
        is_bookmarked: dto.is_bookmarked,
        is_reposted: dto.is_reposted,
        dismissed: dto.dismissed,
        like_count,
        reply_count,
        manual_rank: dto.manual_rank,
        author_name: dto.author_name,
        trigger_kind: FeedTriggerKind::parse(&dto.trigger_kind),
        created_at_ms: dto.created_at_ms,
        updated_at_ms: dto.updated_at_ms,
        deleted_at_ms: None,
        author_id: dto.author_id,
        author_kind: author_kind_from_dto(dto.author_kind),
        author_bot_id: dto.author_bot_id,
        author_avatar_shape: dto.author_avatar_shape,
        author_avatar_color: dto.author_avatar_color,
        author_avatar_url: dto.author_avatar_url,
        media: dto.media.into_iter().map(media_from_dto).collect(),
        tags: dto.tags,
        moment_origin: origin_from_dto(dto.source_origin),
        likes,
        comments,
        source_origin,
        dedup_key: dto.coalesce_key,
        ..Default::default()
    }
}

pub fn publish_request_from_feed_post(post: &FeedPost) -> FabushiMomentPublishRequest {
    publish_request_from_feed_post_with_visibility(
        post,
        fabushi_proto::moderation_contracts::ContentVisibility::Public,
    )
}

pub fn publish_request_from_feed_post_with_visibility(
    post: &FeedPost,
    visibility: fabushi_proto::moderation_contracts::ContentVisibility,
) -> FabushiMomentPublishRequest {
    let title = post.title.trim();
    let butler_archetype = infer_butler_archetype_from_post(post);
    let commitment_id = infer_commitment_id_from_post(post);
    let coalesce_key = post
        .dedup_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let action_prompt = post
        .action_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let is_bot_or_butler = post.author_kind != FeedAuthorKind::Human
        || post.moment_origin != FeedPostOrigin::Manual
        || butler_archetype.is_some();
    let candidate_hints = if is_bot_or_butler {
        let evidence_summary = {
            let w = post.why_shown.trim();
            if !w.is_empty() {
                Some(w.to_string())
            } else if !title.is_empty() {
                Some(title.to_string())
            } else {
                None
            }
        };
        let origin_kind = post
            .source_origin
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                if butler_archetype.is_some() {
                    Some("butler_proactive".to_string())
                } else {
                    Some(match post.moment_origin {
                        FeedPostOrigin::Manual => "manual".to_string(),
                        FeedPostOrigin::BotAutonomous => "bot_autonomous".to_string(),
                        FeedPostOrigin::BotUserRequested => "bot_user_requested".to_string(),
                        FeedPostOrigin::EditorialCurated => "editorial_curated".to_string(),
                    })
                }
            });
        Some(FabushiMomentCandidateHintsDto {
            topic_tags: post.tags.clone(),
            user_relevance_score: Some(0.85),
            anti_noise_score: Some(0.90),
            evidence_summary,
            local_gate_verified: true,
            origin_kind,
        })
    } else {
        None
    };

    FabushiMomentPublishRequest {
        author_kind: author_kind_to_dto(post.author_kind),
        author_bot_id: post.author_bot_id,
        author_name: (!post.author_name.trim().is_empty()).then(|| post.author_name.clone()),
        author_avatar_shape: post.author_avatar_shape.clone(),
        author_avatar_color: post.author_avatar_color.clone(),
        author_avatar_url: post.author_avatar_url.clone(),
        title: (!title.is_empty()).then(|| title.to_string()),
        body: post.body.clone(),
        media: post
            .media
            .iter()
            .filter(|m| m.url.as_deref().is_some_and(|u| !u.trim().is_empty()))
            .map(media_to_dto)
            .collect(),
        tags: post.tags.clone(),
        source_origin: origin_to_dto(post.moment_origin),
        visibility,
        butler_archetype,
        commitment_id,
        coalesce_key,
        action_prompt,
        candidate_hints,
    }
}

pub fn toggle_like_request_from_identity(
    actor: &MomentActorIdentity,
) -> FabushiMomentToggleLikeRequest {
    FabushiMomentToggleLikeRequest {
        actor_kind: author_kind_to_dto(actor.actor_kind),
        actor_bot_id: actor.bot_id,
        actor_name: (!actor.display_name.trim().is_empty()).then(|| actor.display_name.clone()),
        actor_avatar_shape: actor.avatar_shape.clone(),
        actor_avatar_color: actor.avatar_color.clone(),
        actor_avatar_url: actor.avatar_url.clone(),
    }
}

pub fn add_comment_request_from_input(
    input: &AddMomentCommentInput,
) -> FabushiMomentAddCommentRequest {
    FabushiMomentAddCommentRequest {
        author_kind: author_kind_to_dto(input.author.actor_kind),
        author_bot_id: input.author.bot_id,
        author_name: (!input.author.display_name.trim().is_empty())
            .then(|| input.author.display_name.clone()),
        author_avatar_shape: input.author.avatar_shape.clone(),
        author_avatar_color: input.author.avatar_color.clone(),
        author_avatar_url: input.author.avatar_url.clone(),
        body: input.body.clone(),
        reply_to_comment_id: input.reply_to_comment_id.clone(),
        reply_to_author_name: input.reply_to_author_name.clone(),
    }
}

pub fn profile_update_request_from_profile(
    profile: &FeedMomentProfile,
) -> FabushiMomentProfileUpdateRequest {
    FabushiMomentProfileUpdateRequest {
        actor_kind: author_kind_to_dto(profile.actor_kind),
        bot_id: profile.bot_id,
        display_name: (!profile.display_name.trim().is_empty())
            .then(|| profile.display_name.clone()),
        bio: Some(profile.bio.clone()),
        cover_image_url: profile.cover_image_url.clone(),
        cover_preset: Some(profile.cover_preset.clone()),
        avatar_shape: profile.avatar_shape.clone(),
        avatar_color: profile.avatar_color.clone(),
        avatar_url: profile.avatar_url.clone(),
    }
}

/// Uploads a local image file to `/api/v1/media` when authenticated and returns its
/// relative server stream URL (`/api/v1/media/stream/<file_id>`), registering local cache path.
pub async fn upload_local_image_for_moment(
    client: &Arc<TelegramClient>,
    local_path: &str,
) -> Option<String> {
    if std::env::var_os("GPUI_OFFLINE_TEST").is_some() || client.token().is_none() {
        return None;
    }
    let path = Path::new(local_path);
    let mime = guess_image_mime(path)?;
    let bytes = std::fs::read(path).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("moment.png")
        .to_string();
    let uploaded = client.upload_media(&fname, mime, bytes).await.ok()?;
    let fid = uploaded.file_id.trim().to_string();
    if fid.is_empty() {
        return None;
    }
    fabushi_desktop_ui::rich_meta::register_local_media_path(&fid, path.to_path_buf());
    Some(format!("/api/v1/media/stream/{fid}"))
}

/// Extracts the bare `<file_id>` from authenticated server media references such as
/// `/api/v1/media/stream/<fid>`, `/api/v1/media/<fid>`, or `http(s)://.../api/v1/media/(stream/)?<fid>`.
pub fn extract_moment_media_file_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_query = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    let lower = without_query.to_ascii_lowercase();
    let path = if lower.starts_with("http://") || lower.starts_with("https://") {
        let (_, after_scheme) = without_query.split_once("://")?;
        let slash_idx = after_scheme.find('/')?;
        &after_scheme[slash_idx..]
    } else {
        without_query
    };
    let rest = path
        .strip_prefix("/api/v1/media/stream/")
        .or_else(|| path.strip_prefix("/api/v1/media/"))?;
    let fid = rest.trim_matches('/');
    if fid.is_empty()
        || fid.eq_ignore_ascii_case("stream")
        || fid.eq_ignore_ascii_case("upload")
        || fid.contains('/')
        || fid.contains('\\')
        || fid.contains("..")
        || fid.contains('\0')
    {
        return None;
    }
    Some(fid.to_string())
}

fn safe_moment_media_cache_filename(fid: &str) -> String {
    let safe: String = fid
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!("moment_{safe}.img")
}

/// Merges server-returned Moment media items with originally staged local media items so
/// `local_path` entries stay intact in their original slots even when remote uploads fail.
pub fn merge_local_and_remote_moment_media(
    original_local: &[FeedMomentMedia],
    remote: Vec<FeedMomentMedia>,
) -> Vec<FeedMomentMedia> {
    if original_local.is_empty() {
        return remote;
    }
    let mut unused_remote: Vec<Option<FeedMomentMedia>> = remote.into_iter().map(Some).collect();
    let mut merged = Vec::with_capacity(original_local.len().max(unused_remote.len()));

    for orig in original_local {
        let orig_fid = orig
            .url
            .as_deref()
            .and_then(extract_moment_media_file_id);
        let matched_idx = unused_remote.iter().position(|slot| {
            let Some(rm) = slot.as_ref() else {
                return false;
            };
            (!orig.id.trim().is_empty() && rm.id == orig.id)
                || (orig.url.is_some() && rm.url == orig.url)
                || (orig_fid.is_some()
                    && rm.url.as_deref().and_then(extract_moment_media_file_id) == orig_fid)
        });
        if let Some(idx) = matched_idx {
            if let Some(mut rm) = unused_remote[idx].take() {
                if rm.local_path.is_none() {
                    rm.local_path = orig.local_path.clone();
                }
                if rm.mime_type.is_none() {
                    rm.mime_type = orig.mime_type.clone();
                }
                if rm.caption.is_none() {
                    rm.caption = orig.caption.clone();
                }
                merged.push(rm);
                continue;
            }
        }
        // Upload failed or omitted by server: keep the local staged image intact.
        merged.push(orig.clone());
    }

    for leftover in unused_remote.into_iter().flatten() {
        merged.push(leftover);
    }
    merged
}

/// Reconciles the server response of an idempotent Moments publish back into local SQLite,
/// preserving local media paths and any in-flight likes/comments.
/// Returns `false` if the user already deleted the local post before publish returned.
pub fn reconcile_published_moment_in_store(
    svc: &FabushiFeedService,
    local_id: &str,
    uploaded_local_media: &[FeedMomentMedia],
    mut remote_post: FeedPost,
) -> bool {
    remote_post.media =
        merge_local_and_remote_moment_media(uploaded_local_media, remote_post.media);

    let Some(cur_local) = svc.get_post(local_id).ok().flatten() else {
        return false;
    };

    if remote_post.id == local_id {
        for like in cur_local.likes {
            if !remote_post
                .likes
                .iter()
                .any(|l| l.actor_id == like.actor_id)
            {
                remote_post.likes.push(like);
            }
        }
        for cmt in cur_local.comments {
            if !remote_post.comments.iter().any(|c| c.id == cmt.id) {
                remote_post.comments.push(cmt);
            }
        }
        remote_post.is_liked = remote_post.is_liked || cur_local.is_liked;
        remote_post.like_count = remote_post.likes.len().min(u32::MAX as usize) as u32;
        remote_post.reply_count = remote_post.comments.len().min(u32::MAX as usize) as u32;
        if remote_post.media != cur_local.media
            && remote_post.updated_at_ms <= cur_local.updated_at_ms
        {
            remote_post.updated_at_ms = cur_local.updated_at_ms.saturating_add(1);
        }
        let _ = svc.upsert_remote_moments(vec![remote_post]);
        true
    } else {
        for like in cur_local.likes {
            if !remote_post
                .likes
                .iter()
                .any(|l| l.actor_id == like.actor_id)
            {
                let mut migrated = like;
                migrated.post_id = remote_post.id.clone();
                remote_post.likes.push(migrated);
            }
        }
        for cmt in cur_local.comments {
            if !remote_post.comments.iter().any(|c| c.id == cmt.id) {
                let mut migrated = cmt;
                migrated.post_id = remote_post.id.clone();
                remote_post.comments.push(migrated);
            }
        }
        remote_post.is_liked = remote_post.is_liked || cur_local.is_liked;
        remote_post.like_count = remote_post.likes.len().min(u32::MAX as usize) as u32;
        remote_post.reply_count = remote_post.comments.len().min(u32::MAX as usize) as u32;
        let _ = svc.delete_moment_post(local_id);
        let _ = svc.upsert_remote_moments(vec![remote_post]);
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CommentReconcileOutcome {
    AlreadyMatched,
    Reconciled,
    DeletedLocallyBeforeSync,
    PostMissing,
}

/// Atomically replaces the optimistic local comment ID (`local_comment_id`) with the canonical
/// server `canonical_comment` so comments never duplicate on subsequent syncs and remote comment
/// deletion always targets the canonical server comment ID.
pub(crate) fn reconcile_added_moment_comment_in_store(
    svc: &FabushiFeedService,
    post_id: &str,
    local_comment_id: &str,
    canonical_comment: FeedMomentComment,
) -> CommentReconcileOutcome {
    if canonical_comment.id == local_comment_id {
        return CommentReconcileOutcome::AlreadyMatched;
    }
    let Ok(Some(mut post)) = svc.get_post(post_id) else {
        return CommentReconcileOutcome::PostMissing;
    };
    let Some(local_idx) = post.comments.iter().position(|c| c.id == local_comment_id) else {
        if post.comments.iter().any(|c| c.id == canonical_comment.id) {
            return CommentReconcileOutcome::AlreadyMatched;
        }
        return CommentReconcileOutcome::DeletedLocallyBeforeSync;
    };

    post.comments.remove(local_idx);
    if !post.comments.iter().any(|c| c.id == canonical_comment.id) {
        let insert_at = local_idx.min(post.comments.len());
        post.comments.insert(insert_at, canonical_comment);
    }
    post.reply_count = post.comments.len().min(u32::MAX as usize) as u32;
    let _ = svc.upsert_remote_moments(vec![post]);
    CommentReconcileOutcome::Reconciled
}

/// Reconciles the authoritative likes list returned by `POST /api/v1/fabushi/moments/{id}/like`
/// back into local SQLite (both additions and unlikes).
pub(crate) fn reconcile_toggled_moment_likes_in_store(
    svc: &FabushiFeedService,
    post_id: &str,
    server_likes: Vec<FeedMomentLike>,
    liked_flag: bool,
    human_actor_id: Option<&str>,
    actor_kind: FeedAuthorKind,
) {
    let Ok(Some(mut post)) = svc.get_post(post_id) else {
        return;
    };
    post.likes = server_likes;
    post.like_count = post.likes.len().min(u32::MAX as usize) as u32;
    if let Some(h_aid) = human_actor_id.map(str::trim).filter(|s| !s.is_empty()) {
        post.is_liked = post.likes.iter().any(|l| l.actor_id == h_aid);
    } else if actor_kind == FeedAuthorKind::Human {
        post.is_liked = liked_flag;
    }
    let _ = svc.upsert_remote_moments(vec![post]);
}

fn can_sync_moments_remote(client: &TelegramClient) -> bool {
    std::env::var_os("GPUI_OFFLINE_TEST").is_none() && client.token().is_some()
}

impl super::workspace::CommunityWorkspace {
    /// Synchronizes live Human + Bot identities and Global vs Per-Bot entry context from `AppShell`.
    pub fn sync_moments_identities_and_context(
        &mut self,
        human: super::moments_state::MomentsIdentityOption,
        identities: Vec<super::moments_state::MomentsIdentityOption>,
        entry_context: super::moments_state::MomentsEntryContext,
        bound_bot: Option<super::moments_state::MomentsIdentityOption>,
        cx: &mut gpui::Context<Self>,
    ) {
        use super::moments_state::{MomentsEntryContext, MomentsSubView};

        let mut changed = false;
        let prev_entry = self.state.moments.entry_context.clone();
        let prev_bound_id = self
            .state
            .moments
            .bound_bot_identity
            .as_ref()
            .map(|b| b.actor_id.clone());

        if self.state.moments.human_identity.as_ref() != Some(&human) {
            self.state.moments.human_identity = Some(human.clone());
            changed = true;
        }
        if self.state.moments.identities != identities {
            self.state.moments.identities = identities;
            changed = true;
        }
        if self.state.moments.active_identity_id.trim().is_empty()
            || !self
                .state
                .moments
                .identities
                .iter()
                .any(|i| i.actor_id == self.state.moments.active_identity_id)
        {
            self.state.moments.active_identity_id = human.actor_id.clone();
            changed = true;
        }
        if self.state.moments.entry_context != entry_context {
            self.state.moments.entry_context = entry_context.clone();
            self.state.moments.close_transient_popovers();
            changed = true;
        }
        if self.state.moments.bound_bot_identity != bound_bot {
            self.state.moments.bound_bot_identity = bound_bot.clone();
            changed = true;
        }

        // Prevent stale X profile / bio-edit / vertical publish form state from leaking across any
        // entry context transition (Bot A -> Global, Bot A -> Human/Group chat, Global -> Bot B, Bot A -> Bot B).
        if prev_entry != entry_context {
            self.state.moments.feed_tab = super::moments_state::MomentsFeedTab::All;
            if self.state.moments.music_publish_open
                || !self.state.moments.music_publish_draft.artist.is_empty()
            {
                self.state.moments.music_publish_open = false;
                self.state.moments.music_publish_draft = Default::default();
                changed = true;
            }
            if self.state.moments.book_publish_open
                || !self.state.moments.book_publish_draft.author.is_empty()
            {
                self.state.moments.book_publish_open = false;
                self.state.moments.book_publish_draft = Default::default();
                changed = true;
            }
            if self.state.moments.shop_editor.open {
                self.state.moments.shop_editor = Default::default();
                changed = true;
            }
            if self.state.moments.editing_bio {
                self.state.moments.editing_bio = false;
                changed = true;
            }
            if self.state.active_input == super::state::ActiveCommunityInput::MomentProfileBio {
                self.state.blur_input();
                changed = true;
            }
            if let MomentsSubView::ProfileAlbum { actor_id } = &self.state.moments.sub_view {
                if let (MomentsEntryContext::Bot { .. }, Some(new_bot)) =
                    (&entry_context, &bound_bot)
                {
                    if prev_bound_id.as_deref() == Some(actor_id.as_str())
                        && new_bot.actor_id != *actor_id
                    {
                        self.state.moments.sub_view = MomentsSubView::ProfileAlbum {
                            actor_id: new_bot.actor_id.clone(),
                        };
                        self.state.moments.profile_tab =
                            super::moments_state::MomentsProfileTab::Posts;
                        changed = true;
                    } else if new_bot.actor_id != *actor_id {
                        self.state.moments.sub_view = MomentsSubView::Feed;
                        self.state.moments.profile_tab =
                            super::moments_state::MomentsProfileTab::Posts;
                        changed = true;
                    }
                } else {
                    self.state.moments.sub_view = MomentsSubView::Feed;
                    self.state.moments.profile_tab =
                        super::moments_state::MomentsProfileTab::Posts;
                    changed = true;
                }
            }
        }

        if changed {
            cx.notify();
        }
    }

    /// Enters Global Moments (`动态`) mode, defaulting to the current human user, and optionally
    /// opening the Moments Composer right away (e.g. when clicking `+` in the left sidebar).
    pub fn open_global_moments_view(
        &mut self,
        open_composer: bool,
        cx: &mut gpui::Context<Self>,
    ) {
        use super::moments_state::{MomentsEntryContext, MomentsFeedTab, MomentsProfileTab, MomentsSubView};

        self.state.editorial.legacy_community_mode = false;
        self.state.route = super::state::CommunityRoute::Feed;
        self.state.moments.entry_context = MomentsEntryContext::Global;
        self.state.moments.bound_bot_identity = None;
        self.state.moments.sub_view = MomentsSubView::Feed;
        self.state.moments.feed_tab = MomentsFeedTab::All;
        self.state.moments.profile_tab = MomentsProfileTab::Posts;
        self.state.moments.editing_bio = false;
        self.state.moments.close_transient_popovers();
        if let Some(ref human) = self.state.moments.human_identity {
            if self.state.moments.active_identity_id.trim().is_empty() {
                self.state.moments.active_identity_id = human.actor_id.clone();
            }
        }
        if open_composer {
            self.state.moments.composer_open = true;
            self.state.moments.composer_error = None;
            self.state
                .focus_input(super::state::ActiveCommunityInput::MomentComposerBody);
        }
        self.refresh_editorial_feed(cx);
        self.prefetch_visible_moment_media(cx);
        self.sync_moments_from_server(cx);
        cx.notify();
    }

    /// Prefetches authenticated `/api/v1/media/(stream/)?<fid>` assets referenced by visible
    /// Moment posts, actor avatars, and cover profiles into `<temp_dir>/fabushi_media_cache/moment_<safe>.img`,
    /// registering each path in `rich_meta::register_local_media_path` so GPUI renders them cleanly.
    pub(super) fn prefetch_visible_moment_media(&mut self, cx: &mut gpui::Context<Self>) {
        if !can_sync_moments_remote(&self.client) {
            return;
        }
        let Ok((expected_epoch, token)) = self.client.snapshot_pinned_session() else {
            return;
        };

        let mut candidate_urls: Vec<&str> = Vec::new();
        for post in &self.state.moments.posts {
            for m in &post.media {
                if let Some(ref u) = m.url {
                    candidate_urls.push(u.as_str());
                }
            }
            if let Some(ref u) = post.author_avatar_url {
                candidate_urls.push(u.as_str());
            }
            for like in &post.likes {
                if let Some(ref u) = like.actor_avatar_url {
                    candidate_urls.push(u.as_str());
                }
            }
            for cmt in &post.comments {
                if let Some(ref u) = cmt.author_avatar_url {
                    candidate_urls.push(u.as_str());
                }
            }
        }
        for prof in self.state.moments.profiles.values() {
            if let Some(ref u) = prof.cover_image_url {
                candidate_urls.push(u.as_str());
            }
            if let Some(ref u) = prof.avatar_url {
                candidate_urls.push(u.as_str());
            }
        }
        for ident in &self.state.moments.identities {
            if let Some(ref u) = ident.avatar_url {
                candidate_urls.push(u.as_str());
            }
        }
        if let Some(ref human) = self.state.moments.human_identity {
            if let Some(ref u) = human.avatar_url {
                candidate_urls.push(u.as_str());
            }
        }
        if let Some(ref bot) = self.state.moments.bound_bot_identity {
            if let Some(ref u) = bot.avatar_url {
                candidate_urls.push(u.as_str());
            }
        }
        for track in &self.state.moments.music_tracks {
            if let Some(ref u) = track.cover_image_url {
                candidate_urls.push(u.as_str());
            }
        }
        for album in &self.state.moments.music_albums {
            if let Some(ref u) = album.cover_image_url {
                candidate_urls.push(u.as_str());
            }
        }
        for book in &self.state.moments.books {
            if let Some(ref u) = book.cover_image_url {
                candidate_urls.push(u.as_str());
            }
        }
        for game in &self.state.moments.games {
            if let Some(ref u) = game.icon_url {
                candidate_urls.push(u.as_str());
            }
        }
        for goods in &self.state.moments.shop_goods {
            if let Some(ref u) = goods.cover_image_url {
                candidate_urls.push(u.as_str());
            }
            if let Some(ref u) = goods.seller_avatar_url {
                candidate_urls.push(u.as_str());
            }
        }

        const MAX_PREFETCH_BATCH: usize = 64;
        let mut to_fetch: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for raw in candidate_urls {
            let Some(fid) = extract_moment_media_file_id(raw) else {
                continue;
            };
            if !seen.insert(fid.clone()) {
                continue;
            }
            if fabushi_desktop_ui::rich_meta::lookup_local_media_path(&fid).is_some()
                || self.state.moments.prefetching_media_ids.contains(&fid)
            {
                continue;
            }
            to_fetch.push(fid);
            if to_fetch.len() >= MAX_PREFETCH_BATCH {
                break;
            }
        }
        if to_fetch.is_empty() {
            return;
        }
        for fid in &to_fetch {
            self.state.moments.prefetching_media_ids.insert(fid.clone());
        }

        let client = Arc::clone(&self.client);
        let rt_handle = self.facade.runtime_handle().clone();
        cx.spawn(
            async move |weak: gpui::WeakEntity<Self>, app: &mut gpui::AsyncApp| {
                for chunk in to_fetch.chunks(4) {
                    let chunk_ids: Vec<String> = chunk.to_vec();
                    let chunk_for_tokio = chunk_ids.clone();
                    let client_bg = Arc::clone(&client);
                    let token_bg = token.clone();
                    let downloaded_res =
                        super::workspace::run_on_community_tokio(&rt_handle, async move {
                            let cache_dir = std::env::temp_dir().join("fabushi_media_cache");
                            let _ = std::fs::create_dir_all(&cache_dir);
                            let futs = chunk_for_tokio.into_iter().map(|fid| {
                                let c = Arc::clone(&client_bg);
                                let tok = token_bg.clone();
                                let dir = cache_dir.clone();
                                async move {
                                    let bytes = match c
                                        .get_media_bytes_with_token(&tok, expected_epoch, &fid)
                                        .await
                                    {
                                        Ok(b) if !b.is_empty() => b,
                                        _ => return false,
                                    };
                                    let dest = dir.join(safe_moment_media_cache_filename(&fid));
                                    if std::fs::write(&dest, &bytes).is_ok() {
                                        fabushi_desktop_ui::rich_meta::register_local_media_path(
                                            &fid, dest,
                                        );
                                        return true;
                                    }
                                    false
                                }
                            });
                            futures::future::join_all(futs)
                                .await
                                .into_iter()
                                .any(|ok| ok)
                        })
                        .await;

                    let any_registered = downloaded_res.unwrap_or(false);
                    let alive = weak
                        .update(app, |this, cx| {
                            for fid in &chunk_ids {
                                this.state.moments.prefetching_media_ids.remove(fid);
                            }
                            if any_registered {
                                cx.notify();
                            }
                        })
                        .is_ok();
                    if !alive {
                        break;
                    }
                }
            },
        )
        .detach();
    }

    /// Pulls latest Moments posts (other humans & Bots) and profiles from `/api/v1/fabushi/moments`
    /// using the active rank mode (`recommended` or `latest`) and merges them idempotently into
    /// local `FabushiFeedService` while preserving hidden/dismissed state and filtering legacy
    /// operational plumbing trivia in `Recommended` mode.
    pub fn sync_moments_from_server(&mut self, cx: &mut gpui::Context<Self>) {
        if self.state.moments.is_syncing || !can_sync_moments_remote(&self.client) {
            return;
        }
        let Some(svc) = self.feed_service.clone() else {
            return;
        };
        self.state.moments.is_syncing = true;
        self.state.moments.sync_error = None;
        cx.notify();

        let client = Arc::clone(&self.client);
        let rt_handle = self.facade.runtime_handle().clone();
        let rank_mode = self.state.moments.rank_mode;
        let rank_mode_dto = rank_mode_to_dto(rank_mode);
        cx.spawn(
            async move |weak: gpui::WeakEntity<Self>, app: &mut gpui::AsyncApp| {
                let res = super::workspace::run_on_community_tokio(&rt_handle, async move {
                    client
                        .fabushi_moments_list_ranked_with_active_token(
                            None,
                            Some(120),
                            Some(rank_mode_dto),
                        )
                        .await
                })
                .await;

                let _ = weak.update(app, |this, cx| {
                    this.state.moments.is_syncing = false;
                    match res {
                        Ok(Ok(resp)) => {
                            let now_ms = chrono::Utc::now().timestamp_millis();
                            let profile_opt = svc.get_user_interest_profile().ok();
                            let allow_devops_plumbing = profile_opt.as_ref().is_some_and(|p| {
                                let (aff, zero_neg) = p.explicit_devops_debug_affinity(now_ms);
                                aff >= 0.70 && zero_neg
                            });

                            let mut remote_reasons: Vec<(String, String)> = Vec::new();
                            let mut remote_scores: Vec<(String, f32)> = Vec::new();
                            let mut mapped_posts: Vec<FeedPost> = Vec::with_capacity(resp.posts.len());

                            for dto in resp.posts {
                                if let Some(ref reason) = dto.recommendation_reason {
                                    let trimmed = reason.trim();
                                    if !trimmed.is_empty() {
                                        remote_reasons.push((dto.id.clone(), trimmed.to_string()));
                                    }
                                }
                                if let Some(score) = dto.recommendation_score {
                                    remote_scores.push((dto.id.clone(), score));
                                }
                                let mut post = feed_post_from_moment_dto(dto);
                                // Preserve local hidden/dismissed state so sync never resurrects hidden posts.
                                if let Ok(Some(local_existing)) = svc.get_post(&post.id) {
                                    if local_existing.dismissed {
                                        post.dismissed = true;
                                    }
                                }
                                // In Recommended mode, filter legacy server-cached internal bot plumbing trivia
                                // unless user explicitly has sustained devops/debug preference.
                                if rank_mode == MomentRankMode::Recommended
                                    && post.moment_origin == FeedPostOrigin::BotAutonomous
                                    && !allow_devops_plumbing
                                    && assess_internal_plumbing(
                                        &post.title,
                                        &post.body,
                                        &post.tags,
                                        None,
                                    )
                                    .is_plumbing
                                {
                                    continue;
                                }
                                mapped_posts.push(post);
                            }

                            let _ = svc.upsert_remote_moments(mapped_posts);
                            for prof_dto in resp.profiles {
                                let remote = feed_profile_from_moment_dto(prof_dto);
                                let should_apply = svc
                                    .get_moment_profile(&remote.actor_id)
                                    .ok()
                                    .flatten()
                                    .is_none_or(|local| remote.updated_at_ms >= local.updated_at_ms);
                                if should_apply {
                                    let _ = svc.upsert_moment_profile(remote);
                                }
                            }
                            this.state.moments.last_sync_ms = now_ms;
                            this.state.moments.sync_error = None;
                            this.refresh_editorial_feed(cx);
                            for (pid, reason) in remote_reasons {
                                this.state
                                    .moments
                                    .recommendation_reasons
                                    .entry(pid)
                                    .or_insert(reason);
                            }
                            for (pid, score) in remote_scores {
                                this.state
                                    .moments
                                    .recommendation_scores
                                    .entry(pid)
                                    .or_insert(score);
                            }
                            this.prefetch_visible_moment_media(cx);
                        }
                        Ok(Err(_)) | Err(_) => {
                            // Local-first: stay cleanly operational offline without noisy popups.
                            this.prefetch_visible_moment_media(cx);
                        }
                    }
                    cx.notify();
                });
            },
        )
        .detach();
    }

    pub(super) fn refresh_moments_with_sync(&mut self, cx: &mut gpui::Context<Self>) {
        self.refresh_editorial_feed(cx);
        self.sync_moments_from_server(cx);
    }

    pub fn open_moment_profile_album(
        &mut self,
        actor_id: String,
        cx: &mut gpui::Context<Self>,
    ) {
        let trimmed = actor_id.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        self.state.moments.close_transient_popovers();
        self.state.moments.editing_bio = false;
        self.state.moments.music_publish_open = false;
        self.state.moments.music_publish_draft = Default::default();
        self.state.moments.book_publish_open = false;
        self.state.moments.book_publish_draft = Default::default();
        self.state.moments.shop_editor = Default::default();
        self.state.moments.profile_tab = super::moments_state::MomentsProfileTab::Posts;
        self.state.moments.sub_view = super::moments_state::MomentsSubView::ProfileAlbum {
            actor_id: trimmed.clone(),
        };
        if self.has_active_editorial_input() {
            self.state.blur_input();
        }
        cx.notify();

        // Opportunistically hydrate remote cover & bio for this actor when authenticated.
        if can_sync_moments_remote(&self.client) {
            if let Some(svc) = self.feed_service.clone() {
                let client = Arc::clone(&self.client);
                let rt_handle = self.facade.runtime_handle().clone();
                cx.spawn(
                    async move |weak: gpui::WeakEntity<Self>, app: &mut gpui::AsyncApp| {
                        let res = super::workspace::run_on_community_tokio(&rt_handle, async move {
                            client
                                .fabushi_moments_get_profile_with_active_token(Some(&trimmed))
                                .await
                        })
                        .await;
                        if let Ok(Ok(resp)) = res {
                            let remote = feed_profile_from_moment_dto(resp.profile);
                            let should_apply = svc
                                .get_moment_profile(&remote.actor_id)
                                .ok()
                                .flatten()
                                .is_none_or(|local| remote.updated_at_ms >= local.updated_at_ms);
                            if should_apply {
                                let _ = svc.upsert_moment_profile(remote);
                            }
                            let _ = weak.update(app, |this, cx| {
                                this.refresh_editorial_feed(cx);
                                this.prefetch_visible_moment_media(cx);
                            });
                        }
                    },
                )
                .detach();
            }
        }
    }

    pub(super) fn return_to_moments_feed(&mut self, cx: &mut gpui::Context<Self>) {
        self.state.moments.sub_view = super::moments_state::MomentsSubView::Feed;
        self.state.moments.profile_tab = super::moments_state::MomentsProfileTab::Posts;
        self.state.moments.editing_bio = false;
        self.state.moments.close_transient_popovers();
        cx.notify();
    }

    pub fn set_moment_profile_tab(
        &mut self,
        tab: super::moments_state::MomentsProfileTab,
        cx: &mut gpui::Context<Self>,
    ) {
        if self.state.moments.profile_tab != tab {
            self.state.moments.profile_tab = tab;
            self.state.moments.close_transient_popovers();
            if tab.is_vertical_tab() {
                self.state.moments.composer_open = false;
            }
            if self.has_active_editorial_input() {
                self.state.blur_input();
            }
            self.emit_profile_vertical_tab_refresh(tab, cx);
            cx.notify();
        }
    }

    pub fn set_moment_feed_tab(
        &mut self,
        tab: super::moments_state::MomentsFeedTab,
        cx: &mut gpui::Context<Self>,
    ) {
        let changed = self.state.moments.feed_tab != tab;
        if changed {
            self.state.moments.feed_tab = tab;
            self.state.moments.close_transient_popovers();
            if tab.is_vertical_tab() {
                self.state.moments.composer_open = false;
            }
            if self.has_active_editorial_input() {
                self.state.blur_input();
            }
            self.emit_vertical_tab_refresh(tab, cx);
            cx.notify();
        }
    }

    fn emit_profile_vertical_tab_refresh(
        &mut self,
        tab: super::moments_state::MomentsProfileTab,
        cx: &mut gpui::Context<Self>,
    ) {
        use super::moments_state::MomentsProfileTab;
        use super::state::CommunityWorkspaceAction;
        match tab {
            MomentsProfileTab::CodeScenes => {
                self.emit_action(CommunityWorkspaceAction::RefreshCodeScenes, cx);
            }
            MomentsProfileTab::Music => {
                self.emit_action(CommunityWorkspaceAction::RefreshMomentsMusic, cx);
            }
            MomentsProfileTab::Books => {
                self.emit_action(CommunityWorkspaceAction::RefreshMomentsBooks, cx);
            }
            MomentsProfileTab::Games => {
                self.emit_action(CommunityWorkspaceAction::RefreshMomentsGames, cx);
            }
            MomentsProfileTab::Shop => {
                self.emit_action(CommunityWorkspaceAction::RefreshShopGoods, cx);
            }
            MomentsProfileTab::Posts | MomentsProfileTab::Media | MomentsProfileTab::Likes => {}
        }
    }

    fn emit_vertical_tab_refresh(
        &mut self,
        tab: super::moments_state::MomentsFeedTab,
        cx: &mut gpui::Context<Self>,
    ) {
        use super::moments_state::MomentsFeedTab;
        use super::state::CommunityWorkspaceAction;
        match tab {
            MomentsFeedTab::CodeScenes => {
                self.emit_action(CommunityWorkspaceAction::RefreshCodeScenes, cx);
            }
            MomentsFeedTab::Music => {
                self.emit_action(CommunityWorkspaceAction::RefreshMomentsMusic, cx);
            }
            MomentsFeedTab::Books => {
                self.emit_action(CommunityWorkspaceAction::RefreshMomentsBooks, cx);
            }
            MomentsFeedTab::Games => {
                self.emit_action(CommunityWorkspaceAction::RefreshMomentsGames, cx);
            }
            MomentsFeedTab::Shop => {
                self.emit_action(CommunityWorkspaceAction::RefreshShopGoods, cx);
            }
            MomentsFeedTab::All
            | MomentsFeedTab::Media
            | MomentsFeedTab::ActorPosts
            | MomentsFeedTab::Liked => {}
        }
    }

    pub(super) fn toggle_moment_identity_switcher(&mut self, cx: &mut gpui::Context<Self>) {
        let next = !self.state.moments.identity_switcher_open;
        self.state.moments.close_transient_popovers();
        self.state.moments.identity_switcher_open = next;
        cx.notify();
    }

    pub(super) fn select_moment_identity(
        &mut self,
        actor_id: String,
        cx: &mut gpui::Context<Self>,
    ) {
        self.state.moments.active_identity_id = actor_id.clone();
        self.state.moments.close_transient_popovers();
        self.state.moments.editing_bio = false;
        if matches!(
            self.state.moments.sub_view,
            super::moments_state::MomentsSubView::ProfileAlbum { .. }
        ) {
            self.state.moments.sub_view =
                super::moments_state::MomentsSubView::ProfileAlbum { actor_id };
            self.state.moments.profile_tab = super::moments_state::MomentsProfileTab::Posts;
        }
        cx.notify();
    }

    pub(super) fn toggle_moment_cover_picker(&mut self, cx: &mut gpui::Context<Self>) {
        let next = !self.state.moments.cover_picker_open;
        self.state.moments.close_transient_popovers();
        self.state.moments.cover_picker_open = next;
        cx.notify();
    }

    fn build_updated_header_profile(
        &self,
        cover_preset: Option<String>,
        cover_image_url: Option<Option<String>>,
        bio: Option<String>,
    ) -> FeedMomentProfile {
        let is_zh = self.language_id.starts_with("zh");
        let actor = self.state.moments.header_actor(is_zh);
        let existing = self.state.moments.profile_for_actor(&actor.actor_id).cloned();
        let mut profile = existing.unwrap_or_else(|| FeedMomentProfile {
            actor_id: actor.actor_id.clone(),
            actor_kind: actor.actor_kind,
            display_name: actor.display_name.clone(),
            bio: actor.bio.clone(),
            cover_image_url: None,
            cover_preset: fabushi_harness::feed::DEFAULT_COVER_PRESET.to_string(),
            avatar_shape: actor.avatar_shape.clone(),
            avatar_color: actor.avatar_color.clone(),
            avatar_url: actor.avatar_url.clone(),
            bot_id: actor.bot_id,
            updated_at_ms: chrono::Utc::now().timestamp_millis(),
        });
        profile.display_name = actor.display_name;
        profile.actor_kind = actor.actor_kind;
        profile.bot_id = actor.bot_id;
        if let Some(p) = cover_preset {
            profile.cover_preset = p;
        }
        if let Some(img_opt) = cover_image_url {
            profile.cover_image_url = img_opt;
        }
        if let Some(b) = bio {
            profile.bio = b;
        }
        profile.updated_at_ms = chrono::Utc::now().timestamp_millis();
        profile
    }

    fn persist_and_sync_moment_profile(
        &mut self,
        profile: FeedMomentProfile,
        cx: &mut gpui::Context<Self>,
    ) {
        if let Some(svc) = self.feed_service.clone() {
            if let Ok(saved) = svc.upsert_moment_profile(profile.clone()) {
                self.state
                    .moments
                    .profiles
                    .insert(saved.actor_id.clone(), saved.clone());
                self.refresh_editorial_feed(cx);
                if can_sync_moments_remote(&self.client) {
                    let client = Arc::clone(&self.client);
                    let rt_handle = self.facade.runtime_handle().clone();
                    rt_handle.spawn(async move {
                        let mut remote_prof = saved;
                        if let Some(cover) = remote_prof.cover_image_url.clone() {
                            let is_local_file = !cover.starts_with("http://")
                                && !cover.starts_with("https://")
                                && !cover.starts_with("/api/v1/media/")
                                && Path::new(&cover).is_file();
                            if is_local_file {
                                remote_prof.cover_image_url =
                                    upload_local_image_for_moment(&client, &cover).await;
                            }
                        }
                        let req = profile_update_request_from_profile(&remote_prof);
                        let _ = client
                            .fabushi_moments_update_profile_with_active_token(&req)
                            .await;
                    });
                }
            }
        } else {
            self.state
                .moments
                .profiles
                .insert(profile.actor_id.clone(), profile);
            cx.notify();
        }
    }

    pub(super) fn set_moment_cover_preset(
        &mut self,
        preset_id: String,
        cx: &mut gpui::Context<Self>,
    ) {
        self.state.moments.cover_picker_open = false;
        let profile = self.build_updated_header_profile(Some(preset_id), Some(None), None);
        self.persist_and_sync_moment_profile(profile, cx);
    }

    pub(super) fn clear_moment_cover_image(&mut self, cx: &mut gpui::Context<Self>) {
        self.state.moments.cover_picker_open = false;
        let profile = self.build_updated_header_profile(
            Some(fabushi_harness::feed::DEFAULT_COVER_PRESET.to_string()),
            Some(None),
            None,
        );
        self.persist_and_sync_moment_profile(profile, cx);
    }

    pub(super) fn pick_moment_cover_image(&mut self, cx: &mut gpui::Context<Self>) {
        self.state.moments.cover_picker_open = false;
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn(
            async move |weak: gpui::WeakEntity<Self>, app: &mut gpui::AsyncApp| {
                if let Ok(Ok(Some(paths))) = rx.await {
                    if let Some(first) = paths.into_iter().find(|p| guess_image_mime(p).is_some()) {
                        let path_str = first.to_string_lossy().to_string();
                        let _ = weak.update(app, |this, cx| {
                            let profile =
                                this.build_updated_header_profile(None, Some(Some(path_str)), None);
                            this.persist_and_sync_moment_profile(profile, cx);
                        });
                    }
                }
            },
        )
        .detach();
    }

    pub(super) fn begin_edit_moment_bio(&mut self, cx: &mut gpui::Context<Self>) {
        let is_zh = self.language_id.starts_with("zh");
        let actor = self.state.moments.header_actor(is_zh);
        let cur = self
            .state
            .moments
            .bio_for_actor(&actor.actor_id, &actor.bio);
        self.state.moments.bio_draft = cur;
        self.state.moments.editing_bio = true;
        self.state.moments.close_transient_popovers();
        self.state
            .focus_input(super::state::ActiveCommunityInput::MomentProfileBio);
        cx.notify();
    }

    pub(super) fn cancel_edit_moment_bio(&mut self, cx: &mut gpui::Context<Self>) {
        self.state.moments.editing_bio = false;
        if self.state.active_input == super::state::ActiveCommunityInput::MomentProfileBio {
            self.state.blur_input();
        }
        cx.notify();
    }

    pub(super) fn save_moment_profile_bio(&mut self, cx: &mut gpui::Context<Self>) {
        if !self.require_host_auth_for_write(
            "登录后即可编辑动态主页简介",
            "Sign in to edit your Moments bio",
            cx,
        ) {
            return;
        }
        let bio = self.state.moments.bio_draft.trim().to_string();
        self.state.moments.editing_bio = false;
        if self.state.active_input == super::state::ActiveCommunityInput::MomentProfileBio {
            self.state.blur_input();
        }
        let profile = self.build_updated_header_profile(None, None, Some(bio));
        self.persist_and_sync_moment_profile(profile, cx);
    }

    pub(super) fn open_moment_composer(&mut self, cx: &mut gpui::Context<Self>) {
        if !self.require_host_auth_for_write(
            "登录后即可发布动态",
            "Sign in to publish a Moment",
            cx,
        ) {
            return;
        }
        self.state.moments.close_transient_popovers();
        if self.state.moments.feed_tab.is_vertical_tab() {
            self.state.moments.feed_tab = super::moments_state::MomentsFeedTab::All;
        }
        if self.state.moments.profile_tab.is_vertical_tab() {
            self.state.moments.profile_tab = super::moments_state::MomentsProfileTab::Posts;
        }
        self.state.moments.composer_open = true;
        self.state.moments.composer_error = None;
        self.state
            .focus_input(super::state::ActiveCommunityInput::MomentComposerBody);
        cx.notify();
    }

    pub(super) fn close_moment_composer(&mut self, cx: &mut gpui::Context<Self>) {
        self.state.moments.composer_open = false;
        self.state.moments.composer_error = None;
        if matches!(
            self.state.active_input,
            super::state::ActiveCommunityInput::MomentComposerBody
                | super::state::ActiveCommunityInput::MomentComposerTags
        ) {
            self.state.blur_input();
        }
        cx.notify();
    }

    pub(super) fn pick_moment_composer_images(&mut self, cx: &mut gpui::Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn(
            async move |weak: gpui::WeakEntity<Self>, app: &mut gpui::AsyncApp| {
                if let Ok(Ok(Some(paths))) = rx.await {
                    let _ = weak.update(app, |this, cx| {
                        let mut added = false;
                        for path in paths {
                            if this.state.moments.composer_media.len()
                                >= fabushi_harness::feed::MAX_MOMENT_MEDIA_ITEMS
                            {
                                break;
                            }
                            let Some(mime) = guess_image_mime(&path) else {
                                continue;
                            };
                            let lp = path.to_string_lossy().to_string();
                            if this
                                .state
                                .moments
                                .composer_media
                                .iter()
                                .any(|m| m.local_path == lp)
                            {
                                continue;
                            }
                            let filename = path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("photo.png")
                                .to_string();
                            this.state.moments.composer_media.push(
                                super::moments_state::MomentDraftMediaItem {
                                    local_path: lp,
                                    filename,
                                    mime_type: mime.to_string(),
                                },
                            );
                            added = true;
                        }
                        if added {
                            this.state.moments.composer_error = None;
                            cx.notify();
                        }
                    });
                }
            },
        )
        .detach();
    }

    pub(super) fn remove_moment_composer_image(
        &mut self,
        idx: usize,
        cx: &mut gpui::Context<Self>,
    ) {
        if idx < self.state.moments.composer_media.len() {
            self.state.moments.composer_media.remove(idx);
            cx.notify();
        }
    }

    pub(super) fn submit_moment_post(&mut self, cx: &mut gpui::Context<Self>) {
        if !self.require_host_auth_for_write(
            "登录后即可发布动态",
            "Sign in to publish a Moment",
            cx,
        ) {
            return;
        }
        let lang = self.language_id.as_str();
        let is_zh = lang.starts_with("zh");
        let body = self.state.moments.composer_body_draft.trim().to_string();
        if body.is_empty() {
            self.state.moments.composer_error = Some(
                fabushi_desktop_ui::i18n::tr_str(lang, "请输入动态正文内容", "Please enter some text to post")
                    .to_string(),
            );
            cx.notify();
            return;
        }
        let Some(svc) = self.feed_service.clone() else {
            self.state.moments.composer_error = Some(
                fabushi_desktop_ui::i18n::tr_str(lang, "本地动态服务尚未就绪", "Local feed service not ready")
                    .to_string(),
            );
            cx.notify();
            return;
        };

        let actor = self.state.moments.active_identity(is_zh);
        let tags = super::moments_state::parse_tags_input(&self.state.moments.composer_tags_draft);
        let staged_media = self.state.moments.composer_media.clone();
        let media: Vec<FeedMomentMedia> = staged_media
            .iter()
            .enumerate()
            .map(|(i, item)| FeedMomentMedia {
                id: format!("local_img_{i}"),
                url: None,
                local_path: Some(item.local_path.clone()),
                caption: None,
                width: None,
                height: None,
                mime_type: Some(item.mime_type.clone()),
            })
            .collect();

        let input = fabushi_harness::feed::PublishMomentInput {
            author: actor.to_moment_actor_identity(),
            title: None,
            body,
            media,
            tags,
            moment_origin: FeedPostOrigin::Manual,
            ..Default::default()
        };

        let composer_visibility = self.state.moments.composer_visibility;
        match svc.publish_moment(input) {
            Ok(created) => {
                self.state.moments.composer_body_draft.clear();
                self.state.moments.composer_tags_draft.clear();
                self.state.moments.composer_media.clear();
                self.state.moments.composer_visibility =
                    fabushi_proto::moderation_contracts::ContentVisibility::Public;
                self.state.moments.composer_error = None;
                self.state.moments.composer_open = false;
                self.state.blur_input();
                self.refresh_editorial_feed(cx);

                if can_sync_moments_remote(&self.client) {
                    let client = Arc::clone(&self.client);
                    let svc_bg = Arc::clone(&svc);
                    let rt_handle = self.facade.runtime_handle().clone();
                    rt_handle.spawn(async move {
                        let local_id = created.id.clone();
                        let mut post_for_remote = created;
                        for m in &mut post_for_remote.media {
                            if m.url.is_none() {
                                if let Some(ref lp) = m.local_path {
                                    m.url = upload_local_image_for_moment(&client, lp).await;
                                }
                            }
                        }
                        let uploaded_local_media = post_for_remote.media.clone();
                        let req = publish_request_from_feed_post_with_visibility(
                            &post_for_remote,
                            composer_visibility,
                        );
                        match client
                            .fabushi_moments_publish_with_id_with_active_token(Some(&local_id), &req)
                            .await
                        {
                            Ok(resp) => {
                                let remote_post = feed_post_from_moment_dto(resp.post);
                                let remote_id = remote_post.id.clone();
                                if !reconcile_published_moment_in_store(
                                    &svc_bg,
                                    &local_id,
                                    &uploaded_local_media,
                                    remote_post,
                                ) {
                                    let _ = client
                                        .fabushi_moments_delete_with_active_token(&remote_id)
                                        .await;
                                }
                            }
                            Err(err) => {
                                eprintln!(
                                    "[MomentsSync] Failed syncing locally composed moment {local_id} to /api/v1/fabushi/moments: {err}"
                                );
                            }
                        }
                    });
                }
            }
            Err(err) => {
                self.state.moments.composer_error = Some(err.to_string());
                cx.notify();
            }
        }
    }

    pub(super) fn toggle_moment_post_action_popover(
        &mut self,
        post_id: String,
        cx: &mut gpui::Context<Self>,
    ) {
        if self.state.moments.action_popover_post_id.as_deref() == Some(post_id.as_str()) {
            self.state.moments.action_popover_post_id = None;
        } else {
            self.state.moments.close_transient_popovers();
            self.state.moments.action_popover_post_id = Some(post_id);
        }
        cx.notify();
    }

    pub fn toggle_moment_like(&mut self, post_id: String, cx: &mut gpui::Context<Self>) {
        self.state.moments.action_popover_post_id = None;
        if !self.require_host_auth_for_write(
            "登录后即可点赞互动",
            "Sign in to like Moments",
            cx,
        ) {
            return;
        }
        let is_zh = self.language_id.starts_with("zh");
        let actor = self
            .state
            .moments
            .active_identity(is_zh)
            .to_moment_actor_identity();
        let svc_opt = self.feed_service.clone();
        if let Some(ref svc) = svc_opt {
            let _ = svc.toggle_moment_like(&post_id, actor.clone());
            self.refresh_editorial_feed(cx);
        }
        if can_sync_moments_remote(&self.client) {
            let client = Arc::clone(&self.client);
            let req = toggle_like_request_from_identity(&actor);
            let actor_kind = actor.actor_kind;
            let human_actor_id = self
                .state
                .moments
                .human_identity
                .as_ref()
                .map(|h| h.actor_id.clone());
            let pid = post_id;
            self.facade.runtime_handle().spawn(async move {
                if let Ok(resp) = client
                    .fabushi_moments_toggle_like_with_active_token(&pid, &req)
                    .await
                {
                    if let Some(svc_bg) = svc_opt {
                        let server_likes: Vec<FeedMomentLike> =
                            resp.likes.into_iter().map(like_from_dto).collect();
                        reconcile_toggled_moment_likes_in_store(
                            &svc_bg,
                            &pid,
                            server_likes,
                            resp.liked,
                            human_actor_id.as_deref(),
                            actor_kind,
                        );
                    }
                }
            });
        }
    }

    pub(super) fn begin_moment_comment(
        &mut self,
        post_id: String,
        reply_to_comment_id: Option<String>,
        reply_to_author_name: Option<String>,
        cx: &mut gpui::Context<Self>,
    ) {
        self.state.moments.close_transient_popovers();
        if !self.require_host_auth_for_write(
            "登录后即可发表评论",
            "Sign in to comment on Moments",
            cx,
        ) {
            return;
        }
        if self.state.moments.commenting_post_id.as_deref() != Some(post_id.as_str()) {
            self.state.moments.comment_draft.clear();
        }
        self.state.moments.commenting_post_id = Some(post_id);
        self.state.moments.comment_reply_to_id = reply_to_comment_id;
        self.state.moments.comment_reply_to_name = reply_to_author_name;
        self.state
            .focus_input(super::state::ActiveCommunityInput::MomentCommentInput);
        cx.notify();
    }

    pub(super) fn cancel_moment_comment(&mut self, cx: &mut gpui::Context<Self>) {
        self.state.moments.commenting_post_id = None;
        self.state.moments.comment_reply_to_id = None;
        self.state.moments.comment_reply_to_name = None;
        self.state.moments.comment_draft.clear();
        if self.state.active_input == super::state::ActiveCommunityInput::MomentCommentInput {
            self.state.blur_input();
        }
        cx.notify();
    }

    pub(super) fn submit_moment_comment(&mut self, cx: &mut gpui::Context<Self>) {
        if !self.require_host_auth_for_write(
            "登录后即可发表评论",
            "Sign in to post a comment",
            cx,
        ) {
            return;
        }
        let Some(post_id) = self.state.moments.commenting_post_id.clone() else {
            return;
        };
        let body = self.state.moments.comment_draft.trim().to_string();
        if body.is_empty() {
            return;
        }
        let is_zh = self.language_id.starts_with("zh");
        let actor = self
            .state
            .moments
            .active_identity(is_zh)
            .to_moment_actor_identity();
        let input = AddMomentCommentInput {
            post_id: post_id.clone(),
            author: actor,
            body,
            reply_to_comment_id: self.state.moments.comment_reply_to_id.clone(),
            reply_to_author_name: self.state.moments.comment_reply_to_name.clone(),
        };
        if let Some(svc) = self.feed_service.clone() {
            if let Ok(local_comment) = svc.add_moment_comment(input.clone()) {
                let local_comment_id = local_comment.id.clone();
                self.cancel_moment_comment(cx);
                self.refresh_editorial_feed(cx);
                if can_sync_moments_remote(&self.client) {
                    let client = Arc::clone(&self.client);
                    let svc_bg = Arc::clone(&svc);
                    let req = add_comment_request_from_input(&input);
                    self.facade.runtime_handle().spawn(async move {
                        if let Ok(resp) = client
                            .fabushi_moments_add_comment_with_active_token(&post_id, &req)
                            .await
                        {
                            let canonical = comment_from_dto(resp.comment);
                            let canonical_id = canonical.id.clone();
                            let outcome = reconcile_added_moment_comment_in_store(
                                &svc_bg,
                                &post_id,
                                &local_comment_id,
                                canonical,
                            );
                            if outcome == CommentReconcileOutcome::DeletedLocallyBeforeSync {
                                let _ = client
                                    .fabushi_moments_delete_comment_with_active_token(
                                        &post_id,
                                        &canonical_id,
                                    )
                                    .await;
                            }
                        }
                    });
                }
            }
        }
    }

    pub(super) fn delete_moment_comment(
        &mut self,
        post_id: String,
        comment_id: String,
        cx: &mut gpui::Context<Self>,
    ) {
        if !self.require_host_auth_for_write(
            "登录后即可管理评论",
            "Sign in to manage comments",
            cx,
        ) {
            return;
        }
        if let Some(svc) = self.feed_service.clone() {
            let _ = svc.delete_moment_comment(&comment_id, None);
            self.refresh_editorial_feed(cx);
        }
        if can_sync_moments_remote(&self.client) {
            let client = Arc::clone(&self.client);
            self.facade.runtime_handle().spawn(async move {
                let _ = client
                    .fabushi_moments_delete_comment_with_active_token(&post_id, &comment_id)
                    .await;
            });
        }
    }

    pub(super) fn delete_moment_post(&mut self, post_id: String, cx: &mut gpui::Context<Self>) {
        self.state.moments.action_popover_post_id = None;
        if !self.require_host_auth_for_write(
            "登录后即可删除动态",
            "Sign in to delete Moments",
            cx,
        ) {
            return;
        }
        if let Some(svc) = self.feed_service.clone() {
            let _ = svc.delete_moment_post(&post_id);
            self.refresh_editorial_feed(cx);
        } else {
            self.state.moments.posts.retain(|p| p.id != post_id);
            cx.notify();
        }
        if can_sync_moments_remote(&self.client) {
            let client = Arc::clone(&self.client);
            self.facade.runtime_handle().spawn(async move {
                let _ = client
                    .fabushi_moments_delete_with_active_token(&post_id)
                    .await;
            });
        }
    }

    pub(super) fn ask_active_bot_publish_moment(&mut self, cx: &mut gpui::Context<Self>) {
        let is_zh = self.language_id.starts_with("zh");
        let active = self.state.moments.active_identity(is_zh);
        if let Some(bot_user_id) = active.bot_id {
            self.ask_specific_bot_publish_moment(
                bot_user_id,
                active.chat_id,
                active.display_name,
                cx,
            );
        }
    }

    pub(super) fn ask_specific_bot_publish_moment(
        &mut self,
        bot_user_id: i64,
        chat_id: Option<u64>,
        bot_name: String,
        cx: &mut gpui::Context<Self>,
    ) {
        self.state.moments.composer_open = false;
        self.state.moments.close_transient_popovers();
        self.state.blur_input();
        if !self.require_host_auth_for_write(
            "登录后即可让 AI 助手发布动态",
            "Sign in to ask your bot to publish a Moment",
            cx,
        ) {
            return;
        }
        self.emit_action(
            super::state::CommunityWorkspaceAction::AskBotPublishMoment {
                bot_user_id,
                chat_id,
                bot_name,
            },
            cx,
        );
    }

    pub(super) fn set_moment_rank_mode(
        &mut self,
        mode: MomentRankMode,
        cx: &mut gpui::Context<Self>,
    ) {
        if self.state.moments.rank_mode == mode {
            return;
        }
        self.state.moments.rank_mode = mode;
        self.refresh_editorial_feed(cx);
        self.sync_moments_from_server(cx);
    }

    pub(super) fn toggle_moment_reco_profile_panel(&mut self, cx: &mut gpui::Context<Self>) {
        self.state.moments.reco_profile_open = !self.state.moments.reco_profile_open;
        if self.state.moments.reco_profile_open {
            if let Some(ref svc) = self.feed_service {
                self.state.moments.recommendation_brief = svc.get_recommendation_brief().ok();
            }
        }
        cx.notify();
    }

    pub(super) fn submit_moment_feedback(
        &mut self,
        post_id: String,
        feedback: MomentFeedbackKind,
        reason: Option<String>,
        cx: &mut gpui::Context<Self>,
    ) {
        self.state.moments.action_popover_post_id = None;
        let lang = self.language_id.clone();
        if let Some(svc) = self.feed_service.clone() {
            let _ = svc.record_moment_feedback(&post_id, feedback.clone(), reason.as_deref());
            self.refresh_editorial_feed(cx);
        } else if matches!(
            feedback,
            MomentFeedbackKind::NotInterested | MomentFeedbackKind::Hide
        ) {
            self.state.moments.posts.retain(|p| p.id != post_id);
            cx.notify();
        }

        let toast_opt = match &feedback {
            MomentFeedbackKind::NotInterested => Some(
                fabushi_desktop_ui::i18n::tr_str(&lang, "已减少此类内容推荐", "Showing fewer posts like this")
                    .to_string(),
            ),
            MomentFeedbackKind::Hide => {
                Some(fabushi_desktop_ui::i18n::tr_str(&lang, "已隐藏此动态", "Post hidden").to_string())
            }
            MomentFeedbackKind::MuteTopic { topic } => Some(if lang.starts_with("zh") {
                format!("已减少「#{topic}」相关内容")
            } else {
                format!("Muted topic \"#{topic}\"")
            }),
            MomentFeedbackKind::MuteAuthor { .. } => Some(
                fabushi_desktop_ui::i18n::tr_str(
                    &lang,
                    "已屏蔽该作者的自动总结",
                    "Muted auto insights from this author",
                )
                .to_string(),
            ),
            _ => None,
        };
        if let Some(text) = toast_opt {
            self.emit_action(
                super::state::CommunityWorkspaceAction::ShowToast {
                    text,
                    is_error: false,
                },
                cx,
            );
        }

        if can_sync_moments_remote(&self.client) && !post_id.trim().is_empty() {
            let client = Arc::clone(&self.client);
            let req = feedback_request_from_kind(&feedback, reason);
            self.facade.runtime_handle().spawn(async move {
                let _ = client
                    .fabushi_moments_submit_feedback_with_active_token(&post_id, &req)
                    .await;
            });
        }
    }

    pub(super) fn record_proactive_feedback_for_post(
        &self,
        post_id: &str,
        feedback: fabushi_harness::ProactiveFeedbackKind,
        suppress_days: Option<u32>,
    ) {
        let Some(ref proactive) = self.proactive_service else {
            return;
        };
        let owned_fallback;
        let post: &FeedPost = if let Some(found) = self
            .state
            .moments
            .posts
            .iter()
            .find(|p| p.id == post_id)
        {
            found
        } else if let Some(found) = self
            .feed_service
            .as_ref()
            .and_then(|svc| svc.get_post(post_id).ok().flatten())
        {
            owned_fallback = found;
            &owned_fallback
        } else {
            return;
        };
        let bot_id = post
            .author_bot_id
            .filter(|&id| id > 0)
            .map(|id| id.to_string())
            .or_else(|| {
                post.author_id
                    .as_deref()
                    .and_then(super::moments_state::parse_bot_id_from_actor_id)
                    .map(|id| id.to_string())
            })
            .unwrap_or_else(|| "777000".to_string());
        let commitment_id = infer_commitment_id_from_post(post);
        let category_key = post
            .dedup_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| infer_butler_archetype_from_post(post))
            .or_else(|| {
                post.tags
                    .first()
                    .map(|t| t.trim().trim_start_matches('#').to_string())
                    .filter(|t| !t.is_empty())
            });
        let _ = proactive.record_feedback(
            &bot_id,
            commitment_id.as_deref(),
            post.dedup_key.as_deref(),
            category_key.as_deref(),
            feedback,
            suppress_days,
        );
    }

    /// 1-tap `[以后少发这类]` butler feedback: suppresses this category in `FabushiProactiveService`,
    /// records a negative signal in `UserInterestProfile`, and immediately dismisses the card.
    pub(super) fn submit_butler_moment_less_like_this(
        &mut self,
        post_id: String,
        cx: &mut gpui::Context<Self>,
    ) {
        self.record_proactive_feedback_for_post(
            &post_id,
            fabushi_harness::ProactiveFeedbackKind::MutedTopic,
            Some(7),
        );
        let primary_tag = self
            .state
            .moments
            .posts
            .iter()
            .find(|p| p.id == post_id)
            .and_then(|p| p.tags.first())
            .map(|t| t.trim().trim_start_matches('#').to_string())
            .filter(|t| !t.is_empty());
        if let (Some(svc), Some(tag)) = (self.feed_service.clone(), primary_tag) {
            let _ = svc.record_moment_feedback(
                &post_id,
                MomentFeedbackKind::MuteTopic { topic: tag },
                Some("butler_less_like_this"),
            );
        }
        self.submit_moment_feedback(
            post_id,
            MomentFeedbackKind::NotInterested,
            Some("butler_less_like_this".to_string()),
            cx,
        );
    }

    pub(super) fn trigger_organize_living_moments_now(&mut self, cx: &mut gpui::Context<Self>) {
        if self.state.moments.butler_status.is_organizing || self.state.editorial.is_generating {
            return;
        }
        self.state.moments.butler_status.is_organizing = true;
        self.state.moments.close_transient_popovers();
        self.emit_action(
            super::state::CommunityWorkspaceAction::OrganizeLivingMomentsNow,
            cx,
        );
    }

    pub(super) fn unmute_moment_topic(&mut self, topic: String, cx: &mut gpui::Context<Self>) {
        let trimmed = topic.trim().to_ascii_lowercase();
        if trimmed.is_empty() {
            return;
        }
        if let Some(svc) = self.feed_service.clone() {
            if let Ok(mut profile) = svc.get_user_interest_profile() {
                profile
                    .muted_topics
                    .retain(|m| !m.eq_ignore_ascii_case(&trimmed));
                let _ = svc.store().save_user_interest_profile(&profile);
                self.refresh_editorial_feed(cx);
            }
        }
    }

    pub(super) fn clear_avoided_moment_topic(
        &mut self,
        topic: String,
        cx: &mut gpui::Context<Self>,
    ) {
        let trimmed = topic.trim().to_ascii_lowercase();
        if trimmed.is_empty() {
            return;
        }
        if let Some(svc) = self.feed_service.clone() {
            if let Ok(mut profile) = svc.get_user_interest_profile() {
                if let Some(entry) = profile.topics.get_mut(&trimmed) {
                    entry.neg_weight = 0.0;
                    entry.neg_events = 0;
                }
                profile
                    .muted_topics
                    .retain(|m| !m.eq_ignore_ascii_case(&trimmed));
                let _ = svc.store().save_user_interest_profile(&profile);
                self.refresh_editorial_feed(cx);
            }
        }
    }

    pub(super) fn unmute_moment_author(
        &mut self,
        author_id: String,
        cx: &mut gpui::Context<Self>,
    ) {
        let trimmed = author_id.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some(svc) = self.feed_service.clone() {
            if let Ok(mut profile) = svc.get_user_interest_profile() {
                profile
                    .muted_authors
                    .retain(|m| !m.eq_ignore_ascii_case(trimmed));
                let _ = svc.store().save_user_interest_profile(&profile);
                self.refresh_editorial_feed(cx);
            }
        }
    }

    pub(super) fn record_moment_click_and_mark_read(
        &mut self,
        post_id: String,
        cx: &mut gpui::Context<Self>,
    ) {
        self.mark_editorial_post_read(post_id.clone(), cx);
        if let Some(ref svc) = self.feed_service {
            let _ = svc.record_moment_feedback(&post_id, MomentFeedbackKind::Click, None);
        }
        if can_sync_moments_remote(&self.client) && !post_id.trim().is_empty() {
            let client = Arc::clone(&self.client);
            let req = feedback_request_from_kind(&MomentFeedbackKind::Click, None);
            self.facade.runtime_handle().spawn(async move {
                let _ = client
                    .fabushi_moments_submit_feedback_with_active_token(&post_id, &req)
                    .await;
            });
        }
    }

    pub(super) fn record_visible_moment_impressions(&mut self, post_ids: Vec<String>) {
        let Some(svc) = self.feed_service.clone() else {
            return;
        };
        let mut newly_seen = Vec::new();
        for pid in post_ids.into_iter().take(12) {
            if !pid.trim().is_empty()
                && self.state.moments.seen_impression_post_ids.insert(pid.clone())
            {
                newly_seen.push(pid);
            }
        }
        if newly_seen.is_empty() {
            return;
        }
        for pid in newly_seen {
            let _ = svc.record_moment_feedback(&pid, MomentFeedbackKind::Impression, None);
        }
    }

    pub(super) fn toggle_moment_body_expanded(
        &mut self,
        post_id: String,
        cx: &mut gpui::Context<Self>,
    ) {
        let now_ms = chrono::Utc::now().timestamp_millis();
        if self.state.moments.expanded_body_post_ids.remove(&post_id) {
            // Closing an expanded post after >= 3s emits a Dwell engagement signal.
            if let Some(opened_at) = self.state.moments.expanded_opened_at_ms.remove(&post_id) {
                let dwell_ms = now_ms.saturating_sub(opened_at).max(0) as u64;
                if dwell_ms >= 3_000 {
                    let fb = MomentFeedbackKind::Dwell { dwell_ms };
                    if let Some(ref svc) = self.feed_service {
                        let _ = svc.record_moment_feedback(&post_id, fb.clone(), None);
                    }
                    if can_sync_moments_remote(&self.client) {
                        let client = Arc::clone(&self.client);
                        let req = feedback_request_from_kind(&fb, None);
                        let pid = post_id.clone();
                        self.facade.runtime_handle().spawn(async move {
                            let _ = client
                                .fabushi_moments_submit_feedback_with_active_token(&pid, &req)
                                .await;
                        });
                    }
                }
            }
        } else {
            self.state
                .moments
                .expanded_body_post_ids
                .insert(post_id.clone());
            self.state
                .moments
                .expanded_opened_at_ms
                .insert(post_id.clone(), now_ms);
            if let Some(ref svc) = self.feed_service {
                let _ = svc.record_moment_feedback(&post_id, MomentFeedbackKind::Click, None);
            }
            if can_sync_moments_remote(&self.client) && !post_id.trim().is_empty() {
                let client = Arc::clone(&self.client);
                let req = feedback_request_from_kind(&MomentFeedbackKind::Click, None);
                let pid = post_id.clone();
                self.facade.runtime_handle().spawn(async move {
                    let _ = client
                        .fabushi_moments_submit_feedback_with_active_token(&pid, &req)
                        .await;
                });
            }
        }
        cx.notify();
    }

    pub(super) fn toggle_moment_comments_expanded(
        &mut self,
        post_id: String,
        cx: &mut gpui::Context<Self>,
    ) {
        if !self
            .state
            .moments
            .expanded_comments_post_ids
            .remove(&post_id)
        {
            self.state
                .moments
                .expanded_comments_post_ids
                .insert(post_id);
        }
        cx.notify();
    }

    // ── Integrated Moments Vertical Tabs (Music / Books / Games / Shop) Shell Bridge ──

    /// Navigates directly to a specific `MomentsFeedTab` (e.g. from deep links or `OpenCreationDetail`).
    pub fn open_moments_tab(
        &mut self,
        tab: super::moments_state::MomentsFeedTab,
        cx: &mut gpui::Context<Self>,
    ) {
        self.state.editorial.legacy_community_mode = false;
        self.state.route = super::state::CommunityRoute::Feed;
        self.state.moments.sub_view = super::moments_state::MomentsSubView::Feed;
        self.state.moments.feed_tab = tab;
        self.state.moments.profile_tab =
            super::moments_state::MomentsProfileTab::from_feed_tab(tab);
        if tab.is_vertical_tab() {
            self.state.moments.composer_open = false;
        }
        self.state.moments.editing_bio = false;
        self.state.moments.close_transient_popovers();
        if self.has_active_editorial_input() {
            self.state.blur_input();
        }
        self.emit_vertical_tab_refresh(tab, cx);
        cx.notify();
    }

    /// Pushes merged Music tracks & albums snapshots from `AppShell` into the Moments `音乐` tab.
    pub fn sync_moments_music_snapshot(
        &mut self,
        tracks: Vec<super::moments_state::MomentsMusicTrackItem>,
        albums: Vec<super::moments_state::MomentsMusicAlbumItem>,
        cx: &mut gpui::Context<Self>,
    ) {
        let changed =
            self.state.moments.music_tracks != tracks || self.state.moments.music_albums != albums;
        if changed {
            self.state.moments.music_tracks = tracks;
            self.state.moments.music_albums = albums;
            self.prefetch_visible_moment_media(cx);
            cx.notify();
        }
    }

    /// Pushes live playback state from the Global Floating Dock / `MusicTransportEngine`.
    pub fn sync_moments_music_playback_state(
        &mut self,
        active_creation_id: Option<String>,
        active_track_id: Option<String>,
        is_playing: bool,
        cx: &mut gpui::Context<Self>,
    ) {
        if self.state.moments.active_music_creation_id != active_creation_id
            || self.state.moments.active_music_track_id != active_track_id
            || self.state.moments.is_music_playing != is_playing
        {
            self.state.moments.active_music_creation_id = active_creation_id;
            self.state.moments.active_music_track_id = active_track_id;
            self.state.moments.is_music_playing = is_playing;
            cx.notify();
        }
    }

    /// Completes an in-flight inline `发表音乐` submission (`error == None` clears & closes form).
    pub fn finish_moments_music_publish(
        &mut self,
        error: Option<String>,
        cx: &mut gpui::Context<Self>,
    ) {
        self.state.moments.music_publish_draft.submitting = false;
        if let Some(err) = error {
            self.state.moments.music_publish_draft.error = Some(err);
        } else {
            self.state.moments.music_publish_draft = Default::default();
            self.state.moments.music_publish_open = false;
            if matches!(
                self.state.active_input,
                super::state::ActiveCommunityInput::MomentMusicTitle
                    | super::state::ActiveCommunityInput::MomentMusicArtist
                    | super::state::ActiveCommunityInput::MomentMusicAlbum
                    | super::state::ActiveCommunityInput::MomentMusicGenre
                    | super::state::ActiveCommunityInput::MomentMusicLyrics
            ) {
                self.state.blur_input();
            }
        }
        cx.notify();
    }

    /// Pushes merged Books catalog & reading progress snapshots into the Moments `图书` tab.
    pub fn sync_moments_books_snapshot(
        &mut self,
        books: Vec<super::moments_state::MomentsBookItem>,
        cx: &mut gpui::Context<Self>,
    ) {
        if self.state.moments.books != books {
            self.state.moments.books = books;
            self.prefetch_visible_moment_media(cx);
            cx.notify();
        }
    }

    /// Pushes the active reading book creation ID from the Global Floating Dock.
    pub fn sync_moments_active_book(
        &mut self,
        active_creation_id: Option<String>,
        cx: &mut gpui::Context<Self>,
    ) {
        if self.state.moments.active_book_creation_id != active_creation_id {
            self.state.moments.active_book_creation_id = active_creation_id;
            cx.notify();
        }
    }

    /// Completes an in-flight inline `发表图书` submission (`error == None` clears & closes form).
    pub fn finish_moments_book_publish(
        &mut self,
        error: Option<String>,
        cx: &mut gpui::Context<Self>,
    ) {
        self.state.moments.book_publish_draft.submitting = false;
        if let Some(err) = error {
            self.state.moments.book_publish_draft.error = Some(err);
        } else {
            self.state.moments.book_publish_draft = Default::default();
            self.state.moments.book_publish_open = false;
            if matches!(
                self.state.active_input,
                super::state::ActiveCommunityInput::MomentBookTitle
                    | super::state::ActiveCommunityInput::MomentBookAuthor
                    | super::state::ActiveCommunityInput::MomentBookSummary
                    | super::state::ActiveCommunityInput::MomentBookChapterTitle
                    | super::state::ActiveCommunityInput::MomentBookChapterContent
            ) {
                self.state.blur_input();
            }
        }
        cx.notify();
    }

    /// Pushes unified game MiniApps (`category = "game"`) & legacy games into the Moments `游戏` tab.
    pub fn sync_moments_games_snapshot(
        &mut self,
        games: Vec<super::moments_state::MomentsGameItem>,
        cx: &mut gpui::Context<Self>,
    ) {
        if self.state.moments.games != games {
            self.state.moments.games = games;
            self.prefetch_visible_moment_media(cx);
            cx.notify();
        }
    }

    /// Pushes the currently running game ID from the Global Floating Dock.
    pub fn sync_moments_active_game(
        &mut self,
        active_game_id: Option<String>,
        cx: &mut gpui::Context<Self>,
    ) {
        if self.state.moments.active_game_id != active_game_id {
            self.state.moments.active_game_id = active_game_id;
            cx.notify();
        }
    }

    /// Pushes real server-loaded Code Scenes (`CodeSceneDto`) into the Moments `代码场景` tab.
    pub fn set_code_scenes(
        &mut self,
        scenes: Vec<fabushi_proto::fabushi_scenes_contracts::CodeSceneDto>,
        loading: bool,
        cx: &mut gpui::Context<Self>,
    ) {
        let changed = self.state.moments.code_scenes != scenes
            || self.state.moments.code_scenes_loading != loading;
        self.state.moments.code_scenes = scenes;
        self.state.moments.code_scenes_loading = loading;
        if changed {
            self.prefetch_visible_moment_media(cx);
            cx.notify();
        }
    }

    /// Pushes synced WeChat-Shop-style goods listings into the Moments `商品` tab.
    pub fn sync_moments_shop_goods(
        &mut self,
        goods: Vec<fabushi_proto::fabushi_shop_contracts::FabushiShopGoodsDto>,
        viewer_user_id: Option<i64>,
        error: Option<String>,
        cx: &mut gpui::Context<Self>,
    ) {
        self.state.moments.shop_loading = false;
        self.state.moments.shop_error = error;
        if viewer_user_id.is_some() {
            self.state.moments.viewer_user_id = viewer_user_id;
        }
        if self.state.moments.shop_goods != goods {
            self.state.moments.shop_goods = goods;
            self.prefetch_visible_moment_media(cx);
        }
        cx.notify();
    }

    /// Optimistically or authoritatively inserts/updates a single goods listing in the Shop tab.
    pub fn upsert_moments_shop_goods_item(
        &mut self,
        item: fabushi_proto::fabushi_shop_contracts::FabushiShopGoodsDto,
        cx: &mut gpui::Context<Self>,
    ) {
        if let Some(existing) = self
            .state
            .moments
            .shop_goods
            .iter_mut()
            .find(|g| g.id == item.id)
        {
            *existing = item;
        } else {
            self.state.moments.shop_goods.insert(0, item);
        }
        self.state.moments.shop_error = None;
        self.prefetch_visible_moment_media(cx);
        cx.notify();
    }

    /// Removes a deleted goods listing from the Moments `商品` tab immediately.
    pub fn remove_moments_shop_goods_item(
        &mut self,
        goods_id: &str,
        cx: &mut gpui::Context<Self>,
    ) {
        let before = self.state.moments.shop_goods.len();
        self.state.moments.shop_goods.retain(|g| g.id != goods_id);
        if self.state.moments.shop_editor.editing_goods_id.as_deref() == Some(goods_id) {
            self.close_moments_shop_editor(cx);
            return;
        }
        if self.state.moments.shop_goods.len() != before {
            cx.notify();
        }
    }

    /// Completes an in-flight Shop create/update mutation (`error == None` closes & resets editor).
    pub fn finish_moments_shop_mutation(
        &mut self,
        error: Option<String>,
        cx: &mut gpui::Context<Self>,
    ) {
        self.state.moments.shop_editor.submitting = false;
        if let Some(err) = error {
            self.state.moments.shop_editor.error = Some(err);
            cx.notify();
        } else {
            self.close_moments_shop_editor(cx);
        }
    }

    /// Toggles the loading indicator on the Moments `商品` tab.
    pub fn set_moments_shop_loading(&mut self, loading: bool, cx: &mut gpui::Context<Self>) {
        if self.state.moments.shop_loading != loading {
            self.state.moments.shop_loading = loading;
            cx.notify();
        }
    }

    // ── Inline Publish / Shop Editor Actions ──

    pub(super) fn toggle_moments_music_publish_form(&mut self, cx: &mut gpui::Context<Self>) {
        if self.state.moments.music_publish_open {
            self.close_moments_music_publish_form(cx);
            return;
        }
        let is_zh = self.language_id.starts_with("zh");
        let author_identity = self.state.moments.works_author_identity(is_zh);
        if self.state.moments.music_publish_draft.artist.trim().is_empty() {
            self.state.moments.music_publish_draft.artist = author_identity.display_name;
        }
        self.state.moments.music_publish_draft.error = None;
        self.state.moments.music_publish_open = true;
        self.state
            .focus_input(super::state::ActiveCommunityInput::MomentMusicTitle);
        cx.notify();
    }

    pub(super) fn close_moments_music_publish_form(&mut self, cx: &mut gpui::Context<Self>) {
        self.state.moments.music_publish_open = false;
        self.state.moments.music_publish_draft.error = None;
        self.state.moments.music_publish_draft.submitting = false;
        if matches!(
            self.state.active_input,
            super::state::ActiveCommunityInput::MomentMusicTitle
                | super::state::ActiveCommunityInput::MomentMusicArtist
                | super::state::ActiveCommunityInput::MomentMusicAlbum
                | super::state::ActiveCommunityInput::MomentMusicGenre
                | super::state::ActiveCommunityInput::MomentMusicLyrics
        ) {
            self.state.blur_input();
        }
        cx.notify();
    }

    pub(super) fn submit_moments_music_publish(&mut self, cx: &mut gpui::Context<Self>) {
        let lang = self.language_id.as_str();
        let is_zh = lang.starts_with("zh");
        let title = self.state.moments.music_publish_draft.title.trim().to_string();
        if title.is_empty() {
            self.state.moments.music_publish_draft.error = Some(
                fabushi_desktop_ui::i18n::tr_str(lang, "请输入歌曲名称", "Please enter a track title")
                    .to_string(),
            );
            cx.notify();
            return;
        }
        let author_identity = self.state.moments.works_author_identity(is_zh);
        let creator_bot_user_id = if author_identity.is_bot() {
            author_identity
                .bot_id
                .filter(|&id| id > 0)
                .or_else(|| {
                    super::moments_state::parse_bot_id_from_actor_id(&author_identity.actor_id)
                })
        } else {
            None
        };
        let creator_chat_id = creator_bot_user_id.and_then(|_| {
            author_identity
                .chat_id
                .and_then(|c| i64::try_from(c).ok())
                .filter(|&c| c > 0)
        });
        let artist_raw = self.state.moments.music_publish_draft.artist.trim();
        let artist = if artist_raw.is_empty() {
            author_identity.display_name
        } else {
            artist_raw.to_string()
        };
        let album_raw = self.state.moments.music_publish_draft.album_title.trim();
        let album_title = if album_raw.is_empty() {
            title.clone()
        } else {
            album_raw.to_string()
        };
        let genre_raw = self.state.moments.music_publish_draft.genre.trim();
        let genre = if genre_raw.is_empty() {
            if is_zh {
                "流行".to_string()
            } else {
                "Pop".to_string()
            }
        } else {
            genre_raw.to_string()
        };
        let lyrics_or_style = self
            .state
            .moments
            .music_publish_draft
            .lyrics_or_style
            .trim()
            .to_string();

        let visibility = if self.state.moments.music_publish_draft.visibility.is_private() {
            fabushi_proto::creations::CreationVisibility::Private
        } else {
            fabushi_proto::creations::CreationVisibility::Public
        };
        self.state.moments.music_publish_draft.error = None;
        self.state.moments.music_publish_draft.submitting = true;
        self.emit_action(
            super::state::CommunityWorkspaceAction::PublishMomentsMusic {
                title,
                artist,
                album_title,
                genre,
                lyrics_or_style,
                visibility,
                creator_bot_user_id,
                creator_chat_id,
            },
            cx,
        );
    }

    pub(super) fn toggle_moments_book_publish_form(&mut self, cx: &mut gpui::Context<Self>) {
        if self.state.moments.book_publish_open {
            self.close_moments_book_publish_form(cx);
            return;
        }
        let is_zh = self.language_id.starts_with("zh");
        let author_identity = self.state.moments.works_author_identity(is_zh);
        if self.state.moments.book_publish_draft.author.trim().is_empty() {
            self.state.moments.book_publish_draft.author = author_identity.display_name;
        }
        if self
            .state
            .moments
            .book_publish_draft
            .chapter_title
            .trim()
            .is_empty()
        {
            self.state.moments.book_publish_draft.chapter_title = if is_zh {
                "第一章".to_string()
            } else {
                "Chapter 1".to_string()
            };
        }
        self.state.moments.book_publish_draft.error = None;
        self.state.moments.book_publish_open = true;
        self.state
            .focus_input(super::state::ActiveCommunityInput::MomentBookTitle);
        cx.notify();
    }

    pub(super) fn close_moments_book_publish_form(&mut self, cx: &mut gpui::Context<Self>) {
        self.state.moments.book_publish_open = false;
        self.state.moments.book_publish_draft.error = None;
        self.state.moments.book_publish_draft.submitting = false;
        if matches!(
            self.state.active_input,
            super::state::ActiveCommunityInput::MomentBookTitle
                | super::state::ActiveCommunityInput::MomentBookAuthor
                | super::state::ActiveCommunityInput::MomentBookSummary
                | super::state::ActiveCommunityInput::MomentBookChapterTitle
                | super::state::ActiveCommunityInput::MomentBookChapterContent
        ) {
            self.state.blur_input();
        }
        cx.notify();
    }

    pub(super) fn submit_moments_book_publish(&mut self, cx: &mut gpui::Context<Self>) {
        let lang = self.language_id.as_str();
        let is_zh = lang.starts_with("zh");
        let title = self.state.moments.book_publish_draft.title.trim().to_string();
        if title.is_empty() {
            self.state.moments.book_publish_draft.error = Some(
                fabushi_desktop_ui::i18n::tr_str(lang, "请输入图书标题", "Please enter a book title")
                    .to_string(),
            );
            cx.notify();
            return;
        }
        let chapter_content = self
            .state
            .moments
            .book_publish_draft
            .chapter_content
            .trim()
            .to_string();
        if chapter_content.chars().count() < 20 {
            self.state.moments.book_publish_draft.error = Some(
                fabushi_desktop_ui::i18n::tr_str(
                    lang,
                    "章节正文至少需要 20 个字",
                    "Chapter content needs at least 20 characters",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let author_identity = self.state.moments.works_author_identity(is_zh);
        let creator_bot_user_id = if author_identity.is_bot() {
            author_identity
                .bot_id
                .filter(|&id| id > 0)
                .or_else(|| {
                    super::moments_state::parse_bot_id_from_actor_id(&author_identity.actor_id)
                })
        } else {
            None
        };
        let creator_chat_id = creator_bot_user_id.and_then(|_| {
            author_identity
                .chat_id
                .and_then(|c| i64::try_from(c).ok())
                .filter(|&c| c > 0)
        });
        let author_raw = self.state.moments.book_publish_draft.author.trim();
        let author = if author_raw.is_empty() {
            author_identity.display_name
        } else {
            author_raw.to_string()
        };
        let summary_raw = self.state.moments.book_publish_draft.summary.trim();
        let summary = if summary_raw.is_empty() {
            chapter_content.chars().take(120).collect()
        } else {
            summary_raw.to_string()
        };
        let chapter_title_raw = self.state.moments.book_publish_draft.chapter_title.trim();
        let chapter_title = if chapter_title_raw.is_empty() {
            if is_zh {
                "第一章".to_string()
            } else {
                "Chapter 1".to_string()
            }
        } else {
            chapter_title_raw.to_string()
        };

        let visibility = if self.state.moments.book_publish_draft.visibility.is_private() {
            fabushi_proto::creations::CreationVisibility::Private
        } else {
            fabushi_proto::creations::CreationVisibility::Public
        };
        self.state.moments.book_publish_draft.error = None;
        self.state.moments.book_publish_draft.submitting = true;
        self.emit_action(
            super::state::CommunityWorkspaceAction::PublishMomentsBook {
                title,
                author,
                summary,
                chapter_title,
                chapter_content,
                visibility,
                creator_bot_user_id,
                creator_chat_id,
            },
            cx,
        );
    }

    pub(super) fn open_moments_shop_create_editor(&mut self, cx: &mut gpui::Context<Self>) {
        if self.state.moments.shop_editor.open
            && self.state.moments.shop_editor.editing_goods_id.is_none()
        {
            self.close_moments_shop_editor(cx);
            return;
        }
        self.state.moments.shop_editor.reset_for_create();
        self.state
            .focus_input(super::state::ActiveCommunityInput::MomentShopTitle);
        cx.notify();
    }

    pub(super) fn open_moments_shop_edit_editor(
        &mut self,
        goods: fabushi_proto::fabushi_shop_contracts::FabushiShopGoodsDto,
        cx: &mut gpui::Context<Self>,
    ) {
        self.state.moments.shop_editor.load_from_goods(&goods);
        self.state
            .focus_input(super::state::ActiveCommunityInput::MomentShopTitle);
        cx.notify();
    }

    pub(super) fn close_moments_shop_editor(&mut self, cx: &mut gpui::Context<Self>) {
        self.state.moments.shop_editor = Default::default();
        if matches!(
            self.state.active_input,
            super::state::ActiveCommunityInput::MomentShopTitle
                | super::state::ActiveCommunityInput::MomentShopPriceYuan
                | super::state::ActiveCommunityInput::MomentShopStock
                | super::state::ActiveCommunityInput::MomentShopCategory
                | super::state::ActiveCommunityInput::MomentShopCoverUrl
                | super::state::ActiveCommunityInput::MomentShopDescription
        ) {
            self.state.blur_input();
        }
        cx.notify();
    }

    pub(super) fn submit_moments_shop_editor(&mut self, cx: &mut gpui::Context<Self>) {
        use fabushi_proto::fabushi_shop_contracts::{
            CreateShopGoodsRequest, DEFAULT_SHOP_CURRENCY, DEFAULT_SHOP_GOODS_CATEGORY,
            MAX_SHOP_GOODS_DESCRIPTION_CHARS, MAX_SHOP_GOODS_TITLE_CHARS, UpdateShopGoodsRequest,
            parse_price_to_cents,
        };

        let lang_owned = self.language_id.clone();
        let lang = lang_owned.as_str();
        let is_zh = lang.starts_with("zh");
        let ed = self.state.moments.shop_editor.clone();

        let title = ed.title.trim().to_string();
        if title.is_empty() {
            self.state.moments.shop_editor.error = Some(
                fabushi_desktop_ui::i18n::tr_str(lang, "请输入商品名称", "Please enter a product title")
                    .to_string(),
            );
            cx.notify();
            return;
        }
        if title.chars().count() > MAX_SHOP_GOODS_TITLE_CHARS {
            self.state.moments.shop_editor.error = Some(
                fabushi_desktop_ui::i18n::tr_str(
                    lang,
                    "商品名称不能超过 120 字",
                    "Product title cannot exceed 120 characters",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }

        let price_raw = ed.price_yuan.trim();
        let Some(price_cents) = parse_price_to_cents(price_raw) else {
            self.state.moments.shop_editor.error = Some(
                fabushi_desktop_ui::i18n::tr_str(
                    lang,
                    "请输入有效售价（如 19.90 或 0）",
                    "Please enter a valid price (e.g. 19.90 or 0)",
                )
                .to_string(),
            );
            cx.notify();
            return;
        };

        let stock_raw = ed.stock.trim();
        let stock = if stock_raw.is_empty() {
            1
        } else {
            match stock_raw.parse::<i64>() {
                Ok(n) if n >= 0 => n,
                _ => {
                    self.state.moments.shop_editor.error = Some(
                        fabushi_desktop_ui::i18n::tr_str(
                            lang,
                            "库存需为非负整数",
                            "Stock must be a non-negative integer",
                        )
                        .to_string(),
                    );
                    cx.notify();
                    return;
                }
            }
        };

        let description = ed.description.trim().to_string();
        if description.chars().count() > MAX_SHOP_GOODS_DESCRIPTION_CHARS {
            self.state.moments.shop_editor.error = Some(
                fabushi_desktop_ui::i18n::tr_str(
                    lang,
                    "商品描述不能超过 4000 字",
                    "Description cannot exceed 4000 characters",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }

        let cover_trimmed = ed.cover_image_url.trim();
        if !cover_trimmed.is_empty() && !is_valid_shop_image_url(cover_trimmed) {
            self.state.moments.shop_editor.error = Some(
                fabushi_desktop_ui::i18n::tr_str(
                    lang,
                    "封面链接需为 http(s):// 或 /api/v1/media/ 路径",
                    "Cover URL must be http(s):// or /api/v1/media/...",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let cover_image_url = (!cover_trimmed.is_empty()).then(|| cover_trimmed.to_string());

        let category_raw = ed.category.trim();
        let category = if category_raw.is_empty() {
            DEFAULT_SHOP_GOODS_CATEGORY.to_string()
        } else {
            category_raw.to_string()
        };
        let status = ed.status;
        let visibility = ed.visibility;
        let editing_id = ed.editing_goods_id.clone();

        self.state.moments.shop_editor.error = None;
        self.state.moments.shop_editor.submitting = true;

        if let Some(goods_id) = editing_id {
            let request = UpdateShopGoodsRequest {
                title: Some(title),
                description: Some(description),
                price_cents: Some(price_cents),
                currency: Some(DEFAULT_SHOP_CURRENCY.to_string()),
                stock: Some(stock),
                status: Some(status),
                category: Some(category),
                cover_image_url,
                images: None,
                visibility: Some(visibility),
            };
            self.emit_action(
                super::state::CommunityWorkspaceAction::UpdateShopGoods { goods_id, request },
                cx,
            );
        } else {
            let active = self.state.moments.works_author_identity(is_zh);
            let resolved_bot_id = if active.is_bot() {
                active
                    .bot_id
                    .filter(|&id| id > 0)
                    .or_else(|| super::moments_state::parse_bot_id_from_actor_id(&active.actor_id))
            } else {
                None
            };
            let (seller_kind, seller_bot_id) = if let Some(bid) = resolved_bot_id {
                (Some("bot".to_string()), Some(bid.to_string()))
            } else {
                (Some("human".to_string()), None)
            };
            let seller_name = (!active.display_name.trim().is_empty())
                .then(|| active.display_name.clone());
            let seller_avatar_url = active
                .avatar_url
                .as_deref()
                .map(str::trim)
                .filter(|u| is_valid_shop_image_url(u))
                .map(ToString::to_string);
            let images = cover_image_url.iter().cloned().collect();
            let request = CreateShopGoodsRequest {
                seller_kind,
                seller_bot_id,
                seller_name,
                seller_avatar_url,
                title,
                description,
                price_cents,
                currency: DEFAULT_SHOP_CURRENCY.to_string(),
                stock,
                status: Some(status),
                category: Some(category),
                cover_image_url,
                images,
                visibility,
            };
            self.emit_action(
                super::state::CommunityWorkspaceAction::CreateShopGoods { request },
                cx,
            );
        }
    }

    pub(super) fn toggle_moments_shop_goods_status(
        &mut self,
        goods_id: String,
        current_status: fabushi_proto::fabushi_shop_contracts::FabushiShopGoodsStatus,
        cx: &mut gpui::Context<Self>,
    ) {
        use fabushi_proto::fabushi_shop_contracts::{
            FabushiShopGoodsStatus, UpdateShopGoodsRequest,
        };
        let next_status = match current_status {
            FabushiShopGoodsStatus::OnSale => FabushiShopGoodsStatus::OffShelf,
            FabushiShopGoodsStatus::OffShelf
            | FabushiShopGoodsStatus::Draft
            | FabushiShopGoodsStatus::SoldOut => FabushiShopGoodsStatus::OnSale,
        };
        let request = UpdateShopGoodsRequest {
            status: Some(next_status),
            ..Default::default()
        };
        self.emit_action(
            super::state::CommunityWorkspaceAction::UpdateShopGoods { goods_id, request },
            cx,
        );
    }

    pub(super) fn delete_moments_shop_goods(
        &mut self,
        goods_id: String,
        cx: &mut gpui::Context<Self>,
    ) {
        self.emit_action(
            super::state::CommunityWorkspaceAction::DeleteShopGoods { goods_id },
            cx,
        );
    }
}

fn is_valid_shop_image_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("https://")
        || lower.starts_with("http://")
        || trimmed.starts_with("/api/v1/media/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moment_dto_converts_cleanly_to_domain_feed_post_and_publish_request() {
        let dto = FabushiMomentPostDto {
            id: "fpost_sync_1".into(),
            title: "Zero-copy fix".into(),
            body: "Resolved WAL contention in SQLite.".into(),
            author_id: Some("bot:7".into()),
            author_name: "BuilderBot".into(),
            author_kind: FabushiMomentAuthorKindDto::Bot,
            author_bot_id: Some(7),
            author_avatar_shape: Some("plush:nexo".into()),
            author_avatar_color: Some("blue".into()),
            media: vec![FabushiMomentMediaDto {
                id: "m1".into(),
                url: Some("/api/v1/media/stream/abc".into()),
                mime_type: Some("image/png".into()),
                ..Default::default()
            }],
            tags: vec!["rust".into()],
            source_origin: FabushiMomentOriginDto::BotAutonomous,
            created_at_ms: 1_700_000_000_000,
            updated_at_ms: 1_700_000_000_000,
            ..Default::default()
        };
        let post = feed_post_from_moment_dto(dto);
        assert_eq!(post.author_kind, FeedAuthorKind::Bot);
        assert_eq!(post.author_bot_id, Some(7));
        assert_eq!(post.moment_origin, FeedPostOrigin::BotAutonomous);
        assert_eq!(post.media.len(), 1);

        let req = publish_request_from_feed_post(&post);
        assert_eq!(req.author_kind, FabushiMomentAuthorKindDto::Bot);
        assert_eq!(req.author_bot_id, Some(7));
        assert_eq!(req.source_origin, FabushiMomentOriginDto::BotAutonomous);
        assert_eq!(req.media.len(), 1);
        assert_eq!(req.tags, vec!["rust"]);
        assert!(
            req.candidate_hints
                .as_ref()
                .is_some_and(|h| h.local_gate_verified),
            "bot moments must populate local_gate_verified candidate hints for server sync"
        );
    }

    #[test]
    fn butler_moment_archetype_commitment_and_coalesce_roundtrip() {
        let dto = FabushiMomentPostDto {
            id: "fpost_butler_1".into(),
            title: "CI 构建已通过".into(),
            body: "Release workflow finished cleanly in 42s.".into(),
            author_id: Some("bot:777000".into()),
            author_name: "Fabushi".into(),
            author_kind: FabushiMomentAuthorKindDto::Bot,
            author_bot_id: Some(777_000),
            tags: vec!["ci".into()],
            source_origin: FabushiMomentOriginDto::BotAutonomous,
            action_prompt: Some("帮我核对发布包并准备发版".into()),
            butler_archetype: Some("milestone_artifact".into()),
            commitment_id: Some("pcmt_42".into()),
            coalesce_key: Some("ci:release-main".into()),
            ..Default::default()
        };
        let post = feed_post_from_moment_dto(dto);
        assert_eq!(post.category, "milestone_artifact");
        assert_eq!(post.dedup_key.as_deref(), Some("ci:release-main"));
        assert_eq!(post.source_origin.as_deref(), Some("butler_proactive"));
        assert_eq!(
            infer_butler_archetype_from_post(&post).as_deref(),
            Some("milestone_artifact")
        );
        assert_eq!(
            infer_commitment_id_from_post(&post).as_deref(),
            Some("pcmt_42")
        );

        let req = publish_request_from_feed_post(&post);
        assert_eq!(req.butler_archetype.as_deref(), Some("milestone_artifact"));
        assert_eq!(req.commitment_id.as_deref(), Some("pcmt_42"));
        assert_eq!(req.coalesce_key.as_deref(), Some("ci:release-main"));
        assert_eq!(
            req.action_prompt.as_deref(),
            Some("帮我核对发布包并准备发版")
        );
        assert!(req.candidate_hints.as_ref().is_some_and(|h| {
            h.local_gate_verified && h.origin_kind.as_deref() == Some("butler_proactive")
        }));
    }

    #[test]
    fn extract_moment_media_file_id_parses_stream_and_direct_refs_and_rejects_unsafe() {
        assert_eq!(
            extract_moment_media_file_id("/api/v1/media/stream/abc-123"),
            Some("abc-123".to_string())
        );
        assert_eq!(
            extract_moment_media_file_id("/api/v1/media/avatar_99"),
            Some("avatar_99".to_string())
        );
        assert_eq!(
            extract_moment_media_file_id(
                "http://127.0.0.1:8080/api/v1/media/stream/img_42?size=orig#top"
            ),
            Some("img_42".to_string())
        );
        assert_eq!(
            extract_moment_media_file_id("https://api.fabushi.example/api/v1/media/cover_7"),
            Some("cover_7".to_string())
        );
        assert_eq!(
            extract_moment_media_file_id("https://cdn.example.com/photo.png"),
            None
        );
        assert_eq!(
            extract_moment_media_file_id("/api/v1/media/stream/../secret"),
            None
        );
        assert_eq!(extract_moment_media_file_id("/api/v1/media/stream/"), None);
        assert_eq!(extract_moment_media_file_id("/api/v1/media/stream"), None);
    }

    #[test]
    fn merge_local_and_remote_moment_media_preserves_local_paths_when_uploads_fail() {
        let local_staged = vec![
            FeedMomentMedia {
                id: "local_img_0".into(),
                url: None, // simulated failed upload
                local_path: Some("/tmp/photo_0.png".into()),
                caption: None,
                width: None,
                height: None,
                mime_type: Some("image/png".into()),
            },
            FeedMomentMedia {
                id: "local_img_1".into(),
                url: Some("/api/v1/media/stream/fid_ok_1".into()),
                local_path: Some("/tmp/photo_1.png".into()),
                caption: None,
                width: None,
                height: None,
                mime_type: Some("image/png".into()),
            },
        ];

        // Server returns only item 1 (with a server-rewritten media id).
        let remote_partial = vec![FeedMomentMedia {
            id: "fmedia_srv_1".into(),
            url: Some("/api/v1/media/stream/fid_ok_1".into()),
            local_path: None,
            caption: None,
            width: Some(800),
            height: Some(600),
            mime_type: None,
        }];
        let merged = merge_local_and_remote_moment_media(&local_staged, remote_partial);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].local_path.as_deref(), Some("/tmp/photo_0.png"));
        assert_eq!(merged[0].url, None);
        assert_eq!(merged[1].id, "fmedia_srv_1");
        assert_eq!(
            merged[1].url.as_deref(),
            Some("/api/v1/media/stream/fid_ok_1")
        );
        assert_eq!(merged[1].local_path.as_deref(), Some("/tmp/photo_1.png"));
        assert_eq!(merged[1].mime_type.as_deref(), Some("image/png"));

        // Full upload failure keeps every local image intact.
        let merged_all_failed = merge_local_and_remote_moment_media(&local_staged, Vec::new());
        assert_eq!(merged_all_failed.len(), 2);
        assert_eq!(
            merged_all_failed[0].local_path.as_deref(),
            Some("/tmp/photo_0.png")
        );
        assert_eq!(
            merged_all_failed[1].local_path.as_deref(),
            Some("/tmp/photo_1.png")
        );
    }

    #[test]
    fn reconcile_comment_like_and_publish_eliminates_duplicates_and_preserves_inflight_state() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let db = Arc::new(
            fabushi_harness::storage::FabushiStateDb::open(
                dir.path().join("moments_sync_reconcile.db"),
            )
            .expect("db"),
        );
        let svc = Arc::new(FabushiFeedService::new(db, None));

        let alice = MomentActorIdentity {
            actor_id: "user:42".into(),
            actor_kind: FeedAuthorKind::Human,
            display_name: "Alice".into(),
            bot_id: None,
            avatar_shape: None,
            avatar_color: None,
            avatar_url: None,
        };

        let created = svc
            .publish_moment(fabushi_harness::feed::PublishMomentInput {
                author: alice.clone(),
                title: None,
                body: "Testing Moments sync reconciliation".into(),
                media: vec![FeedMomentMedia {
                    id: "local_img_0".into(),
                    url: None,
                    local_path: Some("/tmp/local_only.png".into()),
                    caption: None,
                    width: None,
                    height: None,
                    mime_type: Some("image/png".into()),
                }],
                tags: vec!["sync".into()],
                moment_origin: FeedPostOrigin::Manual,
                ..Default::default()
            })
            .expect("publish local moment");

        // User likes the post while publish is still in flight.
        let _ = svc
            .toggle_moment_like(&created.id, alice.clone())
            .expect("local like");

        // Server acknowledges the exact same post ID (`?id=<local_id>`) with empty media/likes.
        let mut remote_ack = created.clone();
        remote_ack.media.clear();
        remote_ack.likes.clear();
        remote_ack.is_liked = false;
        assert!(reconcile_published_moment_in_store(
            &svc,
            &created.id,
            &created.media,
            remote_ack
        ));

        let after_pub = svc.get_post(&created.id).expect("get").expect("present");
        assert_eq!(after_pub.id, created.id);
        assert_eq!(after_pub.media.len(), 1);
        assert_eq!(
            after_pub.media[0].local_path.as_deref(),
            Some("/tmp/local_only.png")
        );
        assert_eq!(after_pub.likes.len(), 1);
        assert!(after_pub.is_liked);

        // User adds a comment locally, then server returns canonical ID `fcmt_server_1`.
        let local_cmt = svc
            .add_moment_comment(AddMomentCommentInput {
                post_id: created.id.clone(),
                author: alice.clone(),
                body: "Great progress!".into(),
                reply_to_comment_id: None,
                reply_to_author_name: None,
            })
            .expect("add local comment");

        let canonical_cmt = FeedMomentComment {
            id: "fcmt_server_1".into(),
            post_id: created.id.clone(),
            author_id: alice.actor_id.clone(),
            author_kind: alice.actor_kind,
            author_name: alice.display_name.clone(),
            author_avatar_shape: None,
            author_avatar_color: None,
            author_avatar_url: None,
            reply_to_comment_id: None,
            reply_to_author_name: None,
            body: "Great progress!".into(),
            created_at_ms: local_cmt.created_at_ms + 1,
        };
        assert_eq!(
            reconcile_added_moment_comment_in_store(
                &svc,
                &created.id,
                &local_cmt.id,
                canonical_cmt.clone()
            ),
            CommentReconcileOutcome::Reconciled
        );

        let after_cmt = svc.get_post(&created.id).expect("get").expect("present");
        assert_eq!(after_cmt.comments.len(), 1);
        assert_eq!(after_cmt.comments[0].id, "fcmt_server_1");

        // Subsequent remote sync with the same server comment never duplicates it.
        let mut remote_sync_post = after_cmt.clone();
        remote_sync_post.comments = vec![canonical_cmt];
        let _ = svc.upsert_remote_moments(vec![remote_sync_post]);
        let after_sync = svc.get_post(&created.id).expect("get").expect("present");
        assert_eq!(after_sync.comments.len(), 1);
        assert_eq!(after_sync.comments[0].id, "fcmt_server_1");

        // Reconciling a remote unlike removes the like cleanly.
        reconcile_toggled_moment_likes_in_store(
            &svc,
            &created.id,
            Vec::new(),
            false,
            Some("user:42"),
            FeedAuthorKind::Human,
        );
        let after_unlike = svc.get_post(&created.id).expect("get").expect("present");
        assert!(after_unlike.likes.is_empty());
        assert!(!after_unlike.is_liked);
    }

    #[test]
    fn shop_image_url_validation_and_status_filter_behave_safely() {
        use fabushi_proto::fabushi_shop_contracts::FabushiShopGoodsStatus;

        use super::super::moments_shop_tab::matches_shop_filter;
        use super::super::moments_state::MomentsShopFilter;

        assert!(is_valid_shop_image_url("https://cdn.example.com/item.png"));
        assert!(is_valid_shop_image_url("http://example.com/item.jpg"));
        assert!(is_valid_shop_image_url("/api/v1/media/stream/abc123"));
        assert!(!is_valid_shop_image_url(""));
        assert!(!is_valid_shop_image_url("file:///etc/passwd"));
        assert!(!is_valid_shop_image_url("javascript:alert(1)"));
        assert!(!is_valid_shop_image_url("https://example.com/bad path.png"));

        assert!(matches_shop_filter(
            FabushiShopGoodsStatus::OnSale,
            MomentsShopFilter::OnSale
        ));
        assert!(!matches_shop_filter(
            FabushiShopGoodsStatus::OffShelf,
            MomentsShopFilter::OnSale
        ));
        assert!(matches_shop_filter(
            FabushiShopGoodsStatus::OffShelf,
            MomentsShopFilter::OffShelf
        ));
        assert!(matches_shop_filter(
            FabushiShopGoodsStatus::Draft,
            MomentsShopFilter::OffShelf
        ));
        assert!(matches_shop_filter(
            FabushiShopGoodsStatus::SoldOut,
            MomentsShopFilter::All
        ));
    }

    #[test]
    fn set_moment_profile_tab_closes_composer_and_emits_vertical_refreshes() {
        const HEADLESS_ENV: &str = "GPUI_MOMENTS_PROFILE_TAB_SYNC_HEADLESS";
        if std::env::var(HEADLESS_ENV).as_deref() == Ok("1") {
            use gpui::{App, AppContext as _, Application};
            use fabushi_client::ClientConfig;

            use super::super::moments_state::{MomentsFeedTab, MomentsProfileTab, MomentsSubView};
            use super::super::state::CommunityWorkspaceAction;
            use super::super::workspace::CommunityWorkspace;
            use fabushi_desktop_ui::theme::TdesktopThemePalette;

            Application::headless().run(|cx: &mut App| {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut cfg = ClientConfig::default();
                    cfg.server_url = "http://127.0.0.1:9".to_string();
                    cfg.max_reconnect_attempts = 0;
                    let client = Arc::new(TelegramClient::new(cfg));
                    let _rt_guard = client.runtime().enter();

                    let ws = cx.new(|wcx| {
                        CommunityWorkspace::new(
                            client.clone(),
                            TdesktopThemePalette::default(),
                            "zh-CN",
                            wcx,
                        )
                    });

                    ws.update(cx, |w, wcx| {
                        let _ = w.take_pending_actions();
                        w.state.moments.sub_view = MomentsSubView::ProfileAlbum {
                            actor_id: "bot:1001".to_string(),
                        };
                        w.state.moments.profile_tab = MomentsProfileTab::Posts;
                        w.state.moments.composer_open = true;

                        // Switching to Music closes composer and emits RefreshMomentsMusic.
                        w.set_moment_profile_tab(MomentsProfileTab::Music, wcx);
                        assert_eq!(w.state.moments.profile_tab, MomentsProfileTab::Music);
                        assert!(!w.state.moments.composer_open);
                        let actions = w.take_pending_actions();
                        assert!(
                            matches!(
                                actions.as_slice(),
                                [CommunityWorkspaceAction::RefreshMomentsMusic]
                            ),
                            "expected [RefreshMomentsMusic], got {actions:?}"
                        );

                        // Books
                        w.state.moments.composer_open = true;
                        w.set_moment_profile_tab(MomentsProfileTab::Books, wcx);
                        assert_eq!(w.state.moments.profile_tab, MomentsProfileTab::Books);
                        assert!(!w.state.moments.composer_open);
                        let actions = w.take_pending_actions();
                        assert!(
                            matches!(
                                actions.as_slice(),
                                [CommunityWorkspaceAction::RefreshMomentsBooks]
                            ),
                            "expected [RefreshMomentsBooks], got {actions:?}"
                        );

                        // Games
                        w.state.moments.composer_open = true;
                        w.set_moment_profile_tab(MomentsProfileTab::Games, wcx);
                        assert_eq!(w.state.moments.profile_tab, MomentsProfileTab::Games);
                        assert!(!w.state.moments.composer_open);
                        let actions = w.take_pending_actions();
                        assert!(
                            matches!(
                                actions.as_slice(),
                                [CommunityWorkspaceAction::RefreshMomentsGames]
                            ),
                            "expected [RefreshMomentsGames], got {actions:?}"
                        );

                        // Shop
                        w.state.moments.composer_open = true;
                        w.set_moment_profile_tab(MomentsProfileTab::Shop, wcx);
                        assert_eq!(w.state.moments.profile_tab, MomentsProfileTab::Shop);
                        assert!(!w.state.moments.composer_open);
                        let actions = w.take_pending_actions();
                        assert!(
                            matches!(
                                actions.as_slice(),
                                [CommunityWorkspaceAction::RefreshShopGoods]
                            ),
                            "expected [RefreshShopGoods], got {actions:?}"
                        );

                        // Opening composer from a vertical profile tab switches back to Posts.
                        w.open_moment_composer(wcx);
                        assert_eq!(w.state.moments.profile_tab, MomentsProfileTab::Posts);
                        assert!(w.state.moments.composer_open);
                        let _ = w.take_pending_actions();

                        // Non-vertical profile tabs do not emit vertical refreshes.
                        w.set_moment_profile_tab(MomentsProfileTab::Media, wcx);
                        assert!(w.take_pending_actions().is_empty());
                        w.set_moment_profile_tab(MomentsProfileTab::Likes, wcx);
                        assert!(w.take_pending_actions().is_empty());

                        // open_moments_tab from ProfileAlbum switches cleanly to Feed and syncs profile_tab.
                        w.open_moments_tab(MomentsFeedTab::Games, wcx);
                        assert_eq!(w.state.moments.sub_view, MomentsSubView::Feed);
                        assert_eq!(w.state.moments.feed_tab, MomentsFeedTab::Games);
                        assert_eq!(w.state.moments.profile_tab, MomentsProfileTab::Games);
                        assert!(!w.state.moments.composer_open);
                        let actions = w.take_pending_actions();
                        assert!(
                            matches!(
                                actions.as_slice(),
                                [CommunityWorkspaceAction::RefreshMomentsGames]
                            ),
                            "expected [RefreshMomentsGames] from open_moments_tab, got {actions:?}"
                        );
                    });
                }));
                match res {
                    Ok(()) => std::process::exit(0),
                    Err(payload) => {
                        let msg = payload
                            .downcast_ref::<&str>()
                            .copied()
                            .or_else(|| payload.downcast_ref::<String>().map(|s| s.as_str()))
                            .unwrap_or("panic");
                        eprintln!("[moments_profile_tab_sync_test panic] {msg}");
                        std::process::exit(101);
                    }
                }
            });
        }

        let exe = std::env::current_exe().expect("current test exe");
        let out = std::process::Command::new(exe)
            .arg("--exact")
            .arg("views::community::moments_sync::tests::set_moment_profile_tab_closes_composer_and_emits_vertical_refreshes")
            .arg("--nocapture")
            .env(HEADLESS_ENV, "1")
            .env("GPUI_OFFLINE_TEST", "1")
            .output()
            .expect("spawn headless moments profile tab test subprocess");
        assert!(
            out.status.success(),
            "headless set_moment_profile_tab test failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn moment_reco_dto_and_feedback_request_mappings_work() {
        assert_eq!(
            super::super::moments_state::MomentsUiState::default().rank_mode,
            MomentRankMode::Recommended
        );
        assert_eq!(
            rank_mode_to_dto(MomentRankMode::Recommended),
            FabushiMomentRankModeDto::Recommended
        );
        assert_eq!(
            rank_mode_to_dto(MomentRankMode::Latest),
            FabushiMomentRankModeDto::Latest
        );

        let fb_not_int = feedback_request_from_kind(
            &MomentFeedbackKind::NotInterested,
            Some("noise".to_string()),
        );
        assert_eq!(fb_not_int.kind, FabushiMomentFeedbackKindDto::NotInterested);
        assert_eq!(fb_not_int.reason.as_deref(), Some("noise"));

        let fb_hide = feedback_request_from_kind(&MomentFeedbackKind::Hide, None);
        assert_eq!(fb_hide.kind, FabushiMomentFeedbackKindDto::Hide);

        let fb_more = feedback_request_from_kind(&MomentFeedbackKind::ShowMore, None);
        assert_eq!(fb_more.kind, FabushiMomentFeedbackKindDto::ShowMore);

        let fb_click = feedback_request_from_kind(&MomentFeedbackKind::Click, None);
        assert_eq!(fb_click.kind, FabushiMomentFeedbackKindDto::Click);

        let fb_imp = feedback_request_from_kind(&MomentFeedbackKind::Impression, None);
        assert_eq!(fb_imp.kind, FabushiMomentFeedbackKindDto::Impression);

        let fb_dwell = feedback_request_from_kind(&MomentFeedbackKind::Dwell { dwell_ms: 4500 }, None);
        assert_eq!(fb_dwell.kind, FabushiMomentFeedbackKindDto::Dwell);
        assert_eq!(fb_dwell.dwell_ms, Some(4500));

        let fb_mute_topic = feedback_request_from_kind(
            &MomentFeedbackKind::MuteTopic {
                topic: "crypto".to_string(),
            },
            None,
        );
        assert_eq!(fb_mute_topic.kind, FabushiMomentFeedbackKindDto::MuteTopic);
        assert_eq!(fb_mute_topic.topic.as_deref(), Some("crypto"));

        let fb_mute_author = feedback_request_from_kind(
            &MomentFeedbackKind::MuteAuthor {
                author_id: "bot:777000".to_string(),
            },
            None,
        );
        assert_eq!(fb_mute_author.kind, FabushiMomentFeedbackKindDto::MuteAuthor);
        assert_eq!(fb_mute_author.author_id.as_deref(), Some("bot:777000"));

        // Verify Recommended-mode legacy plumbing filter blocks bot operational trivia
        // while keeping analytical non-engineering domain insights intact.
        assert!(
            assess_internal_plumbing(
                "启动超时，先查状态再重试",
                "小应用启动等待30s超时，发送任务进度15/250，建议先查状态再重试。",
                &["任务状态".to_string()],
                None,
            )
            .is_plumbing
        );
        assert!(
            !assess_internal_plumbing(
                "高估值不代表高回报：2026 财报观察",
                "梳理今年 30 家科技龙头财报与自由现金流收益率，资本开支周期往往压低高估值标的的超额回报。",
                &["财报".to_string(), "估值".to_string()],
                None,
            )
            .is_plumbing
        );

        let dto = FabushiMomentPostDto {
            id: "fpost_reco_1".to_string(),
            author_id: Some("bot:777000".to_string()),
            author_kind: FabushiMomentAuthorKindDto::Bot,
            author_name: "Fabushi".to_string(),
            title: "Rust async runtime insights".to_string(),
            body: "Deep architectural breakdown.".to_string(),
            is_bookmarked: true,
            is_reposted: true,
            dismissed: false,
            recommendation_score: Some(0.88),
            recommendation_reason: Some("与你近期关注的「rust」高度相关".to_string()),
            ..Default::default()
        };
        let post = feed_post_from_moment_dto(dto);
        assert!(post.is_bookmarked);
        assert!(post.is_reposted);
        assert!(!post.dismissed);
    }

    #[test]
    fn bot_homepage_publish_attributes_to_bot_and_resets_drafts_on_switch() {
        const HEADLESS_ENV: &str = "GPUI_MOMENTS_BOT_PUBLISH_ATTR_HEADLESS";
        if std::env::var(HEADLESS_ENV).as_deref() == Ok("1") {
            use gpui::{App, AppContext as _, Application};
            use fabushi_client::ClientConfig;

            use super::super::moments_state::{
                MomentsEntryContext, MomentsIdentityOption, MomentsSubView,
            };
            use super::super::state::CommunityWorkspaceAction;
            use super::super::workspace::CommunityWorkspace;
            use fabushi_desktop_ui::theme::TdesktopThemePalette;

            Application::headless().run(|cx: &mut App| {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut cfg = ClientConfig::default();
                    cfg.server_url = "http://127.0.0.1:9".to_string();
                    cfg.max_reconnect_attempts = 0;
                    let client = Arc::new(TelegramClient::new(cfg));
                    let _rt_guard = client.runtime().enter();

                    let ws = cx.new(|wcx| {
                        CommunityWorkspace::new(
                            client.clone(),
                            TdesktopThemePalette::default(),
                            "zh-CN",
                            wcx,
                        )
                    });

                    let human = MomentsIdentityOption {
                        actor_id: "user:42".to_string(),
                        actor_kind: FeedAuthorKind::Human,
                        display_name: "我".to_string(),
                        handle: Some("@me".to_string()),
                        bio: String::new(),
                        bot_id: None,
                        chat_id: None,
                        avatar_seed: "me".to_string(),
                        avatar_shape: None,
                        avatar_color: None,
                        avatar_url: None,
                    };
                    let bot_11 = MomentsIdentityOption {
                        actor_id: "bot:600011".to_string(),
                        actor_kind: FeedAuthorKind::Bot,
                        display_name: "十一".to_string(),
                        handle: Some("@bot_11".to_string()),
                        bio: String::new(),
                        bot_id: Some(600_011),
                        chat_id: Some(91_011),
                        avatar_seed: "bot_11".to_string(),
                        avatar_shape: None,
                        avatar_color: None,
                        avatar_url: None,
                    };
                    let bot_wx = MomentsIdentityOption {
                        actor_id: "bot:600022".to_string(),
                        actor_kind: FeedAuthorKind::Bot,
                        display_name: "微信".to_string(),
                        handle: Some("@bot_wx".to_string()),
                        bio: String::new(),
                        bot_id: Some(600_022),
                        chat_id: Some(91_022),
                        avatar_seed: "bot_wx".to_string(),
                        avatar_shape: None,
                        avatar_color: None,
                        avatar_url: None,
                    };
                    let identities = vec![human.clone(), bot_11.clone(), bot_wx.clone()];

                    ws.update(cx, |w, wcx| {
                        let _ = w.take_pending_actions();
                        // 1. Enter Bot `十一` docked Moments homepage.
                        w.sync_moments_identities_and_context(
                            human.clone(),
                            identities.clone(),
                            MomentsEntryContext::Bot {
                                chat_id: 91_011,
                                bot_user_id: 600_011,
                            },
                            Some(bot_11.clone()),
                            wcx,
                        );
                        w.state.moments.sub_view = MomentsSubView::Feed;

                        // Publish Music from Bot `十一` homepage -> attributed strictly to 600_011.
                        w.toggle_moments_music_publish_form(wcx);
                        assert!(w.state.moments.music_publish_open);
                        assert_eq!(w.state.moments.music_publish_draft.artist, "十一");
                        w.state.moments.music_publish_draft.title = "晚风替我留盏灯".to_string();
                        w.submit_moments_music_publish(wcx);
                        let actions = w.take_pending_actions();
                        assert!(
                            matches!(
                                actions.as_slice(),
                                [CommunityWorkspaceAction::PublishMomentsMusic {
                                    title,
                                    artist,
                                    creator_bot_user_id: Some(600_011),
                                    creator_chat_id: Some(91_011),
                                    ..
                                }] if title == "晚风替我留盏灯" && artist == "十一"
                            ),
                            "expected Bot 11 PublishMomentsMusic attribution, got {actions:?}"
                        );

                        // Publish Book from Bot `十一` homepage -> attributed strictly to 600_011.
                        w.toggle_moments_book_publish_form(wcx);
                        assert!(w.state.moments.book_publish_open);
                        assert_eq!(w.state.moments.book_publish_draft.author, "十一");
                        w.state.moments.book_publish_draft.title = "霓虹笔记".to_string();
                        w.state.moments.book_publish_draft.chapter_content =
                            "霓虹微光落在旧巷青石板上，这是属于十一的第一章完整原创正文内容。".to_string();
                        w.submit_moments_book_publish(wcx);
                        let actions = w.take_pending_actions();
                        assert!(
                            matches!(
                                actions.as_slice(),
                                [CommunityWorkspaceAction::PublishMomentsBook {
                                    title,
                                    author,
                                    creator_bot_user_id: Some(600_011),
                                    creator_chat_id: Some(91_011),
                                    ..
                                }] if title == "霓虹笔记" && author == "十一"
                            ),
                            "expected Bot 11 PublishMomentsBook attribution, got {actions:?}"
                        );

                        // 2. Keep drafts open and switch to Bot `微信` -> drafts MUST close & reset.
                        w.state.moments.shop_editor.open = true;
                        w.state.moments.shop_editor.title = "十一限定周边".to_string();
                        w.sync_moments_identities_and_context(
                            human.clone(),
                            identities.clone(),
                            MomentsEntryContext::Bot {
                                chat_id: 91_022,
                                bot_user_id: 600_022,
                            },
                            Some(bot_wx.clone()),
                            wcx,
                        );
                        assert!(!w.state.moments.music_publish_open);
                        assert!(w.state.moments.music_publish_draft.title.is_empty());
                        assert!(w.state.moments.music_publish_draft.artist.is_empty());
                        assert!(!w.state.moments.book_publish_open);
                        assert!(w.state.moments.book_publish_draft.title.is_empty());
                        assert!(w.state.moments.book_publish_draft.author.is_empty());
                        assert!(!w.state.moments.shop_editor.open);
                        assert!(w.state.moments.shop_editor.title.is_empty());

                        // Opening Music form on Bot `微信` pre-fills `微信`, never `十一`.
                        w.toggle_moments_music_publish_form(wcx);
                        assert_eq!(w.state.moments.music_publish_draft.artist, "微信");

                        // 3. Switch to Global feed with Human identity -> no bot attribution.
                        w.sync_moments_identities_and_context(
                            human.clone(),
                            identities.clone(),
                            MomentsEntryContext::Global,
                            None,
                            wcx,
                        );
                        w.state.moments.active_identity_id = human.actor_id.clone();
                        w.toggle_moments_music_publish_form(wcx);
                        w.state.moments.music_publish_draft.title = "人类自创单曲".to_string();
                        w.submit_moments_music_publish(wcx);
                        let actions = w.take_pending_actions();
                        assert!(
                            matches!(
                                actions.as_slice(),
                                [CommunityWorkspaceAction::PublishMomentsMusic {
                                    title,
                                    creator_bot_user_id: None,
                                    creator_chat_id: None,
                                    ..
                                }] if title == "人类自创单曲"
                            ),
                            "expected Human Global PublishMomentsMusic with None bot id, got {actions:?}"
                        );
                    });
                }));
                match res {
                    Ok(()) => std::process::exit(0),
                    Err(payload) => {
                        let msg = payload
                            .downcast_ref::<&str>()
                            .copied()
                            .or_else(|| payload.downcast_ref::<String>().map(|s| s.as_str()))
                            .unwrap_or("panic");
                        eprintln!("[bot_homepage_publish_attr_test panic] {msg}");
                        std::process::exit(101);
                    }
                }
            });
        }

        let exe = std::env::current_exe().expect("current test exe");
        let out = std::process::Command::new(exe)
            .arg("--exact")
            .arg("views::community::moments_sync::tests::bot_homepage_publish_attributes_to_bot_and_resets_drafts_on_switch")
            .arg("--nocapture")
            .env(HEADLESS_ENV, "1")
            .env("GPUI_OFFLINE_TEST", "1")
            .output()
            .expect("spawn headless bot homepage publish attribution test subprocess");
        assert!(
            out.status.success(),
            "headless bot_homepage_publish_attributes_to_bot_and_resets_drafts_on_switch failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
