//! Social Moments ("动态") domain models, actor identity, media attachments,
//! multi-actor likes, inline comments, profiles, and service input/filter DTOs.

use serde::{Deserialize, Serialize};

use crate::feed::types::{FeedActionKind, FeedPreviewCard, FeedSourceLink};

/// Default visual cover banner preset for Moments profiles without a custom cover image.
pub const DEFAULT_COVER_PRESET: &str = "cosmic_nebula";

/// Maximum body length (Unicode scalar values) accepted for a Moment post.
pub const MAX_MOMENT_BODY_CHARS: usize = 4_000;

/// Maximum optional headline length (Unicode scalar values) for a Moment post.
pub const MAX_MOMENT_TITLE_CHARS: usize = 200;

/// Maximum number of media attachments per Moment post (WeChat 9-grid limit).
pub const MAX_MOMENT_MEDIA_ITEMS: usize = 9;

/// Maximum number of topic tags attached to a Moment post.
pub const MAX_MOMENT_TAGS: usize = 12;

/// Maximum comment length (Unicode scalar values) on a Moment post.
pub const MAX_MOMENT_COMMENT_CHARS: usize = 1_500;

/// Deduplication window (10 minutes) for identical autonomous bot Moments by the same author.
pub const BOT_AUTONOMOUS_DEDUP_WINDOW_MS: i64 = 10 * 60 * 1_000;

/// Per-bot minimum cooldown (4 hours) between distinct autonomous Moments.
pub const BOT_AUTONOMOUS_COOLDOWN_MS: i64 = 4 * 60 * 60 * 1_000;

/// Global minimum spacing (45 minutes) across all bots so multiple bots never flood the timeline.
pub const BOT_AUTONOMOUS_GLOBAL_COOLDOWN_MS: i64 = 45 * 60 * 1_000;

/// Maximum autonomous Moments a single bot may publish within any rolling 24-hour window.
pub const BOT_AUTONOMOUS_DAILY_CAP_PER_BOT: usize = 2;

/// Maximum autonomous Moments across all bots combined within any rolling 24-hour window.
pub const BOT_AUTONOMOUS_DAILY_CAP_GLOBAL: usize = 5;

/// Semantic & topic deduplication lookback window (7 days) for autonomous bot Moments.
pub const BOT_AUTONOMOUS_SEMANTIC_DEDUP_WINDOW_MS: i64 = 7 * 24 * 60 * 60 * 1_000;

fn default_cover_preset() -> String {
    DEFAULT_COVER_PRESET.to_string()
}

fn default_true() -> bool {
    true
}

fn default_moments_limit() -> usize {
    50
}

/// Author category distinguishing Human users, AI Bots, and system Editorial briefings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedAuthorKind {
    Human,
    Bot,
    #[default]
    SystemEditorial,
}

impl FeedAuthorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Bot => "bot",
            Self::SystemEditorial => "system_editorial",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "human" | "user" => Self::Human,
            "bot" | "agent" => Self::Bot,
            _ => Self::SystemEditorial,
        }
    }
}

/// Provenance describing how a feed/moment post originated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedPostOrigin {
    Manual,
    BotAutonomous,
    BotUserRequested,
    #[default]
    EditorialCurated,
}

impl FeedPostOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::BotAutonomous => "bot_autonomous",
            Self::BotUserRequested => "bot_user_requested",
            Self::EditorialCurated => "editorial_curated",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "manual" | "user" => Self::Manual,
            "bot_autonomous" | "autonomous" | "autonomous_insight" => Self::BotAutonomous,
            "bot_user_requested" | "user_requested" => Self::BotUserRequested,
            _ => Self::EditorialCurated,
        }
    }
}

/// Image or media attachment embedded in a Moment post (up to 9 per post).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedMomentMedia {
    #[serde(default)]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

/// Single actor like record persisted in `feed_post_likes`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedMomentLike {
    pub post_id: String,
    pub actor_id: String,
    #[serde(default)]
    pub actor_kind: FeedAuthorKind,
    pub actor_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_avatar_shape: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_avatar_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_avatar_url: Option<String>,
    pub created_at_ms: i64,
}

/// Inline comment or reply persisted in `feed_post_comments`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedMomentComment {
    pub id: String,
    pub post_id: String,
    pub author_id: String,
    #[serde(default)]
    pub author_kind: FeedAuthorKind,
    pub author_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar_shape: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_comment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_author_name: Option<String>,
    pub body: String,
    pub created_at_ms: i64,
}

/// Per-actor Moments header profile (cover image/preset, bio, avatar metadata).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedMomentProfile {
    pub actor_id: String,
    #[serde(default)]
    pub actor_kind: FeedAuthorKind,
    pub display_name: String,
    #[serde(default)]
    pub bio: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_image_url: Option<String>,
    #[serde(default = "default_cover_preset")]
    pub cover_preset: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_shape: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<i64>,
    #[serde(default)]
    pub updated_at_ms: i64,
}

impl Default for FeedMomentProfile {
    fn default() -> Self {
        Self {
            actor_id: String::new(),
            actor_kind: FeedAuthorKind::Human,
            display_name: String::new(),
            bio: String::new(),
            cover_image_url: None,
            cover_preset: DEFAULT_COVER_PRESET.to_string(),
            avatar_shape: None,
            avatar_color: None,
            avatar_url: None,
            bot_id: None,
            updated_at_ms: 0,
        }
    }
}

/// Host-verified identity of the human user or AI bot acting on Moments.
/// Must NEVER be deserialized directly from untrusted LLM tool arguments.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MomentActorIdentity {
    pub actor_id: String,
    #[serde(default)]
    pub actor_kind: FeedAuthorKind,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_shape: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
}

impl MomentActorIdentity {
    /// Builds a canonical human actor identity (`actor_id = "user:<user_id>"`).
    pub fn human(user_id: u64, display_name: impl Into<String>) -> Self {
        Self {
            actor_id: format!("user:{user_id}"),
            actor_kind: FeedAuthorKind::Human,
            display_name: display_name.into(),
            bot_id: None,
            avatar_shape: None,
            avatar_color: None,
            avatar_url: None,
        }
    }

    /// Builds a canonical bot actor identity (`actor_id = "bot:<bot_id>"`).
    pub fn bot(bot_id: i64, display_name: impl Into<String>) -> Self {
        Self {
            actor_id: format!("bot:{bot_id}"),
            actor_kind: FeedAuthorKind::Bot,
            display_name: display_name.into(),
            bot_id: Some(bot_id),
            avatar_shape: None,
            avatar_color: None,
            avatar_url: None,
        }
    }

    /// Builds the system editorial author identity.
    pub fn system_editorial() -> Self {
        Self {
            actor_id: "system:fabushi".to_string(),
            actor_kind: FeedAuthorKind::SystemEditorial,
            display_name: "Fabushi".to_string(),
            bot_id: None,
            avatar_shape: None,
            avatar_color: None,
            avatar_url: None,
        }
    }
}

/// Input payload for publishing a social Moment post (human manual or bot autonomous/requested).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishMomentInput {
    pub author: MomentActorIdentity,
    #[serde(default)]
    pub title: Option<String>,
    pub body: String,
    #[serde(default)]
    pub media: Vec<FeedMomentMedia>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub source_links: Vec<FeedSourceLink>,
    #[serde(default)]
    pub preview_cards: Vec<FeedPreviewCard>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub why_shown: Option<String>,
    #[serde(default)]
    pub action_kind: FeedActionKind,
    #[serde(default)]
    pub action_label: Option<String>,
    #[serde(default)]
    pub action_prompt: Option<String>,
    #[serde(default, alias = "source_origin")]
    pub moment_origin: FeedPostOrigin,
}

impl Default for PublishMomentInput {
    fn default() -> Self {
        Self {
            author: MomentActorIdentity::default(),
            title: None,
            body: String::new(),
            media: Vec::new(),
            tags: Vec::new(),
            source_links: Vec::new(),
            preview_cards: Vec::new(),
            icon: None,
            category: None,
            why_shown: None,
            action_kind: FeedActionKind::Discuss,
            action_label: None,
            action_prompt: None,
            moment_origin: FeedPostOrigin::Manual,
        }
    }
}

/// Query filter for listing social Moments (global stream or per-actor / per-bot profile view).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MomentsListFilter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_bot_id: Option<i64>,
    #[serde(default = "default_true")]
    pub include_editorial: bool,
    #[serde(default = "default_moments_limit")]
    pub limit: usize,
}

impl Default for MomentsListFilter {
    fn default() -> Self {
        Self {
            author_id: None,
            author_bot_id: None,
            include_editorial: true,
            limit: 50,
        }
    }
}

/// Input payload for adding an inline comment or reply to a Moment post.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AddMomentCommentInput {
    pub post_id: String,
    pub author: MomentActorIdentity,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_comment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_author_name: Option<String>,
}
