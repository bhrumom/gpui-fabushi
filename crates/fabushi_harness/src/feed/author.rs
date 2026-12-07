//! Bot author identity normalization, SSRF-safe avatar URL validation, and SQLite
//! synchronization / engagement counter helpers for [`super::store::FeedStore`].

use rusqlite::{TransactionBehavior, params};

use crate::feed::generator::validate_and_normalize_public_url;
use crate::feed::types::{FeedAuthorIdentity, FeedError, FeedPost};
use crate::storage::FabushiStateDb;

/// Normalizes an optional string field by trimming whitespace and dropping empty strings.
pub(crate) fn clean_opt_str(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Normalizes a bot handle by trimming whitespace and stripping any leading `@` characters.
pub(crate) fn normalize_author_handle(raw: Option<&str>) -> Option<String> {
    raw.map(|s| s.trim().trim_start_matches('@').trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Validates an optional author avatar URL: accepts verified public HTTP(S) URLs
/// (via `SafeHttpPolicy` + `browser_policy`) or server-relative `/api/v1/files/` paths,
/// rejecting loopback/private/IMDS/javascript/data URLs.
pub(crate) fn sanitize_author_avatar_url(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed.len() > 2_048 {
        return None;
    }
    if trimmed.starts_with("/api/v1/files/")
        && !trimmed.contains("..")
        && !trimmed.chars().any(char::is_whitespace)
    {
        return Some(trimmed.to_string());
    }
    validate_and_normalize_public_url(trimmed)
}

/// Returns a cleaned copy of `identity` with trimmed fields, normalized handle, and validated avatar URL.
pub fn normalize_author_identity(identity: &FeedAuthorIdentity) -> FeedAuthorIdentity {
    let bot_id = identity.bot_id.filter(|&id| id > 0);
    let agent_id = clean_opt_str(identity.agent_id.as_deref());
    let handle = normalize_author_handle(identity.handle.as_deref());
    let display_name = identity.display_name.trim().to_string();
    let avatar_shape = clean_opt_str(identity.avatar_shape.as_deref());
    let avatar_color = clean_opt_str(identity.avatar_color.as_deref());
    let avatar_url = sanitize_author_avatar_url(identity.avatar_url.as_deref());
    FeedAuthorIdentity {
        bot_id,
        agent_id,
        display_name,
        handle,
        avatar_shape,
        avatar_color,
        avatar_url,
    }
}

/// Applies `identity` onto `post`, overwriting author metadata with normalized authoritative values
/// while preserving non-empty `author_name` fallback (`"Fabushi"` if empty).
pub fn apply_author_identity_to_post(post: &mut FeedPost, identity: &FeedAuthorIdentity) {
    let norm = normalize_author_identity(identity);
    if norm.bot_id.is_some() {
        post.author_bot_id = norm.bot_id;
    }
    if norm.agent_id.is_some() {
        post.author_agent_id = norm.agent_id;
    }
    if !norm.display_name.is_empty() {
        post.author_name = norm.display_name;
    } else if post.author_name.trim().is_empty() {
        post.author_name = "Fabushi".to_string();
    }
    if norm.handle.is_some() {
        post.author_handle = norm.handle;
    }
    if norm.avatar_shape.is_some() {
        post.author_avatar_shape = norm.avatar_shape;
    }
    if norm.avatar_color.is_some() {
        post.author_avatar_color = norm.avatar_color;
    }
    if norm.avatar_url.is_some() {
        post.author_avatar_url = norm.avatar_url;
    }
}

/// Synchronizes a bot's live display name, handle, and avatar fields across active persisted
/// `feed_posts` matching `identity.bot_id` or `identity.agent_id`.
///
/// When `claim_unattributed_official` is `true`, legacy active posts with `author_bot_id IS NULL`
/// and default/empty `author_name` (`""` or `"Fabushi"`) whose `trigger_kind != 'user_created'`
/// are also attributed to this bot so older rows seamlessly inherit live bot names & avatars.
pub(crate) fn sync_author_bot_identity_in_db(
    db: &FabushiStateDb,
    identity: &FeedAuthorIdentity,
    claim_unattributed_official: bool,
    now_ms: i64,
) -> Result<usize, FeedError> {
    let norm = normalize_author_identity(identity);
    if norm.bot_id.is_none() && norm.agent_id.is_none() {
        return Ok(0);
    }

    let updated = db.with_conn_mut(|conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut touched = 0usize;

        if let Some(bot_id) = norm.bot_id {
            let n = tx.execute(
                "UPDATE feed_posts SET
                    author_bot_id = ?1,
                    author_agent_id = COALESCE(?2, author_agent_id),
                    author_name = CASE WHEN ?3 != '' THEN ?3 ELSE author_name END,
                    author_handle = COALESCE(?4, author_handle),
                    author_avatar_shape = COALESCE(?5, author_avatar_shape),
                    author_avatar_color = COALESCE(?6, author_avatar_color),
                    author_avatar_url = COALESCE(?7, author_avatar_url),
                    updated_at_ms = ?8
                 WHERE deleted_at_ms IS NULL
                   AND (
                       author_bot_id = ?1
                       OR (
                           author_bot_id IS NULL
                           AND ?2 IS NOT NULL
                           AND LOWER(COALESCE(author_agent_id, '')) = LOWER(?2)
                       )
                   )
                   AND (
                       COALESCE(author_bot_id, -1) != ?1
                       OR (?2 IS NOT NULL AND COALESCE(author_agent_id, '') != ?2)
                       OR (?3 != '' AND author_name != ?3)
                       OR (?4 IS NOT NULL AND COALESCE(author_handle, '') != ?4)
                       OR (?5 IS NOT NULL AND COALESCE(author_avatar_shape, '') != ?5)
                       OR (?6 IS NOT NULL AND COALESCE(author_avatar_color, '') != ?6)
                       OR (?7 IS NOT NULL AND COALESCE(author_avatar_url, '') != ?7)
                   )",
                params![
                    bot_id,
                    norm.agent_id,
                    norm.display_name,
                    norm.handle,
                    norm.avatar_shape,
                    norm.avatar_color,
                    norm.avatar_url,
                    now_ms,
                ],
            )?;
            touched += n;

            if claim_unattributed_official {
                let claimed = tx.execute(
                    "UPDATE feed_posts SET
                        author_bot_id = ?1,
                        author_agent_id = COALESCE(?2, author_agent_id),
                        author_name = CASE WHEN ?3 != '' THEN ?3 ELSE author_name END,
                        author_handle = COALESCE(?4, author_handle),
                        author_avatar_shape = COALESCE(?5, author_avatar_shape),
                        author_avatar_color = COALESCE(?6, author_avatar_color),
                        author_avatar_url = COALESCE(?7, author_avatar_url),
                        updated_at_ms = ?8
                     WHERE deleted_at_ms IS NULL
                       AND author_bot_id IS NULL
                       AND (author_agent_id IS NULL OR TRIM(author_agent_id) = '')
                       AND trigger_kind != 'user_created'
                       AND (TRIM(author_name) = '' OR author_name = 'Fabushi')",
                    params![
                        bot_id,
                        norm.agent_id,
                        norm.display_name,
                        norm.handle,
                        norm.avatar_shape,
                        norm.avatar_color,
                        norm.avatar_url,
                        now_ms,
                    ],
                )?;
                touched += claimed;
            }
        } else if let Some(ref agent_id) = norm.agent_id {
            let n = tx.execute(
                "UPDATE feed_posts SET
                    author_agent_id = ?1,
                    author_name = CASE WHEN ?2 != '' THEN ?2 ELSE author_name END,
                    author_handle = COALESCE(?3, author_handle),
                    author_avatar_shape = COALESCE(?4, author_avatar_shape),
                    author_avatar_color = COALESCE(?5, author_avatar_color),
                    author_avatar_url = COALESCE(?6, author_avatar_url),
                    updated_at_ms = ?7
                 WHERE deleted_at_ms IS NULL
                   AND LOWER(COALESCE(author_agent_id, '')) = LOWER(?1)
                   AND (
                       (?2 != '' AND author_name != ?2)
                       OR (?3 IS NOT NULL AND COALESCE(author_handle, '') != ?3)
                       OR (?4 IS NOT NULL AND COALESCE(author_avatar_shape, '') != ?4)
                       OR (?5 IS NOT NULL AND COALESCE(author_avatar_color, '') != ?5)
                       OR (?6 IS NOT NULL AND COALESCE(author_avatar_url, '') != ?6)
                   )",
                params![
                    agent_id,
                    norm.display_name,
                    norm.handle,
                    norm.avatar_shape,
                    norm.avatar_color,
                    norm.avatar_url,
                    now_ms,
                ],
            )?;
            touched += n;
        }

        tx.commit()?;
        Ok(touched)
    })?;
    Ok(updated)
}

/// Atomically increments `reply_count` and marks the post read on discussion/action engagement.
pub(crate) fn increment_reply_count_in_db(
    db: &FabushiStateDb,
    post_id: &str,
    now_ms: i64,
) -> Result<bool, FeedError> {
    let rows = db.with_conn_mut(|conn| {
        let mut stmt = conn.prepare_cached(
            "UPDATE feed_posts
             SET is_read = 1,
                 reply_count = reply_count + 1,
                 updated_at_ms = ?2
             WHERE id = ?1 AND deleted_at_ms IS NULL",
        )?;
        let n = stmt.execute(params![post_id, now_ms])?;
        Ok(n)
    })?;
    Ok(rows > 0)
}

/// Applies validated fields from [`crate::feed::types::UpdateFeedPostPatch`] onto `post`.
pub(crate) fn apply_update_patch_to_post(
    post: &mut FeedPost,
    patch: &crate::feed::types::UpdateFeedPostPatch,
    now_ms: i64,
) -> Result<(), FeedError> {
    if let Some(ref title) = patch.title {
        let clean = title.trim();
        if clean.is_empty() {
            return Err(FeedError::InvalidArgument(
                "title cannot be empty".to_string(),
            ));
        }
        post.title = clean.to_string();
    }
    if let Some(ref body) = patch.body {
        let clean = body.trim();
        if clean.is_empty() {
            return Err(FeedError::InvalidArgument(
                "body cannot be empty".to_string(),
            ));
        }
        post.body = clean.to_string();
    }
    if let Some(ref icon) = patch.icon {
        let clean = icon.trim();
        if !clean.is_empty() {
            post.icon = clean.to_string();
        }
    }
    if let Some(ref category) = patch.category {
        let clean = category.trim();
        if !clean.is_empty() {
            post.category = clean.to_string();
        }
    }
    if let Some(ref why) = patch.why_shown {
        post.why_shown = why.trim().to_string();
    }
    if let Some(ref links) = patch.source_links {
        post.source_links = links.clone();
    }
    if let Some(ref cards) = patch.preview_cards {
        post.preview_cards = cards.clone();
    }
    if let Some(kind) = patch.action_kind {
        post.action_kind = kind;
        if patch.action_label.is_none() {
            post.action_label = kind.default_label().to_string();
        }
    }
    if let Some(ref label) = patch.action_label {
        let clean = label.trim();
        if !clean.is_empty() {
            post.action_label = clean.to_string();
        }
    }
    if let Some(ref prompt_opt) = patch.action_prompt {
        post.action_prompt = prompt_opt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }
    if let Some(deadline_opt) = patch.deadline_at_ms {
        post.deadline_at_ms = deadline_opt;
    }
    if let Some(is_read) = patch.is_read {
        post.is_read = is_read;
    }
    if let Some(is_liked) = patch.is_liked {
        if is_liked != post.is_liked {
            post.like_count = if is_liked {
                post.like_count.saturating_add(1).max(1)
            } else {
                post.like_count.saturating_sub(1)
            };
        }
        post.is_liked = is_liked;
    }
    if let Some(is_bookmarked) = patch.is_bookmarked {
        post.is_bookmarked = is_bookmarked;
    }
    if let Some(is_reposted) = patch.is_reposted {
        if is_reposted != post.is_reposted {
            post.repost_count = if is_reposted {
                post.repost_count.saturating_add(1).max(1)
            } else {
                post.repost_count.saturating_sub(1)
            };
        }
        post.is_reposted = is_reposted;
    }
    if let Some(rank_opt) = patch.manual_rank {
        post.manual_rank = rank_opt;
    }
    if let Some(signal_kind) = patch.signal_kind {
        post.signal_kind = signal_kind;
    }
    if let Some(severity) = patch.severity {
        post.severity = severity;
    }
    if let Some(icon_kind) = patch.icon_kind {
        post.icon_kind = icon_kind;
    }
    if let Some(ref cards) = patch.attachment_cards {
        post.attachment_cards = cards.clone();
    }
    if let Some(ref origin_opt) = patch.source_origin {
        post.source_origin = clean_opt_str(origin_opt.as_deref());
    }
    if let Some(ref key_opt) = patch.dedup_key {
        post.dedup_key = clean_opt_str(key_opt.as_deref());
    }
    if let Some(dismissed) = patch.dismissed {
        post.dismissed = dismissed;
    }
    if let Some(ref hint_opt) = patch.target_chat_hint {
        post.target_chat_hint = clean_opt_str(hint_opt.as_deref());
    }
    post.updated_at_ms = now_ms;
    Ok(())
}

/// Decodes a `feed_posts` v7 SQLite row (`POST_SELECT_COLUMNS` column order) into [`FeedPost`].
pub(crate) fn row_to_post(r: &rusqlite::Row<'_>) -> rusqlite::Result<FeedPost> {
    use crate::feed::cards::{FeedAttachmentCard, FeedIconKind, FeedSeverity, FeedSignalKind};
    use crate::feed::types::{FeedActionKind, FeedPreviewCard, FeedSourceLink, FeedTriggerKind};

    let links_raw: String = r.get(6)?;
    let cards_raw: String = r.get(7)?;
    let action_kind_raw: String = r.get(8)?;
    let is_read_int: i64 = r.get(12)?;
    let is_liked_int: i64 = r.get(13)?;
    let trigger_raw: String = r.get(16)?;
    let is_bookmarked_int: i64 = r.get(26)?;
    let is_reposted_int: i64 = r.get(27)?;
    let like_count_int: i64 = r.get(28)?;
    let reply_count_int: i64 = r.get(29)?;
    let repost_count_int: i64 = r.get(30)?;
    let signal_kind_raw: String = r.get(31)?;
    let severity_raw: String = r.get(32)?;
    let icon_kind_raw: String = r.get(33)?;
    let attachment_raw: String = r.get(34)?;
    let dismissed_int: i64 = r.get(37)?;

    let icon: String = r.get(3)?;
    let signal_kind = FeedSignalKind::from_str_lossy(&signal_kind_raw);
    let parsed_icon_kind = FeedIconKind::from_str_lossy(&icon_kind_raw);
    let icon_kind = if parsed_icon_kind == FeedIconKind::SparkleInsight {
        FeedIconKind::infer_from_legacy_icon_and_kind(&icon, signal_kind)
    } else {
        parsed_icon_kind
    };

    Ok(FeedPost {
        id: r.get(0)?,
        title: r.get(1)?,
        body: r.get(2)?,
        icon,
        category: r.get(4)?,
        why_shown: r.get(5)?,
        source_links: serde_json::from_str::<Vec<FeedSourceLink>>(&links_raw).unwrap_or_default(),
        preview_cards: serde_json::from_str::<Vec<FeedPreviewCard>>(&cards_raw).unwrap_or_default(),
        action_kind: FeedActionKind::parse(&action_kind_raw),
        action_label: r.get(9)?,
        action_prompt: r.get(10)?,
        deadline_at_ms: r.get(11)?,
        is_read: is_read_int != 0,
        is_liked: is_liked_int != 0,
        is_bookmarked: is_bookmarked_int != 0,
        is_reposted: is_reposted_int != 0,
        like_count: like_count_int.max(0) as u32,
        reply_count: reply_count_int.max(0) as u32,
        repost_count: repost_count_int.max(0) as u32,
        manual_rank: r.get(14)?,
        author_bot_id: r.get(20)?,
        author_agent_id: r.get(21)?,
        author_name: r.get(15)?,
        author_handle: r.get(22)?,
        author_avatar_shape: r.get(23)?,
        author_avatar_color: r.get(24)?,
        author_avatar_url: r.get(25)?,
        trigger_kind: FeedTriggerKind::parse(&trigger_raw),
        created_at_ms: r.get(17)?,
        updated_at_ms: r.get(18)?,
        deleted_at_ms: r.get(19)?,
        signal_kind,
        severity: FeedSeverity::from_str_lossy(&severity_raw),
        icon_kind,
        attachment_cards: serde_json::from_str::<Vec<FeedAttachmentCard>>(&attachment_raw)
            .unwrap_or_default(),
        source_origin: r.get(35)?,
        dedup_key: r.get(36)?,
        dismissed: dismissed_int != 0,
        target_chat_hint: r.get(38)?,
    })
}
