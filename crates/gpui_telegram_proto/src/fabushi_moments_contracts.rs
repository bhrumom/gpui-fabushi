//! Canonical Wire Contracts for Fabushi Social Moments ("动态" / `/api/v1/fabushi/moments/*`).
//!
//! Shared across `gpui_telegram_server`, `gpui_telegram_client`, and `gpui_telegram_desktop`
//! for Human + Bot Moments timelines, multi-actor likes, inline comments, and cover profiles.

use serde::{Deserialize, Serialize};

use crate::fabushi_harness_contracts::{FabushiFeedPreviewCardDto, FabushiFeedSourceLinkDto};
use crate::moderation_contracts::ContentVisibility;

fn default_cover_preset() -> String {
    "cosmic_nebula".to_string()
}

/// Wire representation of a Moment author category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FabushiMomentAuthorKindDto {
    Human,
    Bot,
    #[default]
    SystemEditorial,
}

/// Wire representation of how a Moment post originated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FabushiMomentOriginDto {
    Manual,
    BotAutonomous,
    BotUserRequested,
    #[default]
    EditorialCurated,
}

/// Wire representation of a media item attached to a Moment post (max 9).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiMomentMediaDto {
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

/// Wire representation of a single actor like on a Moment post.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiMomentLikeDto {
    pub post_id: String,
    pub actor_id: String,
    #[serde(default)]
    pub actor_kind: FabushiMomentAuthorKindDto,
    pub actor_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_avatar_shape: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_avatar_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_avatar_url: Option<String>,
    pub created_at_ms: i64,
}

/// Wire representation of an inline comment or reply on a Moment post.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiMomentCommentDto {
    pub id: String,
    pub post_id: String,
    pub author_id: String,
    #[serde(default)]
    pub author_kind: FabushiMomentAuthorKindDto,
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

/// Wire representation of a human or bot Moments profile header (cover, bio, avatar).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiMomentProfileDto {
    pub actor_id: String,
    #[serde(default)]
    pub actor_kind: FabushiMomentAuthorKindDto,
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

impl Default for FabushiMomentProfileDto {
    fn default() -> Self {
        Self {
            actor_id: String::new(),
            actor_kind: FabushiMomentAuthorKindDto::Human,
            display_name: String::new(),
            bio: String::new(),
            cover_image_url: None,
            cover_preset: default_cover_preset(),
            avatar_shape: None,
            avatar_color: None,
            avatar_url: None,
            bot_id: None,
            updated_at_ms: 0,
        }
    }
}

fn default_true() -> bool {
    true
}

/// Local-gate and Stage-1 reflection candidate hints forwarded alongside Moment publishes
/// so Desktop-to-Server sync preserves verified local relevance context and avoids
/// cold-start server re-gating rejections.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FabushiMomentCandidateHintsDto {
    #[serde(default)]
    pub topic_tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_relevance_score: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anti_noise_score: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_summary: Option<String>,
    #[serde(default)]
    pub local_gate_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_kind: Option<String>,
}

/// Canonical wire representation of a Moments post (backward-compatible with Editorial posts).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FabushiMomentPostDto {
    pub id: String,
    #[serde(default)]
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub icon: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub why_shown: String,
    #[serde(default)]
    pub source_links: Vec<FabushiFeedSourceLinkDto>,
    #[serde(default)]
    pub preview_cards: Vec<FabushiFeedPreviewCardDto>,
    #[serde(default)]
    pub action_kind: String,
    #[serde(default)]
    pub action_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_at_ms: Option<i64>,
    #[serde(default)]
    pub is_read: bool,
    #[serde(default)]
    pub is_liked: bool,
    #[serde(default)]
    pub is_bookmarked: bool,
    #[serde(default)]
    pub is_reposted: bool,
    #[serde(default)]
    pub dismissed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation_score: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_rank: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_id: Option<String>,
    #[serde(default)]
    pub author_name: String,
    #[serde(default)]
    pub author_kind: FabushiMomentAuthorKindDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_bot_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar_shape: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar_url: Option<String>,
    #[serde(default)]
    pub media: Vec<FabushiMomentMediaDto>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub source_origin: FabushiMomentOriginDto,
    #[serde(default)]
    pub likes: Vec<FabushiMomentLikeDto>,
    #[serde(default)]
    pub comments: Vec<FabushiMomentCommentDto>,
    #[serde(default)]
    pub trigger_kind: String,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub updated_at_ms: i64,
    #[serde(default)]
    pub visibility: ContentVisibility,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moderation_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moderation_summary: Option<String>,
    /// Optional butler archetype (`"milestone_artifact" | "quiet_observation" | "sleep_reflection" | "soft_proposal" | "intervention_notice"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub butler_archetype: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commitment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coalesce_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_hints: Option<FabushiMomentCandidateHintsDto>,
}

/// Response payload for `GET /api/v1/fabushi/moments`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FabushiMomentsListResponse {
    #[serde(default)]
    pub posts: Vec<FabushiMomentPostDto>,
    #[serde(default)]
    pub profiles: Vec<FabushiMomentProfileDto>,
    #[serde(default)]
    pub total: usize,
}

/// Request payload for `POST /api/v1/fabushi/moments`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FabushiMomentPublishRequest {
    #[serde(default)]
    pub author_kind: FabushiMomentAuthorKindDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_bot_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar_shape: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub body: String,
    #[serde(default)]
    pub media: Vec<FabushiMomentMediaDto>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub source_origin: FabushiMomentOriginDto,
    #[serde(default)]
    pub visibility: ContentVisibility,
    /// Optional butler archetype (`"milestone_artifact" | "quiet_observation" | "sleep_reflection" | "soft_proposal" | "intervention_notice"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub butler_archetype: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commitment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coalesce_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_hints: Option<FabushiMomentCandidateHintsDto>,
}

/// Response payload for `POST /api/v1/fabushi/moments`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FabushiMomentPublishResponse {
    pub post: FabushiMomentPostDto,
}

/// Request payload for `POST /api/v1/fabushi/moments/{post_id}/like`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiMomentToggleLikeRequest {
    #[serde(default)]
    pub actor_kind: FabushiMomentAuthorKindDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_bot_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_avatar_shape: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_avatar_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_avatar_url: Option<String>,
}

/// Response payload for `POST /api/v1/fabushi/moments/{post_id}/like`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiMomentToggleLikeResponse {
    pub post_id: String,
    pub liked: bool,
    #[serde(default)]
    pub likes: Vec<FabushiMomentLikeDto>,
}

/// Request payload for `POST /api/v1/fabushi/moments/{post_id}/comments`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiMomentAddCommentRequest {
    #[serde(default)]
    pub author_kind: FabushiMomentAuthorKindDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_bot_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar_shape: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar_url: Option<String>,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_comment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_author_name: Option<String>,
}

/// Response payload for `POST /api/v1/fabushi/moments/{post_id}/comments`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiMomentAddCommentResponse {
    pub comment: FabushiMomentCommentDto,
}

/// Response payload for `DELETE /api/v1/fabushi/moments/{id}` or comment deletion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiMomentDeleteResponse {
    pub id: String,
    pub deleted: bool,
}

/// Request payload for `PUT /api/v1/fabushi/moments/profile`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiMomentProfileUpdateRequest {
    #[serde(default)]
    pub actor_kind: FabushiMomentAuthorKindDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bio: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_image_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_shape: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
}

/// Response payload for `GET/PUT /api/v1/fabushi/moments/profile`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiMomentProfileResponse {
    pub profile: FabushiMomentProfileDto,
}

/// Ordering mode for `GET /api/v1/fabushi/moments?sort=recommended|latest`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FabushiMomentRankModeDto {
    #[default]
    Recommended,
    Latest,
}

impl FabushiMomentRankModeDto {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Recommended => "recommended",
            Self::Latest => "latest",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "recommended" | "for_you" | "algo" => Some(Self::Recommended),
            "latest" | "chronological" | "new" => Some(Self::Latest),
            _ => None,
        }
    }
}

/// Explicit or implicit user engagement/feedback kind for `POST /api/v1/fabushi/moments/{id}/feedback`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FabushiMomentFeedbackKindDto {
    #[default]
    NotInterested,
    Hide,
    ShowMore,
    Click,
    Dwell,
    Impression,
    MuteTopic,
    MuteAuthor,
}

impl FabushiMomentFeedbackKindDto {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotInterested => "not_interested",
            Self::Hide => "hide",
            Self::ShowMore => "show_more",
            Self::Click => "click",
            Self::Dwell => "dwell",
            Self::Impression => "impression",
            Self::MuteTopic => "mute_topic",
            Self::MuteAuthor => "mute_author",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "not_interested" | "less" => Some(Self::NotInterested),
            "hide" | "dismiss" => Some(Self::Hide),
            "show_more" | "more" => Some(Self::ShowMore),
            "click" => Some(Self::Click),
            "dwell" => Some(Self::Dwell),
            "impression" => Some(Self::Impression),
            "mute_topic" => Some(Self::MuteTopic),
            "mute_author" => Some(Self::MuteAuthor),
            _ => None,
        }
    }
}

/// Request payload for `POST /api/v1/fabushi/moments/{id}/feedback`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiMomentFeedbackRequest {
    #[serde(default)]
    pub kind: FabushiMomentFeedbackKindDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dwell_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Response payload for `POST /api/v1/fabushi/moments/{id}/feedback`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiMomentFeedbackResponse {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub post_id: String,
    #[serde(default)]
    pub hidden: bool,
}

/// Transparent user recommendation profile summary returned by
/// `GET /api/v1/fabushi/moments/recommendation-profile`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FabushiMomentProfileSummaryDto {
    #[serde(default)]
    pub top_interests: Vec<String>,
    #[serde(default)]
    pub avoid_topics: Vec<String>,
    #[serde(default)]
    pub muted_topics: Vec<String>,
    #[serde(default = "default_true")]
    pub autonomous_enabled: bool,
    #[serde(default)]
    pub profile_warmth: f32,
    #[serde(default)]
    pub recent_reject_count: u32,
}

impl Default for FabushiMomentProfileSummaryDto {
    fn default() -> Self {
        Self {
            top_interests: Vec::new(),
            avoid_topics: Vec::new(),
            muted_topics: Vec::new(),
            autonomous_enabled: true,
            profile_warmth: 0.0,
            recent_reject_count: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moments_contracts_roundtrip_serde() {
        let post = FabushiMomentPostDto {
            id: "fpost_1".into(),
            title: "Rust SQLite WAL Lesson".into(),
            body: "Always clear generating flags before broadcasting terminal events.".into(),
            is_bookmarked: true,
            is_reposted: false,
            dismissed: false,
            recommendation_score: Some(0.87),
            recommendation_reason: Some("Matches your interest in Rust storage".into()),
            author_id: Some("bot:42".into()),
            author_name: "BuildBot".into(),
            author_kind: FabushiMomentAuthorKindDto::Bot,
            author_bot_id: Some(42),
            author_avatar_shape: Some("plush:nexo".into()),
            author_avatar_color: Some("blue".into()),
            media: vec![FabushiMomentMediaDto {
                id: "m1".into(),
                url: Some("https://example.com/chart.png".into()),
                caption: Some("Latency graph".into()),
                width: Some(1200),
                height: Some(800),
                mime_type: Some("image/png".into()),
                ..Default::default()
            }],
            tags: vec!["rust".into(), "sqlite".into()],
            source_origin: FabushiMomentOriginDto::BotAutonomous,
            likes: vec![FabushiMomentLikeDto {
                post_id: "fpost_1".into(),
                actor_id: "user:7".into(),
                actor_kind: FabushiMomentAuthorKindDto::Human,
                actor_name: "Alice".into(),
                created_at_ms: 1_700_000_000_000,
                ..Default::default()
            }],
            comments: vec![FabushiMomentCommentDto {
                id: "fcmt_1".into(),
                post_id: "fpost_1".into(),
                author_id: "user:7".into(),
                author_kind: FabushiMomentAuthorKindDto::Human,
                author_name: "Alice".into(),
                body: "Super helpful!".into(),
                created_at_ms: 1_700_000_000_500,
                ..Default::default()
            }],
            created_at_ms: 1_700_000_000_000,
            updated_at_ms: 1_700_000_000_500,
            ..Default::default()
        };
        let list = FabushiMomentsListResponse {
            posts: vec![post],
            profiles: vec![FabushiMomentProfileDto {
                actor_id: "bot:42".into(),
                actor_kind: FabushiMomentAuthorKindDto::Bot,
                display_name: "BuildBot".into(),
                bio: "Shipping clean Rust builds".into(),
                bot_id: Some(42),
                ..Default::default()
            }],
            total: 1,
        };
        let raw = serde_json::to_string(&list).expect("serialize moments list");
        let parsed: FabushiMomentsListResponse =
            serde_json::from_str(&raw).expect("deserialize moments list");
        assert_eq!(parsed, list);
        assert_eq!(parsed.profiles[0].cover_preset, "cosmic_nebula");
        assert!(parsed.posts[0].is_bookmarked);
        assert_eq!(parsed.posts[0].recommendation_score, Some(0.87));
    }

    #[test]
    fn moments_feedback_and_profile_summary_contracts_backward_compatible() {
        // Legacy minimal JSON missing new fields deserializes cleanly to defaults
        let legacy_post: FabushiMomentPostDto =
            serde_json::from_str(r#"{"id":"fpost_legacy","body":"Hello"}"#).expect("legacy post");
        assert!(!legacy_post.is_bookmarked);
        assert!(!legacy_post.is_reposted);
        assert!(!legacy_post.dismissed);
        assert_eq!(legacy_post.recommendation_score, None);
        assert_eq!(legacy_post.recommendation_reason, None);

        // Feedback request/response roundtrip
        let fb_req = FabushiMomentFeedbackRequest {
            kind: FabushiMomentFeedbackKindDto::Dwell,
            dwell_ms: Some(12_500),
            topic: Some("rust".into()),
            author_id: Some("bot:777000".into()),
            reason: None,
        };
        let fb_raw = serde_json::to_string(&fb_req).expect("serialize feedback req");
        assert!(fb_raw.contains(r#""kind":"dwell""#));
        let fb_parsed: FabushiMomentFeedbackRequest =
            serde_json::from_str(&fb_raw).expect("deserialize feedback req");
        assert_eq!(fb_parsed, fb_req);

        let fb_resp = FabushiMomentFeedbackResponse {
            ok: true,
            post_id: "fpost_1".into(),
            hidden: true,
        };
        let resp_parsed: FabushiMomentFeedbackResponse =
            serde_json::from_str(&serde_json::to_string(&fb_resp).unwrap()).unwrap();
        assert_eq!(resp_parsed, fb_resp);

        // Recommendation profile summary roundtrip + defaults
        let summary_default: FabushiMomentProfileSummaryDto =
            serde_json::from_str("{}").expect("empty summary");
        assert!(summary_default.autonomous_enabled);
        assert_eq!(summary_default.profile_warmth, 0.0);

        let summary = FabushiMomentProfileSummaryDto {
            top_interests: vec!["rust".into(), "ai".into()],
            avoid_topics: vec!["debug_logs".into()],
            muted_topics: vec!["crypto".into()],
            autonomous_enabled: true,
            profile_warmth: 0.72,
            recent_reject_count: 3,
        };
        let summary_parsed: FabushiMomentProfileSummaryDto =
            serde_json::from_str(&serde_json::to_string(&summary).unwrap()).unwrap();
        assert_eq!(summary_parsed, summary);

        assert_eq!(FabushiMomentRankModeDto::parse("recommended"), Some(FabushiMomentRankModeDto::Recommended));
        assert_eq!(FabushiMomentRankModeDto::parse("latest"), Some(FabushiMomentRankModeDto::Latest));
        assert_eq!(FabushiMomentFeedbackKindDto::parse("not_interested"), Some(FabushiMomentFeedbackKindDto::NotInterested));
        assert_eq!(FabushiMomentFeedbackKindDto::parse("mute_author"), Some(FabushiMomentFeedbackKindDto::MuteAuthor));
    }

    #[test]
    fn moments_proactive_butler_fields_and_candidate_hints_roundtrip_and_compat() {
        // Legacy minimal publish request and post without new proactive/butler fields still deserialize cleanly.
        let legacy_req: FabushiMomentPublishRequest =
            serde_json::from_str(r#"{"body":"Legacy moment body"}"#)
                .expect("deserialize legacy publish request");
        assert_eq!(legacy_req.body, "Legacy moment body");
        assert_eq!(legacy_req.butler_archetype, None);
        assert_eq!(legacy_req.commitment_id, None);
        assert_eq!(legacy_req.coalesce_key, None);
        assert_eq!(legacy_req.action_prompt, None);
        assert_eq!(legacy_req.candidate_hints, None);
        let serialized_legacy = serde_json::to_string(&legacy_req).expect("serialize legacy req");
        assert!(!serialized_legacy.contains("butler_archetype"));
        assert!(!serialized_legacy.contains("candidate_hints"));

        let empty_hints: FabushiMomentCandidateHintsDto =
            serde_json::from_str("{}").expect("deserialize empty hints");
        assert!(empty_hints.topic_tags.is_empty());
        assert!(!empty_hints.local_gate_verified);
        assert_eq!(empty_hints.user_relevance_score, None);

        let hints = FabushiMomentCandidateHintsDto {
            topic_tags: vec!["rust".to_string(), "release".to_string()],
            user_relevance_score: Some(0.92),
            anti_noise_score: Some(0.88),
            evidence_summary: Some("Release artifacts uploaded for v2.62.0".to_string()),
            local_gate_verified: true,
            origin_kind: Some("butler_proactive".to_string()),
        };

        let req = FabushiMomentPublishRequest {
            author_kind: FabushiMomentAuthorKindDto::Bot,
            author_bot_id: Some(777_000),
            title: Some("Release v2.62.0 ready".to_string()),
            body: "All three platform bundles passed verification.".to_string(),
            tags: vec!["release".to_string()],
            source_origin: FabushiMomentOriginDto::BotAutonomous,
            butler_archetype: Some("milestone_artifact".to_string()),
            commitment_id: Some("pcmt_release_262".to_string()),
            coalesce_key: Some("release:v2.62.0".to_string()),
            action_prompt: Some("Inspect release notes and trigger publish".to_string()),
            candidate_hints: Some(hints.clone()),
            ..Default::default()
        };
        let req_raw = serde_json::to_string(&req).expect("serialize proactive publish req");
        let req_parsed: FabushiMomentPublishRequest =
            serde_json::from_str(&req_raw).expect("deserialize proactive publish req");
        assert_eq!(req_parsed, req);

        let post = FabushiMomentPostDto {
            id: "fpost_butler_1".to_string(),
            title: "Release v2.62.0 ready".to_string(),
            body: "All three platform bundles passed verification.".to_string(),
            action_prompt: Some("Inspect release notes and trigger publish".to_string()),
            butler_archetype: Some("milestone_artifact".to_string()),
            commitment_id: Some("pcmt_release_262".to_string()),
            coalesce_key: Some("release:v2.62.0".to_string()),
            candidate_hints: Some(hints),
            ..Default::default()
        };
        let post_raw = serde_json::to_string(&post).expect("serialize proactive post");
        let post_parsed: FabushiMomentPostDto =
            serde_json::from_str(&post_raw).expect("deserialize proactive post");
        assert_eq!(post_parsed, post);
    }
}
