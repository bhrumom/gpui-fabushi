//! Data models, input DTOs, events, and error types for Fabushi Proactive Intelligence Feed v2
//! (`fabushi_harness::feed`).

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::feed::cards::{FeedAttachmentCard, FeedIconKind, FeedSeverity, FeedSignalKind};
use crate::feed::signals::FeedSignalItem;

/// Legacy v1 default brief kept for non-destructive migration & default-brief detection.
pub const LEGACY_DEFAULT_FEED_BRIEF: &str = "Make me a feed about my interests. Keep the tone clear and direct. Ensure it is quick to skim. Try to avoid clickbait.";

/// Default user-editable proactive feed brief seeded on fresh v6 databases.
pub const DEFAULT_FEED_BRIEF: &str = "Track concrete upcoming deadlines & expirations, failed workflows or pending approvals/checkpoints, connector auth or policy changes, and verified updates on my active projects and chosen topics. Stay silent when there is no concrete signal—never generate generic communication tips or filler.";

/// Threshold separating the usefulness-ranked recent bucket from older reverse-chronological posts (72 hours).
pub const RECENT_WINDOW_MS: i64 = 72 * 60 * 60 * 1000;

/// Stable durable job identifier inside [`crate::scheduler::FabushiScheduler`].
pub const FEED_SCHEDULER_JOB_ID: &str = "fabushi.feed.autonomous_editorial";

/// Primary CTA style rendered on a feed post.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedActionKind {
    #[default]
    Discuss,
    StartNow,
}

impl FeedActionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Discuss => "discuss",
            Self::StartNow => "start_now",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "start_now" | "start" | "act" | "action" => Self::StartNow,
            _ => Self::Discuss,
        }
    }

    pub fn default_label(self) -> &'static str {
        match self {
            Self::Discuss => "讨论",
            Self::StartNow => "立即开始",
        }
    }
}

/// Origin trigger that initiated a feed post or generation run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedTriggerKind {
    ScheduledMorning,
    ScheduledEvening,
    BriefChanged,
    #[default]
    OnDemand,
    AgentCreated,
    UserCreated,
    EngagementNudge,
}

impl FeedTriggerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ScheduledMorning => "scheduled_morning",
            Self::ScheduledEvening => "scheduled_evening",
            Self::BriefChanged => "brief_changed",
            Self::OnDemand => "on_demand",
            Self::AgentCreated => "agent_created",
            Self::UserCreated => "user_created",
            Self::EngagementNudge => "engagement_nudge",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "scheduled_morning" => Self::ScheduledMorning,
            "scheduled_evening" => Self::ScheduledEvening,
            "brief_changed" => Self::BriefChanged,
            "agent_created" => Self::AgentCreated,
            "user_created" => Self::UserCreated,
            "engagement_nudge" => Self::EngagementNudge,
            _ => Self::OnDemand,
        }
    }
}

/// User engagement signal persisted in `feed_engagements` and distilled into taste.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedEngagementKind {
    Like,
    Unlike,
    Bookmark,
    Unbookmark,
    Repost,
    Unrepost,
    Delete,
    Dismiss,
    Discuss,
    Act,
    Read,
    Unread,
}

impl FeedEngagementKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Like => "like",
            Self::Unlike => "unlike",
            Self::Bookmark => "bookmark",
            Self::Unbookmark => "unbookmark",
            Self::Repost => "repost",
            Self::Unrepost => "unrepost",
            Self::Delete => "delete",
            Self::Dismiss => "dismiss",
            Self::Discuss => "discuss",
            Self::Act => "act",
            Self::Read => "read",
            Self::Unread => "unread",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "like" => Self::Like,
            "unlike" => Self::Unlike,
            "bookmark" => Self::Bookmark,
            "unbookmark" => Self::Unbookmark,
            "repost" => Self::Repost,
            "unrepost" => Self::Unrepost,
            "delete" => Self::Delete,
            "dismiss" => Self::Dismiss,
            "discuss" => Self::Discuss,
            "act" => Self::Act,
            "unread" => Self::Unread,
            _ => Self::Read,
        }
    }
}

/// Fine-grained lifecycle stage reported silently while generating a feed post.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedGenerationStage {
    GatheringContext,
    Synthesizing,
    Saving,
}

impl FeedGenerationStage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::GatheringContext => "gathering_context",
            Self::Synthesizing => "synthesizing",
            Self::Saving => "saving",
        }
    }
}

/// Real-time silent feed broadcast events (never push notifications or chat spam).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FeedEvent {
    PostsChanged {
        reason: String,
        post_id: Option<String>,
    },
    PostDismissed {
        post_id: String,
    },
    BriefUpdated {
        revision: i64,
        triggered_generation: bool,
    },
    TasteUpdated {
        activity_score: f64,
    },
    ScheduleUpdated {
        next_run_at_ms: Option<i64>,
        last_status: String,
    },
    GenerationStarted {
        trigger: FeedTriggerKind,
    },
    GenerationProgress {
        trigger: FeedTriggerKind,
        stage: FeedGenerationStage,
    },
    GenerationFailed {
        trigger: FeedTriggerKind,
        unavailable: bool,
        message: String,
    },
}

/// Honest errors emitted by a [`super::generator::FeedGenerationDriver`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FeedDriverError {
    #[error("feed LLM provider unavailable: {0}")]
    Unavailable(String),
    #[error("feed generation failed: {0}")]
    Failed(String),
}

/// Errors produced by [`super::FabushiFeedService`] and [`super::store::FeedStore`].
#[derive(Debug, Error)]
pub enum FeedError {
    #[error("storage error: {0}")]
    Storage(#[from] crate::storage::StorageError),
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("JSON error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("scheduler error: {0}")]
    Scheduler(#[from] crate::scheduler::SchedulerError),
    #[error("generation driver error: {0}")]
    Driver(#[from] FeedDriverError),
    #[error("feed item not found: {0}")]
    NotFound(String),
    #[error("invalid feed argument: {0}")]
    InvalidArgument(String),
    #[error("autonomous moment rejected by quality gate: {0}")]
    QualityRejected(String),
    #[error("autonomous moment skipped by rate limit or duplicate guard: {0}")]
    RateLimited(String),
}

/// Grounded external HTTP(S) or allowlisted `fabushi://` link attached to a feed post.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedSourceLink {
    #[serde(default, alias = "title")]
    pub label: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub domain: String,
}

/// Rich web preview card attached to a feed post (1 card = hero card; 2+ = 2-up thumbnails).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedPreviewCard {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub excerpt: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub site_name: String,
    #[serde(default)]
    pub domain: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,
}

/// Authoritative Bot author identity attached to an editorial feed post or generation driver.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedAuthorIdentity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_shape: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
}

/// Canonical proactive editorial feed & Social Moments post persisted in `feed_posts`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedPost {
    pub id: String,
    pub title: String,
    pub body: String,
    pub icon: String,
    pub category: String,
    pub why_shown: String,
    #[serde(default)]
    pub source_links: Vec<FeedSourceLink>,
    #[serde(default)]
    pub preview_cards: Vec<FeedPreviewCard>,
    pub action_kind: FeedActionKind,
    pub action_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_at_ms: Option<i64>,
    pub is_read: bool,
    pub is_liked: bool,
    #[serde(default)]
    pub is_bookmarked: bool,
    #[serde(default)]
    pub is_reposted: bool,
    #[serde(default)]
    pub like_count: u32,
    #[serde(default)]
    pub reply_count: u32,
    #[serde(default)]
    pub repost_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_rank: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_id: Option<String>,
    #[serde(default)]
    pub author_kind: crate::feed::moments_types::FeedAuthorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_bot_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_agent_id: Option<String>,
    pub author_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar_shape: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar_url: Option<String>,
    #[serde(default)]
    pub media: Vec<crate::feed::moments_types::FeedMomentMedia>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub moment_origin: crate::feed::moments_types::FeedPostOrigin,
    #[serde(default)]
    pub likes: Vec<crate::feed::moments_types::FeedMomentLike>,
    #[serde(default)]
    pub comments: Vec<crate::feed::moments_types::FeedMomentComment>,
    pub trigger_kind: FeedTriggerKind,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_at_ms: Option<i64>,
    #[serde(default)]
    pub signal_kind: FeedSignalKind,
    #[serde(default)]
    pub severity: FeedSeverity,
    #[serde(default)]
    pub icon_kind: FeedIconKind,
    #[serde(default)]
    pub attachment_cards: Vec<FeedAttachmentCard>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedup_key: Option<String>,
    #[serde(default)]
    pub dismissed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_chat_hint: Option<String>,
}

/// Ranked post wrapper emitted by [`super::ranking::rank_posts`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedRankedItem {
    pub post: FeedPost,
    pub usefulness_score: f64,
    pub is_recent_bucket: bool,
}

/// Editable editorial feed brief persisted in `feed_brief`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedBrief {
    pub id: String,
    pub brief_text: String,
    pub updated_at_ms: i64,
    pub updated_by: String,
    pub revision: i64,
}

/// Result of calling `update_brief`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedBriefUpdateResult {
    pub brief: FeedBrief,
    pub changed: bool,
    pub triggered_generation: bool,
}

/// Individual engagement row persisted in `feed_engagements`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedEngagement {
    pub id: String,
    pub post_id: String,
    pub kind: FeedEngagementKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub created_at_ms: i64,
}

/// Compact distilled user taste profile (generator reads this summary, NEVER raw chat logs).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedTasteProfile {
    pub id: String,
    pub summary_text: String,
    #[serde(default)]
    pub preferred_topics: Vec<String>,
    #[serde(default)]
    pub avoid_topics: Vec<String>,
    #[serde(default)]
    pub reaction_signals: Vec<String>,
    #[serde(default)]
    pub main_chat_signals: Vec<String>,
    pub activity_score: f64,
    pub updated_at_ms: i64,
}

/// Autonomous local scheduler status persisted in `feed_schedule_state`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedScheduleState {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at_ms: Option<i64>,
    pub last_window: String,
    pub last_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub consecutive_empty: i64,
    pub activity_score: f64,
    pub runs_today: i64,
    pub updated_at_ms: i64,
}

/// Turn metadata passed from Desktop/Agent when a conversation turn completes.
/// Side chats, threads, forum topics, and group rooms are strictly ignored.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FeedMainChatTurn {
    pub session_id: String,
    pub user_message: String,
    #[serde(default)]
    pub assistant_reply: Option<String>,
    #[serde(default)]
    pub is_side_chat: bool,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub topic_id: Option<i64>,
    #[serde(default)]
    pub is_group_room: bool,
    pub occurred_at_ms: i64,
    #[serde(default)]
    pub thread_title: Option<String>,
    #[serde(default)]
    pub bot_id: Option<String>,
}

impl FeedMainChatTurn {
    /// Returns `true` strictly for 1:1 main chat turns (excludes side chats, threads, topics, and group rooms).
    pub fn is_eligible_main_chat(&self) -> bool {
        if self.is_side_chat
            || self.thread_id.as_deref().is_some_and(|s| !s.trim().is_empty())
            || self.topic_id.is_some()
            || self.is_group_room
        {
            return false;
        }
        let sid = self.session_id.trim();
        if sid.starts_with("group:") || sid.contains(":thread:") || sid.contains(":side:") {
            return false;
        }
        !self.user_message.trim().is_empty()
    }
}

/// Input payload for creating a feed post directly (user or agent).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateFeedPostInput {
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub why_shown: Option<String>,
    #[serde(default)]
    pub source_links: Vec<FeedSourceLink>,
    #[serde(default)]
    pub preview_cards: Vec<FeedPreviewCard>,
    #[serde(default)]
    pub action_kind: FeedActionKind,
    #[serde(default)]
    pub action_label: Option<String>,
    #[serde(default)]
    pub action_prompt: Option<String>,
    #[serde(default)]
    pub deadline_at_ms: Option<i64>,
    #[serde(default)]
    pub author_bot_id: Option<i64>,
    #[serde(default)]
    pub author_agent_id: Option<String>,
    #[serde(default)]
    pub author_name: Option<String>,
    #[serde(default)]
    pub author_handle: Option<String>,
    #[serde(default)]
    pub author_avatar_shape: Option<String>,
    #[serde(default)]
    pub author_avatar_color: Option<String>,
    #[serde(default)]
    pub author_avatar_url: Option<String>,
    #[serde(default)]
    pub trigger_kind: Option<FeedTriggerKind>,
    #[serde(default)]
    pub manual_rank: Option<i64>,
    #[serde(default)]
    pub signal_kind: Option<FeedSignalKind>,
    #[serde(default)]
    pub severity: Option<FeedSeverity>,
    #[serde(default)]
    pub icon_kind: Option<FeedIconKind>,
    #[serde(default)]
    pub attachment_cards: Vec<FeedAttachmentCard>,
    #[serde(default)]
    pub source_origin: Option<String>,
    #[serde(default)]
    pub dedup_key: Option<String>,
    #[serde(default)]
    pub dismissed: bool,
    #[serde(default)]
    pub target_chat_hint: Option<String>,
}

/// Contract alias for [`CreateFeedPostInput`].
pub type FeedPostCreate = CreateFeedPostInput;

/// Partial update patch for editing an existing feed post.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateFeedPostPatch {
    pub title: Option<String>,
    pub body: Option<String>,
    pub icon: Option<String>,
    pub category: Option<String>,
    pub why_shown: Option<String>,
    pub source_links: Option<Vec<FeedSourceLink>>,
    pub preview_cards: Option<Vec<FeedPreviewCard>>,
    pub action_kind: Option<FeedActionKind>,
    pub action_label: Option<String>,
    pub action_prompt: Option<Option<String>>,
    pub deadline_at_ms: Option<Option<i64>>,
    pub is_read: Option<bool>,
    pub is_liked: Option<bool>,
    #[serde(default)]
    pub is_bookmarked: Option<bool>,
    #[serde(default)]
    pub is_reposted: Option<bool>,
    pub manual_rank: Option<Option<i64>>,
    pub signal_kind: Option<FeedSignalKind>,
    pub severity: Option<FeedSeverity>,
    pub icon_kind: Option<FeedIconKind>,
    pub attachment_cards: Option<Vec<FeedAttachmentCard>>,
    pub source_origin: Option<Option<String>>,
    pub dedup_key: Option<Option<String>>,
    pub dismissed: Option<bool>,
    pub target_chat_hint: Option<Option<String>>,
}

/// Contract alias for [`UpdateFeedPostPatch`].
pub type FeedPostPatch = UpdateFeedPostPatch;

/// Complete read snapshot rendered by Desktop UI and returned by `/api/v1/fabushi/feed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedSnapshot {
    pub items: Vec<FeedRankedItem>,
    pub brief: FeedBrief,
    pub taste: FeedTasteProfile,
    pub schedule: FeedScheduleState,
    pub unread_count: usize,
    pub is_generating: bool,
}

/// Outcome of an autonomous or on-demand feed generation attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum FeedGenerationOutcome {
    Created { post: FeedPost },
    SkippedDuplicate { reason: String },
}

/// Parameters passed to [`super::generator::FeedGenerationDriver::gather_context`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedContextGatherRequest {
    pub brief: String,
    pub taste_summary: String,
    pub preferred_topics: Vec<String>,
    pub avoid_topics: Vec<String>,
    pub topic_instruction: Option<String>,
    pub recent_post_titles: Vec<String>,
    pub trigger: FeedTriggerKind,
}

/// Single untrusted external snippet retrieved via web search or connected local MCP services.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedExternalSnippet {
    pub origin: String,
    pub title: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,
}

/// Local + external grounding bundle returned by a [`super::generator::FeedGenerationDriver`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedExternalContext {
    #[serde(default)]
    pub user_profile_summary: String,
    #[serde(default)]
    pub memory_highlights: Vec<String>,
    #[serde(default)]
    pub active_goals: Vec<String>,
    #[serde(default)]
    pub active_tasks: Vec<String>,
    #[serde(default)]
    pub active_schedules: Vec<String>,
    #[serde(default)]
    pub web_snippets: Vec<FeedExternalSnippet>,
    #[serde(default)]
    pub mcp_snippets: Vec<FeedExternalSnippet>,
    #[serde(default)]
    pub allowed_urls: Vec<String>,
    #[serde(default)]
    pub connected_services: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<FeedAuthorIdentity>,
    #[serde(default)]
    pub signals: Vec<FeedSignalItem>,
    #[serde(default)]
    pub active_entities: Vec<String>,
}
