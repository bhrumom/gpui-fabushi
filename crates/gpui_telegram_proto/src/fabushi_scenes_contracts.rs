//! Canonical wire contracts for Fabushi Code Scenes ("视界 · 代码场景" / `/api/v1/fabushi/scenes/*`).
//!
//! Powers the Douyin/TikTok-style vertical swipeable interactive code-scene feed across
//! Desktop, Server, Client, and CLI.

use serde::{Deserialize, Serialize};

use crate::moderation_contracts::ContentVisibility;

/// Canonical built-in slug for the featured flagship scene *The Pilot*.
pub const SCENE_SLUG_THE_PILOT: &str = "the-pilot";

/// Maximum title length (in Unicode scalar values) for a published code scene.
pub const MAX_SCENE_TITLE_CHARS: usize = 96;
/// Maximum subtitle length.
pub const MAX_SCENE_SUBTITLE_CHARS: usize = 160;
/// Maximum description length.
pub const MAX_SCENE_DESCRIPTION_CHARS: usize = 2000;
/// Maximum controls hint length.
pub const MAX_SCENE_CONTROLS_HINT_CHARS: usize = 240;
/// Maximum tags per scene.
pub const MAX_SCENE_TAGS: usize = 8;
/// Maximum characters per tag.
pub const MAX_SCENE_TAG_CHARS: usize = 32;
/// Maximum tech stack entries per scene.
pub const MAX_SCENE_TECH_STACK: usize = 8;
/// Maximum raw HTML bundle payload size in bytes (2 MiB).
pub const MAX_SCENE_HTML_BYTES: usize = 2 * 1024 * 1024;
/// Maximum comment body length.
pub const MAX_SCENE_COMMENT_CHARS: usize = 500;
/// Default scene aspect ratio (`4:5`, matching vertical cinematic shorts like *The Pilot*).
pub const DEFAULT_SCENE_ASPECT_RATIO: &str = "4:5";

/// Interactive runtime technology powering a code-built scene.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CodeSceneRuntimeKind {
    #[default]
    ThreeJsWebgl2,
    RawWebgl2,
    Canvas2d,
    InteractiveHtml,
}

impl CodeSceneRuntimeKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ThreeJsWebgl2 => "three_js_webgl2",
            Self::RawWebgl2 => "raw_webgl2",
            Self::Canvas2d => "canvas_2d",
            Self::InteractiveHtml => "interactive_html",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "three_js_webgl2" | "threejs" | "three.js" | "three" => Some(Self::ThreeJsWebgl2),
            "raw_webgl2" | "webgl2" | "webgl" => Some(Self::RawWebgl2),
            "canvas_2d" | "canvas2d" | "canvas" => Some(Self::Canvas2d),
            "interactive_html" | "html" | "web" => Some(Self::InteractiveHtml),
            _ => None,
        }
    }

    pub const fn badge_label(self) -> &'static str {
        match self {
            Self::ThreeJsWebgl2 => "Three.js WebGL2",
            Self::RawWebgl2 => "WebGL2 Shader",
            Self::Canvas2d => "Canvas 2D",
            Self::InteractiveHtml => "Interactive HTML",
        }
    }
}

/// Playback presentation mode for a scene that ships both live interactive code and a video render.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CodeScenePlaybackMode {
    /// Live real-time interactive HTML/WebGL2/WebAudio code scene (default).
    #[default]
    CodeScene,
    /// Pre-rendered video playback (when `video_url` is available on the scene).
    Video,
}

/// Top-level Douyin-style feed filter tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CodeSceneFeedTab {
    #[default]
    ForYou,
    Featured,
    Latest,
    Saved,
}

impl CodeSceneFeedTab {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ForYou => "for_you",
            Self::Featured => "featured",
            Self::Latest => "latest",
            Self::Saved => "saved",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "for_you" | "foryou" | "recommend" | "recommended" => Some(Self::ForYou),
            "featured" | "curated" => Some(Self::Featured),
            "latest" | "new" => Some(Self::Latest),
            "saved" | "bookmarks" | "favorites" => Some(Self::Saved),
            _ => None,
        }
    }
}

/// Wire DTO describing a published interactive code-built scene in the vertical feed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeSceneDto {
    pub id: String,
    pub slug: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    #[serde(default)]
    pub description: String,
    pub author_name: String,
    pub author_handle: String,
    pub author_actor_id: String,
    #[serde(default)]
    pub author_avatar_color: Option<String>,
    #[serde(default)]
    pub runtime_kind: CodeSceneRuntimeKind,
    #[serde(default = "default_aspect_ratio")]
    pub aspect_ratio: String,
    #[serde(default)]
    pub duration_secs: u32,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub controls_hint: String,
    #[serde(default)]
    pub tech_stack: Vec<String>,
    #[serde(default)]
    pub source_repo_url: Option<String>,
    #[serde(default)]
    pub video_url: Option<String>,
    #[serde(default)]
    pub cover_image_url: Option<String>,
    #[serde(default)]
    pub bundle_url: Option<String>,
    #[serde(default)]
    pub is_builtin: bool,
    #[serde(default)]
    pub featured: bool,
    #[serde(default)]
    pub pinned_order: i64,
    #[serde(default)]
    pub likes_count: i64,
    #[serde(default)]
    pub bookmarks_count: i64,
    #[serde(default)]
    pub views_count: i64,
    #[serde(default)]
    pub comments_count: i64,
    #[serde(default)]
    pub liked_by_me: bool,
    #[serde(default)]
    pub bookmarked_by_me: bool,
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
}

fn default_aspect_ratio() -> String {
    DEFAULT_SCENE_ASPECT_RATIO.to_string()
}

/// Query parameters for `GET /api/v1/fabushi/scenes`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenesListQuery {
    #[serde(default)]
    pub tab: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub offset: Option<u32>,
}

/// Response payload for `GET /api/v1/fabushi/scenes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenesListResponse {
    pub scenes: Vec<CodeSceneDto>,
    pub total: usize,
}

/// Response payload for single-scene fetch or creation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SceneMutationResponse {
    pub scene: CodeSceneDto,
}

/// Request payload for `POST /api/v1/fabushi/scenes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateCodeSceneRequest {
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub runtime_kind: CodeSceneRuntimeKind,
    #[serde(default = "default_aspect_ratio")]
    pub aspect_ratio: String,
    #[serde(default)]
    pub duration_secs: u32,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub controls_hint: String,
    #[serde(default)]
    pub tech_stack: Vec<String>,
    /// Complete single-file HTML/JS/CSS scene bundle rendered inside the isolated scene runtime.
    pub html_bundle: String,
    /// Optional public HTTPS video URL (e.g. showcase MP4) enabling Code ↔ Video toggle.
    #[serde(default)]
    pub video_url: Option<String>,
    /// Optional public HTTPS cover/poster image URL.
    #[serde(default)]
    pub cover_image_url: Option<String>,
    /// Optional public HTTPS source repository URL (e.g. GitHub link).
    #[serde(default)]
    pub source_repo_url: Option<String>,
    #[serde(default)]
    pub visibility: ContentVisibility,
}

/// Response payload for like/bookmark/view toggles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SceneEngagementResponse {
    pub scene_id: String,
    pub liked_by_me: bool,
    pub bookmarked_by_me: bool,
    pub likes_count: i64,
    pub bookmarks_count: i64,
    pub views_count: i64,
}

/// Wire DTO for a comment attached to a code scene.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeSceneCommentDto {
    pub id: String,
    pub scene_id: String,
    pub author_name: String,
    pub author_handle: String,
    pub author_actor_id: String,
    pub body: String,
    pub created_at_ms: i64,
}

/// Request payload for `POST /api/v1/fabushi/scenes/{id}/comments`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSceneCommentRequest {
    pub body: String,
}

/// Response payload for `GET /api/v1/fabushi/scenes/{id}/comments`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SceneCommentsResponse {
    pub comments: Vec<CodeSceneCommentDto>,
    pub total: usize,
}

/// Response payload for `POST /api/v1/fabushi/scenes/{id}/comments`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SceneCommentMutationResponse {
    pub comment: CodeSceneCommentDto,
    pub comments_count: i64,
}

/// Response payload for `DELETE /api/v1/fabushi/scenes/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteCodeSceneResponse {
    pub deleted: bool,
    pub scene_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_kind_and_feed_tab_roundtrip() {
        for kind in [
            CodeSceneRuntimeKind::ThreeJsWebgl2,
            CodeSceneRuntimeKind::RawWebgl2,
            CodeSceneRuntimeKind::Canvas2d,
            CodeSceneRuntimeKind::InteractiveHtml,
        ] {
            assert_eq!(CodeSceneRuntimeKind::parse_str(kind.as_str()), Some(kind));
            let json = serde_json::to_string(&kind).expect("serialize runtime kind");
            let parsed: CodeSceneRuntimeKind =
                serde_json::from_str(&json).expect("deserialize runtime kind");
            assert_eq!(parsed, kind);
        }

        for tab in [
            CodeSceneFeedTab::ForYou,
            CodeSceneFeedTab::Featured,
            CodeSceneFeedTab::Latest,
            CodeSceneFeedTab::Saved,
        ] {
            assert_eq!(CodeSceneFeedTab::parse_str(tab.as_str()), Some(tab));
        }
    }

    #[test]
    fn code_scene_dto_roundtrip() {
        let dto = CodeSceneDto {
            id: "scene_the_pilot".to_string(),
            slug: SCENE_SLUG_THE_PILOT.to_string(),
            title: "The Pilot".to_string(),
            subtitle: "Five nested mechs".to_string(),
            description: "10m to 1,600km mech ladder".to_string(),
            author_name: "RezAIT00".to_string(),
            author_handle: "@RezAIT00".to_string(),
            author_actor_id: "builtin:rezait00".to_string(),
            author_avatar_color: Some("#FF6B35".to_string()),
            runtime_kind: CodeSceneRuntimeKind::ThreeJsWebgl2,
            aspect_ratio: DEFAULT_SCENE_ASPECT_RATIO.to_string(),
            duration_secs: 40,
            tags: vec!["ThePilot".to_string(), "ThreeJS".to_string()],
            controls_hint: "Drag to orbit, wheel to zoom, press G to wave".to_string(),
            tech_stack: vec!["Three.js r180".to_string(), "WebGL2".to_string()],
            source_repo_url: Some(
                "https://github.com/RezAIT00/agent-demos/tree/main/prompts/the-pilot".to_string(),
            ),
            video_url: Some(
                "https://raw.githubusercontent.com/RezAIT00/agent-demos/main/prompts/the-pilot/generations/sonnet-5.6-next-new-checkpoint/the-pilot_share.mp4"
                    .to_string(),
            ),
            cover_image_url: Some("/api/v1/fabushi/scenes/assets/the-pilot/poster.jpg".to_string()),
            bundle_url: Some("/api/v1/fabushi/scenes/scene_the_pilot/bundle".to_string()),
            is_builtin: true,
            featured: true,
            pinned_order: 1000,
            likes_count: 128,
            bookmarks_count: 42,
            views_count: 512,
            comments_count: 2,
            liked_by_me: false,
            bookmarked_by_me: false,
            created_at_ms: 1_765_000_000_000,
            updated_at_ms: 1_765_000_000_000,
            visibility: ContentVisibility::Public,
            moderation_status: None,
            moderation_summary: None,
        };
        let encoded = serde_json::to_string(&dto).expect("encode dto");
        let decoded: CodeSceneDto = serde_json::from_str(&encoded).expect("decode dto");
        assert_eq!(decoded, dto);
    }
}
