use crate::db::{ServerDatabase, SqliteResultExt};
use fabushi_core::error::{Result, TelegramError};
use fabushi_core::types::{ChatId, UserId};
use fabushi_proto::contracts::{
    CallRecordDto, GifResultDto, StickerItemDto, StickerSetDto, StoryDto,
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallSignalOutcome {
    Applied(CallRecordDto),
    NotFound,
    Forbidden(&'static str),
    Conflict {
        code: &'static str,
        message: &'static str,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaMetadataDto {
    pub media_id: String,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_seconds: Option<u32>,
    pub waveform: Option<Vec<u8>>,
    pub thumbnail_data_url: Option<String>,
    pub is_voice: bool,
    pub is_video_note: bool,
    pub created_at_ms: i64,
}

impl ServerDatabase {
    pub fn save_media_file(
        &self,
        m: &MediaMetadataDto,
        uploader_id: UserId,
        chat_id: Option<ChatId>,
    ) -> Result<()> {
        self.pool.with_conn(|conn| {
            let wf = m.waveform.as_ref().map(|v| serde_json::to_string(v).unwrap_or_else(|_| "[]".into()));
            conn.execute(
                r#"INSERT OR REPLACE INTO media_files
                (media_id, uploader_id, chat_id, filename, mime_type, size_bytes, sha256, width, height, duration_seconds, waveform_json, thumbnail_data_url, is_voice, is_video_note, created_at_ms)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)"#,
                params![
                    m.media_id, uploader_id.0 as i64, chat_id.map(|c| c.0), m.filename, m.mime_type,
                    m.size_bytes as i64, m.sha256, m.width.map(|v| v as i64), m.height.map(|v| v as i64),
                    m.duration_seconds.map(|v| v as i64), wf, m.thumbnail_data_url,
                    m.is_voice as i64, m.is_video_note as i64, m.created_at_ms,
                ],
            ).map_db()?;
            Ok(())
        })
    }

    pub fn get_media_file(
        &self,
        media_id: &str,
    ) -> Result<Option<(MediaMetadataDto, UserId, Option<ChatId>)>> {
        self.pool.with_reader(|conn| {
            conn.query_row(
                "SELECT media_id, uploader_id, chat_id, filename, mime_type, size_bytes, sha256, width, height, duration_seconds, waveform_json, thumbnail_data_url, is_voice, is_video_note, created_at_ms FROM media_files WHERE media_id = ?1",
                params![media_id],
                |r| {
                    let wf: Option<String> = r.get(10)?;
                    Ok((MediaMetadataDto {
                        media_id: r.get(0)?, filename: r.get(3)?, mime_type: r.get(4)?,
                        size_bytes: r.get::<_, i64>(5)? as u64, sha256: r.get(6)?,
                        width: r.get::<_, Option<i64>>(7)?.map(|v| v as u32),
                        height: r.get::<_, Option<i64>>(8)?.map(|v| v as u32),
                        duration_seconds: r.get::<_, Option<i64>>(9)?.map(|v| v as u32),
                        waveform: wf.and_then(|s| serde_json::from_str(&s).ok()),
                        thumbnail_data_url: r.get(11)?,
                        is_voice: r.get::<_, i64>(12)? != 0,
                        is_video_note: r.get::<_, i64>(13)? != 0,
                        created_at_ms: r.get(14)?,
                    }, UserId(r.get::<_, i64>(1)? as u64), r.get::<_, Option<i64>>(2)?.map(ChatId)))
                },
            ).optional().map_db()
        })
    }

    pub fn user_can_access_media(&self, user_id: UserId, media_id: &str) -> Result<bool> {
        let Some((_, uploader, chat_opt)) = self.get_media_file(media_id)? else {
            return Ok(true);
        };
        if uploader == user_id {
            return Ok(true);
        }
        let is_chat_media = chat_opt.is_some();
        if let Some(cid) = chat_opt {
            if self.is_user_in_chat(cid, user_id)? {
                return Ok(true);
            }
        }
        self.pool.with_reader(|conn| {
            // Upstream community rule: only non-chat uploads can be exposed via public posts.
            if !is_chat_media
                && fabushi_community::store::ops::is_media_referenced_publicly_conn(conn, media_id)?
            { return Ok(true); }
            // Fabushi Moments rule: allow non-chat uploads referenced by active Moments posts,
            // profiles, likes, or active comments (photos, covers, and actor avatars).
            if !is_chat_media
                && crate::db::moments_store::is_media_referenced_in_moments_conn(conn, media_id)?
            { return Ok(true); }
            // Creations rule: any media (incl. chat uploads) referenced by a published public creation.
            let in_creations: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM creation_public_assets WHERE media_id = ?1)",
                params![media_id],
                |r| r.get(0),
            ).map_db()?;
            if in_creations { return Ok(true); }
            // Stories rule: allow viewers authorized by active story privacy policy.
            let now_ms = chrono::Utc::now().timestamp_millis();
            let mut story_stmt = conn
                .prepare_cached("SELECT user_id, privacy FROM stories WHERE media_id = ?1 AND expires_at_ms > ?2").map_db()?;
            let story_rows: Vec<(i64, String)> = story_stmt
                .query_map(params![media_id, now_ms], |r| Ok((r.get(0)?, r.get(1)?))).map_db()?
                .collect::<std::result::Result<Vec<_>, _>>().map_db()?;
            for (author_raw, privacy_raw) in story_rows {
                if Self::can_viewer_see_story_conn(conn, UserId(author_raw as u64), user_id, &privacy_raw)? {
                    return Ok(true);
                }
            }
            // Public stickers & GIFs catalog media are readable by authenticated users.
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM stickers WHERE file_id = ?1) OR EXISTS(SELECT 1 FROM gifs_catalog WHERE file_id = ?1)",
                params![media_id],
                |r| r.get(0),
            ).map_db()
        })
    }

    /// Purges legacy hardcoded demo sticker pack (`pack_durov`) and fake `builtin_gif_*` GIF
    /// catalog rows while preserving any real uploaded stickers/GIFs.
    pub fn purge_legacy_builtin_sticker_gif_catalog(&self) -> Result<()> {
        self.pool.with_transaction(|tx| {
            tx.execute("DELETE FROM user_sticker_sets WHERE set_id = 'pack_durov'", [])
            .map_err(|e| TelegramError::Database(e.to_string()))?;
            tx.execute("DELETE FROM stickers WHERE set_id = 'pack_durov' OR file_id LIKE 'builtin_stk_%'", [])
            .map_err(|e| TelegramError::Database(e.to_string()))?;
            tx.execute("DELETE FROM sticker_sets WHERE set_id = 'pack_durov'", [])
            .map_err(|e| TelegramError::Database(e.to_string()))?;
            tx.execute(
                "DELETE FROM gifs_catalog WHERE gif_id IN ('gif_celebrate', 'gif_rocket', 'gif_thumbsup', 'gif_coding') OR url LIKE '/api/v1/media/builtin_%'",
                [],
            ).map_err(|e| TelegramError::Database(e.to_string()))?;
            Ok(())
        })
    }

    pub fn list_sticker_sets(&self, user_id: UserId) -> Result<Vec<StickerSetDto>> {
        self.pool.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT s.set_id, s.short_name, s.title, s.is_animated, s.is_video, EXISTS(SELECT 1 FROM user_sticker_sets u WHERE u.user_id = ?1 AND u.set_id = s.set_id) FROM sticker_sets s ORDER BY s.created_at_ms ASC"
            ).map_db()?;
            let raw_sets: Vec<(StickerSetDto, bool, bool)> = stmt.query_map(params![user_id.0 as i64], |r| Ok((StickerSetDto {
                set_id: r.get(0)?, short_name: r.get(1)?, title: r.get(2)?,
                count: 0, is_installed: r.get::<_, i64>(5)? != 0, stickers: Vec::new(),
            }, r.get::<_, i64>(3)? != 0, r.get::<_, i64>(4)? != 0))).map_db()?.collect::<std::result::Result<Vec<_>, _>>().map_db()?;
            let mut out = Vec::with_capacity(raw_sets.len());
            for (mut s, anim, vid) in raw_sets {
                let mut st = conn.prepare_cached("SELECT sticker_id, set_id, emoji, mime_type, width, height, file_id FROM stickers WHERE set_id = ?1 ORDER BY sort_order ASC").map_db()?;
                s.stickers = st.query_map(params![s.set_id], |r| Ok(StickerItemDto {
                    id: r.get(0)?, set_id: r.get(1)?, emoji: r.get(2)?, mime_type: r.get(3)?,
                    width: r.get::<_, i64>(4)? as u32, height: r.get::<_, i64>(5)? as u32,
                    file_id: r.get(6)?, is_animated: anim, is_video: vid,
                })).map_db()?.collect::<std::result::Result<Vec<_>, _>>().map_db()?;
                s.count = s.stickers.len() as u32;
                out.push(s);
            }
            Ok(out)
        })
    }

    pub fn install_sticker_set(
        &self,
        user_id: UserId,
        set_id: &str,
        install: bool,
    ) -> Result<bool> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_conn(|conn| {
            let exists: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM sticker_sets WHERE set_id = ?1)", params![set_id], |r| r.get(0)).map_db()?;
            if !exists { return Ok(false); }
            if install {
                conn.execute("INSERT OR IGNORE INTO user_sticker_sets (user_id, set_id, installed_at_ms) VALUES (?1, ?2, ?3)", params![user_id.0 as i64, set_id, now_ms]).map_db()?;
            } else {
                conn.execute("DELETE FROM user_sticker_sets WHERE user_id = ?1 AND set_id = ?2", params![user_id.0 as i64, set_id]).map_db()?;
            }
            Ok(true)
        })
    }

    pub fn create_sticker_set(
        &self,
        creator_id: UserId,
        short_name: &str,
        title: &str,
        is_animated: bool,
        is_video: bool,
        stickers: &[(String, String, String, u32, u32, Option<String>)],
    ) -> Result<StickerSetDto> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let set_id = format!("pack_{}", uuid::Uuid::new_v4().simple());
        self.pool.with_transaction(|tx| {
            let dup: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sticker_sets WHERE LOWER(short_name) = LOWER(?1))",
                    params![short_name],
                    |r| r.get(0),
                ).map_err(|e| TelegramError::Database(e.to_string()))?;
            if dup { return Err(TelegramError::Validation("Sticker set short_name already exists".into())); }
            tx.execute(
                "INSERT INTO sticker_sets (set_id, short_name, title, is_animated, is_video, created_at_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![set_id, short_name, title, is_animated as i64, is_video as i64, now_ms],
            ).map_err(|e| TelegramError::Database(e.to_string()))?;
            let mut items = Vec::with_capacity(stickers.len());
            for (idx, (emoji, file_id, mime_type, width, height, _lottie_json)) in stickers.iter().enumerate() {
                let sticker_id = format!("stk_{}", uuid::Uuid::new_v4().simple());
                tx.execute(
                    "INSERT INTO stickers (sticker_id, set_id, emoji, mime_type, width, height, file_id, sort_order) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![sticker_id, set_id, emoji, mime_type, *width as i64, *height as i64, file_id, idx as i64],
                ).map_err(|e| TelegramError::Database(e.to_string()))?;
                items.push(StickerItemDto {
                    id: sticker_id,
                    set_id: set_id.clone(),
                    emoji: emoji.clone(),
                    mime_type: mime_type.clone(),
                    width: *width,
                    height: *height,
                    file_id: Some(file_id.clone()),
                    is_animated,
                    is_video,
                });
            }
            tx.execute(
                "INSERT OR IGNORE INTO user_sticker_sets (user_id, set_id, installed_at_ms) VALUES (?1, ?2, ?3)",
                params![creator_id.0 as i64, set_id, now_ms],
            ).map_err(|e| TelegramError::Database(e.to_string()))?;
            Ok(StickerSetDto {
                set_id,
                short_name: short_name.to_string(),
                title: title.to_string(),
                count: items.len() as u32,
                is_installed: true,
                stickers: items,
            })
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_gif(
        &self,
        title: &str,
        tags: &str,
        file_id: &str,
        width: u32,
        height: u32,
        mime_type: &str,
        preview_file_id: Option<&str>,
    ) -> Result<GifResultDto> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let gif_id = format!("gif_{}", uuid::Uuid::new_v4().simple());
        let url = format!("/api/v1/media/{file_id}");
        let preview_id = preview_file_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(file_id);
        let preview_url = format!("/api/v1/media/{preview_id}");
        self.pool.with_conn(|conn| {
            conn.execute(
                "INSERT INTO gifs_catalog (gif_id, title, tags, width, height, mime_type, url, preview_url, created_at_ms, file_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![gif_id, title, tags, width as i64, height as i64, mime_type, url, preview_url, now_ms, file_id],
            ).map_db()?;
            Ok(GifResultDto {
                id: gif_id,
                file_id: file_id.to_string(),
                title: title.to_string(),
                width,
                height,
                mime_type: mime_type.to_string(),
                url,
                preview_url,
            })
        })
    }

    pub fn search_gifs(&self, query: &str, limit: usize) -> Result<Vec<GifResultDto>> {
        let q = format!("%{}%", query.trim().to_lowercase());
        self.pool.with_reader(|conn| {
            let mut stmt = conn.prepare_cached("SELECT gif_id, title, width, height, mime_type, url, preview_url, file_id FROM gifs_catalog WHERE lower(title) LIKE ?1 OR lower(tags) LIKE ?1 ORDER BY created_at_ms DESC LIMIT ?2").map_db()?;
            let rows = stmt.query_map(params![q, limit as i64], |r| {
                let id: String = r.get(0)?;
                let stored_fid: Option<String> = r.get(7)?;
                let url: String = r.get(5)?;
                let file_id = stored_fid.filter(|s| !s.trim().is_empty())
                    .or_else(|| url.strip_prefix("/api/v1/media/").map(str::to_string)).unwrap_or_else(|| id.clone());
                Ok(GifResultDto {
                    file_id,
                    id,
                    title: r.get(1)?,
                    width: r.get::<_, i64>(2)? as u32,
                    height: r.get::<_, i64>(3)? as u32,
                    mime_type: r.get(4)?,
                    url,
                    preview_url: r.get(6)?,
                })
            }).map_db()?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_db()
        })
    }

    pub fn create_story(
        &self,
        user_id: UserId,
        media_id: Option<&str>,
        media_url: Option<&str>,
        media_type: &str,
        caption: Option<&str>,
        privacy: &str,
        ttl_secs: i64,
    ) -> Result<StoryDto> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let expires_at_ms = now_ms + ttl_secs.clamp(60, 172_800) * 1000;
        let story_id = uuid::Uuid::new_v4().to_string();
        self.pool.with_conn(|conn| {
            conn.execute(
                "INSERT INTO stories (story_id, user_id, media_id, media_url, media_type, caption, privacy, view_count, created_at_ms, expires_at_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, ?9)",
                params![story_id, user_id.0 as i64, media_id, media_url, media_type, caption, privacy, now_ms, expires_at_ms],
            ).map_db()?;
            let (first_name, username): (String, Option<String>) = conn.query_row("SELECT first_name, username FROM users WHERE user_id = ?1", params![user_id.0 as i64], |r| Ok((r.get(0)?, r.get(1)?))).unwrap_or_else(|_| ("User".into(), None));
            Ok(StoryDto {
                story_id, user_id: user_id.0, username, first_name, media_id: media_id.map(str::to_string),
                media_type: media_type.to_string(), caption: caption.map(str::to_string), privacy: privacy.to_string(),
                views_count: 0, is_viewed: false, created_at_ms: now_ms, expires_at_ms,
            })
        })
    }

    pub fn list_active_stories(&self, viewer: UserId) -> Result<Vec<StoryDto>> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                r#"SELECT s.story_id, s.user_id, u.username, u.first_name, s.media_id, s.media_type, s.caption, s.privacy, s.view_count,
                          EXISTS(SELECT 1 FROM story_views sv WHERE sv.story_id = s.story_id AND sv.viewer_user_id = ?1), s.created_at_ms, s.expires_at_ms
                   FROM stories s
                   JOIN users u ON u.user_id = s.user_id
                   WHERE s.expires_at_ms > ?2
                     AND (s.user_id = ?1 OR NOT EXISTS (
                         SELECT 1 FROM blocked_users b
                         WHERE (b.owner_user_id = s.user_id AND b.blocked_user_id = ?1)
                            OR (b.owner_user_id = ?1 AND b.blocked_user_id = s.user_id)
                     ))
                   ORDER BY s.created_at_ms DESC"#
            ).map_db()?;
            let rows = stmt.query_map(params![viewer.0 as i64, now_ms], |r| Ok(StoryDto {
                story_id: r.get(0)?, user_id: r.get::<_, i64>(1)? as u64, username: r.get(2)?,
                first_name: r.get(3)?, media_id: r.get(4)?, media_type: r.get(5)?, caption: r.get(6)?,
                privacy: r.get(7)?, views_count: r.get::<_, i64>(8)? as u32,
                is_viewed: r.get::<_, i64>(9)? != 0, created_at_ms: r.get(10)?, expires_at_ms: r.get(11)?,
            })).map_db()?;
            let mut visible = Vec::new();
            for row in rows {
                let dto = row.map_db()?;
                if Self::can_viewer_see_story_conn(conn, UserId(dto.user_id), viewer, &dto.privacy)? {
                    visible.push(dto);
                }
            }
            Ok(visible)
        })
    }

    pub fn view_story(
        &self,
        story_id: &str,
        viewer: UserId,
        reaction: Option<&str>,
    ) -> Result<u32> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_transaction(|tx| {
            let story_row: Option<(i64, String)> = tx.query_row(
                    "SELECT user_id, privacy FROM stories WHERE story_id = ?1 AND expires_at_ms > ?2",
                    params![story_id, now_ms],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                ).optional().map_err(|e| TelegramError::Database(e.to_string()))?;
            let Some((author_id_raw, privacy_raw)) = story_row else {
                return Err(TelegramError::NotFound("Story not found or expired".into()));
            };
            let author_id = UserId(author_id_raw as u64);
            if !Self::can_viewer_see_story_conn(tx, author_id, viewer, &privacy_raw)? {
                return Err(TelegramError::PermissionDenied(
                    "Story is not visible to viewer".into(),
                ));
            }
            tx.execute(
                "INSERT OR REPLACE INTO story_views (story_id, viewer_user_id, reaction, viewed_at_ms) VALUES (?1, ?2, ?3, ?4)",
                params![story_id, viewer.0 as i64, reaction, now_ms],
            ).map_err(|e| TelegramError::Database(e.to_string()))?;
            let cnt: i64 = tx
                .query_row("SELECT COUNT(*) FROM story_views WHERE story_id = ?1", params![story_id], |r| r.get(0),)
                .map_err(|e| TelegramError::Database(e.to_string()))?;
            tx.execute("UPDATE stories SET view_count = ?1 WHERE story_id = ?2", params![cnt, story_id])
            .map_err(|e| TelegramError::Database(e.to_string()))?;
            Ok(cnt as u32)
        })
    }

    pub fn can_viewer_see_story(&self, story_id: &str, viewer: UserId) -> Result<bool> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_reader(|conn| {
            let row: Option<(i64, String)> = conn.query_row(
                    "SELECT user_id, privacy FROM stories WHERE story_id = ?1 AND expires_at_ms > ?2",
                    params![story_id, now_ms],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                ).optional().map_db()?;
            let Some((author_raw, privacy_raw)) = row else { return Ok(false); };
            Self::can_viewer_see_story_conn(conn, UserId(author_raw as u64), viewer, &privacy_raw)
        })
    }

    pub(crate) fn can_viewer_see_story_conn(
        conn: &rusqlite::Connection,
        author: UserId,
        viewer: UserId,
        privacy_raw: &str,
    ) -> Result<bool> {
        if viewer == author {
            return Ok(true);
        }
        let blocked: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM blocked_users WHERE (owner_user_id = ?1 AND blocked_user_id = ?2) OR (owner_user_id = ?2 AND blocked_user_id = ?1))",
                params![author.0 as i64, viewer.0 as i64],
                |r| r.get(0),
            ).map_db()?;
        if blocked {
            return Ok(false);
        }

        let policy = StoryPrivacyPolicy::parse(privacy_raw);
        if policy.deny_user_ids.contains(&viewer.0) {
            return Ok(false);
        }
        if policy.allow_user_ids.contains(&viewer.0) {
            return Ok(true);
        }
        match policy.mode {
            StoryPrivacyMode::Everyone => Ok(true),
            StoryPrivacyMode::Contacts => {
                let is_contact: bool = conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM contacts WHERE owner_user_id = ?1 AND contact_user_id = ?2)",
                        params![author.0 as i64, viewer.0 as i64],
                        |r| r.get(0),
                    ).map_db()?;
                Ok(is_contact)
            }
            StoryPrivacyMode::CloseFriends
            | StoryPrivacyMode::SelectedUsers
            | StoryPrivacyMode::Nobody => Ok(false),
        }
    }

    pub fn delete_story(&self, story_id: &str, owner: UserId) -> Result<bool> {
        self.pool.with_conn(|conn| {
            let n = conn
                .execute(
                    "DELETE FROM stories WHERE story_id = ?1 AND user_id = ?2",
                    params![story_id, owner.0 as i64],
                )
                .map_db()?;
            Ok(n > 0)
        })
    }

    pub fn save_call(&self, c: &CallRecordDto, chat_id: Option<ChatId>) -> Result<()> {
        self.pool.with_conn(|conn| {
            conn.execute(
                "INSERT OR REPLACE INTO calls (call_id, chat_id, caller_id, callee_id, is_video, state, duration_secs, rating, feedback, started_at_ms, ended_at_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9, ?10)",
                params![c.call_id, chat_id.map(|v| v.0), c.caller_id as i64, c.callee_id as i64, c.is_video as i64, c.state, c.duration_secs as i64, c.rating.map(|v| v as i64), c.started_at_ms, c.ended_at_ms],
            ).map_db()?;
            Ok(())
        })
    }

    pub fn get_call(&self, call_id: &str) -> Result<Option<CallRecordDto>> {
        self.pool.with_reader(|conn| {
            conn.query_row(
                "SELECT call_id, caller_id, callee_id, is_video, state, duration_secs, rating, started_at_ms, ended_at_ms FROM calls WHERE call_id = ?1",
                params![call_id],
                |r| Ok(CallRecordDto {
                    call_id: r.get(0)?, caller_id: r.get::<_, i64>(1)? as u64, callee_id: r.get::<_, i64>(2)? as u64,
                    is_video: r.get::<_, i64>(3)? != 0, state: r.get(4)?, duration_secs: r.get::<_, i64>(5)? as u32,
                    rating: r.get::<_, Option<i64>>(6)?.map(|v| v as u8), started_at_ms: r.get(7)?, ended_at_ms: r.get(8)?,
                }),
            ).optional().map_db()
        })
    }

    pub fn update_call_state_and_rating(
        &self,
        call_id: &str,
        state: Option<&str>,
        ended_at_ms: Option<i64>,
        rating: Option<u8>,
        feedback: Option<&str>,
    ) -> Result<Option<CallRecordDto>> {
        self.pool.with_transaction(|tx| {
            if let Some(st) = state {
                tx.execute("UPDATE calls SET state = ?1 WHERE call_id = ?2", params![st, call_id]).map_err(|e| TelegramError::Database(e.to_string()))?;
            }
            if let Some(end) = ended_at_ms {
                tx.execute("UPDATE calls SET ended_at_ms = ?1, duration_secs = MAX((?1 - started_at_ms) / 1000, 0) WHERE call_id = ?2", params![end, call_id])
                    .map_err(|e| TelegramError::Database(e.to_string()))?;
            }
            if let Some(r) = rating {
                tx.execute("UPDATE calls SET rating = ?1, feedback = COALESCE(?2, feedback) WHERE call_id = ?3", params![r as i64, feedback, call_id])
                    .map_err(|e| TelegramError::Database(e.to_string()))?;
            }
            tx.query_row(
                "SELECT call_id, caller_id, callee_id, is_video, state, duration_secs, rating, started_at_ms, ended_at_ms FROM calls WHERE call_id = ?1",
                params![call_id],
                |r| Ok(CallRecordDto {
                    call_id: r.get(0)?, caller_id: r.get::<_, i64>(1)? as u64, callee_id: r.get::<_, i64>(2)? as u64,
                    is_video: r.get::<_, i64>(3)? != 0, state: r.get(4)?, duration_secs: r.get::<_, i64>(5)? as u32,
                    rating: r.get::<_, Option<i64>>(6)?.map(|v| v as u8), started_at_ms: r.get(7)?, ended_at_ms: r.get(8)?,
                }),
            ).optional().map_err(|e| TelegramError::Database(e.to_string()))
        })
    }

    pub fn apply_call_signal(
        &self,
        call_id: &str,
        actor_user_id: u64,
        signal_type: &str,
        ended_at_ms: i64,
    ) -> Result<CallSignalOutcome> {
        self.pool.with_transaction(|tx| {
            let row: Option<CallRecordDto> = tx.query_row(
                "SELECT call_id, caller_id, callee_id, is_video, state, duration_secs, rating, started_at_ms, ended_at_ms FROM calls WHERE call_id = ?1",
                params![call_id],
                |r| Ok(CallRecordDto {
                    call_id: r.get(0)?,
                    caller_id: r.get::<_, i64>(1)? as u64,
                    callee_id: r.get::<_, i64>(2)? as u64,
                    is_video: r.get::<_, i64>(3)? != 0,
                    state: r.get(4)?,
                    duration_secs: r.get::<_, i64>(5)? as u32,
                    rating: r.get::<_, Option<i64>>(6)?.map(|v| v as u8),
                    started_at_ms: r.get(7)?,
                    ended_at_ms: r.get(8)?,
                }),
            ).optional().map_err(|e| TelegramError::Database(e.to_string()))?;

            let Some(rec) = row else { return Ok(CallSignalOutcome::NotFound); };

            if rec.caller_id != actor_user_id && rec.callee_id != actor_user_id {
                return Ok(CallSignalOutcome::Forbidden("Caller did not participate in this call"));
            }

            if rec.state == "ended" {
                return Ok(CallSignalOutcome::Conflict {
                    code: "call_ended",
                    message: "Cannot signal an ended call",
                });
            }

            if matches!(signal_type, "ringing" | "accept") && rec.callee_id != actor_user_id {
                return Ok(CallSignalOutcome::Forbidden("Only callee can acknowledge ringing or accept call"));
            }

            let (new_state, ended_at) = match signal_type {
                "ringing" => {
                    if matches!(rec.state.as_str(), "active" | "connected") {
                        return Ok(CallSignalOutcome::Conflict {
                            code: "invalid_state_transition",
                            message: "Cannot revert an active call to ringing",
                        });
                    }
                    (Some("ringing"), None)
                }
                "accept" | "answer" => (Some("active"), None),
                "hangup" | "end" | "decline" => (Some("ended"), Some(ended_at_ms)),
                _ => (None, None),
            };

            if let Some(st) = new_state {
                tx.execute("UPDATE calls SET state = ?1 WHERE call_id = ?2", params![st, call_id])
                    .map_err(|e| TelegramError::Database(e.to_string()))?;
            }
            if let Some(end) = ended_at {
                tx.execute("UPDATE calls SET ended_at_ms = ?1, duration_secs = MAX((?1 - started_at_ms) / 1000, 0) WHERE call_id = ?2", params![end, call_id])
                    .map_err(|e| TelegramError::Database(e.to_string()))?;
            }

            let updated = tx.query_row(
                "SELECT call_id, caller_id, callee_id, is_video, state, duration_secs, rating, started_at_ms, ended_at_ms FROM calls WHERE call_id = ?1",
                params![call_id],
                |r| Ok(CallRecordDto {
                    call_id: r.get(0)?,
                    caller_id: r.get::<_, i64>(1)? as u64,
                    callee_id: r.get::<_, i64>(2)? as u64,
                    is_video: r.get::<_, i64>(3)? != 0,
                    state: r.get(4)?,
                    duration_secs: r.get::<_, i64>(5)? as u32,
                    rating: r.get::<_, Option<i64>>(6)?.map(|v| v as u8),
                    started_at_ms: r.get(7)?,
                    ended_at_ms: r.get(8)?,
                }),
            ).map_err(|e| TelegramError::Database(e.to_string()))?;

            Ok(CallSignalOutcome::Applied(updated))
        })
    }

    pub fn list_calls_for_user(&self, user_id: UserId) -> Result<Vec<CallRecordDto>> {
        self.pool.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT call_id, caller_id, callee_id, is_video, state, duration_secs, rating, started_at_ms, ended_at_ms FROM calls WHERE caller_id = ?1 OR callee_id = ?1 ORDER BY started_at_ms DESC LIMIT 100"
            ).map_db()?;
            let rows = stmt.query_map(params![user_id.0 as i64], |r| Ok(CallRecordDto {
                call_id: r.get(0)?, caller_id: r.get::<_, i64>(1)? as u64, callee_id: r.get::<_, i64>(2)? as u64,
                is_video: r.get::<_, i64>(3)? != 0, state: r.get(4)?, duration_secs: r.get::<_, i64>(5)? as u32,
                rating: r.get::<_, Option<i64>>(6)?.map(|v| v as u8), started_at_ms: r.get(7)?, ended_at_ms: r.get(8)?,
            })).map_db()?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_db()
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StoryPrivacyMode {
    Everyone,
    Contacts,
    CloseFriends,
    SelectedUsers,
    Nobody,
}

#[derive(Debug, Clone)]
struct StoryPrivacyPolicy {
    mode: StoryPrivacyMode,
    allow_user_ids: Vec<u64>,
    deny_user_ids: Vec<u64>,
}

impl StoryPrivacyPolicy {
    fn parse_mode(raw: &str) -> StoryPrivacyMode {
        match raw.trim().to_ascii_lowercase().as_str() {
            "everyone" | "everybody" | "public" => StoryPrivacyMode::Everyone,
            "contacts" => StoryPrivacyMode::Contacts,
            "close_friends" => StoryPrivacyMode::CloseFriends,
            "selected_users" | "selected_contacts" | "allowlist" => StoryPrivacyMode::SelectedUsers,
            "nobody" | "private" => StoryPrivacyMode::Nobody,
            _ => StoryPrivacyMode::Nobody, // Fail closed on unknown policy
        }
    }

    fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.starts_with('{') {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
                if let Some(obj) = val.as_object() {
                    let mode = obj
                        .get("mode")
                        .and_then(|v| v.as_str())
                        .map(Self::parse_mode)
                        .unwrap_or(StoryPrivacyMode::Nobody);
                    let mut allow_user_ids = Vec::new();
                    for key in [
                        "allow_user_ids",
                        "allowed_user_ids",
                        "selected_user_ids",
                        "close_friend_ids",
                    ] {
                        if let Some(arr) = obj.get(key).and_then(|v| v.as_array()) {
                            for item in arr {
                                if let Some(id) = item.as_u64() {
                                    if !allow_user_ids.contains(&id) {
                                        allow_user_ids.push(id);
                                    }
                                }
                            }
                        }
                    }
                    let mut deny_user_ids = Vec::new();
                    for key in ["deny_user_ids", "excluded_user_ids"] {
                        if let Some(arr) = obj.get(key).and_then(|v| v.as_array()) {
                            for item in arr {
                                if let Some(id) = item.as_u64() {
                                    if !deny_user_ids.contains(&id) {
                                        deny_user_ids.push(id);
                                    }
                                }
                            }
                        }
                    }
                    return Self {
                        mode,
                        allow_user_ids,
                        deny_user_ids,
                    };
                }
            }
            return Self {
                mode: StoryPrivacyMode::Nobody,
                allow_user_ids: Vec::new(),
                deny_user_ids: Vec::new(),
            };
        }
        Self {
            mode: Self::parse_mode(trimmed),
            allow_user_ids: Vec::new(),
            deny_user_ids: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::moments_store::{
        ServerMomentPostInput, ServerMomentProfileUpsert, scoped_default_bot_actor_id,
    };
    use crate::db::schema::UserRecord;
    use fabushi_proto::fabushi_moments_contracts::{
        FabushiMomentAuthorKindDto, FabushiMomentMediaDto, FabushiMomentOriginDto,
    };

    fn seed_test_user(db: &ServerDatabase, uid: u64, username: &str) {
        let now_ms = chrono::Utc::now().timestamp_millis();
        db.create_user(&UserRecord {
            user_id: UserId(uid),
            username: Some(username.to_string()),
            phone: None,
            first_name: username.to_string(),
            last_name: None,
            bio: None,
            password_hash: Some("hash".to_string()),
            is_bot: false,
            is_verified: false,
            is_support: false,
            is_scam: false,
            is_fake: false,
            profile_photo_file_id: None,
            account_generation: 1,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        })
        .expect("seed user");
    }

    fn seed_media(db: &ServerDatabase, media_id: &str, uploader: UserId, chat_id: Option<ChatId>) {
        db.save_media_file(
            &MediaMetadataDto {
                media_id: media_id.to_string(),
                filename: format!("{media_id}.png"),
                mime_type: "image/png".to_string(),
                size_bytes: 128,
                sha256: media_id.to_string(),
                width: Some(640),
                height: Some(480),
                duration_seconds: None,
                waveform: None,
                thumbnail_data_url: None,
                is_voice: false,
                is_video_note: false,
                created_at_ms: chrono::Utc::now().timestamp_millis(),
            },
            uploader,
            chat_id,
        )
        .expect("save media");
    }

    #[test]
    fn user_can_access_media_allows_active_moments_photos_covers_and_avatars_only() {
        let db = ServerDatabase::open_in_memory().expect("open in-memory db");
        let alice = UserId(7101);
        let bob = UserId(7102);
        seed_test_user(&db, alice.0, "alice_acl");
        seed_test_user(&db, bob.0, "bob_acl");

        // Non-chat media uploaded by Alice.
        seed_media(&db, "moment_photo_1", alice, None);
        seed_media(&db, "moment_avatar_1", alice, None);
        seed_media(&db, "moment_cover_1", alice, None);
        seed_media(&db, "moment_prof_av_1", alice, None);
        seed_media(&db, "moment_bot_cover_1", alice, None);
        seed_media(&db, "private_unreferenced", alice, None);
        seed_media(&db, "moment_photo_10", alice, None);
        // Private chat media uploaded by Alice (must NEVER be exposed via Moments).
        seed_media(&db, "private_chat_photo", alice, Some(ChatId(88_001)));

        // Before referencing in Moments, Bob is denied all of Alice's uploads.
        assert!(db.user_can_access_media(alice, "moment_photo_1").unwrap());
        assert!(!db.user_can_access_media(bob, "moment_photo_1").unwrap());
        assert!(!db.user_can_access_media(bob, "moment_avatar_1").unwrap());
        assert!(!db.user_can_access_media(bob, "moment_cover_1").unwrap());
        assert!(!db.user_can_access_media(bob, "private_unreferenced").unwrap());

        // Alice publishes a Moment with a stream photo URL, author avatar, and a caption
        // mentioning another media_id (caption text must NOT grant ACL).
        let post = db
            .upsert_moment_post(&ServerMomentPostInput {
                id: Some("fpost_acl_1".to_string()),
                owner_user_id: alice.0 as i64,
                author_id: format!("user:{}", alice.0),
                author_kind: FabushiMomentAuthorKindDto::Human,
                author_name: "Alice".to_string(),
                author_bot_id: None,
                author_avatar_shape: None,
                author_avatar_color: None,
                author_avatar_url: Some("/api/v1/media/moment_avatar_1".to_string()),
                title: "ACL Test".to_string(),
                body: "Sharing a photo".to_string(),
                media: vec![
                    FabushiMomentMediaDto {
                        id: "m1".to_string(),
                        url: Some("/api/v1/media/stream/moment_photo_1".to_string()),
                        caption: Some("/api/v1/media/private_unreferenced".to_string()),
                        ..Default::default()
                    },
                    FabushiMomentMediaDto {
                        id: "m2".to_string(),
                        url: Some("/api/v1/media/stream/private_chat_photo".to_string()),
                        ..Default::default()
                    },
                ],
                tags: Vec::new(),
                source_origin: FabushiMomentOriginDto::Manual,
                created_at_ms: None,
                visibility: fabushi_proto::ContentVisibility::Public,
                moderation_status: "approved".to_string(),
                moderation_summary: None,
                moderation_model: None,
                moderation_sha256: None,
                ..Default::default()
            })
            .expect("publish moment");

        // Alice updates her human profile cover/avatar and her scoped 777_000 bot cover.
        db.upsert_moment_profile(
            &ServerMomentProfileUpsert {
                owner_user_id: alice.0 as i64,
                actor_id: format!("user:{}", alice.0),
                actor_kind: FabushiMomentAuthorKindDto::Human,
                display_name: "Alice".to_string(),
                bio: "Moments cover".to_string(),
                cover_image_url: Some("/api/v1/media/stream/moment_cover_1".to_string()),
                cover_preset: "cosmic_nebula".to_string(),
                avatar_shape: None,
                avatar_color: None,
                avatar_url: Some("/api/v1/media/moment_prof_av_1".to_string()),
                bot_id: None,
            },
            false,
        )
        .expect("upsert human profile");

        db.upsert_moment_profile(
            &ServerMomentProfileUpsert {
                owner_user_id: alice.0 as i64,
                actor_id: scoped_default_bot_actor_id(alice.0 as i64),
                actor_kind: FabushiMomentAuthorKindDto::Bot,
                display_name: "Fabushi AI".to_string(),
                bio: "Bot cover".to_string(),
                cover_image_url: Some("/api/v1/media/stream/moment_bot_cover_1".to_string()),
                cover_preset: "cosmic_nebula".to_string(),
                avatar_shape: None,
                avatar_color: None,
                avatar_url: None,
                bot_id: Some(777_000),
            },
            false,
        )
        .expect("upsert scoped default bot profile");

        // Bob CAN now read active Moment photos, author avatar, and profile covers/avatars.
        assert!(db.user_can_access_media(bob, "moment_photo_1").unwrap());
        assert!(db.user_can_access_media(bob, "moment_avatar_1").unwrap());
        assert!(db.user_can_access_media(bob, "moment_cover_1").unwrap());
        assert!(db.user_can_access_media(bob, "moment_prof_av_1").unwrap());
        assert!(db.user_can_access_media(bob, "moment_bot_cover_1").unwrap());

        // Bob is STILL denied unreferenced media, prefix-collision IDs, caption-only refs, and
        // private chat media.
        assert!(!db.user_can_access_media(bob, "private_unreferenced").unwrap());
        assert!(!db.user_can_access_media(bob, "moment_photo_10").unwrap());
        assert!(!db.user_can_access_media(bob, "private_chat_photo").unwrap());

        // Soft-deleting the Moment revokes Bob's access to the deleted post's photo & avatar.
        assert!(
            db.delete_moment_post(&post.id, alice.0 as i64, false)
                .expect("delete moment")
        );
        assert!(!db.user_can_access_media(bob, "moment_photo_1").unwrap());
        assert!(!db.user_can_access_media(bob, "moment_avatar_1").unwrap());
        // Profile cover remains accessible while still referenced by the active profile.
        assert!(db.user_can_access_media(bob, "moment_cover_1").unwrap());
    }
}
