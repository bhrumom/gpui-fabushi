//! State models, cover presets, identity resolution, and chronological date grouping
//! for the WeChat-Moments-style Fabushi Social Moments ("动态") workspace.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use chrono::{Datelike, Local};
use fabushi_harness::feed::{
    DEFAULT_COVER_PRESET, FeedAuthorKind, FeedMomentComment, FeedMomentProfile, FeedPost,
    MAX_MOMENT_TAGS, MomentActorIdentity,
};

/// How the user entered the Moments ("动态") surface.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum MomentsEntryContext {
    /// Global entry (left sidebar `动态` row / `+`, far-left `AppleAppSidebar` `动态` icon,
    /// or right-sidebar `动态` inside a non-bot chat). Defaults to the current human user
    /// with an explicit `切换身份 ▾` switcher across self and all Bots.
    #[default]
    Global,
    /// Per-Bot entry (right-sidebar `动态` tab inside a Bot chat). Immediately binds the
    /// cover header, avatar, display name, and posting/album actions to that specific Bot.
    Bot { chat_id: u64, bot_user_id: i64 },
}

/// Active screen within the Moments surface.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum MomentsSubView {
    /// Unified timeline displaying Moments from self, other users, Bots, and curated briefings.
    #[default]
    Feed,
    /// WeChat-style personal/bot chronological Profile Album (`今天` + camera tile, `DD MM月` groups).
    ProfileAlbum { actor_id: String },
}

/// Switchable Human or Bot identity resolved from live `AppShell` session + `FabushiBotHost` data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MomentsIdentityOption {
    pub actor_id: String,
    pub actor_kind: FeedAuthorKind,
    pub display_name: String,
    pub bio: String,
    pub bot_id: Option<i64>,
    pub chat_id: Option<u64>,
    pub avatar_seed: String,
    pub avatar_shape: Option<String>,
    pub avatar_color: Option<String>,
    pub avatar_url: Option<String>,
}

impl MomentsIdentityOption {
    pub fn is_bot(&self) -> bool {
        self.actor_kind == FeedAuthorKind::Bot
    }

    pub fn to_moment_actor_identity(&self) -> MomentActorIdentity {
        MomentActorIdentity {
            actor_id: self.actor_id.clone(),
            actor_kind: self.actor_kind,
            display_name: self.display_name.clone(),
            bot_id: self.bot_id,
            avatar_shape: self.avatar_shape.clone(),
            avatar_color: self.avatar_color.clone(),
            avatar_url: self.avatar_url.clone(),
        }
    }

    pub fn fallback_human(is_zh: bool) -> Self {
        Self {
            actor_id: "user:0".to_string(),
            actor_kind: FeedAuthorKind::Human,
            display_name: if is_zh {
                "我".to_string()
            } else {
                "Me".to_string()
            },
            bio: String::new(),
            bot_id: None,
            chat_id: None,
            avatar_seed: "user:0".to_string(),
            avatar_shape: None,
            avatar_color: Some("#3B82F6".to_string()),
            avatar_url: None,
        }
    }
}

/// Staged local image attachment in the Moments composer (max 9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MomentDraftMediaItem {
    pub local_path: String,
    pub filename: String,
    pub mime_type: String,
}

/// Curated atmospheric dark cover banner preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MomentCoverPreset {
    pub id: &'static str,
    pub label_zh: &'static str,
    pub label_en: &'static str,
    pub base_hex: u32,
    pub mid_hex: u32,
    pub glow_a_hex: u32,
    pub glow_b_hex: u32,
    pub accent_hex: u32,
}

/// Curated WeChat-inspired dark cover banner themes (`cosmic_nebula` is the default).
pub const MOMENT_COVER_PRESETS: [MomentCoverPreset; 5] = [
    MomentCoverPreset {
        id: DEFAULT_COVER_PRESET,
        label_zh: "深空星云",
        label_en: "Cosmic Nebula",
        base_hex: 0x060A16,
        mid_hex: 0x0E1B36,
        glow_a_hex: 0x264B8A,
        glow_b_hex: 0x4C2D73,
        accent_hex: 0x7EB8FF,
    },
    MomentCoverPreset {
        id: "aurora_night",
        label_zh: "极光夜色",
        label_en: "Aurora Night",
        base_hex: 0x051218,
        mid_hex: 0x0B2630,
        glow_a_hex: 0x166A6B,
        glow_b_hex: 0x22497A,
        accent_hex: 0x67E8D2,
    },
    MomentCoverPreset {
        id: "dusk_horizon",
        label_zh: "暮色地平线",
        label_en: "Dusk Horizon",
        base_hex: 0x120D1D,
        mid_hex: 0x261834,
        glow_a_hex: 0x7A385C,
        glow_b_hex: 0xB5683B,
        accent_hex: 0xF5B584,
    },
    MomentCoverPreset {
        id: "obsidian_grid",
        label_zh: "黑曜极简",
        label_en: "Obsidian Minimal",
        base_hex: 0x0D0F14,
        mid_hex: 0x181C24,
        glow_a_hex: 0x2D3546,
        glow_b_hex: 0x232938,
        accent_hex: 0x94A3B8,
    },
    MomentCoverPreset {
        id: "forest_mist",
        label_zh: "林间晨雾",
        label_en: "Forest Mist",
        base_hex: 0x081411,
        mid_hex: 0x112722,
        glow_a_hex: 0x215246,
        glow_b_hex: 0x2E4B3E,
        accent_hex: 0x86D4B8,
    },
];

pub fn resolve_cover_preset(id: &str) -> &'static MomentCoverPreset {
    let trimmed = id.trim();
    MOMENT_COVER_PRESETS
        .iter()
        .find(|p| p.id.eq_ignore_ascii_case(trimmed))
        .unwrap_or(&MOMENT_COVER_PRESETS[0])
}

/// Chronological local-date group rendered in the WeChat Profile Album view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MomentAlbumDateGroup {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub is_today: bool,
    pub is_yesterday: bool,
    pub post_indices: Vec<usize>,
}

/// Complete client-side UI state for the WeChat-Moments-style `动态` surface.
#[derive(Debug, Clone, Default)]
pub struct MomentsUiState {
    pub entry_context: MomentsEntryContext,
    pub sub_view: MomentsSubView,
    pub human_identity: Option<MomentsIdentityOption>,
    pub identities: Vec<MomentsIdentityOption>,
    pub active_identity_id: String,
    pub bound_bot_identity: Option<MomentsIdentityOption>,
    pub posts: Vec<FeedPost>,
    pub profiles: HashMap<String, FeedMomentProfile>,
    pub composer_open: bool,
    pub composer_body_draft: String,
    pub composer_tags_draft: String,
    pub composer_media: Vec<MomentDraftMediaItem>,
    pub composer_error: Option<String>,
    pub commenting_post_id: Option<String>,
    pub comment_reply_to_id: Option<String>,
    pub comment_reply_to_name: Option<String>,
    pub comment_draft: String,
    pub action_popover_post_id: Option<String>,
    pub identity_switcher_open: bool,
    pub cover_picker_open: bool,
    pub editing_bio: bool,
    pub bio_draft: String,
    pub expanded_body_post_ids: HashSet<String>,
    pub expanded_comments_post_ids: HashSet<String>,
    pub expanded_album_post_id: Option<String>,
    pub is_syncing: bool,
    pub last_sync_ms: i64,
    pub sync_error: Option<String>,
    pub prefetching_media_ids: HashSet<String>,
}

impl MomentsUiState {
    /// Returns the currently acting identity (bound Bot in Per-Bot docked mode, or the
    /// selected identity in Global mode defaulting to the current human user).
    pub fn active_identity(&self, is_zh: bool) -> MomentsIdentityOption {
        if let MomentsEntryContext::Bot { bot_user_id, .. } = self.entry_context {
            if let Some(ref bound) = self.bound_bot_identity {
                return bound.clone();
            }
            let target_id = format!("bot:{bot_user_id}");
            if let Some(found) = self
                .identities
                .iter()
                .find(|id| id.actor_id == target_id || id.bot_id == Some(bot_user_id))
            {
                return found.clone();
            }
        }
        if !self.active_identity_id.trim().is_empty() {
            if let Some(found) = self
                .identities
                .iter()
                .find(|id| id.actor_id == self.active_identity_id)
            {
                return found.clone();
            }
        }
        if let Some(ref human) = self.human_identity {
            return human.clone();
        }
        if let Some(first) = self.identities.first() {
            return first.clone();
        }
        MomentsIdentityOption::fallback_human(is_zh)
    }

    /// Returns the actor displayed in the top cover banner + overlapping avatar seam.
    pub fn header_actor(&self, is_zh: bool) -> MomentsIdentityOption {
        match &self.sub_view {
            MomentsSubView::Feed => self.active_identity(is_zh),
            MomentsSubView::ProfileAlbum { actor_id } => self.resolve_actor(actor_id, is_zh),
        }
    }

    /// Resolves any actor ID (`user:<uid>`, `bot:<bid>`, `system:fabushi`, etc.) into a renderable identity.
    pub fn resolve_actor(&self, actor_id: &str, is_zh: bool) -> MomentsIdentityOption {
        let trimmed = actor_id.trim();
        if let Some(ref bound) = self.bound_bot_identity {
            if bound.actor_id == trimmed {
                return bound.clone();
            }
        }
        if let Some(found) = self.identities.iter().find(|id| id.actor_id == trimmed) {
            return found.clone();
        }
        if let Some(ref human) = self.human_identity {
            if human.actor_id == trimmed {
                return human.clone();
            }
        }
        if let Some(prof) = self.profiles.get(trimmed) {
            return MomentsIdentityOption {
                actor_id: prof.actor_id.clone(),
                actor_kind: prof.actor_kind,
                display_name: prof.display_name.clone(),
                bio: prof.bio.clone(),
                bot_id: prof.bot_id,
                chat_id: None,
                avatar_seed: prof
                    .bot_id
                    .map(|id| format!("bot-{id}"))
                    .unwrap_or_else(|| prof.actor_id.clone()),
                avatar_shape: prof.avatar_shape.clone(),
                avatar_color: prof.avatar_color.clone(),
                avatar_url: prof.avatar_url.clone(),
            };
        }
        // Fallback: inspect posts, likes, and comments to hydrate remote humans/bots seamlessly.
        for post in &self.posts {
            if is_actor_post(post, trimmed) {
                let name = if !post.author_name.trim().is_empty() {
                    post.author_name.clone()
                } else {
                    trimmed.to_string()
                };
                return MomentsIdentityOption {
                    actor_id: post
                        .author_id
                        .clone()
                        .unwrap_or_else(|| trimmed.to_string()),
                    actor_kind: post.author_kind,
                    display_name: name,
                    bio: String::new(),
                    bot_id: post.author_bot_id,
                    chat_id: None,
                    avatar_seed: post
                        .author_bot_id
                        .map(|id| format!("bot-{id}"))
                        .unwrap_or_else(|| trimmed.to_string()),
                    avatar_shape: post.author_avatar_shape.clone(),
                    avatar_color: post.author_avatar_color.clone(),
                    avatar_url: post.author_avatar_url.clone(),
                };
            }
            for like in &post.likes {
                if like.actor_id == trimmed {
                    return MomentsIdentityOption {
                        actor_id: like.actor_id.clone(),
                        actor_kind: like.actor_kind,
                        display_name: like.actor_name.clone(),
                        bio: String::new(),
                        bot_id: parse_bot_id_from_actor_id(&like.actor_id),
                        chat_id: None,
                        avatar_seed: like.actor_id.clone(),
                        avatar_shape: like.actor_avatar_shape.clone(),
                        avatar_color: like.actor_avatar_color.clone(),
                        avatar_url: like.actor_avatar_url.clone(),
                    };
                }
            }
            for cmt in &post.comments {
                if cmt.author_id == trimmed {
                    return MomentsIdentityOption {
                        actor_id: cmt.author_id.clone(),
                        actor_kind: cmt.author_kind,
                        display_name: cmt.author_name.clone(),
                        bio: String::new(),
                        bot_id: parse_bot_id_from_actor_id(&cmt.author_id),
                        chat_id: None,
                        avatar_seed: cmt.author_id.clone(),
                        avatar_shape: cmt.author_avatar_shape.clone(),
                        avatar_color: cmt.author_avatar_color.clone(),
                        avatar_url: cmt.author_avatar_url.clone(),
                    };
                }
            }
        }
        if trimmed == "system:fabushi" {
            return MomentsIdentityOption {
                actor_id: "system:fabushi".to_string(),
                actor_kind: FeedAuthorKind::SystemEditorial,
                display_name: "Fabushi".to_string(),
                bio: if is_zh {
                    "个人精选与智能动态".to_string()
                } else {
                    "Personal briefings & insights".to_string()
                },
                bot_id: None,
                chat_id: None,
                avatar_seed: "system:fabushi".to_string(),
                avatar_shape: None,
                avatar_color: None,
                avatar_url: None,
            };
        }
        let kind = if trimmed.starts_with("bot:") {
            FeedAuthorKind::Bot
        } else {
            FeedAuthorKind::Human
        };
        MomentsIdentityOption {
            actor_id: trimmed.to_string(),
            actor_kind: kind,
            display_name: trimmed.to_string(),
            bio: String::new(),
            bot_id: parse_bot_id_from_actor_id(trimmed),
            chat_id: None,
            avatar_seed: trimmed.to_string(),
            avatar_shape: None,
            avatar_color: None,
            avatar_url: None,
        }
    }

    pub fn profile_for_actor(&self, actor_id: &str) -> Option<&FeedMomentProfile> {
        self.profiles.get(actor_id.trim())
    }

    pub fn cover_preset_for_actor(&self, actor_id: &str) -> &'static MomentCoverPreset {
        let preset_id = self
            .profile_for_actor(actor_id)
            .map(|p| p.cover_preset.as_str())
            .unwrap_or(DEFAULT_COVER_PRESET);
        resolve_cover_preset(preset_id)
    }

    pub fn cover_image_url_for_actor(&self, actor_id: &str) -> Option<&str> {
        self.profile_for_actor(actor_id)
            .and_then(|p| p.cover_image_url.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    pub fn bio_for_actor(&self, actor_id: &str, fallback_bio: &str) -> String {
        if let Some(prof) = self.profile_for_actor(actor_id) {
            if !prof.bio.trim().is_empty() {
                return prof.bio.clone();
            }
        }
        fallback_bio.trim().to_string()
    }

    /// Returns `true` if the current local user controls `actor_id` (self or one of their Bots).
    pub fn is_controlled_actor(&self, actor_id: &str) -> bool {
        let trimmed = actor_id.trim();
        if trimmed.is_empty() {
            return false;
        }
        if self
            .human_identity
            .as_ref()
            .is_some_and(|h| h.actor_id == trimmed)
        {
            return true;
        }
        if self
            .bound_bot_identity
            .as_ref()
            .is_some_and(|b| b.actor_id == trimmed)
        {
            return true;
        }
        self.identities.iter().any(|id| id.actor_id == trimmed)
    }

    pub fn can_delete_post(&self, post: &FeedPost) -> bool {
        match post.author_id.as_deref().map(str::trim) {
            Some(aid) if !aid.is_empty() => {
                self.is_controlled_actor(aid)
                    || aid == "system:fabushi"
                    || post.author_kind == FeedAuthorKind::SystemEditorial
            }
            _ => true,
        }
    }

    pub fn can_delete_comment(&self, post: &FeedPost, comment: &FeedMomentComment) -> bool {
        self.is_controlled_actor(&comment.author_id) || self.can_delete_post(post)
    }

    pub fn is_post_liked_by(&self, post: &FeedPost, actor_id: &str) -> bool {
        if post.likes.iter().any(|l| l.actor_id == actor_id) {
            return true;
        }
        // Backward compatibility with legacy boolean `is_liked` for human actor.
        let is_human = self
            .human_identity
            .as_ref()
            .is_some_and(|h| h.actor_id == actor_id)
            || actor_id.starts_with("user:");
        is_human && post.is_liked && post.likes.is_empty()
    }

    /// Dismisses transient popovers cleanly.
    pub fn close_transient_popovers(&mut self) -> bool {
        let mut changed = false;
        if self.identity_switcher_open {
            self.identity_switcher_open = false;
            changed = true;
        }
        if self.cover_picker_open {
            self.cover_picker_open = false;
            changed = true;
        }
        if self.action_popover_post_id.take().is_some() {
            changed = true;
        }
        changed
    }
}

pub fn parse_bot_id_from_actor_id(actor_id: &str) -> Option<i64> {
    actor_id
        .trim()
        .strip_prefix("bot:")
        .and_then(|rest| rest.parse::<i64>().ok())
        .filter(|&id| id > 0)
}

/// Canonical actor ID for a `FeedPost`, synthesizing `bot:<id>` or `system:fabushi` when absent.
pub fn effective_post_author_id(post: &FeedPost) -> String {
    if let Some(ref aid) = post.author_id {
        let trimmed = aid.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Some(bid) = post.author_bot_id {
        if bid > 0 {
            return format!("bot:{bid}");
        }
    }
    match post.author_kind {
        FeedAuthorKind::SystemEditorial => "system:fabushi".to_string(),
        FeedAuthorKind::Bot => "bot:0".to_string(),
        FeedAuthorKind::Human => "user:0".to_string(),
    }
}

/// Returns `true` if `post` was authored by `actor_id`.
pub fn is_actor_post(post: &FeedPost, actor_id: &str) -> bool {
    let target = actor_id.trim();
    if target.is_empty() {
        return false;
    }
    if effective_post_author_id(post) == target {
        return true;
    }
    if let Some(bid) = parse_bot_id_from_actor_id(target) {
        if post.author_bot_id == Some(bid) {
            return true;
        }
    }
    false
}

/// Groups an actor's posts into reverse-chronological local calendar date buckets for the Profile Album.
pub fn group_album_posts_by_date(
    posts: &[FeedPost],
    actor_id: &str,
    now_ms: i64,
) -> Vec<MomentAlbumDateGroup> {
    let now_local = chrono::DateTime::from_timestamp_millis(now_ms)
        .map(|dt| dt.with_timezone(&Local))
        .unwrap_or_else(Local::now);
    let today_date = now_local.date_naive();
    let yesterday_date = today_date.pred_opt();

    let mut matched: Vec<(usize, i64)> = posts
        .iter()
        .enumerate()
        .filter(|(_, p)| !p.dismissed && is_actor_post(p, actor_id))
        .map(|(idx, p)| (idx, p.created_at_ms))
        .collect();
    matched.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut groups: Vec<MomentAlbumDateGroup> = Vec::new();
    for (idx, created_at_ms) in matched {
        let dt = chrono::DateTime::from_timestamp_millis(created_at_ms)
            .map(|d| d.with_timezone(&Local))
            .unwrap_or(now_local);
        let date = dt.date_naive();
        let (year, month, day) = (date.year(), date.month(), date.day());
        if let Some(last) = groups.last_mut() {
            if last.year == year && last.month == month && last.day == day {
                last.post_indices.push(idx);
                continue;
            }
        }
        groups.push(MomentAlbumDateGroup {
            year,
            month,
            day,
            is_today: date == today_date,
            is_yesterday: yesterday_date.is_some_and(|y| y == date),
            post_indices: vec![idx],
        });
    }
    groups
}

/// Parses space/comma/Chinese-comma separated `#tag` tokens cleanly.
pub fn parse_tags_input(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for token in raw.split(|c: char| {
        c.is_whitespace() || c == ',' || c == '，' || c == ';' || c == '；' || c == '、'
    }) {
        let cleaned = token.trim().trim_start_matches('#').trim();
        if cleaned.is_empty() {
            continue;
        }
        let clipped: String = cleaned.chars().take(40).collect();
        let key = clipped.to_lowercase();
        if seen.insert(key) {
            out.push(clipped);
            if out.len() >= MAX_MOMENT_TAGS {
                break;
            }
        }
    }
    out
}

/// Checks whether a local filesystem path is a supported image for Moments upload/display.
pub fn guess_image_mime(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        "bmp" => Some("image/bmp"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bot_entry_context_binds_active_identity_to_bot_while_global_defaults_to_human() {
        let human = MomentsIdentityOption {
            actor_id: "user:42".into(),
            actor_kind: FeedAuthorKind::Human,
            display_name: "Alice".into(),
            bio: "Builder".into(),
            bot_id: None,
            chat_id: None,
            avatar_seed: "user:42".into(),
            avatar_shape: None,
            avatar_color: None,
            avatar_url: None,
        };
        let bot = MomentsIdentityOption {
            actor_id: "bot:9001".into(),
            actor_kind: FeedAuthorKind::Bot,
            display_name: "Nexo".into(),
            bio: "Rust engineer".into(),
            bot_id: Some(9001),
            chat_id: Some(77),
            avatar_seed: "nexo-agent".into(),
            avatar_shape: Some("plush:nexo".into()),
            avatar_color: Some("blue".into()),
            avatar_url: None,
        };

        let mut st = MomentsUiState {
            entry_context: MomentsEntryContext::Global,
            human_identity: Some(human.clone()),
            identities: vec![human.clone(), bot.clone()],
            active_identity_id: "user:42".into(),
            ..Default::default()
        };
        assert_eq!(st.active_identity(true).actor_id, "user:42");

        // Switch identity in Global mode
        st.active_identity_id = "bot:9001".into();
        assert_eq!(st.active_identity(true).actor_id, "bot:9001");

        // Per-Bot docked context always binds to the active chat's bot
        st.active_identity_id = "user:42".into();
        st.entry_context = MomentsEntryContext::Bot {
            chat_id: 77,
            bot_user_id: 9001,
        };
        st.bound_bot_identity = Some(bot.clone());
        assert_eq!(st.active_identity(true).actor_id, "bot:9001");
        assert_eq!(st.header_actor(true).display_name, "Nexo");
    }

    #[test]
    fn group_album_posts_filters_by_actor_and_groups_dates_chronologically() {
        let now_ms = 1_730_710_000_000i64; // 2024-11-04
        let day_ms = 86_400_000i64;
        let posts = vec![
            FeedPost {
                id: "p1".into(),
                author_id: Some("bot:9".into()),
                author_bot_id: Some(9),
                created_at_ms: now_ms - 10_000,
                ..Default::default()
            },
            FeedPost {
                id: "p2".into(),
                author_id: Some("user:1".into()),
                created_at_ms: now_ms - 5_000,
                ..Default::default()
            },
            FeedPost {
                id: "p3".into(),
                author_id: Some("bot:9".into()),
                author_bot_id: Some(9),
                created_at_ms: now_ms - 2 * day_ms,
                ..Default::default()
            },
        ];
        let groups = group_album_posts_by_date(&posts, "bot:9", now_ms);
        assert_eq!(groups.len(), 2);
        assert!(groups[0].is_today);
        assert_eq!(groups[0].post_indices, vec![0]);
        assert!(!groups[1].is_today);
        assert_eq!(groups[1].post_indices, vec![2]);
    }

    #[test]
    fn parse_tags_input_strips_hashes_and_deduplicates() {
        let parsed = parse_tags_input("#Rust, #SQLite，gpui #rust  #动态");
        assert_eq!(parsed, vec!["Rust", "SQLite", "gpui", "动态"]);
    }
}
