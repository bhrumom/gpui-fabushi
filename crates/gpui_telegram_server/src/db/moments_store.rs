//! SQLite persistence for Fabushi Social Moments ("动态" / `/api/v1/fabushi/moments/*`).
//!
//! Migration V62 creates four normalized tables:
//! - `fabushi_moments_posts`: Human + Bot Moments posts (with media/tags JSON & soft-delete)
//! - `fabushi_moments_likes`: Per-actor likes on Moments posts
//! - `fabushi_moments_comments`: Inline comments & replies (with soft-delete)
//! - `fabushi_moments_profiles`: Per-actor cover banner, bio, and avatar metadata

use std::collections::{BTreeSet, HashMap};

use chrono::Utc;
use fabushi_harness::{
    BOT_AUTONOMOUS_SEMANTIC_DEDUP_WINDOW_MS, DEFAULT_COVER_PRESET, find_semantic_duplicate,
};
use gpui_telegram_core::error::{Result, TelegramError};
use gpui_telegram_proto::fabushi_moments_contracts::{
    FabushiMomentAuthorKindDto, FabushiMomentCommentDto, FabushiMomentLikeDto,
    FabushiMomentMediaDto, FabushiMomentOriginDto, FabushiMomentPostDto, FabushiMomentProfileDto,
    FabushiMomentsListResponse,
};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value as SqlValue};
use uuid::Uuid;

use crate::db::{ServerDatabase, SqliteResultExt};

/// Default number of Moments returned by `GET /api/v1/fabushi/moments`.
pub const DEFAULT_SERVER_MOMENTS_LIMIT: usize = 60;
/// Maximum number of Moments returned in a single page.
pub const MAX_SERVER_MOMENTS_LIMIT: usize = 200;

/// Official shared default Fabushi AI bot user ID (`777_000`).
pub const OFFICIAL_DEFAULT_BOT_USER_ID: i64 =
    gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID;

/// Canonical external actor ID for the Official Default Bot (`"bot:777000"`).
pub(crate) const OFFICIAL_DEFAULT_BOT_ACTOR_ID: &str = "bot:777000";

/// Per-user storage actor ID for the Official Default Bot's personal profile and likes so every
/// authenticated user has an isolated `777_000` cover/bio/like slot without cross-user overwrites.
pub(crate) fn scoped_default_bot_actor_id(owner_user_id: i64) -> String {
    format!("bot:{OFFICIAL_DEFAULT_BOT_USER_ID}:u:{owner_user_id}")
}

/// Parses `<owner_user_id>` from `"bot:777000:u:<uid>"`, returning `None` for any other format.
pub(crate) fn parse_scoped_default_bot_owner(actor_id: &str) -> Option<i64> {
    actor_id
        .trim()
        .strip_prefix("bot:777000:u:")
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|&uid| uid > 0)
}

fn strip_http_scheme(s: &str) -> Option<&str> {
    if let Some(prefix) = s.get(..8) {
        if prefix.eq_ignore_ascii_case("https://") {
            return s.get(8..);
        }
    }
    if let Some(prefix) = s.get(..7) {
        if prefix.eq_ignore_ascii_case("http://") {
            return s.get(7..);
        }
    }
    None
}

/// Extracts the bare `<media_id>` from a server media reference such as `/api/v1/media/<id>`,
/// `/api/v1/media/stream/<id>`, or `http(s)://<host>/api/v1/media/(stream/)?<id>`.
///
/// Strips query strings and fragments before parsing so external URLs carrying `/api/v1/media/`
/// inside a query parameter never match, and rejects multi-segment or traversal paths.
pub(crate) fn extract_server_media_id(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path_only = if trimmed.starts_with('/') {
        trimmed.split(['?', '#']).next()?
    } else {
        let rest = strip_http_scheme(trimmed)?;
        let slash_idx = rest.find('/')?;
        let after_host = &rest[slash_idx..];
        after_host.split(['?', '#']).next()?
    };
    let after_prefix = path_only.strip_prefix("/api/v1/media/")?;
    let candidate = after_prefix.strip_prefix("stream/").unwrap_or(after_prefix);
    if candidate.is_empty()
        || candidate.contains('/')
        || candidate.contains('\\')
        || candidate == "."
        || candidate == ".."
    {
        return None;
    }
    Some(candidate)
}

/// Returns `true` if `media_id` is explicitly referenced in any active (non-deleted)
/// `fabushi_moments_posts` (`media_json` item URL or `author_avatar_url`), any
/// `fabushi_moments_profiles` (`cover_image_url` or `avatar_url`), or active
/// `fabushi_moments_comments` / `fabushi_moments_likes` avatars attached to active posts.
pub(crate) fn is_media_referenced_in_moments_conn(
    conn: &Connection,
    media_id: &str,
) -> Result<bool> {
    let trimmed = media_id.trim();
    if trimmed.is_empty() {
        return Ok(false);
    }

    // 1. Active Moments posts (`media_json` item URLs + `author_avatar_url`).
    {
        let mut stmt = conn
            .prepare(
                "SELECT author_avatar_url, media_json
                 FROM fabushi_moments_posts
                 WHERE deleted_at_ms IS NULL
                   AND (
                       INSTR(COALESCE(author_avatar_url, ''), ?1) > 0
                       OR INSTR(media_json, ?1) > 0
                   )",
            )
            .map_db()?;
        let rows = stmt
            .query_map(params![trimmed], |r| {
                Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?))
            })
            .map_db()?;
        for row in rows {
            let (avatar_url, media_json) = row.map_db()?;
            if avatar_url
                .as_deref()
                .and_then(extract_server_media_id)
                == Some(trimmed)
            {
                return Ok(true);
            }
            if let Ok(items) = serde_json::from_str::<Vec<FabushiMomentMediaDto>>(&media_json) {
                if items.iter().any(|item| {
                    item.url.as_deref().and_then(extract_server_media_id) == Some(trimmed)
                }) {
                    return Ok(true);
                }
            }
        }
    }

    // 2. Moments header profiles (`cover_image_url` + `avatar_url`).
    {
        let mut stmt = conn
            .prepare(
                "SELECT cover_image_url, avatar_url
                 FROM fabushi_moments_profiles
                 WHERE INSTR(COALESCE(cover_image_url, ''), ?1) > 0
                    OR INSTR(COALESCE(avatar_url, ''), ?1) > 0",
            )
            .map_db()?;
        let rows = stmt
            .query_map(params![trimmed], |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<String>>(1)?,
                ))
            })
            .map_db()?;
        for row in rows {
            let (cover_url, avatar_url) = row.map_db()?;
            if cover_url.as_deref().and_then(extract_server_media_id) == Some(trimmed)
                || avatar_url.as_deref().and_then(extract_server_media_id) == Some(trimmed)
            {
                return Ok(true);
            }
        }
    }

    // 3. Active Moments comments & likes actor avatars on active posts.
    {
        let mut stmt = conn
            .prepare(
                "SELECT c.author_avatar_url
                 FROM fabushi_moments_comments c
                 JOIN fabushi_moments_posts p ON p.id = c.post_id
                 WHERE c.deleted_at_ms IS NULL
                   AND p.deleted_at_ms IS NULL
                   AND INSTR(COALESCE(c.author_avatar_url, ''), ?1) > 0",
            )
            .map_db()?;
        let rows = stmt
            .query_map(params![trimmed], |r| r.get::<_, Option<String>>(0))
            .map_db()?;
        for row in rows {
            let avatar_url = row.map_db()?;
            if avatar_url.as_deref().and_then(extract_server_media_id) == Some(trimmed) {
                return Ok(true);
            }
        }
    }
    {
        let mut stmt = conn
            .prepare(
                "SELECT l.actor_avatar_url
                 FROM fabushi_moments_likes l
                 JOIN fabushi_moments_posts p ON p.id = l.post_id
                 WHERE p.deleted_at_ms IS NULL
                   AND INSTR(COALESCE(l.actor_avatar_url, ''), ?1) > 0",
            )
            .map_db()?;
        let rows = stmt
            .query_map(params![trimmed], |r| r.get::<_, Option<String>>(0))
            .map_db()?;
        for row in rows {
            let avatar_url = row.map_db()?;
            if avatar_url.as_deref().and_then(extract_server_media_id) == Some(trimmed) {
                return Ok(true);
            }
        }
    }

    Ok(false)
}

/// Additive SQLite migration V62 creating Social Moments tables and indexes.
pub const MIGRATION_V62_FABUSHI_MOMENTS: &str = r#"
CREATE TABLE IF NOT EXISTS fabushi_moments_posts (
    id TEXT PRIMARY KEY,
    owner_user_id INTEGER NOT NULL,
    author_id TEXT NOT NULL,
    author_kind TEXT NOT NULL,
    author_name TEXT NOT NULL,
    author_bot_id INTEGER,
    author_avatar_shape TEXT,
    author_avatar_color TEXT,
    author_avatar_url TEXT,
    title TEXT NOT NULL DEFAULT '',
    body TEXT NOT NULL,
    media_json TEXT NOT NULL DEFAULT '[]',
    tags_json TEXT NOT NULL DEFAULT '[]',
    source_origin TEXT NOT NULL DEFAULT 'manual',
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    deleted_at_ms INTEGER
);
CREATE INDEX IF NOT EXISTS idx_fabushi_moments_posts_active_created
    ON fabushi_moments_posts(created_at_ms DESC)
    WHERE deleted_at_ms IS NULL;
CREATE INDEX IF NOT EXISTS idx_fabushi_moments_posts_author
    ON fabushi_moments_posts(author_id, created_at_ms DESC)
    WHERE deleted_at_ms IS NULL;
CREATE INDEX IF NOT EXISTS idx_fabushi_moments_posts_bot
    ON fabushi_moments_posts(author_bot_id, created_at_ms DESC)
    WHERE deleted_at_ms IS NULL;
CREATE INDEX IF NOT EXISTS idx_fabushi_moments_posts_owner
    ON fabushi_moments_posts(owner_user_id, created_at_ms DESC)
    WHERE deleted_at_ms IS NULL;

CREATE TABLE IF NOT EXISTS fabushi_moments_likes (
    post_id TEXT NOT NULL,
    actor_id TEXT NOT NULL,
    owner_user_id INTEGER NOT NULL,
    actor_kind TEXT NOT NULL,
    actor_name TEXT NOT NULL,
    actor_avatar_shape TEXT,
    actor_avatar_color TEXT,
    actor_avatar_url TEXT,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (post_id, actor_id),
    FOREIGN KEY (post_id) REFERENCES fabushi_moments_posts(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_fabushi_moments_likes_post_created
    ON fabushi_moments_likes(post_id, created_at_ms ASC);

CREATE TABLE IF NOT EXISTS fabushi_moments_comments (
    id TEXT PRIMARY KEY,
    post_id TEXT NOT NULL,
    owner_user_id INTEGER NOT NULL,
    author_id TEXT NOT NULL,
    author_kind TEXT NOT NULL,
    author_name TEXT NOT NULL,
    author_avatar_shape TEXT,
    author_avatar_color TEXT,
    author_avatar_url TEXT,
    reply_to_comment_id TEXT,
    reply_to_author_name TEXT,
    body TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    deleted_at_ms INTEGER,
    FOREIGN KEY (post_id) REFERENCES fabushi_moments_posts(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_fabushi_moments_comments_post_created
    ON fabushi_moments_comments(post_id, created_at_ms ASC)
    WHERE deleted_at_ms IS NULL;

CREATE TABLE IF NOT EXISTS fabushi_moments_profiles (
    actor_id TEXT PRIMARY KEY,
    owner_user_id INTEGER NOT NULL,
    actor_kind TEXT NOT NULL,
    display_name TEXT NOT NULL,
    bio TEXT NOT NULL DEFAULT '',
    cover_image_url TEXT,
    cover_preset TEXT NOT NULL DEFAULT 'cosmic_nebula',
    avatar_shape TEXT,
    avatar_color TEXT,
    avatar_url TEXT,
    bot_id INTEGER,
    updated_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_fabushi_moments_profiles_owner
    ON fabushi_moments_profiles(owner_user_id);
CREATE INDEX IF NOT EXISTS idx_fabushi_moments_profiles_bot
    ON fabushi_moments_profiles(bot_id);
"#;

/// Host-verified actor record used by Moment likes, comments, and profile mutations.
#[derive(Debug, Clone)]
pub struct ServerMomentActor {
    pub owner_user_id: i64,
    pub actor_id: String,
    pub actor_kind: FabushiMomentAuthorKindDto,
    pub display_name: String,
    pub bot_id: Option<i64>,
    pub avatar_shape: Option<String>,
    pub avatar_color: Option<String>,
    pub avatar_url: Option<String>,
}

/// Sanitized input for creating or idempotently upserting a server Moment post.
#[derive(Debug, Clone)]
pub struct ServerMomentPostInput {
    pub id: Option<String>,
    pub owner_user_id: i64,
    pub author_id: String,
    pub author_kind: FabushiMomentAuthorKindDto,
    pub author_name: String,
    pub author_bot_id: Option<i64>,
    pub author_avatar_shape: Option<String>,
    pub author_avatar_color: Option<String>,
    pub author_avatar_url: Option<String>,
    pub title: String,
    pub body: String,
    pub media: Vec<FabushiMomentMediaDto>,
    pub tags: Vec<String>,
    pub source_origin: FabushiMomentOriginDto,
    pub created_at_ms: Option<i64>,
}

/// Sanitized input for adding an inline Moment comment or reply.
#[derive(Debug, Clone)]
pub struct ServerMomentCommentInput {
    pub post_id: String,
    pub author: ServerMomentActor,
    pub body: String,
    pub reply_to_comment_id: Option<String>,
    pub reply_to_author_name: Option<String>,
}

/// Query filter for listing Moments visible to a viewer.
#[derive(Debug, Clone)]
pub struct ServerMomentListQuery {
    pub viewer_user_id: i64,
    pub author_id: Option<String>,
    pub author_bot_id: Option<i64>,
    pub limit: usize,
}

/// Sanitized input for creating or updating a Moment header profile.
#[derive(Debug, Clone)]
pub struct ServerMomentProfileUpsert {
    pub owner_user_id: i64,
    pub actor_id: String,
    pub actor_kind: FabushiMomentAuthorKindDto,
    pub display_name: String,
    pub bio: String,
    pub cover_image_url: Option<String>,
    pub cover_preset: String,
    pub avatar_shape: Option<String>,
    pub avatar_color: Option<String>,
    pub avatar_url: Option<String>,
    pub bot_id: Option<i64>,
}

pub(crate) fn author_kind_to_str(kind: FabushiMomentAuthorKindDto) -> &'static str {
    match kind {
        FabushiMomentAuthorKindDto::Human => "human",
        FabushiMomentAuthorKindDto::Bot => "bot",
        FabushiMomentAuthorKindDto::SystemEditorial => "system_editorial",
    }
}

pub(crate) fn parse_author_kind(raw: &str) -> FabushiMomentAuthorKindDto {
    match raw.trim().to_ascii_lowercase().as_str() {
        "human" | "user" => FabushiMomentAuthorKindDto::Human,
        "bot" | "agent" => FabushiMomentAuthorKindDto::Bot,
        _ => FabushiMomentAuthorKindDto::SystemEditorial,
    }
}

pub(crate) fn origin_to_str(origin: FabushiMomentOriginDto) -> &'static str {
    match origin {
        FabushiMomentOriginDto::Manual => "manual",
        FabushiMomentOriginDto::BotAutonomous => "bot_autonomous",
        FabushiMomentOriginDto::BotUserRequested => "bot_user_requested",
        FabushiMomentOriginDto::EditorialCurated => "editorial_curated",
    }
}

pub(crate) fn parse_origin(raw: &str) -> FabushiMomentOriginDto {
    match raw.trim().to_ascii_lowercase().as_str() {
        "manual" | "user" => FabushiMomentOriginDto::Manual,
        "bot_autonomous" | "autonomous" | "autonomous_insight" => {
            FabushiMomentOriginDto::BotAutonomous
        }
        "bot_user_requested" | "user_requested" => FabushiMomentOriginDto::BotUserRequested,
        _ => FabushiMomentOriginDto::EditorialCurated,
    }
}

fn normalize_dedup_text(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn row_to_post_dto(row: &rusqlite::Row<'_>) -> rusqlite::Result<FabushiMomentPostDto> {
    let id: String = row.get(0)?;
    let author_id: String = row.get(1)?;
    let author_kind_raw: String = row.get(2)?;
    let author_name: String = row.get(3)?;
    let author_bot_id: Option<i64> = row.get(4)?;
    let author_avatar_shape: Option<String> = row.get(5)?;
    let author_avatar_color: Option<String> = row.get(6)?;
    let author_avatar_url: Option<String> = row.get(7)?;
    let title: String = row.get(8)?;
    let body: String = row.get(9)?;
    let media_json: String = row.get(10)?;
    let tags_json: String = row.get(11)?;
    let source_origin_raw: String = row.get(12)?;
    let created_at_ms: i64 = row.get(13)?;
    let updated_at_ms: i64 = row.get(14)?;

    let author_kind = parse_author_kind(&author_kind_raw);
    let source_origin = parse_origin(&source_origin_raw);
    let media: Vec<FabushiMomentMediaDto> = serde_json::from_str(&media_json).unwrap_or_default();
    let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();

    let icon = match author_kind {
        FabushiMomentAuthorKindDto::Human => "💬",
        FabushiMomentAuthorKindDto::Bot => "🤖",
        FabushiMomentAuthorKindDto::SystemEditorial => "✨",
    }
    .to_string();
    let category = match source_origin {
        FabushiMomentOriginDto::BotAutonomous => "insight",
        FabushiMomentOriginDto::BotUserRequested | FabushiMomentOriginDto::Manual => "moment",
        FabushiMomentOriginDto::EditorialCurated => "general",
    }
    .to_string();
    let trigger_kind = match source_origin {
        FabushiMomentOriginDto::Manual => "user_created",
        FabushiMomentOriginDto::BotAutonomous | FabushiMomentOriginDto::BotUserRequested => {
            "agent_created"
        }
        FabushiMomentOriginDto::EditorialCurated => "on_demand",
    }
    .to_string();

    Ok(FabushiMomentPostDto {
        id,
        title,
        body,
        icon,
        category,
        why_shown: String::new(),
        source_links: Vec::new(),
        preview_cards: Vec::new(),
        action_kind: "discuss".to_string(),
        action_label: "讨论".to_string(),
        action_prompt: None,
        deadline_at_ms: None,
        is_read: true,
        is_liked: false,
        manual_rank: None,
        author_id: Some(author_id),
        author_name,
        author_kind,
        author_bot_id,
        author_avatar_shape,
        author_avatar_color,
        author_avatar_url,
        media,
        tags,
        source_origin,
        likes: Vec::new(),
        comments: Vec::new(),
        trigger_kind,
        created_at_ms,
        updated_at_ms,
    })
}

fn row_to_like_dto(row: &rusqlite::Row<'_>) -> rusqlite::Result<FabushiMomentLikeDto> {
    let actor_kind_raw: String = row.get(2)?;
    Ok(FabushiMomentLikeDto {
        post_id: row.get(0)?,
        actor_id: row.get(1)?,
        actor_kind: parse_author_kind(&actor_kind_raw),
        actor_name: row.get(3)?,
        actor_avatar_shape: row.get(4)?,
        actor_avatar_color: row.get(5)?,
        actor_avatar_url: row.get(6)?,
        created_at_ms: row.get(7)?,
    })
}

fn row_to_like_with_owner(row: &rusqlite::Row<'_>) -> rusqlite::Result<(FabushiMomentLikeDto, i64)> {
    let dto = row_to_like_dto(row)?;
    let owner_user_id: i64 = row.get(8)?;
    Ok((dto, owner_user_id))
}

fn normalize_like_for_viewer(
    mut like: FabushiMomentLikeDto,
    owner_user_id: i64,
    viewer_user_id: Option<i64>,
) -> FabushiMomentLikeDto {
    if let Some(viewer_uid) = viewer_user_id.filter(|&uid| uid > 0) {
        let viewer_scoped = scoped_default_bot_actor_id(viewer_uid);
        if like.actor_id == viewer_scoped {
            like.actor_id = OFFICIAL_DEFAULT_BOT_ACTOR_ID.to_string();
        } else if like.actor_id == OFFICIAL_DEFAULT_BOT_ACTOR_ID
            && owner_user_id > 0
            && owner_user_id != viewer_uid
        {
            like.actor_id = scoped_default_bot_actor_id(owner_user_id);
        }
    }
    like
}

fn row_to_comment_dto(row: &rusqlite::Row<'_>) -> rusqlite::Result<FabushiMomentCommentDto> {
    let author_kind_raw: String = row.get(3)?;
    Ok(FabushiMomentCommentDto {
        id: row.get(0)?,
        post_id: row.get(1)?,
        author_id: row.get(2)?,
        author_kind: parse_author_kind(&author_kind_raw),
        author_name: row.get(4)?,
        author_avatar_shape: row.get(5)?,
        author_avatar_color: row.get(6)?,
        author_avatar_url: row.get(7)?,
        reply_to_comment_id: row.get(8)?,
        reply_to_author_name: row.get(9)?,
        body: row.get(10)?,
        created_at_ms: row.get(11)?,
    })
}

fn row_to_profile_dto(row: &rusqlite::Row<'_>) -> rusqlite::Result<FabushiMomentProfileDto> {
    let actor_kind_raw: String = row.get(1)?;
    let cover_preset: String = row.get(5)?;
    Ok(FabushiMomentProfileDto {
        actor_id: row.get(0)?,
        actor_kind: parse_author_kind(&actor_kind_raw),
        display_name: row.get(2)?,
        bio: row.get(3)?,
        cover_image_url: row.get(4)?,
        cover_preset: if cover_preset.trim().is_empty() {
            DEFAULT_COVER_PRESET.to_string()
        } else {
            cover_preset
        },
        avatar_shape: row.get(6)?,
        avatar_color: row.get(7)?,
        avatar_url: row.get(8)?,
        bot_id: row.get(9)?,
        updated_at_ms: row.get(10)?,
    })
}

const POST_SELECT_COLS: &str = "id, author_id, author_kind, author_name, author_bot_id, \
    author_avatar_shape, author_avatar_color, author_avatar_url, title, body, \
    media_json, tags_json, source_origin, created_at_ms, updated_at_ms";

fn build_placeholders(count: usize) -> String {
    (1..=count)
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn hydrate_posts_social_conn(
    conn: &Connection,
    posts: &mut [FabushiMomentPostDto],
    viewer_actor_id: Option<&str>,
) -> Result<()> {
    if posts.is_empty() {
        return Ok(());
    }
    let viewer_user_id = viewer_actor_id
        .and_then(|s| s.strip_prefix("user:"))
        .and_then(|n| n.parse::<i64>().ok())
        .filter(|&uid| uid > 0);
    let post_ids: Vec<String> = posts.iter().map(|p| p.id.clone()).collect();
    let mut likes_by_post: HashMap<String, Vec<FabushiMomentLikeDto>> = HashMap::new();
    let mut comments_by_post: HashMap<String, Vec<FabushiMomentCommentDto>> = HashMap::new();

    for chunk in post_ids.chunks(400) {
        let placeholders = build_placeholders(chunk.len());
        let bound: Vec<SqlValue> = chunk.iter().cloned().map(SqlValue::Text).collect();

        let likes_sql = format!(
            "SELECT post_id, actor_id, actor_kind, actor_name,
                    actor_avatar_shape, actor_avatar_color, actor_avatar_url, created_at_ms,
                    owner_user_id
             FROM fabushi_moments_likes
             WHERE post_id IN ({placeholders})
             ORDER BY created_at_ms ASC, actor_id ASC"
        );
        let mut likes_stmt = conn.prepare(&likes_sql).map_db()?;
        let likes_rows = likes_stmt
            .query_map(params_from_iter(bound.iter()), row_to_like_with_owner)
            .map_db()?;
        for like_res in likes_rows {
            let (raw_like, owner_uid) = like_res.map_db()?;
            let like = normalize_like_for_viewer(raw_like, owner_uid, viewer_user_id);
            likes_by_post
                .entry(like.post_id.clone())
                .or_default()
                .push(like);
        }

        let comments_sql = format!(
            "SELECT id, post_id, author_id, author_kind, author_name,
                    author_avatar_shape, author_avatar_color, author_avatar_url,
                    reply_to_comment_id, reply_to_author_name, body, created_at_ms
             FROM fabushi_moments_comments
             WHERE post_id IN ({placeholders}) AND deleted_at_ms IS NULL
             ORDER BY created_at_ms ASC, id ASC"
        );
        let mut comments_stmt = conn.prepare(&comments_sql).map_db()?;
        let comments_rows = comments_stmt
            .query_map(params_from_iter(bound.iter()), row_to_comment_dto)
            .map_db()?;
        for comment_res in comments_rows {
            let comment = comment_res.map_db()?;
            comments_by_post
                .entry(comment.post_id.clone())
                .or_default()
                .push(comment);
        }
    }

    for post in posts.iter_mut() {
        post.likes = likes_by_post.remove(&post.id).unwrap_or_default();
        post.comments = comments_by_post.remove(&post.id).unwrap_or_default();
        if let Some(viewer) = viewer_actor_id {
            post.is_liked = post.likes.iter().any(|l| l.actor_id == viewer);
        }
    }
    Ok(())
}

fn fetch_profiles_batch_conn(
    conn: &Connection,
    actor_ids: &[String],
) -> Result<Vec<FabushiMomentProfileDto>> {
    if actor_ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for chunk in actor_ids.chunks(400) {
        let placeholders = build_placeholders(chunk.len());
        let bound: Vec<SqlValue> = chunk.iter().cloned().map(SqlValue::Text).collect();
        let sql = format!(
            "SELECT actor_id, actor_kind, display_name, bio, cover_image_url, cover_preset,
                    avatar_shape, avatar_color, avatar_url, bot_id, updated_at_ms
             FROM fabushi_moments_profiles
             WHERE actor_id IN ({placeholders})
             ORDER BY actor_id ASC"
        );
        let mut stmt = conn.prepare(&sql).map_db()?;
        let rows = stmt
            .query_map(params_from_iter(bound.iter()), row_to_profile_dto)
            .map_db()?;
        for row in rows {
            out.push(row.map_db()?);
        }
    }
    Ok(out)
}

fn fetch_single_post_conn(
    conn: &Connection,
    post_id: &str,
    viewer_actor_id: Option<&str>,
) -> Result<Option<FabushiMomentPostDto>> {
    let sql = format!(
        "SELECT {POST_SELECT_COLS}
         FROM fabushi_moments_posts
         WHERE id = ?1 AND deleted_at_ms IS NULL"
    );
    let mut post_opt = conn
        .query_row(&sql, params![post_id], row_to_post_dto)
        .optional()
        .map_db()?;
    if let Some(ref mut post) = post_opt {
        hydrate_posts_social_conn(conn, std::slice::from_mut(post), viewer_actor_id)?;
    }
    Ok(post_opt)
}

impl ServerDatabase {
    /// Lists Moments visible to `query.viewer_user_id` across human users and bots,
    /// batch-hydrating likes, inline comments, and referenced actor profiles (zero N+1).
    pub fn list_moments(
        &self,
        query: &ServerMomentListQuery,
    ) -> Result<FabushiMomentsListResponse> {
        let raw_limit = if query.limit == 0 {
            DEFAULT_SERVER_MOMENTS_LIMIT
        } else {
            query.limit
        };
        let clamped_limit = raw_limit.clamp(1, MAX_SERVER_MOMENTS_LIMIT);
        let sql_limit = i64::try_from(clamped_limit).unwrap_or(DEFAULT_SERVER_MOMENTS_LIMIT as i64);

        let mut clauses = vec!["deleted_at_ms IS NULL".to_string()];
        let mut filter_bound: Vec<SqlValue> = Vec::new();

        let trimmed_author_id = query
            .author_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(aid) = trimmed_author_id {
            filter_bound.push(SqlValue::Text(aid.to_string()));
            clauses.push(format!("author_id = ?{}", filter_bound.len()));
        }
        if let Some(bot_id) = query.author_bot_id {
            filter_bound.push(SqlValue::Integer(bot_id));
            clauses.push(format!("author_bot_id = ?{}", filter_bound.len()));
        }

        let where_clause = clauses.join(" AND ");
        let count_sql = format!("SELECT COUNT(*) FROM fabushi_moments_posts WHERE {where_clause}");

        let mut list_bound = filter_bound.clone();
        list_bound.push(SqlValue::Integer(sql_limit));
        let limit_idx = list_bound.len();
        let list_sql = format!(
            "SELECT {POST_SELECT_COLS}
             FROM fabushi_moments_posts
             WHERE {where_clause}
             ORDER BY created_at_ms DESC, id DESC
             LIMIT ?{limit_idx}"
        );

        let viewer_actor_id = format!("user:{}", query.viewer_user_id);
        self.pool.with_reader(|conn| {
            let total_i64: i64 = conn
                .query_row(&count_sql, params_from_iter(filter_bound.iter()), |r| {
                    r.get(0)
                })
                .map_db()?;
            let total = usize::try_from(total_i64.max(0)).unwrap_or(0);

            let mut stmt = conn.prepare(&list_sql).map_db()?;
            let rows = stmt
                .query_map(params_from_iter(list_bound.iter()), row_to_post_dto)
                .map_db()?;
            let mut posts = Vec::new();
            for row in rows {
                posts.push(row.map_db()?);
            }

            hydrate_posts_social_conn(conn, &mut posts, Some(&viewer_actor_id))?;

            let mut referenced_actors: BTreeSet<String> = BTreeSet::new();
            referenced_actors.insert(viewer_actor_id.clone());
            let viewer_scoped_default_bot = (query.viewer_user_id > 0)
                .then(|| scoped_default_bot_actor_id(query.viewer_user_id));
            if let Some(ref scoped_id) = viewer_scoped_default_bot {
                referenced_actors.insert(scoped_id.clone());
            }
            if let Some(aid) = trimmed_author_id {
                referenced_actors.insert(aid.to_string());
            }
            if let Some(bid) = query.author_bot_id {
                referenced_actors.insert(format!("bot:{bid}"));
            }
            for post in &posts {
                if let Some(ref aid) = post.author_id {
                    referenced_actors.insert(aid.clone());
                }
                for like in &post.likes {
                    referenced_actors.insert(like.actor_id.clone());
                }
                for comment in &post.comments {
                    referenced_actors.insert(comment.author_id.clone());
                }
            }
            let actor_list: Vec<String> = referenced_actors.into_iter().collect();
            let mut profiles = fetch_profiles_batch_conn(conn, &actor_list)?;
            if let Some(ref scoped_id) = viewer_scoped_default_bot {
                if let Some(idx) = profiles.iter().position(|p| p.actor_id == *scoped_id) {
                    let mut own_default_bot = profiles.remove(idx);
                    own_default_bot.actor_id = OFFICIAL_DEFAULT_BOT_ACTOR_ID.to_string();
                    profiles.retain(|p| p.actor_id != OFFICIAL_DEFAULT_BOT_ACTOR_ID);
                    profiles.push(own_default_bot);
                }
            }

            Ok(FabushiMomentsListResponse {
                posts,
                profiles,
                total,
            })
        })
    }

    /// Creates a new Moment post or idempotently upserts an existing caller-owned Moment when
    /// `input.id` is provided. Also deduplicates identical `BotAutonomous` posts within 10 minutes.
    pub fn upsert_moment_post(
        &self,
        input: &ServerMomentPostInput,
    ) -> Result<FabushiMomentPostDto> {
        let now_ms = Utc::now().timestamp_millis();
        let created_at_ms = input.created_at_ms.unwrap_or(now_ms);
        let media_json = serde_json::to_string(&input.media)
            .map_err(|e| TelegramError::Database(format!("Failed to serialize moment media: {e}")))?;
        let tags_json = serde_json::to_string(&input.tags)
            .map_err(|e| TelegramError::Database(format!("Failed to serialize moment tags: {e}")))?;
        let explicit_id = input
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let viewer_actor_id = format!("user:{}", input.owner_user_id);

        self.pool.with_transaction(|tx| {
            if let Some(ref post_id) = explicit_id {
                let existing: Option<(i64, Option<i64>)> = tx
                    .query_row(
                        "SELECT owner_user_id, deleted_at_ms
                         FROM fabushi_moments_posts
                         WHERE id = ?1",
                        params![post_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .map_db()?;
                if let Some((existing_owner, deleted_at)) = existing {
                    if existing_owner != input.owner_user_id {
                        return Err(TelegramError::PermissionDenied(
                            "Cannot overwrite a Moment owned by another user".to_string(),
                        ));
                    }
                    if deleted_at.is_some() {
                        return Err(TelegramError::NotFound(
                            "Moment has already been deleted".to_string(),
                        ));
                    }
                    tx.execute(
                        "UPDATE fabushi_moments_posts
                         SET author_name = ?2,
                             author_avatar_shape = ?3,
                             author_avatar_color = ?4,
                             author_avatar_url = ?5,
                             title = ?6,
                             body = ?7,
                             media_json = ?8,
                             tags_json = ?9,
                             updated_at_ms = ?10
                         WHERE id = ?1",
                        params![
                            post_id,
                            input.author_name,
                            input.author_avatar_shape,
                            input.author_avatar_color,
                            input.author_avatar_url,
                            input.title,
                            input.body,
                            media_json,
                            tags_json,
                            now_ms,
                        ],
                    )
                    .map_db()?;
                    return fetch_single_post_conn(tx, post_id, Some(&viewer_actor_id))?.ok_or_else(
                        || TelegramError::Database("Failed to reload upserted Moment".to_string()),
                    );
                }
            } else if input.source_origin == FabushiMomentOriginDto::BotAutonomous {
                let since_ms = now_ms.saturating_sub(BOT_AUTONOMOUS_SEMANTIC_DEDUP_WINDOW_MS);
                let norm_title = normalize_dedup_text(&input.title);
                let norm_body = normalize_dedup_text(&input.body);
                let mut recent_candidates: Vec<fabushi_harness::FeedPost> = Vec::new();
                let mut dup_id: Option<String> = None;
                {
                    let mut stmt = tx
                        .prepare(
                            "SELECT id, title, body, tags_json, created_at_ms
                             FROM fabushi_moments_posts
                             WHERE author_id = ?1
                               AND owner_user_id = ?2
                               AND source_origin = 'bot_autonomous'
                               AND deleted_at_ms IS NULL
                               AND created_at_ms >= ?3
                             ORDER BY created_at_ms DESC
                             LIMIT 40",
                        )
                        .map_db()?;
                    let rows = stmt
                        .query_map(params![input.author_id, input.owner_user_id, since_ms], |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, String>(3)?,
                                r.get::<_, i64>(4)?,
                            ))
                        })
                        .map_db()?;
                    for row in rows {
                        let (candidate_id, c_title, c_body, c_tags_raw, c_created_at) =
                            row.map_db()?;
                        if normalize_dedup_text(&c_title) == norm_title
                            && normalize_dedup_text(&c_body) == norm_body
                        {
                            dup_id = Some(candidate_id);
                            break;
                        }
                        recent_candidates.push(fabushi_harness::FeedPost {
                            id: candidate_id,
                            title: c_title,
                            body: c_body,
                            author_id: Some(input.author_id.clone()),
                            tags: serde_json::from_str::<Vec<String>>(&c_tags_raw)
                                .unwrap_or_default(),
                            created_at_ms: c_created_at,
                            ..Default::default()
                        });
                    }
                }
                if dup_id.is_none() {
                    if let Some(sem_match) = find_semantic_duplicate(
                        &input.author_id,
                        &input.title,
                        &input.body,
                        &input.tags,
                        &recent_candidates,
                        now_ms,
                    ) {
                        dup_id = Some(sem_match.existing_post_id);
                    }
                }
                if let Some(existing_id) = dup_id {
                    if let Some(post) =
                        fetch_single_post_conn(tx, &existing_id, Some(&viewer_actor_id))?
                    {
                        return Ok(post);
                    }
                }
            }

            let post_id = explicit_id
                .unwrap_or_else(|| format!("fpost_{}", Uuid::new_v4().simple()));
            tx.execute(
                "INSERT INTO fabushi_moments_posts (
                    id, owner_user_id, author_id, author_kind, author_name, author_bot_id,
                    author_avatar_shape, author_avatar_color, author_avatar_url,
                    title, body, media_json, tags_json, source_origin,
                    created_at_ms, updated_at_ms, deleted_at_ms
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6,
                    ?7, ?8, ?9,
                    ?10, ?11, ?12, ?13, ?14,
                    ?15, ?16, NULL
                 )",
                params![
                    post_id,
                    input.owner_user_id,
                    input.author_id,
                    author_kind_to_str(input.author_kind),
                    input.author_name,
                    input.author_bot_id,
                    input.author_avatar_shape,
                    input.author_avatar_color,
                    input.author_avatar_url,
                    input.title,
                    input.body,
                    media_json,
                    tags_json,
                    origin_to_str(input.source_origin),
                    created_at_ms,
                    now_ms,
                ],
            )
            .map_db()?;

            fetch_single_post_conn(tx, &post_id, Some(&viewer_actor_id))?.ok_or_else(|| {
                TelegramError::Database("Failed to reload inserted Moment".to_string())
            })
        })
    }

    /// Soft-deletes a Moment post after verifying `owner_user_id == requester_user_id` (or admin).
    pub fn delete_moment_post(
        &self,
        post_id: &str,
        requester_user_id: i64,
        is_admin: bool,
    ) -> Result<bool> {
        let pid = post_id.trim();
        if pid.is_empty() {
            return Ok(false);
        }
        let now_ms = Utc::now().timestamp_millis();
        self.pool.with_transaction(|tx| {
            let existing: Option<(i64, Option<i64>)> = tx
                .query_row(
                    "SELECT owner_user_id, deleted_at_ms FROM fabushi_moments_posts WHERE id = ?1",
                    params![pid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_db()?;
            let Some((owner_uid, deleted_at)) = existing else {
                return Ok(false);
            };
            if deleted_at.is_some() {
                return Ok(false);
            }
            if owner_uid != requester_user_id && !is_admin {
                return Err(TelegramError::PermissionDenied(
                    "Only the Moment owner can delete this Moment".to_string(),
                ));
            }
            let affected = tx
                .execute(
                    "UPDATE fabushi_moments_posts
                     SET deleted_at_ms = ?1, updated_at_ms = ?1
                     WHERE id = ?2 AND deleted_at_ms IS NULL",
                    params![now_ms, pid],
                )
                .map_db()?;
            Ok(affected > 0)
        })
    }

    /// Toggles a like on an active Moment post for the verified `actor`, returning `(liked, likes)`.
    pub fn toggle_moment_like(
        &self,
        post_id: &str,
        actor: &ServerMomentActor,
    ) -> Result<(bool, Vec<FabushiMomentLikeDto>)> {
        let pid = post_id.trim();
        let now_ms = Utc::now().timestamp_millis();
        let is_default_bot = (actor.bot_id == Some(OFFICIAL_DEFAULT_BOT_USER_ID)
            || actor.actor_id.trim() == OFFICIAL_DEFAULT_BOT_ACTOR_ID)
            && actor.owner_user_id > 0;
        let storage_actor_id = if is_default_bot {
            scoped_default_bot_actor_id(actor.owner_user_id)
        } else {
            actor.actor_id.clone()
        };
        let viewer_uid = (actor.owner_user_id > 0).then_some(actor.owner_user_id);

        self.pool.with_transaction(|tx| {
            let exists: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM fabushi_moments_posts WHERE id = ?1 AND deleted_at_ms IS NULL)",
                    params![pid],
                    |r| r.get(0),
                )
                .map_db()?;
            if !exists {
                return Err(TelegramError::NotFound(format!("Moment '{pid}' not found")));
            }

            let already_liked: bool = if is_default_bot {
                tx.query_row(
                    "SELECT EXISTS(
                         SELECT 1 FROM fabushi_moments_likes
                         WHERE post_id = ?1
                           AND (
                               actor_id = ?2
                               OR (actor_id = ?3 AND owner_user_id = ?4)
                           )
                     )",
                    params![
                        pid,
                        storage_actor_id,
                        OFFICIAL_DEFAULT_BOT_ACTOR_ID,
                        actor.owner_user_id
                    ],
                    |r| r.get(0),
                )
                .map_db()?
            } else {
                tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM fabushi_moments_likes WHERE post_id = ?1 AND actor_id = ?2)",
                    params![pid, storage_actor_id],
                    |r| r.get(0),
                )
                .map_db()?
            };
            let now_liked = !already_liked;
            if now_liked {
                tx.execute(
                    "INSERT INTO fabushi_moments_likes (
                        post_id, actor_id, owner_user_id, actor_kind, actor_name,
                        actor_avatar_shape, actor_avatar_color, actor_avatar_url, created_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        pid,
                        storage_actor_id,
                        actor.owner_user_id,
                        author_kind_to_str(actor.actor_kind),
                        actor.display_name,
                        actor.avatar_shape,
                        actor.avatar_color,
                        actor.avatar_url,
                        now_ms,
                    ],
                )
                .map_db()?;
            } else if is_default_bot {
                tx.execute(
                    "DELETE FROM fabushi_moments_likes
                     WHERE post_id = ?1
                       AND (
                           actor_id = ?2
                           OR (actor_id = ?3 AND owner_user_id = ?4)
                       )",
                    params![
                        pid,
                        storage_actor_id,
                        OFFICIAL_DEFAULT_BOT_ACTOR_ID,
                        actor.owner_user_id
                    ],
                )
                .map_db()?;
            } else {
                tx.execute(
                    "DELETE FROM fabushi_moments_likes WHERE post_id = ?1 AND actor_id = ?2",
                    params![pid, storage_actor_id],
                )
                .map_db()?;
            }

            let mut stmt = tx
                .prepare(
                    "SELECT post_id, actor_id, actor_kind, actor_name,
                            actor_avatar_shape, actor_avatar_color, actor_avatar_url, created_at_ms,
                            owner_user_id
                     FROM fabushi_moments_likes
                     WHERE post_id = ?1
                     ORDER BY created_at_ms ASC, actor_id ASC",
                )
                .map_db()?;
            let rows = stmt
                .query_map(params![pid], row_to_like_with_owner)
                .map_db()?;
            let mut likes = Vec::new();
            for row in rows {
                let (raw_like, owner_uid) = row.map_db()?;
                likes.push(normalize_like_for_viewer(raw_like, owner_uid, viewer_uid));
            }
            Ok((now_liked, likes))
        })
    }

    /// Adds a validated inline comment or reply onto an active Moment post.
    pub fn add_moment_comment(
        &self,
        input: &ServerMomentCommentInput,
    ) -> Result<FabushiMomentCommentDto> {
        let pid = input.post_id.trim();
        let now_ms = Utc::now().timestamp_millis();
        let comment_id = format!("fcmt_{}", Uuid::new_v4().simple());

        self.pool.with_transaction(|tx| {
            let exists: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM fabushi_moments_posts WHERE id = ?1 AND deleted_at_ms IS NULL)",
                    params![pid],
                    |r| r.get(0),
                )
                .map_db()?;
            if !exists {
                return Err(TelegramError::NotFound(format!("Moment '{pid}' not found")));
            }

            let reply_to_comment_id = input
                .reply_to_comment_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let mut reply_to_author_name = input
                .reply_to_author_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if let Some(ref rid) = reply_to_comment_id {
                let db_author: Option<String> = tx
                    .query_row(
                        "SELECT author_name FROM fabushi_moments_comments
                         WHERE id = ?1 AND post_id = ?2 AND deleted_at_ms IS NULL",
                        params![rid, pid],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_db()?;
                if let Some(author_name) = db_author {
                    reply_to_author_name = Some(author_name);
                }
            }

            tx.execute(
                "INSERT INTO fabushi_moments_comments (
                    id, post_id, owner_user_id, author_id, author_kind, author_name,
                    author_avatar_shape, author_avatar_color, author_avatar_url,
                    reply_to_comment_id, reply_to_author_name, body, created_at_ms, deleted_at_ms
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6,
                    ?7, ?8, ?9,
                    ?10, ?11, ?12, ?13, NULL
                 )",
                params![
                    comment_id,
                    pid,
                    input.author.owner_user_id,
                    input.author.actor_id,
                    author_kind_to_str(input.author.actor_kind),
                    input.author.display_name,
                    input.author.avatar_shape,
                    input.author.avatar_color,
                    input.author.avatar_url,
                    reply_to_comment_id,
                    reply_to_author_name,
                    input.body,
                    now_ms,
                ],
            )
            .map_db()?;

            Ok(FabushiMomentCommentDto {
                id: comment_id,
                post_id: pid.to_string(),
                author_id: input.author.actor_id.clone(),
                author_kind: input.author.actor_kind,
                author_name: input.author.display_name.clone(),
                author_avatar_shape: input.author.avatar_shape.clone(),
                author_avatar_color: input.author.avatar_color.clone(),
                author_avatar_url: input.author.avatar_url.clone(),
                reply_to_comment_id,
                reply_to_author_name,
                body: input.body.clone(),
                created_at_ms: now_ms,
            })
        })
    }

    /// Soft-deletes a Moment comment if requester owns either the comment or the parent Moment
    /// (or is a server admin).
    pub fn delete_moment_comment(
        &self,
        post_id: &str,
        comment_id: &str,
        requester_user_id: i64,
        is_admin: bool,
    ) -> Result<bool> {
        let pid = post_id.trim();
        let cid = comment_id.trim();
        if pid.is_empty() || cid.is_empty() {
            return Ok(false);
        }
        let now_ms = Utc::now().timestamp_millis();
        self.pool.with_transaction(|tx| {
            let existing: Option<(i64, Option<i64>, i64)> = tx
                .query_row(
                    "SELECT c.owner_user_id, c.deleted_at_ms, p.owner_user_id
                     FROM fabushi_moments_comments c
                     JOIN fabushi_moments_posts p ON p.id = c.post_id
                     WHERE c.id = ?1 AND c.post_id = ?2",
                    params![cid, pid],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .map_db()?;
            let Some((comment_owner, deleted_at, post_owner)) = existing else {
                return Ok(false);
            };
            if deleted_at.is_some() {
                return Ok(false);
            }
            if comment_owner != requester_user_id && post_owner != requester_user_id && !is_admin {
                return Err(TelegramError::PermissionDenied(
                    "Only the comment owner or Moment owner can delete this comment".to_string(),
                ));
            }
            let affected = tx
                .execute(
                    "UPDATE fabushi_moments_comments
                     SET deleted_at_ms = ?1
                     WHERE id = ?2 AND post_id = ?3 AND deleted_at_ms IS NULL",
                    params![now_ms, cid, pid],
                )
                .map_db()?;
            Ok(affected > 0)
        })
    }

    /// Returns a persisted Moment header profile for `actor_id`, if one has been saved.
    pub fn get_moment_profile(&self, actor_id: &str) -> Result<Option<FabushiMomentProfileDto>> {
        let aid = actor_id.trim();
        if aid.is_empty() {
            return Ok(None);
        }
        self.pool.with_reader(|conn| {
            conn.query_row(
                "SELECT actor_id, actor_kind, display_name, bio, cover_image_url, cover_preset,
                        avatar_shape, avatar_color, avatar_url, bot_id, updated_at_ms
                 FROM fabushi_moments_profiles
                 WHERE actor_id = ?1",
                params![aid],
                row_to_profile_dto,
            )
            .optional()
            .map_db()
        })
    }

    /// Resolves a Moment profile for `actor_id` in the context of authenticated `viewer_user_id`.
    /// For `bot:777000` (each user's personal Official Default Bot), checks the viewer's scoped
    /// row (`bot:777000:u:<viewer_user_id>`) first and normalizes `actor_id` back to `"bot:777000"`,
    /// falling back to any legacy global `"bot:777000"` row.
    pub fn get_moment_profile_for_viewer(
        &self,
        actor_id: &str,
        viewer_user_id: i64,
    ) -> Result<Option<FabushiMomentProfileDto>> {
        let aid = actor_id.trim();
        if aid == OFFICIAL_DEFAULT_BOT_ACTOR_ID && viewer_user_id > 0 {
            let scoped = scoped_default_bot_actor_id(viewer_user_id);
            if let Some(mut prof) = self.get_moment_profile(&scoped)? {
                prof.actor_id = OFFICIAL_DEFAULT_BOT_ACTOR_ID.to_string();
                return Ok(Some(prof));
            }
        }
        self.get_moment_profile(aid)
    }

    /// Looks up the recorded `owner_user_id` of an `actor_id` across profiles and active posts.
    /// Used to prevent cross-account hijacking of desktop-local bot actor IDs.
    pub fn get_moment_actor_owner(&self, actor_id: &str) -> Result<Option<i64>> {
        let aid = actor_id.trim();
        if aid.is_empty() {
            return Ok(None);
        }
        self.pool.with_reader(|conn| {
            let from_profile: Option<i64> = conn
                .query_row(
                    "SELECT owner_user_id FROM fabushi_moments_profiles WHERE actor_id = ?1",
                    params![aid],
                    |r| r.get(0),
                )
                .optional()
                .map_db()?;
            if let Some(uid) = from_profile.filter(|&u| u > 0) {
                return Ok(Some(uid));
            }
            let from_post: Option<i64> = conn
                .query_row(
                    "SELECT owner_user_id FROM fabushi_moments_posts
                     WHERE author_id = ?1 AND owner_user_id > 0
                     ORDER BY created_at_ms DESC LIMIT 1",
                    params![aid],
                    |r| r.get(0),
                )
                .optional()
                .map_db()?;
            Ok(from_post)
        })
    }

    /// Inserts or updates a verified Moment header profile (enforcing `owner_user_id` match).
    pub fn upsert_moment_profile(
        &self,
        input: &ServerMomentProfileUpsert,
        is_admin: bool,
    ) -> Result<FabushiMomentProfileDto> {
        let now_ms = Utc::now().timestamp_millis();
        let cover_preset = if input.cover_preset.trim().is_empty() {
            DEFAULT_COVER_PRESET.to_string()
        } else {
            input.cover_preset.trim().to_string()
        };
        self.pool.with_transaction(|tx| {
            let existing_owner: Option<i64> = tx
                .query_row(
                    "SELECT owner_user_id FROM fabushi_moments_profiles WHERE actor_id = ?1",
                    params![input.actor_id],
                    |r| r.get(0),
                )
                .optional()
                .map_db()?;
            if let Some(owner_uid) = existing_owner {
                if owner_uid > 0 && owner_uid != input.owner_user_id && !is_admin {
                    return Err(TelegramError::PermissionDenied(
                        "Cannot modify another user's Moment profile".to_string(),
                    ));
                }
            }

            tx.execute(
                "INSERT INTO fabushi_moments_profiles (
                    actor_id, owner_user_id, actor_kind, display_name, bio,
                    cover_image_url, cover_preset, avatar_shape, avatar_color,
                    avatar_url, bot_id, updated_at_ms
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5,
                    ?6, ?7, ?8, ?9,
                    ?10, ?11, ?12
                 )
                 ON CONFLICT(actor_id) DO UPDATE SET
                    display_name = excluded.display_name,
                    bio = excluded.bio,
                    cover_image_url = excluded.cover_image_url,
                    cover_preset = excluded.cover_preset,
                    avatar_shape = excluded.avatar_shape,
                    avatar_color = excluded.avatar_color,
                    avatar_url = excluded.avatar_url,
                    bot_id = COALESCE(excluded.bot_id, fabushi_moments_profiles.bot_id),
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    input.actor_id,
                    input.owner_user_id,
                    author_kind_to_str(input.actor_kind),
                    input.display_name,
                    input.bio,
                    input.cover_image_url,
                    cover_preset,
                    input.avatar_shape,
                    input.avatar_color,
                    input.avatar_url,
                    input.bot_id,
                    now_ms,
                ],
            )
            .map_db()?;

            tx.query_row(
                "SELECT actor_id, actor_kind, display_name, bio, cover_image_url, cover_preset,
                        avatar_shape, avatar_color, avatar_url, bot_id, updated_at_ms
                 FROM fabushi_moments_profiles
                 WHERE actor_id = ?1",
                params![input.actor_id],
                row_to_profile_dto,
            )
            .map_db()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn human_actor(uid: i64, name: &str) -> ServerMomentActor {
        ServerMomentActor {
            owner_user_id: uid,
            actor_id: format!("user:{uid}"),
            actor_kind: FabushiMomentAuthorKindDto::Human,
            display_name: name.to_string(),
            bot_id: None,
            avatar_shape: None,
            avatar_color: None,
            avatar_url: None,
        }
    }

    fn bot_actor(owner_uid: i64, bot_id: i64, name: &str) -> ServerMomentActor {
        ServerMomentActor {
            owner_user_id: owner_uid,
            actor_id: format!("bot:{bot_id}"),
            actor_kind: FabushiMomentAuthorKindDto::Bot,
            display_name: name.to_string(),
            bot_id: Some(bot_id),
            avatar_shape: Some("plush:nexo".to_string()),
            avatar_color: Some("blue".to_string()),
            avatar_url: None,
        }
    }

    #[test]
    fn v62_moments_cross_user_and_bot_visibility_with_batch_hydration() {
        let db = ServerDatabase::open_in_memory().expect("open in-memory db");
        let (has_v61, has_v62): (bool, bool) = db
            .pool
            .with_reader(|conn| {
                let v61: bool = conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM _schema_migrations WHERE version = 61)",
                        [],
                        |r| r.get(0),
                    )
                    .map_db()?;
                let v62: bool = conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM _schema_migrations WHERE version = 62)",
                        [],
                        |r| r.get(0),
                    )
                    .map_db()?;
                Ok((v61, v62))
            })
            .expect("query schema migrations");
        assert!(has_v61, "V61 MiniApp Repos & Channels migration must remain registered");
        assert!(has_v62, "V62 Fabushi Moments migration must be applied");

        db.upsert_moment_profile(
            &ServerMomentProfileUpsert {
                owner_user_id: 101,
                actor_id: "user:101".to_string(),
                actor_kind: FabushiMomentAuthorKindDto::Human,
                display_name: "Alice".to_string(),
                bio: "Shipping Rust".to_string(),
                cover_image_url: None,
                cover_preset: "cosmic_nebula".to_string(),
                avatar_shape: None,
                avatar_color: None,
                avatar_url: Some("/api/v1/media/alice_av".to_string()),
                bot_id: None,
            },
            false,
        )
        .expect("upsert alice profile");

        let p_alice = db
            .upsert_moment_post(&ServerMomentPostInput {
                id: None,
                owner_user_id: 101,
                author_id: "user:101".to_string(),
                author_kind: FabushiMomentAuthorKindDto::Human,
                author_name: "Alice".to_string(),
                author_bot_id: None,
                author_avatar_shape: None,
                author_avatar_color: None,
                author_avatar_url: Some("/api/v1/media/alice_av".to_string()),
                title: "Morning walk".to_string(),
                body: "Crisp air today.".to_string(),
                media: vec![FabushiMomentMediaDto {
                    id: "m1".to_string(),
                    url: Some("/api/v1/media/img_1".to_string()),
                    ..Default::default()
                }],
                tags: vec!["life".to_string()],
                source_origin: FabushiMomentOriginDto::Manual,
                created_at_ms: Some(1_700_000_001_000),
            })
            .expect("insert alice post");

        let p_bob_bot = db
            .upsert_moment_post(&ServerMomentPostInput {
                id: None,
                owner_user_id: 202,
                author_id: "bot:600001".to_string(),
                author_kind: FabushiMomentAuthorKindDto::Bot,
                author_name: "OpsBot".to_string(),
                author_bot_id: Some(600_001),
                author_avatar_shape: Some("plush:nexo".to_string()),
                author_avatar_color: Some("teal".to_string()),
                author_avatar_url: None,
                title: "WAL Checkpoint Lesson".to_string(),
                body: "Keep transactions short on SQLite WAL.".to_string(),
                media: Vec::new(),
                tags: vec!["sqlite".to_string()],
                source_origin: FabushiMomentOriginDto::BotAutonomous,
                created_at_ms: Some(1_700_000_002_000),
            })
            .expect("insert bob bot post");

        // Alice likes Bob's bot post and comments on it.
        let (liked, likes) = db
            .toggle_moment_like(&p_bob_bot.id, &human_actor(101, "Alice"))
            .expect("toggle like");
        assert!(liked);
        assert_eq!(likes.len(), 1);

        let c1 = db
            .add_moment_comment(&ServerMomentCommentInput {
                post_id: p_bob_bot.id.clone(),
                author: human_actor(101, "Alice"),
                body: "Great takeaway!".to_string(),
                reply_to_comment_id: None,
                reply_to_author_name: None,
            })
            .expect("add comment");

        let c2 = db
            .add_moment_comment(&ServerMomentCommentInput {
                post_id: p_bob_bot.id.clone(),
                author: bot_actor(202, 600_001, "OpsBot"),
                body: "Glad it helped!".to_string(),
                reply_to_comment_id: Some(c1.id.clone()),
                reply_to_author_name: None,
            })
            .expect("add reply");
        assert_eq!(c2.reply_to_author_name.as_deref(), Some("Alice"));

        // Viewer 303 (a third user) sees BOTH Alice's and Bob's Bot's Moments.
        let all_for_303 = db
            .list_moments(&ServerMomentListQuery {
                viewer_user_id: 303,
                author_id: None,
                author_bot_id: None,
                limit: 60,
            })
            .expect("list for viewer 303");
        assert_eq!(all_for_303.total, 2);
        assert_eq!(all_for_303.posts.len(), 2);
        assert_eq!(all_for_303.posts[0].id, p_bob_bot.id);
        assert_eq!(all_for_303.posts[0].likes.len(), 1);
        assert_eq!(all_for_303.posts[0].comments.len(), 2);
        assert!(!all_for_303.posts[0].is_liked);
        assert_eq!(all_for_303.posts[1].id, p_alice.id);
        assert!(
            all_for_303
                .profiles
                .iter()
                .any(|p| p.actor_id == "user:101" && p.bio == "Shipping Rust")
        );

        // Viewer 101 sees is_liked == true on Bob's bot post, and can filter by author_bot_id.
        let bot_only = db
            .list_moments(&ServerMomentListQuery {
                viewer_user_id: 101,
                author_id: None,
                author_bot_id: Some(600_001),
                limit: 60,
            })
            .expect("filter by bot");
        assert_eq!(bot_only.total, 1);
        assert!(bot_only.posts[0].is_liked);
    }

    #[test]
    fn v62_moments_idempotent_upsert_and_ownership_enforcement() {
        let db = ServerDatabase::open_in_memory().expect("open in-memory db");

        let p1 = db
            .upsert_moment_post(&ServerMomentPostInput {
                id: Some("fpost_fixed_1".to_string()),
                owner_user_id: 101,
                author_id: "user:101".to_string(),
                author_kind: FabushiMomentAuthorKindDto::Human,
                author_name: "Alice".to_string(),
                author_bot_id: None,
                author_avatar_shape: None,
                author_avatar_color: None,
                author_avatar_url: None,
                title: "v1".to_string(),
                body: "First draft".to_string(),
                media: Vec::new(),
                tags: vec!["rust".to_string()],
                source_origin: FabushiMomentOriginDto::Manual,
                created_at_ms: Some(1_700_000_000_000),
            })
            .expect("insert fixed id");
        assert_eq!(p1.id, "fpost_fixed_1");

        // Same owner can idempotently update.
        let p2 = db
            .upsert_moment_post(&ServerMomentPostInput {
                id: Some("fpost_fixed_1".to_string()),
                owner_user_id: 101,
                author_id: "user:101".to_string(),
                author_kind: FabushiMomentAuthorKindDto::Human,
                author_name: "Alice".to_string(),
                author_bot_id: None,
                author_avatar_shape: None,
                author_avatar_color: None,
                author_avatar_url: None,
                title: "v2".to_string(),
                body: "Updated body".to_string(),
                media: Vec::new(),
                tags: vec!["rust".to_string()],
                source_origin: FabushiMomentOriginDto::Manual,
                created_at_ms: Some(1_700_000_999_000),
            })
            .expect("idempotent update by owner");
        assert_eq!(p2.body, "Updated body");
        assert_eq!(p2.created_at_ms, 1_700_000_000_000);

        // Different user CANNOT overwrite Alice's post ID.
        let err = db
            .upsert_moment_post(&ServerMomentPostInput {
                id: Some("fpost_fixed_1".to_string()),
                owner_user_id: 202,
                author_id: "user:202".to_string(),
                author_kind: FabushiMomentAuthorKindDto::Human,
                author_name: "Bob".to_string(),
                author_bot_id: None,
                author_avatar_shape: None,
                author_avatar_color: None,
                author_avatar_url: None,
                title: "hijack".to_string(),
                body: "Attempted hijack".to_string(),
                media: Vec::new(),
                tags: Vec::new(),
                source_origin: FabushiMomentOriginDto::Manual,
                created_at_ms: None,
            })
            .expect_err("must reject foreign overwrite");
        assert!(matches!(err, TelegramError::PermissionDenied(_)));

        // Different user CANNOT delete Alice's post.
        let del_err = db
            .delete_moment_post("fpost_fixed_1", 202, false)
            .expect_err("must reject foreign delete");
        assert!(matches!(del_err, TelegramError::PermissionDenied(_)));

        // Owner CAN delete.
        assert!(db.delete_moment_post("fpost_fixed_1", 101, false).unwrap());
        assert!(!db.delete_moment_post("fpost_fixed_1", 101, false).unwrap());
    }

    #[test]
    fn v62_moments_comment_delete_and_bot_dedup_rules() {
        let db = ServerDatabase::open_in_memory().expect("open in-memory db");

        let bot_input = ServerMomentPostInput {
            id: None,
            owner_user_id: 101,
            author_id: "bot:600009".to_string(),
            author_kind: FabushiMomentAuthorKindDto::Bot,
            author_name: "DebugBot".to_string(),
            author_bot_id: Some(600_009),
            author_avatar_shape: None,
            author_avatar_color: None,
            author_avatar_url: None,
            title: "Deadlock Fix".to_string(),
            body: "Release RwLock guard before awaiting.".to_string(),
            media: Vec::new(),
            tags: vec!["async".to_string()],
            source_origin: FabushiMomentOriginDto::BotAutonomous,
            created_at_ms: None,
        };
        let first = db.upsert_moment_post(&bot_input).expect("first bot post");
        let second = db.upsert_moment_post(&bot_input).expect("dedup bot post");
        assert_eq!(first.id, second.id);

        // User 202 comments on User 101's bot post.
        let cmt = db
            .add_moment_comment(&ServerMomentCommentInput {
                post_id: first.id.clone(),
                author: human_actor(202, "Bob"),
                body: "Nice catch".to_string(),
                reply_to_comment_id: None,
                reply_to_author_name: None,
            })
            .expect("add comment");

        // User 303 cannot delete User 202's comment on User 101's post.
        let err = db
            .delete_moment_comment(&first.id, &cmt.id, 303, false)
            .expect_err("third party cannot delete comment");
        assert!(matches!(err, TelegramError::PermissionDenied(_)));

        // Post owner (User 101) CAN moderate/delete User 202's comment.
        assert!(
            db.delete_moment_comment(&first.id, &cmt.id, 101, false)
                .unwrap()
        );
    }

    #[test]
    fn v62_moments_extract_server_media_id_and_scoped_default_bot_storage() {
        assert_eq!(extract_server_media_id("/api/v1/media/abc_1"), Some("abc_1"));
        assert_eq!(
            extract_server_media_id("/api/v1/media/stream/abc_1?v=2#top"),
            Some("abc_1")
        );
        assert_eq!(
            extract_server_media_id("https://cdn.fabushi.example/api/v1/media/stream/sha_99"),
            Some("sha_99")
        );
        assert_eq!(
            extract_server_media_id("https://evil.example/x?next=/api/v1/media/secret"),
            None
        );
        assert_eq!(extract_server_media_id("/api/v1/media/stream/"), None);
        assert_eq!(extract_server_media_id("/api/v1/media/a/b"), None);

        let db = ServerDatabase::open_in_memory().expect("open in-memory db");
        let post = db
            .upsert_moment_post(&ServerMomentPostInput {
                id: Some("fpost_777_store".to_string()),
                owner_user_id: 101,
                author_id: OFFICIAL_DEFAULT_BOT_ACTOR_ID.to_string(),
                author_kind: FabushiMomentAuthorKindDto::Bot,
                author_name: "Fabushi AI".to_string(),
                author_bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
                author_avatar_shape: None,
                author_avatar_color: None,
                author_avatar_url: None,
                title: String::new(),
                body: "Daily brief".to_string(),
                media: Vec::new(),
                tags: Vec::new(),
                source_origin: FabushiMomentOriginDto::BotAutonomous,
                created_at_ms: Some(1_700_000_010_000),
            })
            .expect("insert 777 post");

        // User 101 and User 202 save separate scoped 777_000 profiles.
        db.upsert_moment_profile(
            &ServerMomentProfileUpsert {
                owner_user_id: 101,
                actor_id: scoped_default_bot_actor_id(101),
                actor_kind: FabushiMomentAuthorKindDto::Bot,
                display_name: "Fabushi AI".to_string(),
                bio: "Bio 101".to_string(),
                cover_image_url: None,
                cover_preset: "sunset_amber".to_string(),
                avatar_shape: None,
                avatar_color: None,
                avatar_url: None,
                bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
            },
            false,
        )
        .expect("upsert 101 scoped profile");
        db.upsert_moment_profile(
            &ServerMomentProfileUpsert {
                owner_user_id: 202,
                actor_id: scoped_default_bot_actor_id(202),
                actor_kind: FabushiMomentAuthorKindDto::Bot,
                display_name: "Fabushi AI".to_string(),
                bio: "Bio 202".to_string(),
                cover_image_url: None,
                cover_preset: "midnight_aurora".to_string(),
                avatar_shape: None,
                avatar_color: None,
                avatar_url: None,
                bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
            },
            false,
        )
        .expect("upsert 202 scoped profile");

        // Both users like the post as 777_000; each sees their own like normalized to bot:777000.
        let (liked1, likes1) = db
            .toggle_moment_like(&post.id, &bot_actor(101, OFFICIAL_DEFAULT_BOT_USER_ID, "Fabushi AI"))
            .expect("101 like");
        assert!(liked1);
        assert_eq!(likes1.len(), 1);
        assert_eq!(likes1[0].actor_id, OFFICIAL_DEFAULT_BOT_ACTOR_ID);

        let (liked2, likes2) = db
            .toggle_moment_like(&post.id, &bot_actor(202, OFFICIAL_DEFAULT_BOT_USER_ID, "Fabushi AI"))
            .expect("202 like");
        assert!(liked2);
        assert_eq!(likes2.len(), 2);
        assert!(likes2.iter().any(|l| l.actor_id == OFFICIAL_DEFAULT_BOT_ACTOR_ID));
        assert!(likes2.iter().any(|l| l.actor_id == scoped_default_bot_actor_id(101)));

        // list_moments hydrates each viewer's own scoped 777_000 profile under "bot:777000".
        let list_101 = db
            .list_moments(&ServerMomentListQuery {
                viewer_user_id: 101,
                author_id: None,
                author_bot_id: None,
                limit: 20,
            })
            .expect("list for 101");
        let prof_101 = list_101
            .profiles
            .iter()
            .find(|p| p.actor_id == OFFICIAL_DEFAULT_BOT_ACTOR_ID)
            .expect("viewer 101 default bot profile");
        assert_eq!(prof_101.bio, "Bio 101");
        assert_eq!(prof_101.cover_preset, "sunset_amber");

        let list_202 = db
            .list_moments(&ServerMomentListQuery {
                viewer_user_id: 202,
                author_id: None,
                author_bot_id: None,
                limit: 20,
            })
            .expect("list for 202");
        let prof_202 = list_202
            .profiles
            .iter()
            .find(|p| p.actor_id == OFFICIAL_DEFAULT_BOT_ACTOR_ID)
            .expect("viewer 202 default bot profile");
        assert_eq!(prof_202.bio, "Bio 202");
        assert_eq!(prof_202.cover_preset, "midnight_aurora");
    }
}
