//! Shared signal provenance bitflags, affinity structs, behavioral signal enums,
//! and recommendation brief DTOs for [`super::reco_profile::UserInterestProfile`].

use serde::{Deserialize, Serialize};

/// Provenance source bitflags for [`TopicAffinity::source_mask`].
pub const SIGNAL_SRC_USER_POST: u32 = 1 << 0;
pub const SIGNAL_SRC_LIKE: u32 = 1 << 1;
pub const SIGNAL_SRC_COMMENT: u32 = 1 << 2;
pub const SIGNAL_SRC_BOOKMARK: u32 = 1 << 3;
pub const SIGNAL_SRC_SHARE: u32 = 1 << 4;
pub const SIGNAL_SRC_CHAT: u32 = 1 << 5;
pub const SIGNAL_SRC_MEMORY: u32 = 1 << 6;
pub const SIGNAL_SRC_COMMUNITY: u32 = 1 << 7;
pub const SIGNAL_SRC_WORKFLOW: u32 = 1 << 8;
pub const SIGNAL_SRC_SKILL: u32 = 1 << 9;
pub const SIGNAL_SRC_MINIAPP: u32 = 1 << 10;
pub const SIGNAL_SRC_BROWSER: u32 = 1 << 11;
pub const SIGNAL_SRC_NEGATIVE: u32 = 1 << 12;

/// Per-topic multi-horizon positive/negative affinity record.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TopicAffinity {
    pub short_pos: f32,
    pub long_pos: f32,
    pub neg_weight: f32,
    pub impressions: u32,
    pub pos_events: u32,
    pub neg_events: u32,
    pub last_event_ms: i64,
    pub source_mask: u32,
}

/// Per-author rolling affinity record.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AuthorAffinity {
    pub score: f32,
    pub impressions: u32,
    pub neg_events: u32,
    pub last_event_ms: i64,
}

/// Per-content-archetype preference record.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ArchetypeAffinity {
    pub score: f32,
    pub pos_events: u32,
    pub neg_events: u32,
    pub last_event_ms: i64,
}

/// Multi-source behavioral and content signals feeding [`super::reco_profile::UserInterestProfile`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UserContentSignalKind {
    Like,
    Unlike,
    Comment,
    Bookmark,
    Unbookmark,
    Repost,
    Share,
    Discuss,
    Act,
    ShowMore,
    Click,
    Dwell { dwell_ms: u64 },
    Impression,
    NotInterested,
    Hide,
    Dismiss,
    DeleteAutonomous,
    MuteTopic,
    MuteAuthor,
    UserAuthoredPost,
    UserChatIntent,
    MemoryFact,
    CommunityAffinity,
    WorkflowGoal,
    SkillInstalled,
    MiniAppInterest,
    BrowserDomain,
}

impl UserContentSignalKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Like => "like",
            Self::Unlike => "unlike",
            Self::Comment => "comment",
            Self::Bookmark => "bookmark",
            Self::Unbookmark => "unbookmark",
            Self::Repost => "repost",
            Self::Share => "share",
            Self::Discuss => "discuss",
            Self::Act => "act",
            Self::ShowMore => "show_more",
            Self::Click => "click",
            Self::Dwell { .. } => "dwell",
            Self::Impression => "impression",
            Self::NotInterested => "not_interested",
            Self::Hide => "hide",
            Self::Dismiss => "dismiss",
            Self::DeleteAutonomous => "delete_autonomous",
            Self::MuteTopic => "mute_topic",
            Self::MuteAuthor => "mute_author",
            Self::UserAuthoredPost => "user_authored_post",
            Self::UserChatIntent => "user_chat_intent",
            Self::MemoryFact => "memory_fact",
            Self::CommunityAffinity => "community_affinity",
            Self::WorkflowGoal => "workflow_goal",
            Self::SkillInstalled => "skill_installed",
            Self::MiniAppInterest => "miniapp_interest",
            Self::BrowserDomain => "browser_domain",
        }
    }

    pub fn is_negative(&self) -> bool {
        matches!(
            self,
            Self::NotInterested
                | Self::Hide
                | Self::Dismiss
                | Self::DeleteAutonomous
                | Self::MuteTopic
                | Self::MuteAuthor
                | Self::Unlike
                | Self::Unbookmark
        )
    }

    pub fn source_bit(&self) -> u32 {
        match self {
            Self::UserAuthoredPost => SIGNAL_SRC_USER_POST,
            Self::Like | Self::ShowMore => SIGNAL_SRC_LIKE,
            Self::Comment | Self::Discuss | Self::Act => SIGNAL_SRC_COMMENT,
            Self::Bookmark => SIGNAL_SRC_BOOKMARK,
            Self::Repost | Self::Share => SIGNAL_SRC_SHARE,
            Self::UserChatIntent => SIGNAL_SRC_CHAT,
            Self::MemoryFact => SIGNAL_SRC_MEMORY,
            Self::CommunityAffinity => SIGNAL_SRC_COMMUNITY,
            Self::WorkflowGoal => SIGNAL_SRC_WORKFLOW,
            Self::SkillInstalled => SIGNAL_SRC_SKILL,
            Self::MiniAppInterest => SIGNAL_SRC_MINIAPP,
            Self::BrowserDomain => SIGNAL_SRC_BROWSER,
            Self::NotInterested
            | Self::Hide
            | Self::Dismiss
            | Self::DeleteAutonomous
            | Self::MuteTopic
            | Self::MuteAuthor
            | Self::Unlike
            | Self::Unbookmark => SIGNAL_SRC_NEGATIVE,
            Self::Click | Self::Dwell { .. } | Self::Impression => 0,
        }
    }
}

/// Single normalized user signal ingested into [`super::reco_profile::UserInterestProfile`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserContentSignal {
    pub kind: UserContentSignalKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archetype: Option<String>,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub topics: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight_override: Option<f32>,
    #[serde(default)]
    pub is_autonomous_post: bool,
    pub occurred_at_ms: i64,
}

/// Prompt-ready and UI-ready snapshot distilled from [`super::reco_profile::UserInterestProfile`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UserRecommendationBrief {
    pub short_term_focuses: Vec<(String, f32)>,
    pub long_term_interests: Vec<(String, f32)>,
    pub avoid_topics: Vec<(String, f32)>,
    pub muted_topics: Vec<String>,
    pub muted_authors: Vec<String>,
    pub preferred_archetypes: Vec<(String, f32)>,
    pub recent_feedback_tone: String,
    pub profile_warmth: f32,
    pub adaptive_threshold: f32,
    pub prompt_summary: String,
}

/// Returns `(topic_delta, short_ema_alpha, long_ema_alpha, neg_ema_alpha, is_impression)`.
pub(crate) fn signal_weights(sig: &UserContentSignal) -> (f32, f32, f32, f32, bool) {
    let mult = sig.weight_override.unwrap_or(1.0).clamp(0.1, 3.0);
    match sig.kind {
        UserContentSignalKind::Impression => (0.0, 0.0, 0.0, 0.0, true),
        UserContentSignalKind::Click => (0.45 * mult, 0.06, 0.02, 0.0, false),
        UserContentSignalKind::Dwell { dwell_ms } => {
            if dwell_ms < 2_500 {
                (0.0, 0.0, 0.0, 0.0, false)
            } else {
                let secs = (dwell_ms as f32 / 1_000.0).min(60.0);
                let w = ((secs / 15.0).ln_1p() * 0.85).clamp(0.15, 1.35) * mult;
                (w, 0.08, 0.04, 0.0, false)
            }
        }
        UserContentSignalKind::Like => (1.30 * mult, 0.14, 0.07, 0.0, false),
        UserContentSignalKind::Unlike => (-0.90 * mult, -0.05, -0.02, 0.0, false),
        UserContentSignalKind::Bookmark => (2.10 * mult, 0.18, 0.12, 0.0, false),
        UserContentSignalKind::Unbookmark => (-1.30 * mult, -0.07, -0.04, 0.0, false),
        UserContentSignalKind::Comment => (2.20 * mult, 0.20, 0.11, 0.0, false),
        UserContentSignalKind::Repost | UserContentSignalKind::Share => {
            (2.40 * mult, 0.22, 0.12, 0.0, false)
        }
        UserContentSignalKind::Discuss | UserContentSignalKind::Act => {
            (2.30 * mult, 0.20, 0.11, 0.0, false)
        }
        UserContentSignalKind::ShowMore => (2.60 * mult, 0.24, 0.14, 0.0, false),
        UserContentSignalKind::UserAuthoredPost => (2.50 * mult, 0.22, 0.16, 0.0, false),
        UserContentSignalKind::UserChatIntent => (1.40 * mult, 0.18, 0.08, 0.0, false),
        UserContentSignalKind::MemoryFact => (1.50 * mult, 0.08, 0.14, 0.0, false),
        UserContentSignalKind::CommunityAffinity => (1.20 * mult, 0.10, 0.10, 0.0, false),
        UserContentSignalKind::WorkflowGoal => (1.35 * mult, 0.10, 0.12, 0.0, false),
        UserContentSignalKind::SkillInstalled => (1.10 * mult, 0.06, 0.10, 0.0, false),
        UserContentSignalKind::MiniAppInterest => (0.95 * mult, 0.08, 0.08, 0.0, false),
        UserContentSignalKind::BrowserDomain => (0.75 * mult, 0.08, 0.05, 0.0, false),
        UserContentSignalKind::NotInterested => (-3.20 * mult, -0.22, -0.10, 0.30, false),
        UserContentSignalKind::Hide | UserContentSignalKind::Dismiss => {
            (-3.40 * mult, -0.24, -0.12, 0.32, false)
        }
        UserContentSignalKind::DeleteAutonomous => (-4.00 * mult, -0.28, -0.16, 0.36, false),
        UserContentSignalKind::MuteTopic | UserContentSignalKind::MuteAuthor => {
            (-4.50 * mult, -0.30, -0.20, 0.40, false)
        }
    }
}
