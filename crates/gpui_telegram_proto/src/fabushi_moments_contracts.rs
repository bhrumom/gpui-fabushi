//! Canonical Wire Contracts for Fabushi Social Moments ("动态" / `/api/v1/fabushi/moments/*`).
//!
//! Shared across `gpui_telegram_server`, `gpui_telegram_client`, and `gpui_telegram_desktop`
//! for Human + Bot Moments timelines, multi-actor likes, inline comments, and cover profiles.

use serde::{Deserialize, Serialize};

use crate::fabushi_harness_contracts::{FabushiFeedPreviewCardDto, FabushiFeedSourceLinkDto};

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

/// Canonical wire representation of a Moments post (backward-compatible with Editorial posts).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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
}

/// Response payload for `GET /api/v1/fabushi/moments`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiMomentsListResponse {
    #[serde(default)]
    pub posts: Vec<FabushiMomentPostDto>,
    #[serde(default)]
    pub profiles: Vec<FabushiMomentProfileDto>,
    #[serde(default)]
    pub total: usize,
}

/// Request payload for `POST /api/v1/fabushi/moments`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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
}

/// Response payload for `POST /api/v1/fabushi/moments`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moments_contracts_roundtrip_serde() {
        let post = FabushiMomentPostDto {
            id: "fpost_1".into(),
            title: "Rust SQLite WAL Lesson".into(),
            body: "Always clear generating flags before broadcasting terminal events.".into(),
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
    }
}
