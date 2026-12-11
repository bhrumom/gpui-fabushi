//! SQLite persistence for Fabushi Code Scenes ("动态 · 代码场景" / `/api/v1/fabushi/scenes/*`).
//!
//! Migration V65 creates `fabushi_code_scenes`, `fabushi_code_scene_likes`,
//! `fabushi_code_scene_bookmarks`, and `fabushi_code_scene_comments`.
//! Migration V69 adds first-class Bot author binding columns (`author_kind`, `author_bot_id`,
//! `author_avatar_shape`, `author_avatar_url`), purges all legacy fake built-in seed rows,
//! and adds creator Bot attribution columns to `public_catalog_entries`.

use chrono::Utc;
use gpui_telegram_core::error::{Result, TelegramError};
use gpui_telegram_proto::fabushi_scenes_contracts::{
    CodeSceneCommentDto, CodeSceneDto, CodeSceneFeedTab, CodeSceneRuntimeKind,
    DEFAULT_SCENE_ASPECT_RATIO, DEFAULT_SCENE_AUTHOR_KIND, SceneEngagementResponse,
    ScenesListQuery,
};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value as SqlValue};
use uuid::Uuid;

use crate::db::ServerDatabase;

trait SceneSqliteErr<T> {
    fn db_err(self, ctx: &str) -> Result<T>;
}

impl<T> SceneSqliteErr<T> for std::result::Result<T, rusqlite::Error> {
    fn db_err(self, ctx: &str) -> Result<T> {
        self.map_err(|e| TelegramError::Database(format!("{ctx}: {e}")))
    }
}

pub const DEFAULT_SCENES_LIMIT: usize = 30;
pub const MAX_SCENES_LIMIT: usize = 100;
pub const DEFAULT_SCENE_COMMENTS_LIMIT: usize = 50;

/// Additive SQLite migration V65 creating the Fabushi Code Scenes tables and indexes.
pub const MIGRATION_V65_FABUSHI_CODE_SCENES: &str = r#"
CREATE TABLE IF NOT EXISTS fabushi_code_scenes (
    id TEXT PRIMARY KEY,
    slug TEXT NOT NULL UNIQUE,
    owner_user_id INTEGER NOT NULL DEFAULT 0,
    author_name TEXT NOT NULL,
    author_handle TEXT NOT NULL,
    author_actor_id TEXT NOT NULL,
    author_avatar_color TEXT,
    title TEXT NOT NULL,
    subtitle TEXT NOT NULL DEFAULT '',
    description TEXT NOT NULL DEFAULT '',
    runtime_kind TEXT NOT NULL DEFAULT 'three_js_webgl2',
    aspect_ratio TEXT NOT NULL DEFAULT '4:5',
    duration_secs INTEGER NOT NULL DEFAULT 40,
    tags_json TEXT NOT NULL DEFAULT '[]',
    controls_hint TEXT NOT NULL DEFAULT '',
    tech_stack_json TEXT NOT NULL DEFAULT '[]',
    source_repo_url TEXT,
    video_url TEXT,
    cover_image_url TEXT,
    html_bundle TEXT NOT NULL,
    is_builtin INTEGER NOT NULL DEFAULT 0,
    featured INTEGER NOT NULL DEFAULT 0,
    pinned_order INTEGER NOT NULL DEFAULT 0,
    likes_count INTEGER NOT NULL DEFAULT 0,
    bookmarks_count INTEGER NOT NULL DEFAULT 0,
    views_count INTEGER NOT NULL DEFAULT 0,
    comments_count INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    deleted_at_ms INTEGER
);
CREATE INDEX IF NOT EXISTS idx_fabushi_code_scenes_feed
    ON fabushi_code_scenes(deleted_at_ms, pinned_order DESC, featured DESC, created_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_fabushi_code_scenes_slug
    ON fabushi_code_scenes(slug, deleted_at_ms);

CREATE TABLE IF NOT EXISTS fabushi_code_scene_likes (
    scene_id TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (scene_id, user_id)
);

CREATE TABLE IF NOT EXISTS fabushi_code_scene_bookmarks (
    scene_id TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (scene_id, user_id)
);
CREATE INDEX IF NOT EXISTS idx_fabushi_code_scene_bookmarks_user
    ON fabushi_code_scene_bookmarks(user_id, created_at_ms DESC);

CREATE TABLE IF NOT EXISTS fabushi_code_scene_comments (
    id TEXT PRIMARY KEY,
    scene_id TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    author_name TEXT NOT NULL,
    author_handle TEXT NOT NULL,
    author_actor_id TEXT NOT NULL,
    body TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    deleted_at_ms INTEGER
);
CREATE INDEX IF NOT EXISTS idx_fabushi_code_scene_comments_scene
    ON fabushi_code_scene_comments(scene_id, deleted_at_ms, created_at_ms DESC);
"#;

/// Additive SQLite migration V69:
/// - Adds Bot author binding metadata columns to `fabushi_code_scenes`
/// - Purges all legacy fake built-in scenes (`is_builtin = 1` or `scene_builtin_%`) and child rows
/// - Adds creator Bot attribution columns to `public_catalog_entries` and backfills from `user_creations`
pub const MIGRATION_V69_SCENES_BOT_BINDING_AND_CLEANUP: &str = r#"
ALTER TABLE fabushi_code_scenes ADD COLUMN author_kind TEXT NOT NULL DEFAULT 'human';
ALTER TABLE fabushi_code_scenes ADD COLUMN author_bot_id INTEGER;
ALTER TABLE fabushi_code_scenes ADD COLUMN author_avatar_shape TEXT;
ALTER TABLE fabushi_code_scenes ADD COLUMN author_avatar_url TEXT;
CREATE INDEX IF NOT EXISTS idx_fabushi_code_scenes_author_bot
    ON fabushi_code_scenes(author_bot_id, deleted_at_ms, created_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_fabushi_code_scenes_author_actor
    ON fabushi_code_scenes(author_actor_id, deleted_at_ms, created_at_ms DESC);

DELETE FROM fabushi_code_scene_likes
WHERE scene_id IN (
    SELECT id FROM fabushi_code_scenes
    WHERE is_builtin = 1 OR id LIKE 'scene_builtin_%'
);
DELETE FROM fabushi_code_scene_bookmarks
WHERE scene_id IN (
    SELECT id FROM fabushi_code_scenes
    WHERE is_builtin = 1 OR id LIKE 'scene_builtin_%'
);
DELETE FROM fabushi_code_scene_comments
WHERE scene_id IN (
    SELECT id FROM fabushi_code_scenes
    WHERE is_builtin = 1 OR id LIKE 'scene_builtin_%'
);
DELETE FROM fabushi_code_scenes
WHERE is_builtin = 1 OR id LIKE 'scene_builtin_%';

ALTER TABLE public_catalog_entries ADD COLUMN creator_bot_user_id INTEGER;
ALTER TABLE public_catalog_entries ADD COLUMN creator_bot_name TEXT;
ALTER TABLE public_catalog_entries ADD COLUMN creator_avatar_url TEXT;

UPDATE public_catalog_entries
SET
    creator_bot_user_id = (
        SELECT uc.creator_bot_user_id
        FROM user_creations uc
        WHERE uc.creation_id = public_catalog_entries.creation_id
    ),
    creator_bot_name = (
        SELECT COALESCE(
            NULLIF(TRIM(b.display_name), ''),
            NULLIF(TRIM(u.first_name), ''),
            NULLIF(TRIM(b.username), '')
        )
        FROM user_creations uc
        LEFT JOIN bots_registry b ON b.bot_user_id = uc.creator_bot_user_id
        LEFT JOIN users u ON u.user_id = uc.creator_bot_user_id
        WHERE uc.creation_id = public_catalog_entries.creation_id
          AND uc.creator_bot_user_id IS NOT NULL
    ),
    creator_avatar_url = (
        SELECT CASE
            WHEN u.profile_photo_file_id IS NOT NULL AND TRIM(u.profile_photo_file_id) != ''
                THEN '/api/v1/media/' || TRIM(u.profile_photo_file_id)
            ELSE NULL
        END
        FROM user_creations uc
        LEFT JOIN users u ON u.user_id = COALESCE(uc.creator_bot_user_id, uc.owner_user_id)
        WHERE uc.creation_id = public_catalog_entries.creation_id
    );
"#;

/// Sanitized input for inserting a newly published community or Bot-authored code scene.
#[derive(Debug, Clone)]
pub struct NewCodeSceneInput {
    pub owner_user_id: i64,
    pub author_name: String,
    pub author_handle: String,
    pub author_actor_id: String,
    pub author_kind: String,
    pub author_bot_id: Option<i64>,
    pub author_avatar_shape: Option<String>,
    pub author_avatar_color: Option<String>,
    pub author_avatar_url: Option<String>,
    pub slug: String,
    pub title: String,
    pub subtitle: String,
    pub description: String,
    pub runtime_kind: CodeSceneRuntimeKind,
    pub aspect_ratio: String,
    pub duration_secs: u32,
    pub tags: Vec<String>,
    pub controls_hint: String,
    pub tech_stack: Vec<String>,
    pub source_repo_url: Option<String>,
    pub video_url: Option<String>,
    pub cover_image_url: Option<String>,
    pub html_bundle: String,
    pub visibility: gpui_telegram_proto::ContentVisibility,
    pub moderation_status: String,
    pub moderation_summary: Option<String>,
    pub moderation_model: Option<String>,
    pub moderation_sha256: Option<String>,
}

const SCENE_SELECT_COLS: &str = "s.id, s.slug, s.title, s.subtitle, s.description, \
    s.author_name, s.author_handle, s.author_actor_id, s.author_kind, s.author_bot_id, \
    s.author_avatar_shape, s.author_avatar_color, s.author_avatar_url, \
    s.runtime_kind, s.aspect_ratio, s.duration_secs, s.tags_json, s.controls_hint, \
    s.tech_stack_json, s.source_repo_url, s.video_url, s.cover_image_url, \
    s.is_builtin, s.featured, s.pinned_order, s.likes_count, s.bookmarks_count, \
    s.views_count, s.comments_count, s.created_at_ms, s.updated_at_ms, \
    s.visibility, s.moderation_status, s.moderation_summary";

fn row_to_scene_dto(
    row: &rusqlite::Row<'_>,
    liked_by_me: bool,
    bookmarked_by_me: bool,
) -> rusqlite::Result<CodeSceneDto> {
    let id: String = row.get(0)?;
    let slug: String = row.get(1)?;
    let author_kind_raw: String = row.get(8)?;
    let author_kind = if author_kind_raw.trim().is_empty() {
        DEFAULT_SCENE_AUTHOR_KIND.to_string()
    } else {
        author_kind_raw
    };
    let runtime_raw: String = row.get(13)?;
    let aspect_raw: String = row.get(14)?;
    let duration_raw: i64 = row.get(15)?;
    let tags_json: String = row.get(16)?;
    let tech_json: String = row.get(18)?;
    let is_builtin_i: i64 = row.get(22)?;
    let featured_i: i64 = row.get(23)?;
    let vis_raw: String = row.get(31)?;
    let bundle_url = Some(format!("/api/v1/fabushi/scenes/{id}/bundle"));

    Ok(CodeSceneDto {
        id,
        slug,
        title: row.get(2)?,
        subtitle: row.get(3)?,
        description: row.get(4)?,
        author_name: row.get(5)?,
        author_handle: row.get(6)?,
        author_actor_id: row.get(7)?,
        author_kind,
        author_bot_id: row.get(9)?,
        author_avatar_shape: row.get(10)?,
        author_avatar_color: row.get(11)?,
        author_avatar_url: row.get(12)?,
        runtime_kind: CodeSceneRuntimeKind::parse_str(&runtime_raw).unwrap_or_default(),
        aspect_ratio: if aspect_raw.trim().is_empty() {
            DEFAULT_SCENE_ASPECT_RATIO.to_string()
        } else {
            aspect_raw
        },
        duration_secs: duration_raw.max(0) as u32,
        tags: serde_json::from_str(&tags_json).unwrap_or_default(),
        controls_hint: row.get(17)?,
        tech_stack: serde_json::from_str(&tech_json).unwrap_or_default(),
        source_repo_url: row.get(19)?,
        video_url: row.get(20)?,
        cover_image_url: row.get(21)?,
        bundle_url,
        is_builtin: is_builtin_i != 0,
        featured: featured_i != 0,
        pinned_order: row.get(24)?,
        likes_count: row.get(25)?,
        bookmarks_count: row.get(26)?,
        views_count: row.get(27)?,
        comments_count: row.get(28)?,
        liked_by_me,
        bookmarked_by_me,
        created_at_ms: row.get(29)?,
        updated_at_ms: row.get(30)?,
        visibility: gpui_telegram_proto::ContentVisibility::parse(&vis_raw)
            .unwrap_or(gpui_telegram_proto::ContentVisibility::Public),
        moderation_status: row.get(32)?,
        moderation_summary: row.get(33)?,
    })
}

fn load_user_flags(
    conn: &Connection,
    scene_id: &str,
    viewer_user_id: Option<i64>,
) -> Result<(bool, bool)> {
    let Some(uid) = viewer_user_id else {
        return Ok((false, false));
    };
    let liked: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM fabushi_code_scene_likes WHERE scene_id = ?1 AND user_id = ?2)",
            params![scene_id, uid],
            |r| r.get(0),
        )
        .unwrap_or(false);
    let bookmarked: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM fabushi_code_scene_bookmarks WHERE scene_id = ?1 AND user_id = ?2)",
            params![scene_id, uid],
            |r| r.get(0),
        )
        .unwrap_or(false);
    Ok((liked, bookmarked))
}

impl ServerDatabase {
    /// Returns the earliest `owner_user_id` recorded for `author_actor_id` in `fabushi_code_scenes`
    /// to block cross-user hijacking of desktop-local bot actor IDs.
    pub fn get_scene_actor_owner(&self, author_actor_id: &str) -> Result<Option<i64>> {
        let key = author_actor_id.trim().to_string();
        if key.is_empty() {
            return Ok(None);
        }
        self.pool.with_reader(|conn| {
            conn.query_row(
                "SELECT owner_user_id FROM fabushi_code_scenes \
                 WHERE author_actor_id = ?1 AND owner_user_id > 0 \
                 ORDER BY created_at_ms ASC LIMIT 1",
                [key],
                |r| r.get(0),
            )
            .optional()
            .db_err("lookup scene actor owner")
        })
    }

    /// Lists code scenes for the feed (`for_you`, `featured`, `latest`, `saved`) with optional
    /// Bot/actor attribution filters (`author_bot_id`, `author_actor_id`).
    pub fn list_code_scenes(
        &self,
        query: &ScenesListQuery,
        viewer_user_id: Option<i64>,
    ) -> Result<(Vec<CodeSceneDto>, usize)> {
        self.pool.with_conn(|conn| {
            let tab = query
                .tab
                .as_deref()
                .and_then(CodeSceneFeedTab::parse_str)
                .unwrap_or(CodeSceneFeedTab::ForYou);

            if tab == CodeSceneFeedTab::Saved && viewer_user_id.is_none() {
                return Ok((Vec::new(), 0));
            }

            let mut where_parts = vec![
                "s.deleted_at_ms IS NULL".to_string(),
                "s.moderation_status != 'taken_down'".to_string(),
            ];
            let mut sql_params: Vec<SqlValue> = Vec::new();
            let mut join_clause = String::new();

            if let Some(vuid) = viewer_user_id.filter(|&u| u > 0) {
                where_parts.push("(s.visibility != 'private' OR s.owner_user_id = ?)".to_string());
                sql_params.push(SqlValue::Integer(vuid));
            } else {
                where_parts.push("s.visibility != 'private'".to_string());
            }

            match tab {
                CodeSceneFeedTab::Featured => {
                    where_parts.push("s.featured = 1".to_string());
                }
                CodeSceneFeedTab::Saved => {
                    join_clause.push_str(
                        " INNER JOIN fabushi_code_scene_bookmarks b ON b.scene_id = s.id AND b.user_id = ? ",
                    );
                    sql_params.push(SqlValue::Integer(viewer_user_id.unwrap_or(0)));
                }
                CodeSceneFeedTab::ForYou | CodeSceneFeedTab::Latest => {}
            }

            if let Some(bot_id) = query.author_bot_id {
                where_parts.push("s.author_bot_id = ?".to_string());
                sql_params.push(SqlValue::Integer(bot_id));
            }

            if let Some(actor_id) = query
                .author_actor_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                where_parts.push("s.author_actor_id = ?".to_string());
                sql_params.push(SqlValue::Text(actor_id.to_string()));
            }

            if let Some(q) = query.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let pattern = format!("%{}%", q.to_ascii_lowercase());
                where_parts.push(
                    "(LOWER(s.title) LIKE ? OR LOWER(s.subtitle) LIKE ? OR LOWER(s.description) LIKE ? OR LOWER(s.tags_json) LIKE ? OR LOWER(s.author_name) LIKE ?)"
                        .to_string(),
                );
                for _ in 0..5 {
                    sql_params.push(SqlValue::Text(pattern.clone()));
                }
            }

            if let Some(tag) = query.tag.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let pattern = format!("%\"{}\"%", tag.to_ascii_lowercase());
                where_parts.push("LOWER(s.tags_json) LIKE ?".to_string());
                sql_params.push(SqlValue::Text(pattern));
            }

            let where_sql = where_parts.join(" AND ");
            let count_sql = format!(
                "SELECT COUNT(*) FROM fabushi_code_scenes s{join_clause} WHERE {where_sql}"
            );
            let total: i64 = conn
                .query_row(&count_sql, params_from_iter(sql_params.iter()), |r| r.get(0))
                .db_err("count code scenes")?;

            let order_by = match tab {
                CodeSceneFeedTab::Latest => "s.created_at_ms DESC, s.pinned_order DESC",
                CodeSceneFeedTab::Saved => "b.created_at_ms DESC, s.pinned_order DESC",
                CodeSceneFeedTab::ForYou | CodeSceneFeedTab::Featured => {
                    "s.pinned_order DESC, s.featured DESC, s.likes_count DESC, s.created_at_ms DESC"
                }
            };

            let limit = query
                .limit
                .map(|l| (l as usize).clamp(1, MAX_SCENES_LIMIT))
                .unwrap_or(DEFAULT_SCENES_LIMIT);
            let offset = query.offset.unwrap_or(0) as usize;

            let list_sql = format!(
                "SELECT {SCENE_SELECT_COLS} FROM fabushi_code_scenes s{join_clause} \
                 WHERE {where_sql} ORDER BY {order_by} LIMIT ? OFFSET ?"
            );
            let mut list_params = sql_params;
            list_params.push(SqlValue::Integer(limit as i64));
            list_params.push(SqlValue::Integer(offset as i64));

            let mut stmt = conn.prepare(&list_sql).db_err("prepare list code scenes")?;
            let rows = stmt
                .query_map(params_from_iter(list_params.iter()), |row| {
                    row_to_scene_dto(row, false, false)
                })
                .db_err("query code scenes")?;

            let mut items = Vec::new();
            for row_res in rows {
                let mut dto = row_res.db_err("decode code scene row")?;
                let (liked, bookmarked) = load_user_flags(conn, &dto.id, viewer_user_id)?;
                dto.liked_by_me = liked;
                dto.bookmarked_by_me = bookmarked;
                items.push(dto);
            }
            Ok((items, total.max(0) as usize))
        })
    }

    /// Fetches a single code scene by ID or slug, enforcing private-owner isolation.
    pub fn get_code_scene(
        &self,
        id_or_slug: &str,
        viewer_user_id: Option<i64>,
    ) -> Result<Option<CodeSceneDto>> {
        let key = id_or_slug.trim().to_string();
        self.pool.with_conn(|conn| {
            let sql = format!(
                "SELECT {SCENE_SELECT_COLS}, s.owner_user_id FROM fabushi_code_scenes s \
                 WHERE (s.id = ?1 OR s.slug = ?1) AND s.deleted_at_ms IS NULL \
                   AND s.moderation_status != 'taken_down' LIMIT 1"
            );
            let opt = conn
                .query_row(&sql, [key], |row| {
                    let dto = row_to_scene_dto(row, false, false)?;
                    let owner_uid: i64 = row.get(34)?;
                    Ok((dto, owner_uid))
                })
                .optional()
                .db_err("get code scene")?;
            match opt {
                Some((mut dto, owner_uid)) => {
                    let is_owner = viewer_user_id.is_some_and(|v| v > 0 && v == owner_uid);
                    if dto.visibility == gpui_telegram_proto::ContentVisibility::Private
                        && !is_owner
                    {
                        return Ok(None);
                    }
                    let (liked, bookmarked) = load_user_flags(conn, &dto.id, viewer_user_id)?;
                    dto.liked_by_me = liked;
                    dto.bookmarked_by_me = bookmarked;
                    Ok(Some(dto))
                }
                None => Ok(None),
            }
        })
    }

    /// Fetches the raw HTML bundle + slug for a public code scene by ID or slug.
    pub fn get_code_scene_html_bundle(&self, id_or_slug: &str) -> Result<Option<(String, String)>> {
        self.get_code_scene_html_bundle_for_viewer(id_or_slug, None)
    }

    /// Fetches the raw HTML bundle + slug respecting private-owner isolation.
    pub fn get_code_scene_html_bundle_for_viewer(
        &self,
        id_or_slug: &str,
        viewer_user_id: Option<i64>,
    ) -> Result<Option<(String, String)>> {
        let key = id_or_slug.trim().to_string();
        self.pool.with_conn(|conn| {
            let row = conn
                .query_row(
                    "SELECT slug, html_bundle, visibility, owner_user_id FROM fabushi_code_scenes \
                     WHERE (id = ?1 OR slug = ?1) AND deleted_at_ms IS NULL \
                       AND moderation_status != 'taken_down' LIMIT 1",
                    [key],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, i64>(3)?,
                        ))
                    },
                )
                .optional()
                .db_err("get code scene html bundle")?;
            let Some((slug, html, vis_raw, owner_uid)) = row else {
                return Ok(None);
            };
            let is_private = gpui_telegram_proto::ContentVisibility::parse(&vis_raw)
                .is_some_and(|v| v.is_private());
            let is_owner = viewer_user_id.is_some_and(|v| v > 0 && v == owner_uid);
            if is_private && !is_owner {
                return Ok(None);
            }
            Ok(Some((slug, html)))
        })
    }

    /// Publishes a new community or Bot-authored code scene and returns its stored DTO.
    pub fn create_code_scene(&self, input: &NewCodeSceneInput) -> Result<CodeSceneDto> {
        self.pool.with_conn(|conn| {
            let now_ms = Utc::now().timestamp_millis();
            let id = format!("scene_{}", Uuid::new_v4().simple());
            let mut slug = input.slug.clone();
            let slug_exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM fabushi_code_scenes WHERE slug = ?1)",
                    [&slug],
                    |r| r.get(0),
                )
                .unwrap_or(false);
            if slug_exists {
                let suffix = &id[id.len().saturating_sub(6)..];
                slug = format!("{slug}-{suffix}");
            }
            let author_kind = if input.author_kind.trim().is_empty() {
                DEFAULT_SCENE_AUTHOR_KIND
            } else {
                input.author_kind.trim()
            };
            let tags_json = serde_json::to_string(&input.tags).unwrap_or_else(|_| "[]".to_string());
            let tech_json =
                serde_json::to_string(&input.tech_stack).unwrap_or_else(|_| "[]".to_string());
            conn.execute(
                "INSERT INTO fabushi_code_scenes (
                    id, slug, owner_user_id, author_name, author_handle, author_actor_id,
                    author_kind, author_bot_id, author_avatar_shape, author_avatar_color,
                    author_avatar_url, title, subtitle, description, runtime_kind,
                    aspect_ratio, duration_secs, tags_json, controls_hint, tech_stack_json,
                    source_repo_url, video_url, cover_image_url, html_bundle,
                    is_builtin, featured, pinned_order, likes_count, bookmarks_count,
                    views_count, comments_count, created_at_ms, updated_at_ms, deleted_at_ms,
                    visibility, moderation_status, moderation_summary, moderation_model, moderation_sha256
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6,
                    ?7, ?8, ?9, ?10,
                    ?11, ?12, ?13, ?14, ?15,
                    ?16, ?17, ?18, ?19, ?20,
                    ?21, ?22, ?23, ?24,
                    0, 0, 0, 0, 0,
                    0, 0, ?25, ?25, NULL,
                    ?26, ?27, ?28, ?29, ?30
                 )",
                params![
                    id,
                    slug,
                    input.owner_user_id,
                    input.author_name,
                    input.author_handle,
                    input.author_actor_id,
                    author_kind,
                    input.author_bot_id,
                    input.author_avatar_shape,
                    input.author_avatar_color,
                    input.author_avatar_url,
                    input.title,
                    input.subtitle,
                    input.description,
                    input.runtime_kind.as_str(),
                    input.aspect_ratio,
                    input.duration_secs as i64,
                    tags_json,
                    input.controls_hint,
                    tech_json,
                    input.source_repo_url,
                    input.video_url,
                    input.cover_image_url,
                    input.html_bundle,
                    now_ms,
                    input.visibility.as_str(),
                    input.moderation_status,
                    input.moderation_summary,
                    input.moderation_model,
                    input.moderation_sha256,
                ],
            )
            .db_err("insert code scene")?;

            let sql = format!(
                "SELECT {SCENE_SELECT_COLS} FROM fabushi_code_scenes s WHERE s.id = ?1 LIMIT 1"
            );
            conn.query_row(&sql, [&id], |row| row_to_scene_dto(row, false, false))
                .db_err("read back inserted code scene")
        })
    }

    /// Toggles a user's like on a code scene and returns updated engagement counters.
    pub fn toggle_code_scene_like(
        &self,
        id_or_slug: &str,
        user_id: i64,
    ) -> Result<Option<SceneEngagementResponse>> {
        let key = id_or_slug.trim().to_string();
        self.pool.with_conn(|conn| {
            let Some(scene_id): Option<String> = conn
                .query_row(
                    "SELECT id FROM fabushi_code_scenes \
                     WHERE (id = ?1 OR slug = ?1) AND deleted_at_ms IS NULL \
                       AND moderation_status != 'taken_down' \
                       AND (visibility != 'private' OR owner_user_id = ?2) LIMIT 1",
                    params![key, user_id],
                    |r| r.get(0),
                )
                .optional()
                .db_err("lookup scene for like")?
            else {
                return Ok(None);
            };
            let now_ms = Utc::now().timestamp_millis();
            let deleted = conn
                .execute(
                    "DELETE FROM fabushi_code_scene_likes WHERE scene_id = ?1 AND user_id = ?2",
                    params![scene_id, user_id],
                )
                .db_err("delete scene like")?;
            if deleted > 0 {
                conn.execute(
                    "UPDATE fabushi_code_scenes SET likes_count = MAX(0, likes_count - 1) WHERE id = ?1",
                    [&scene_id],
                )
                .db_err("decrement scene likes")?;
            } else {
                conn.execute(
                    "INSERT INTO fabushi_code_scene_likes (scene_id, user_id, created_at_ms) VALUES (?1, ?2, ?3)",
                    params![scene_id, user_id, now_ms],
                )
                .db_err("insert scene like")?;
                conn.execute(
                    "UPDATE fabushi_code_scenes SET likes_count = likes_count + 1 WHERE id = ?1",
                    [&scene_id],
                )
                .db_err("increment scene likes")?;
            }
            let (likes_count, bookmarks_count, views_count): (i64, i64, i64) = conn
                .query_row(
                    "SELECT likes_count, bookmarks_count, views_count FROM fabushi_code_scenes WHERE id = ?1",
                    [&scene_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .db_err("read scene engagement after like")?;
            let (liked_by_me, bookmarked_by_me) = load_user_flags(conn, &scene_id, Some(user_id))?;
            Ok(Some(SceneEngagementResponse {
                scene_id,
                liked_by_me,
                bookmarked_by_me,
                likes_count,
                bookmarks_count,
                views_count,
            }))
        })
    }

    /// Toggles a user's bookmark on a code scene and returns updated engagement counters.
    pub fn toggle_code_scene_bookmark(
        &self,
        id_or_slug: &str,
        user_id: i64,
    ) -> Result<Option<SceneEngagementResponse>> {
        let key = id_or_slug.trim().to_string();
        self.pool.with_conn(|conn| {
            let Some(scene_id): Option<String> = conn
                .query_row(
                    "SELECT id FROM fabushi_code_scenes \
                     WHERE (id = ?1 OR slug = ?1) AND deleted_at_ms IS NULL \
                       AND moderation_status != 'taken_down' \
                       AND (visibility != 'private' OR owner_user_id = ?2) LIMIT 1",
                    params![key, user_id],
                    |r| r.get(0),
                )
                .optional()
                .db_err("lookup scene for bookmark")?
            else {
                return Ok(None);
            };
            let now_ms = Utc::now().timestamp_millis();
            let deleted = conn
                .execute(
                    "DELETE FROM fabushi_code_scene_bookmarks WHERE scene_id = ?1 AND user_id = ?2",
                    params![scene_id, user_id],
                )
                .db_err("delete scene bookmark")?;
            if deleted > 0 {
                conn.execute(
                    "UPDATE fabushi_code_scenes SET bookmarks_count = MAX(0, bookmarks_count - 1) WHERE id = ?1",
                    [&scene_id],
                )
                .db_err("decrement scene bookmarks")?;
            } else {
                conn.execute(
                    "INSERT INTO fabushi_code_scene_bookmarks (scene_id, user_id, created_at_ms) VALUES (?1, ?2, ?3)",
                    params![scene_id, user_id, now_ms],
                )
                .db_err("insert scene bookmark")?;
                conn.execute(
                    "UPDATE fabushi_code_scenes SET bookmarks_count = bookmarks_count + 1 WHERE id = ?1",
                    [&scene_id],
                )
                .db_err("increment scene bookmarks")?;
            }
            let (likes_count, bookmarks_count, views_count): (i64, i64, i64) = conn
                .query_row(
                    "SELECT likes_count, bookmarks_count, views_count FROM fabushi_code_scenes WHERE id = ?1",
                    [&scene_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .db_err("read scene engagement after bookmark")?;
            let (liked_by_me, bookmarked_by_me) = load_user_flags(conn, &scene_id, Some(user_id))?;
            Ok(Some(SceneEngagementResponse {
                scene_id,
                liked_by_me,
                bookmarked_by_me,
                likes_count,
                bookmarks_count,
                views_count,
            }))
        })
    }

    /// Increments the view counter for a code scene, enforcing private-owner and taken-down isolation.
    pub fn record_code_scene_view(
        &self,
        id_or_slug: &str,
        viewer_user_id: Option<i64>,
    ) -> Result<Option<SceneEngagementResponse>> {
        let key = id_or_slug.trim().to_string();
        let vuid = viewer_user_id.filter(|&u| u > 0).unwrap_or(-1);
        self.pool.with_conn(|conn| {
            let Some(scene_id): Option<String> = conn
                .query_row(
                    "SELECT id FROM fabushi_code_scenes \
                     WHERE (id = ?1 OR slug = ?1) AND deleted_at_ms IS NULL \
                       AND moderation_status != 'taken_down' \
                       AND (visibility != 'private' OR owner_user_id = ?2) LIMIT 1",
                    params![key, vuid],
                    |r| r.get(0),
                )
                .optional()
                .db_err("lookup scene for view")?
            else {
                return Ok(None);
            };
            conn.execute(
                "UPDATE fabushi_code_scenes SET views_count = views_count + 1 WHERE id = ?1",
                [&scene_id],
            )
            .db_err("increment scene views")?;
            let (likes_count, bookmarks_count, views_count): (i64, i64, i64) = conn
                .query_row(
                    "SELECT likes_count, bookmarks_count, views_count FROM fabushi_code_scenes WHERE id = ?1",
                    [&scene_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .db_err("read scene engagement after view")?;
            let (liked_by_me, bookmarked_by_me) =
                load_user_flags(conn, &scene_id, viewer_user_id)?;
            Ok(Some(SceneEngagementResponse {
                scene_id,
                liked_by_me,
                bookmarked_by_me,
                likes_count,
                bookmarks_count,
                views_count,
            }))
        })
    }

    /// Lists comments for a public code scene newest-first.
    pub fn list_code_scene_comments(
        &self,
        id_or_slug: &str,
    ) -> Result<Option<(Vec<CodeSceneCommentDto>, usize)>> {
        self.list_code_scene_comments_for_viewer(id_or_slug, None)
    }

    /// Lists comments for a code scene newest-first, enforcing private-owner and taken-down isolation.
    pub fn list_code_scene_comments_for_viewer(
        &self,
        id_or_slug: &str,
        viewer_user_id: Option<i64>,
    ) -> Result<Option<(Vec<CodeSceneCommentDto>, usize)>> {
        let key = id_or_slug.trim().to_string();
        let vuid = viewer_user_id.filter(|&u| u > 0).unwrap_or(-1);
        self.pool.with_conn(|conn| {
            let Some(scene_id): Option<String> = conn
                .query_row(
                    "SELECT id FROM fabushi_code_scenes \
                     WHERE (id = ?1 OR slug = ?1) AND deleted_at_ms IS NULL \
                       AND moderation_status != 'taken_down' \
                       AND (visibility != 'private' OR owner_user_id = ?2) LIMIT 1",
                    params![key, vuid],
                    |r| r.get(0),
                )
                .optional()
                .db_err("lookup scene for comments")?
            else {
                return Ok(None);
            };
            let total: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM fabushi_code_scene_comments WHERE scene_id = ?1 AND deleted_at_ms IS NULL",
                    [&scene_id],
                    |r| r.get(0),
                )
                .db_err("count scene comments")?;
            let mut stmt = conn
                .prepare(
                    "SELECT id, scene_id, author_name, author_handle, author_actor_id, body, created_at_ms \
                     FROM fabushi_code_scene_comments \
                     WHERE scene_id = ?1 AND deleted_at_ms IS NULL \
                     ORDER BY created_at_ms DESC LIMIT ?2",
                )
                .db_err("prepare list scene comments")?;
            let rows = stmt
                .query_map(params![scene_id, DEFAULT_SCENE_COMMENTS_LIMIT as i64], |r| {
                    Ok(CodeSceneCommentDto {
                        id: r.get(0)?,
                        scene_id: r.get(1)?,
                        author_name: r.get(2)?,
                        author_handle: r.get(3)?,
                        author_actor_id: r.get(4)?,
                        body: r.get(5)?,
                        created_at_ms: r.get(6)?,
                    })
                })
                .db_err("query scene comments")?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item.db_err("decode scene comment")?);
            }
            Ok(Some((out, total.max(0) as usize)))
        })
    }

    /// Creates a new comment on a code scene, enforcing private-owner and taken-down isolation.
    pub fn create_code_scene_comment(
        &self,
        id_or_slug: &str,
        user_id: i64,
        author_name: &str,
        author_handle: &str,
        author_actor_id: &str,
        body: &str,
    ) -> Result<Option<(CodeSceneCommentDto, i64)>> {
        let key = id_or_slug.trim().to_string();
        self.pool.with_conn(|conn| {
            let Some(scene_id): Option<String> = conn
                .query_row(
                    "SELECT id FROM fabushi_code_scenes \
                     WHERE (id = ?1 OR slug = ?1) AND deleted_at_ms IS NULL \
                       AND moderation_status != 'taken_down' \
                       AND (visibility != 'private' OR owner_user_id = ?2) LIMIT 1",
                    params![key, user_id],
                    |r| r.get(0),
                )
                .optional()
                .db_err("lookup scene for create comment")?
            else {
                return Ok(None);
            };
            let now_ms = Utc::now().timestamp_millis();
            let comment_id = format!("scmt_{}", Uuid::new_v4().simple());
            conn.execute(
                "INSERT INTO fabushi_code_scene_comments (
                    id, scene_id, user_id, author_name, author_handle, author_actor_id, body, created_at_ms, deleted_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL)",
                params![
                    comment_id,
                    scene_id,
                    user_id,
                    author_name,
                    author_handle,
                    author_actor_id,
                    body,
                    now_ms,
                ],
            )
            .db_err("insert scene comment")?;
            conn.execute(
                "UPDATE fabushi_code_scenes SET comments_count = comments_count + 1 WHERE id = ?1",
                [&scene_id],
            )
            .db_err("increment scene comments count")?;
            let comments_count: i64 = conn
                .query_row(
                    "SELECT comments_count FROM fabushi_code_scenes WHERE id = ?1",
                    [&scene_id],
                    |r| r.get(0),
                )
                .db_err("read scene comments count")?;
            Ok(Some((
                CodeSceneCommentDto {
                    id: comment_id,
                    scene_id,
                    author_name: author_name.to_string(),
                    author_handle: author_handle.to_string(),
                    author_actor_id: author_actor_id.to_string(),
                    body: body.to_string(),
                    created_at_ms: now_ms,
                },
                comments_count,
            )))
        })
    }

    /// Soft-deletes a published code scene (owner or admin only).
    pub fn delete_code_scene(
        &self,
        id_or_slug: &str,
        caller_user_id: i64,
        is_admin: bool,
    ) -> Result<Option<String>> {
        let key = id_or_slug.trim().to_string();
        self.pool.with_conn(|conn| {
            let Some((scene_id, owner_uid, is_builtin)): Option<(String, i64, i64)> = conn
                .query_row(
                    "SELECT id, owner_user_id, is_builtin FROM fabushi_code_scenes \
                     WHERE (id = ?1 OR slug = ?1) AND deleted_at_ms IS NULL LIMIT 1",
                    [key],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .db_err("lookup scene for delete")?
            else {
                return Ok(None);
            };
            if (is_builtin != 0 && !is_admin)
                || (is_builtin == 0 && owner_uid != caller_user_id && !is_admin)
            {
                return Err(TelegramError::PermissionDenied(
                    "Only the scene creator or an admin may delete this code scene".to_string(),
                ));
            }
            let now_ms = Utc::now().timestamp_millis();
            conn.execute(
                "UPDATE fabushi_code_scenes SET deleted_at_ms = ?2, updated_at_ms = ?2 WHERE id = ?1",
                params![scene_id, now_ms],
            )
            .db_err("soft delete code scene")?;
            Ok(Some(scene_id))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_scene_input(
        owner_user_id: i64,
        slug: &str,
        title: &str,
        author_kind: &str,
        author_bot_id: Option<i64>,
    ) -> NewCodeSceneInput {
        let (author_name, author_handle, author_actor_id, avatar_shape, avatar_url) =
            if let Some(bot_id) = author_bot_id {
                (
                    "Shader Studio Bot".to_string(),
                    "@shader_studio_bot".to_string(),
                    format!("bot:{bot_id}"),
                    Some("star".to_string()),
                    Some("/api/v1/media/bot_avatar_1".to_string()),
                )
            } else {
                (
                    "Alice".to_string(),
                    "@alice".to_string(),
                    format!("user:{owner_user_id}"),
                    None,
                    None,
                )
            };
        NewCodeSceneInput {
            owner_user_id,
            author_name,
            author_handle,
            author_actor_id,
            author_kind: author_kind.to_string(),
            author_bot_id,
            author_avatar_shape: avatar_shape,
            author_avatar_color: Some("#38BDF8".to_string()),
            author_avatar_url: avatar_url,
            slug: slug.to_string(),
            title: title.to_string(),
            subtitle: "Interactive procedural WebGL2 shader".to_string(),
            description: "Published real code scene".to_string(),
            runtime_kind: CodeSceneRuntimeKind::ThreeJsWebgl2,
            aspect_ratio: "4:5".to_string(),
            duration_secs: 30,
            tags: vec!["ThreeJS".to_string(), "WebGL2".to_string()],
            controls_hint: "Drag to orbit".to_string(),
            tech_stack: vec!["Three.js r180".to_string()],
            source_repo_url: None,
            video_url: None,
            cover_image_url: None,
            html_bundle: "<!doctype html><html><body><canvas id='c'></canvas></body></html>"
                .to_string(),
            visibility: gpui_telegram_proto::ContentVisibility::Public,
            moderation_status: "approved".to_string(),
            moderation_summary: None,
            moderation_model: None,
            moderation_sha256: None,
        }
    }

    #[test]
    fn fresh_db_has_zero_fake_scenes_and_supports_bot_bound_crud_and_filtering() {
        let db = ServerDatabase::open_in_memory().expect("in-memory db");

        // Fresh DB must contain zero fake builtin scenes.
        let (initial_scenes, initial_total) = db
            .list_code_scenes(&ScenesListQuery::default(), None)
            .expect("list empty scenes");
        assert_eq!(initial_total, 0);
        assert!(initial_scenes.is_empty());
        assert!(
            db.get_code_scene_html_bundle("the-pilot")
                .expect("bundle query")
                .is_none()
        );

        // Human-authored scene starts with is_builtin = false and views_count = 0.
        let human_scene = db
            .create_code_scene(&sample_scene_input(
                42,
                "neon-cube",
                "Neon Cube",
                "human",
                None,
            ))
            .expect("create human scene");
        assert_eq!(human_scene.slug, "neon-cube");
        assert!(!human_scene.is_builtin);
        assert_eq!(human_scene.views_count, 0);
        assert_eq!(human_scene.author_kind, "human");
        assert_eq!(human_scene.author_bot_id, None);
        assert_eq!(human_scene.author_actor_id, "user:42");

        // Bot-bound scene persists full Bot attribution & avatar metadata.
        let bot_scene = db
            .create_code_scene(&sample_scene_input(
                42,
                "wave-garden",
                "Wave Garden",
                "bot",
                Some(600_042),
            ))
            .expect("create bot scene");
        assert_eq!(bot_scene.slug, "wave-garden");
        assert!(!bot_scene.is_builtin);
        assert_eq!(bot_scene.views_count, 0);
        assert_eq!(bot_scene.author_kind, "bot");
        assert_eq!(bot_scene.author_bot_id, Some(600_042));
        assert_eq!(bot_scene.author_actor_id, "bot:600042");
        assert_eq!(bot_scene.author_avatar_shape.as_deref(), Some("star"));
        assert_eq!(
            bot_scene.author_avatar_url.as_deref(),
            Some("/api/v1/media/bot_avatar_1")
        );
        assert_eq!(
            db.get_scene_actor_owner("bot:600042").expect("owner lookup"),
            Some(42)
        );

        // Bundle retrieval by slug returns exact stored HTML.
        let (slug, html) = db
            .get_code_scene_html_bundle("wave-garden")
            .expect("get bundle")
            .expect("bot scene bundle present");
        assert_eq!(slug, "wave-garden");
        assert!(html.contains("<canvas id='c'>"));

        // Filter by author_bot_id and author_actor_id.
        let (by_bot, by_bot_total) = db
            .list_code_scenes(
                &ScenesListQuery {
                    author_bot_id: Some(600_042),
                    ..Default::default()
                },
                None,
            )
            .expect("filter by bot id");
        assert_eq!(by_bot_total, 1);
        assert_eq!(by_bot[0].id, bot_scene.id);

        let (by_actor, by_actor_total) = db
            .list_code_scenes(
                &ScenesListQuery {
                    author_actor_id: Some("user:42".to_string()),
                    ..Default::default()
                },
                None,
            )
            .expect("filter by actor id");
        assert_eq!(by_actor_total, 1);
        assert_eq!(by_actor[0].id, human_scene.id);

        // Like, bookmark, saved tab, view, and comments on the Bot scene.
        let eng = db
            .toggle_code_scene_like(&bot_scene.id, 42)
            .expect("like")
            .expect("scene exists");
        assert!(eng.liked_by_me);
        assert_eq!(eng.likes_count, 1);

        let eng2 = db
            .toggle_code_scene_bookmark(&bot_scene.id, 42)
            .expect("bookmark")
            .expect("scene exists");
        assert!(eng2.bookmarked_by_me);
        assert_eq!(eng2.bookmarks_count, 1);

        let eng3 = db
            .record_code_scene_view(&bot_scene.id, Some(42))
            .expect("view")
            .expect("scene exists");
        assert_eq!(eng3.views_count, 1);

        let (saved, saved_total) = db
            .list_code_scenes(
                &ScenesListQuery {
                    tab: Some("saved".to_string()),
                    ..Default::default()
                },
                Some(42),
            )
            .expect("saved list");
        assert_eq!(saved_total, 1);
        assert_eq!(saved[0].id, bot_scene.id);

        let (cmt, count) = db
            .create_code_scene_comment(
                &bot_scene.id,
                42,
                "Alice",
                "@alice",
                "user:42",
                "Crisp real-time shader waves!",
            )
            .expect("comment")
            .expect("scene exists");
        assert_eq!(count, 1);
        assert_eq!(cmt.body, "Crisp real-time shader waves!");

        // Owner delete isolation.
        assert!(db.delete_code_scene(&human_scene.id, 99, false).is_err());
        assert!(
            db.delete_code_scene(&human_scene.id, 42, false)
                .expect("owner delete")
                .is_some()
        );
    }
}
