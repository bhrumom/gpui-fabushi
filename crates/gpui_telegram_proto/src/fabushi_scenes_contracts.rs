//! Canonical wire contracts for Fabushi Code Scenes ("动态 · 代码场景" / `/api/v1/fabushi/scenes/*`).
//!
//! Powers Bot-bound and human-published interactive HTML/Canvas/WebGL/Three.js code scenes inside
//! Moments ("动态") and the unified Douyin-style immersive vertical browse feed across Desktop,
//! Server, Client, Agent, and CLI.

use serde::{Deserialize, Serialize};

use crate::moderation_contracts::ContentVisibility;

/// Default author category when omitted on wire payloads (`"human"` or `"bot"`).
pub const DEFAULT_SCENE_AUTHOR_KIND: &str = "human";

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
/// Default scene aspect ratio (`4:5`).
pub const DEFAULT_SCENE_ASPECT_RATIO: &str = "4:5";

fn default_aspect_ratio() -> String {
    DEFAULT_SCENE_ASPECT_RATIO.to_string()
}

fn default_author_kind() -> String {
    DEFAULT_SCENE_AUTHOR_KIND.to_string()
}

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

/// Feed filter tab for listing code scenes.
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

/// Wire DTO describing a published interactive code-built scene.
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
    #[serde(default = "default_author_kind")]
    pub author_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_bot_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar_shape: Option<String>,
    #[serde(default)]
    pub author_avatar_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar_url: Option<String>,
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
    /// Legacy wire compatibility flag; always `false` (all scenes are real published items).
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

/// Query parameters for `GET /api/v1/fabushi/scenes`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenesListQuery {
    #[serde(default)]
    pub tab: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_bot_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_actor_id: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_bot_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar_shape: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar_url: Option<String>,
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
    /// Optional public HTTPS or `/api/v1/media/*` cover/poster image URL.
    #[serde(default)]
    pub cover_image_url: Option<String>,
    /// Optional public HTTPS source repository URL.
    #[serde(default)]
    pub source_repo_url: Option<String>,
    #[serde(default)]
    pub visibility: ContentVisibility,
}

impl Default for CreateCodeSceneRequest {
    fn default() -> Self {
        Self {
            author_kind: None,
            author_bot_id: None,
            author_avatar_shape: None,
            author_avatar_url: None,
            title: String::new(),
            subtitle: String::new(),
            description: String::new(),
            slug: None,
            runtime_kind: CodeSceneRuntimeKind::default(),
            aspect_ratio: default_aspect_ratio(),
            duration_secs: 45,
            tags: Vec::new(),
            controls_hint: String::new(),
            tech_stack: Vec::new(),
            html_bundle: String::new(),
            video_url: None,
            cover_image_url: None,
            source_repo_url: None,
            visibility: ContentVisibility::Public,
        }
    }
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
    fn code_scene_dto_and_request_bot_binding_roundtrip() {
        let dto = CodeSceneDto {
            id: "scene_bot_wave_garden".to_string(),
            slug: "wave-garden".to_string(),
            title: "Wave Garden".to_string(),
            subtitle: "Interactive procedural WebGL2 wave mesh".to_string(),
            description: "Published by a verified Fabushi Bot".to_string(),
            author_name: "Shader Studio Bot".to_string(),
            author_handle: "@shader_studio_bot".to_string(),
            author_actor_id: "bot:4001".to_string(),
            author_kind: "bot".to_string(),
            author_bot_id: Some(4001),
            author_avatar_shape: Some("star".to_string()),
            author_avatar_color: Some("#38BDF8".to_string()),
            author_avatar_url: Some("https://example.com/bots/4001.png".to_string()),
            runtime_kind: CodeSceneRuntimeKind::ThreeJsWebgl2,
            aspect_ratio: DEFAULT_SCENE_ASPECT_RATIO.to_string(),
            duration_secs: 45,
            tags: vec!["ThreeJS".to_string(), "WebGL2".to_string()],
            controls_hint: "Drag to orbit, press Space to pause".to_string(),
            tech_stack: vec!["Three.js r180".to_string(), "WebGL2".to_string()],
            source_repo_url: Some("https://example.com/demos/wave-garden".to_string()),
            video_url: None,
            cover_image_url: Some("/api/v1/media/scenes/wave.jpg".to_string()),
            bundle_url: Some("/api/v1/fabushi/scenes/scene_bot_wave_garden/bundle".to_string()),
            is_builtin: false,
            featured: false,
            pinned_order: 0,
            likes_count: 12,
            bookmarks_count: 4,
            views_count: 95,
            comments_count: 2,
            liked_by_me: false,
            bookmarked_by_me: false,
            created_at_ms: 1_765_000_000_000,
            updated_at_ms: 1_765_000_000_000,
            visibility: ContentVisibility::Public,
            moderation_status: Some("approved".to_string()),
            moderation_summary: None,
        };
        let encoded = serde_json::to_string(&dto).expect("encode dto");
        let decoded: CodeSceneDto = serde_json::from_str(&encoded).expect("decode dto");
        assert_eq!(decoded, dto);

        // Legacy payload missing new Bot fields deserializes cleanly with defaults.
        let legacy_json = r#"{
            "id":"scene_legacy",
            "slug":"legacy-scene",
            "title":"Legacy Scene",
            "author_name":"Alice",
            "author_handle":"@alice",
            "author_actor_id":"user:7"
        }"#;
        let legacy: CodeSceneDto = serde_json::from_str(legacy_json).expect("decode legacy dto");
        assert_eq!(legacy.author_kind, "human");
        assert_eq!(legacy.author_bot_id, None);
        assert!(!legacy.is_builtin);

        let req = CreateCodeSceneRequest {
            author_kind: Some("bot".to_string()),
            author_bot_id: Some(4001),
            title: "Wave Garden".to_string(),
            html_bundle: "<!doctype html><html><body><canvas></canvas></body></html>".to_string(),
            ..Default::default()
        };
        let req_decoded: CreateCodeSceneRequest =
            serde_json::from_str(&serde_json::to_string(&req).unwrap()).unwrap();
        assert_eq!(req_decoded, req);
    }
}
