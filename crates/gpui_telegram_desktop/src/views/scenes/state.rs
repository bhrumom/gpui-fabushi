//! Pure state machine, polymorphic Douyin feed models, Bot-bound publish draft, and pending
//! dynamic bundle buffer for the unified Immersive Browse Stage (`ScenesWorkspace`).
//!
//! Zero fake/builtin seed scenes: fresh state starts genuinely empty and only displays real
//! server-loaded Code Scenes and real Moments items (Games, Books, Moments posts).

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use fabushi_harness::scenes::{DynamicSceneRegistration, SceneInteractionMode};
use gpui_telegram_proto::fabushi_scenes_contracts::{
    CodeSceneCommentDto, CodeSceneDto, CodeSceneFeedTab, CodeScenePlaybackMode,
    CodeSceneRuntimeKind, CreateCodeSceneRequest, DEFAULT_SCENE_ASPECT_RATIO,
    SceneEngagementResponse,
};
use gpui_telegram_proto::moderation_contracts::ContentVisibility;

/// Minimum cooldown between consecutive Douyin-style wheel/trackpad item switches.
pub const DOUYIN_WHEEL_SWITCH_DEBOUNCE_MS: u64 = 300;

/// Category filter tabs inside the unified Douyin-style immersive vertical feed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ImmersiveFeedFilter {
    #[default]
    All,
    CodeScenes,
    Games,
    Books,
    Moments,
}

impl ImmersiveFeedFilter {
    pub const ALL_FILTERS: [Self; 5] = [
        Self::All,
        Self::CodeScenes,
        Self::Games,
        Self::Books,
        Self::Moments,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::CodeScenes => "code_scenes",
            Self::Games => "games",
            Self::Books => "books",
            Self::Moments => "moments",
        }
    }

    pub fn label(self, lang: &str) -> &'static str {
        let zh = lang.starts_with("zh");
        match self {
            Self::All => {
                if zh {
                    "全部"
                } else {
                    "All"
                }
            }
            Self::CodeScenes => {
                if zh {
                    "代码场景"
                } else {
                    "Scenes"
                }
            }
            Self::Games => {
                if zh {
                    "游戏"
                } else {
                    "Games"
                }
            }
            Self::Books => {
                if zh {
                    "图书"
                } else {
                    "Books"
                }
            }
            Self::Moments => {
                if zh {
                    "图文"
                } else {
                    "Moments"
                }
            }
        }
    }
}

/// Canonical author / Bot binding attached to every item in the immersive vertical feed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImmersiveAuthorInfo {
    pub actor_id: String,
    pub is_bot: bool,
    pub bot_id: Option<i64>,
    pub display_name: String,
    pub handle: String,
    pub avatar_seed: String,
    pub avatar_shape: Option<String>,
    pub avatar_color: String,
    pub avatar_url: Option<String>,
}

/// Polymorphic domain payload for a single full-screen item in the Douyin immersive feed.
#[derive(Clone, Debug)]
pub enum ImmersiveItemPayload {
    CodeScene(CodeSceneDto),
    Game {
        id: String,
        launch_url: Option<String>,
        app_id: Option<String>,
        package_id: Option<String>,
        subtitle: String,
        cover_url: Option<String>,
        rating_text: Option<String>,
        install_count: u64,
        is_installed: bool,
    },
    Book {
        id: String,
        creation_id: String,
        subtitle: String,
        excerpt: String,
        cover_url: Option<String>,
        chapter_count: u32,
        read_progress_pct: u8,
        is_favorited: bool,
    },
    MomentPost {
        post_id: String,
        media_urls: Vec<String>,
        tags: Vec<String>,
    },
}

/// Unified vertical feed item combining Code Scenes, Games, Books, and Moments posts.
#[derive(Clone, Debug)]
pub struct ImmersiveFeedItem {
    pub id: String,
    pub title: String,
    pub description: String,
    pub tags: Vec<String>,
    pub author: ImmersiveAuthorInfo,
    pub likes_count: u64,
    pub comments_count: u64,
    pub bookmarks_count: u64,
    pub is_liked: bool,
    pub is_bookmarked: bool,
    pub created_at: i64,
    pub payload: ImmersiveItemPayload,
}

impl ImmersiveFeedItem {
    pub fn filter_kind(&self) -> ImmersiveFeedFilter {
        match &self.payload {
            ImmersiveItemPayload::CodeScene(_) => ImmersiveFeedFilter::CodeScenes,
            ImmersiveItemPayload::Game { .. } => ImmersiveFeedFilter::Games,
            ImmersiveItemPayload::Book { .. } => ImmersiveFeedFilter::Books,
            ImmersiveItemPayload::MomentPost { .. } => ImmersiveFeedFilter::Moments,
        }
    }

    pub fn kind_badge(&self, lang: &str) -> &'static str {
        let zh = lang.starts_with("zh");
        match &self.payload {
            ImmersiveItemPayload::CodeScene(_) => {
                if zh {
                    "代码场景"
                } else {
                    "Code Scene"
                }
            }
            ImmersiveItemPayload::Game { .. } => {
                if zh {
                    "互动游戏"
                } else {
                    "Game"
                }
            }
            ImmersiveItemPayload::Book { .. } => {
                if zh {
                    "电子图书"
                } else {
                    "Book"
                }
            }
            ImmersiveItemPayload::MomentPost { .. } => {
                if zh {
                    "动态图文"
                } else {
                    "Moment"
                }
            }
        }
    }

    pub fn code_scene(&self) -> Option<&CodeSceneDto> {
        match &self.payload {
            ImmersiveItemPayload::CodeScene(scene) => Some(scene),
            _ => None,
        }
    }

    pub fn uses_live_webview(&self) -> bool {
        matches!(self.payload, ImmersiveItemPayload::CodeScene(_))
    }

    pub fn moderation_domain_and_target(
        &self,
    ) -> (
        gpui_telegram_proto::moderation_contracts::ModerationContentDomain,
        String,
    ) {
        use gpui_telegram_proto::moderation_contracts::ModerationContentDomain;
        match &self.payload {
            ImmersiveItemPayload::CodeScene(s) => (ModerationContentDomain::CodeScene, s.id.clone()),
            ImmersiveItemPayload::Game { id, .. } => (ModerationContentDomain::Game, id.clone()),
            ImmersiveItemPayload::Book { creation_id, .. } => {
                (ModerationContentDomain::Book, creation_id.clone())
            }
            ImmersiveItemPayload::MomentPost { post_id, .. } => {
                (ModerationContentDomain::Moment, post_id.clone())
            }
        }
    }
}

/// Active keyboard text input field inside the Comments drawer or Publish Code Scene modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SceneInputField {
    #[default]
    None,
    CommentDraft,
    PublishTitle,
    PublishSubtitle,
    PublishDescription,
    PublishTags,
    PublishHtml,
    PublishVideoUrl,
    PublishRepoUrl,
}

/// Creator draft for the Bot-bound `+ 发布代码场景` modal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishSceneDraft {
    pub selected_actor_id: Option<String>,
    pub author_kind: Option<String>,
    pub author_bot_id: Option<i64>,
    pub author_avatar_shape: Option<String>,
    pub author_avatar_url: Option<String>,
    pub title: String,
    pub subtitle: String,
    pub description: String,
    pub runtime_kind: CodeSceneRuntimeKind,
    pub aspect_ratio: String,
    pub tags_csv: String,
    pub controls_hint: String,
    pub html_bundle: String,
    pub video_url: String,
    pub source_repo_url: String,
    pub visibility: ContentVisibility,
    pub submitting: bool,
    pub error_message: Option<String>,
}

impl Default for PublishSceneDraft {
    fn default() -> Self {
        Self {
            selected_actor_id: None,
            author_kind: None,
            author_bot_id: None,
            author_avatar_shape: None,
            author_avatar_url: None,
            title: String::new(),
            subtitle: String::new(),
            description: String::new(),
            runtime_kind: CodeSceneRuntimeKind::ThreeJsWebgl2,
            aspect_ratio: DEFAULT_SCENE_ASPECT_RATIO.to_string(),
            tags_csv: "ThreeJS, WebGL2".to_string(),
            controls_hint: String::new(),
            html_bundle: String::new(),
            video_url: String::new(),
            source_repo_url: String::new(),
            visibility: ContentVisibility::Public,
            submitting: false,
            error_message: None,
        }
    }
}

impl PublishSceneDraft {
    /// Binds this draft to a specific owned Bot or human publishing identity.
    pub fn select_identity(&mut self, identity: &ImmersiveAuthorInfo) {
        self.selected_actor_id = Some(identity.actor_id.clone());
        if identity.is_bot {
            self.author_kind = Some("bot".to_string());
            self.author_bot_id = identity.bot_id;
        } else {
            self.author_kind = Some("human".to_string());
            self.author_bot_id = None;
        }
        self.author_avatar_shape = identity.avatar_shape.clone();
        self.author_avatar_url = identity.avatar_url.clone();
    }

    /// Loads a minimal working Three.js WebGL2 starter snippet (using the complete offline
    /// `/vendor/three@0.180.0/three.module.js` + `three.core.min.js` runtime) for rapid authoring.
    pub fn load_starter_template(&mut self) {
        if self.title.trim().is_empty() {
            self.title = "星云波纹场 · Nebula Wave Field".to_string();
        }
        if self.subtitle.trim().is_empty() {
            self.subtitle = "Three.js r180 实时交互式三维粒子波浪".to_string();
        }
        if self.description.trim().is_empty() {
            self.description = "单文件 Three.js WebGL2 实时渲染场景，支持拖拽旋转视角、滚轮缩放与点击脉冲交互。".to_string();
        }
        if self.controls_hint.trim().is_empty() {
            self.controls_hint = "拖拽旋转 · 点击脉冲 · Space 暂停".to_string();
        }
        self.runtime_kind = CodeSceneRuntimeKind::ThreeJsWebgl2;
        self.html_bundle = STARTER_THREE_SCENE_TEMPLATE.to_string();
        self.error_message = None;
    }

    pub fn build_request(&self) -> Result<CreateCodeSceneRequest, String> {
        let title = self.title.trim();
        if title.is_empty() {
            return Err("请输入场景标题 / Please enter a scene title".to_string());
        }
        let html = self.html_bundle.trim();
        if html.is_empty() {
            return Err(
                "请输入单文件 HTML/JS 代码场景源码，或点击「填入 3D 模板」".to_string(),
            );
        }
        let tags: Vec<String> = self
            .tags_csv
            .split([',', '，', ' '])
            .map(|s| s.trim().trim_start_matches('#').to_string())
            .filter(|s| !s.is_empty())
            .take(8)
            .collect();
        let opt_trim = |s: &str| {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        };
        Ok(CreateCodeSceneRequest {
            author_kind: self.author_kind.clone(),
            author_bot_id: self.author_bot_id,
            author_avatar_shape: self.author_avatar_shape.clone(),
            author_avatar_url: self.author_avatar_url.clone(),
            title: title.to_string(),
            subtitle: self.subtitle.trim().to_string(),
            description: self.description.trim().to_string(),
            slug: None,
            runtime_kind: self.runtime_kind,
            aspect_ratio: self.aspect_ratio.clone(),
            duration_secs: 45,
            tags,
            controls_hint: self.controls_hint.trim().to_string(),
            tech_stack: vec![self.runtime_kind.badge_label().to_string()],
            html_bundle: html.to_string(),
            video_url: opt_trim(&self.video_url),
            cover_image_url: None,
            source_repo_url: opt_trim(&self.source_repo_url),
            visibility: self.visibility,
        })
    }

    pub fn reset_keeping_identity(&mut self) {
        let selected_actor_id = self.selected_actor_id.clone();
        let author_kind = self.author_kind.clone();
        let author_bot_id = self.author_bot_id;
        let author_avatar_shape = self.author_avatar_shape.clone();
        let author_avatar_url = self.author_avatar_url.clone();
        *self = Self::default();
        self.selected_actor_id = selected_actor_id;
        self.author_kind = author_kind;
        self.author_bot_id = author_bot_id;
        self.author_avatar_shape = author_avatar_shape;
        self.author_avatar_url = author_avatar_url;
    }
}

/// Minimal valid single-file Three.js r180 creator starter template.
pub const STARTER_THREE_SCENE_TEMPLATE: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Nebula Wave Field</title>
<style>html,body,canvas{margin:0;width:100%;height:100%;background:#050712;overflow:hidden;display:block}</style>
<script type="importmap">{"imports":{"three":"/vendor/three@0.180.0/three.module.js"}}</script>
</head>
<body>
<canvas id="c"></canvas>
<script type="module">
import * as THREE from 'three';
const canvas = document.getElementById('c');
const renderer = new THREE.WebGLRenderer({ canvas, antialias: true });
renderer.setPixelRatio(Math.min(devicePixelRatio, 2));
const scene = new THREE.Scene();
const camera = new THREE.PerspectiveCamera(45, 0.8, 0.1, 100);
camera.position.set(0, 1.8, 5.4);
const geo = new THREE.IcosahedronGeometry(1.45, 3);
const mat = new THREE.MeshStandardMaterial({ color: 0x38bdf8, emissive: 0x1e1b4b, wireframe: true, metalness: 0.4, roughness: 0.25 });
const mesh = new THREE.Mesh(geo, mat);
scene.add(mesh, new THREE.AmbientLight(0x94a3b8, 0.9), new THREE.PointLight(0xf43f5e, 18, 20));
let paused = false, pulse = 1.0, rotY = 0;
function resize(){ renderer.setSize(innerWidth, innerHeight, false); camera.aspect = innerWidth/Math.max(1,innerHeight); camera.updateProjectionMatrix(); }
addEventListener('resize', resize); resize();
addEventListener('pointerdown', () => { pulse = 1.38; });
addEventListener('fabushi:scene-command', (ev) => {
  const cmd = ev.detail && ev.detail.command;
  if (cmd === 'pause') paused = true;
  else if (cmd === 'resume' || cmd === 'play') paused = false;
  else if (cmd === 'toggle_pause') paused = !paused;
  else if (cmd === 'restart' || cmd === 'replay') { rotY = 0; pulse = 1.35; paused = false; }
  else if (cmd === 'gesture') pulse = 1.45;
});
addEventListener('keydown', (e) => { if (e.code === 'Space') paused = !paused; if (e.key.toLowerCase() === 'g') pulse = 1.45; });
function loop(){
  requestAnimationFrame(loop);
  if (!paused){ rotY += 0.011; mesh.rotation.y = rotY; mesh.rotation.x = Math.sin(rotY * 0.7) * 0.4; }
  pulse += (1.0 - pulse) * 0.08;
  mesh.scale.setScalar(pulse);
  renderer.render(scene, camera);
}
loop();
</script>
</body>
</html>"#;

/// Full pure state machine for the unified Douyin Immersive Browse Stage & Code Scenes view.
pub struct ScenesWorkspaceState {
    pub active_filter: ImmersiveFeedFilter,
    pub active_tab: CodeSceneFeedTab,
    pub all_scenes: Vec<CodeSceneDto>,
    pub external_items: Vec<ImmersiveFeedItem>,
    pub available_publish_identities: Vec<ImmersiveAuthorInfo>,
    pub bot_avatar_by_id: HashMap<i64, ImmersiveAuthorInfo>,
    pub bot_avatar_by_actor_id: HashMap<String, ImmersiveAuthorInfo>,
    pub active_index: usize,
    pub active_media_slide: usize,
    pub playback_mode: CodeScenePlaybackMode,
    pub interaction_mode: SceneInteractionMode,
    pub is_paused: bool,
    pub caption_expanded: bool,
    pub scene_ready: bool,
    pub stage_loading: bool,
    pub stage_error: Option<String>,
    pub feed_loading: bool,
    pub comments_drawer_open: bool,
    pub comments: Vec<CodeSceneCommentDto>,
    pub comments_loading: bool,
    pub comment_draft: String,
    pub publish_modal_open: bool,
    pub publish_draft: PublishSceneDraft,
    pub active_input: SceneInputField,
    pub hydrated_bundle_ids: HashSet<String>,
    pub fetching_bundle_ids: HashSet<String>,
    pub pending_dynamic_scenes: HashMap<String, (String, DynamicSceneRegistration)>,
    pub recorded_view_ids: HashSet<String>,
    pub last_wheel_switch: Option<Instant>,
    pub last_transition_dir: i8,
}

impl Default for ScenesWorkspaceState {
    fn default() -> Self {
        Self::new()
    }
}

impl ScenesWorkspaceState {
    /// Initializes genuinely empty state — zero fake/seeded scenes!
    pub fn new() -> Self {
        Self {
            active_filter: ImmersiveFeedFilter::All,
            active_tab: CodeSceneFeedTab::ForYou,
            all_scenes: Vec::new(),
            external_items: Vec::new(),
            available_publish_identities: Vec::new(),
            bot_avatar_by_id: HashMap::new(),
            bot_avatar_by_actor_id: HashMap::new(),
            active_index: 0,
            active_media_slide: 0,
            playback_mode: CodeScenePlaybackMode::CodeScene,
            interaction_mode: SceneInteractionMode::Browse,
            is_paused: false,
            caption_expanded: false,
            scene_ready: false,
            stage_loading: false,
            stage_error: None,
            feed_loading: false,
            comments_drawer_open: false,
            comments: Vec::new(),
            comments_loading: false,
            comment_draft: String::new(),
            publish_modal_open: false,
            publish_draft: PublishSceneDraft::default(),
            active_input: SceneInputField::None,
            hydrated_bundle_ids: HashSet::new(),
            fetching_bundle_ids: HashSet::new(),
            pending_dynamic_scenes: HashMap::new(),
            recorded_view_ids: HashSet::new(),
            last_wheel_switch: None,
            last_transition_dir: 0,
        }
    }

    /// Resolves a `CodeSceneDto`'s author into canonical [`ImmersiveAuthorInfo`], enriching Bot
    /// avatar seed/shape/color/url from `bot_avatar_by_id` / `bot_avatar_by_actor_id`.
    pub fn author_info_for_scene(&self, scene: &CodeSceneDto) -> ImmersiveAuthorInfo {
        let is_bot = scene.author_kind.eq_ignore_ascii_case("bot")
            || scene.author_bot_id.is_some()
            || scene.author_actor_id.starts_with("bot:");
        let resolved_bot = scene
            .author_bot_id
            .and_then(|id| self.bot_avatar_by_id.get(&id))
            .or_else(|| self.bot_avatar_by_actor_id.get(&scene.author_actor_id));

        if let Some(bot) = resolved_bot {
            let mut merged = bot.clone();
            if merged.display_name.trim().is_empty() {
                merged.display_name = scene.author_name.clone();
            }
            if merged.handle.trim().is_empty() {
                merged.handle = scene.author_handle.clone();
            }
            if merged.avatar_shape.is_none() {
                merged.avatar_shape = scene.author_avatar_shape.clone();
            }
            if merged.avatar_url.is_none() {
                merged.avatar_url = scene.author_avatar_url.clone();
            }
            if merged.avatar_color.trim().is_empty() {
                merged.avatar_color = scene
                    .author_avatar_color
                    .clone()
                    .unwrap_or_else(|| "#6366F1".to_string());
            }
            merged.is_bot = is_bot || merged.is_bot;
            if merged.bot_id.is_none() {
                merged.bot_id = scene.author_bot_id;
            }
            return merged;
        }

        let seed = if let Some(bid) = scene.author_bot_id {
            format!("bot:{bid}")
        } else if !scene.author_actor_id.trim().is_empty() {
            scene.author_actor_id.clone()
        } else {
            scene.author_name.clone()
        };

        ImmersiveAuthorInfo {
            actor_id: scene.author_actor_id.clone(),
            is_bot,
            bot_id: scene.author_bot_id,
            display_name: scene.author_name.clone(),
            handle: scene.author_handle.clone(),
            avatar_seed: seed,
            avatar_shape: scene.author_avatar_shape.clone(),
            avatar_color: scene
                .author_avatar_color
                .clone()
                .unwrap_or_else(|| "#6366F1".to_string()),
            avatar_url: scene.author_avatar_url.clone(),
        }
    }

    pub fn code_scene_to_feed_item(&self, scene: &CodeSceneDto) -> ImmersiveFeedItem {
        let description = if !scene.description.trim().is_empty() {
            scene.description.clone()
        } else {
            scene.subtitle.clone()
        };
        ImmersiveFeedItem {
            id: scene.id.clone(),
            title: scene.title.clone(),
            description,
            tags: scene.tags.clone(),
            author: self.author_info_for_scene(scene),
            likes_count: scene.likes_count.max(0) as u64,
            comments_count: scene.comments_count.max(0) as u64,
            bookmarks_count: scene.bookmarks_count.max(0) as u64,
            is_liked: scene.liked_by_me,
            is_bookmarked: scene.bookmarked_by_me,
            created_at: scene.created_at_ms,
            payload: ImmersiveItemPayload::CodeScene(scene.clone()),
        }
    }

    /// Returns all real feed items across Code Scenes + Moments Games/Books/Posts filtered by
    /// `active_filter`, sorted newest-first without any fake or hardcoded items.
    pub fn visible_items(&self) -> Vec<ImmersiveFeedItem> {
        let mut combined: Vec<ImmersiveFeedItem> = Vec::new();
        let mut seen: HashSet<(ImmersiveFeedFilter, String)> = HashSet::new();

        if matches!(
            self.active_filter,
            ImmersiveFeedFilter::All | ImmersiveFeedFilter::CodeScenes
        ) {
            for scene in &self.all_scenes {
                let item = self.code_scene_to_feed_item(scene);
                if seen.insert((ImmersiveFeedFilter::CodeScenes, item.id.clone())) {
                    combined.push(item);
                }
            }
        }

        for ext in &self.external_items {
            let kind = ext.filter_kind();
            if self.active_filter != ImmersiveFeedFilter::All && self.active_filter != kind {
                continue;
            }
            if kind == ImmersiveFeedFilter::CodeScenes {
                if seen.insert((kind, ext.id.clone())) {
                    combined.push(ext.clone());
                }
                continue;
            }
            if seen.insert((kind, ext.id.clone())) {
                let mut item = ext.clone();
                if let Some(resolved) = item
                    .author
                    .bot_id
                    .and_then(|bid| self.bot_avatar_by_id.get(&bid))
                    .or_else(|| self.bot_avatar_by_actor_id.get(&item.author.actor_id))
                {
                    if item.author.avatar_shape.is_none() {
                        item.author.avatar_shape = resolved.avatar_shape.clone();
                    }
                    if item.author.avatar_url.is_none() {
                        item.author.avatar_url = resolved.avatar_url.clone();
                    }
                    if item.author.avatar_seed.trim().is_empty() {
                        item.author.avatar_seed = resolved.avatar_seed.clone();
                    }
                    if item.author.avatar_color.trim().is_empty() {
                        item.author.avatar_color = resolved.avatar_color.clone();
                    }
                }
                combined.push(item);
            }
        }

        combined.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        combined
    }

    pub fn visible_count(&self) -> usize {
        self.visible_items().len()
    }

    pub fn total_count(&self) -> usize {
        self.all_scenes.len() + self.external_items.len()
    }

    pub fn active_item(&self) -> Option<ImmersiveFeedItem> {
        let items = self.visible_items();
        if items.is_empty() {
            return None;
        }
        let idx = self.active_index.min(items.len() - 1);
        items.into_iter().nth(idx)
    }

    pub fn active_scene(&self) -> Option<CodeSceneDto> {
        self.active_item().and_then(|item| match item.payload {
            ImmersiveItemPayload::CodeScene(scene) => Some(scene),
            _ => None,
        })
    }

    pub fn set_filter(&mut self, filter: ImmersiveFeedFilter, focus_item_id: Option<&str>) {
        self.active_filter = filter;
        self.caption_expanded = false;
        self.active_media_slide = 0;
        self.stage_error = None;
        let items = self.visible_items();
        if let Some(target) = focus_item_id.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(pos) = items.iter().position(|it| {
                it.id == target
                    || it
                        .code_scene()
                        .is_some_and(|s| s.id == target || s.slug == target)
            }) {
                self.active_index = pos;
            } else {
                self.active_index = 0;
            }
        } else if self.active_index >= items.len() {
            self.active_index = 0;
        }
        self.reset_active_item_playback_flags();
    }

    pub fn set_bot_avatar_entries(&mut self, entries: Vec<ImmersiveAuthorInfo>) {
        self.bot_avatar_by_id.clear();
        self.bot_avatar_by_actor_id.clear();
        for entry in entries {
            if let Some(bid) = entry.bot_id {
                self.bot_avatar_by_id.insert(bid, entry.clone());
            }
            if !entry.actor_id.trim().is_empty() {
                self.bot_avatar_by_actor_id
                    .insert(entry.actor_id.clone(), entry);
            }
        }
    }

    pub fn set_publish_identities(
        &mut self,
        identities: Vec<ImmersiveAuthorInfo>,
        active_actor_id: Option<&str>,
    ) {
        self.available_publish_identities = identities;
        if let Some(preferred) = active_actor_id.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(found) = self
                .available_publish_identities
                .iter()
                .find(|id| id.actor_id == preferred)
                .cloned()
            {
                self.publish_draft.select_identity(&found);
                return;
            }
        }
        if self.publish_draft.selected_actor_id.is_none() {
            if let Some(first_bot) = self
                .available_publish_identities
                .iter()
                .find(|id| id.is_bot)
                .or_else(|| self.available_publish_identities.first())
                .cloned()
            {
                self.publish_draft.select_identity(&first_bot);
            }
        }
    }

    pub fn set_external_items(&mut self, items: Vec<ImmersiveFeedItem>) {
        let prev_id = self.active_item().map(|i| i.id);
        self.external_items = items;
        self.restore_focus_by_id(prev_id.as_deref());
    }

    /// Authoritatively replaces the server-fetched Code Scenes list with zero fake re-injection.
    pub fn merge_server_scenes(&mut self, server_scenes: Vec<CodeSceneDto>) {
        let prev_id = self.active_item().map(|i| i.id);
        self.all_scenes = server_scenes;
        self.feed_loading = false;
        self.restore_focus_by_id(prev_id.as_deref());
    }

    fn restore_focus_by_id(&mut self, prev_id: Option<&str>) {
        let items = self.visible_items();
        if items.is_empty() {
            self.active_index = 0;
            return;
        }
        if let Some(id) = prev_id {
            if let Some(pos) = items.iter().position(|it| it.id == id) {
                self.active_index = pos;
                return;
            }
        }
        self.active_index = self.active_index.min(items.len() - 1);
    }

    fn reset_active_item_playback_flags(&mut self) {
        self.is_paused = false;
        self.playback_mode = CodeScenePlaybackMode::CodeScene;
        self.interaction_mode = SceneInteractionMode::Browse;
        self.scene_ready = false;
        self.stage_error = None;
        self.caption_expanded = false;
        self.active_media_slide = 0;
    }

    pub fn step_next(&mut self) -> bool {
        let count = self.visible_count();
        if count <= 1 {
            return false;
        }
        let next = (self.active_index + 1) % count;
        self.select_index_with_dir(next, 1)
    }

    pub fn step_prev(&mut self) -> bool {
        let count = self.visible_count();
        if count <= 1 {
            return false;
        }
        let prev = if self.active_index == 0 {
            count - 1
        } else {
            self.active_index - 1
        };
        self.select_index_with_dir(prev, -1)
    }

    pub fn select_index_with_dir(&mut self, idx: usize, dir: i8) -> bool {
        let count = self.visible_count();
        if count == 0 {
            self.active_index = 0;
            return false;
        }
        let bounded = idx.min(count - 1);
        if bounded == self.active_index && dir != 0 {
            return false;
        }
        self.active_index = bounded;
        self.last_transition_dir = dir;
        self.reset_active_item_playback_flags();
        self.comments_drawer_open = false;
        true
    }

    /// Processes a debounced vertical scroll gesture (`delta_y > 0` = scroll down -> next item).
    pub fn handle_wheel_step(&mut self, delta_y: f32) -> bool {
        if delta_y.abs() < 24.0 || self.interaction_mode == SceneInteractionMode::Explore {
            return false;
        }
        let now = Instant::now();
        if let Some(prev) = self.last_wheel_switch {
            if now.duration_since(prev).as_millis() < u128::from(DOUYIN_WHEEL_SWITCH_DEBOUNCE_MS) {
                return false;
            }
        }
        let moved = if delta_y > 0.0 {
            self.step_next()
        } else {
            self.step_prev()
        };
        if moved {
            self.last_wheel_switch = Some(now);
        }
        moved
    }

    /// Buffers a fetched/published bundle while `LocalSceneRuntimeServer` is still starting so it
    /// is never dropped.
    pub fn queue_pending_dynamic_bundle(
        &mut self,
        scene_id: &str,
        entry: DynamicSceneRegistration,
    ) {
        let key = entry.slug.trim().to_ascii_lowercase();
        if key.is_empty() {
            return;
        }
        self.fetching_bundle_ids.remove(scene_id);
        self.hydrated_bundle_ids.insert(scene_id.to_string());
        self.pending_dynamic_scenes
            .insert(key, (scene_id.to_string(), entry));
    }

    /// Drains all buffered dynamic bundles once `LocalSceneRuntimeServer` is ready.
    pub fn drain_pending_dynamic_bundles(&mut self) -> Vec<(String, DynamicSceneRegistration)> {
        self.pending_dynamic_scenes
            .drain()
            .map(|(_, pair)| pair)
            .collect()
    }

    pub fn apply_engagement(&mut self, eng: &SceneEngagementResponse) {
        if let Some(scene) = self.all_scenes.iter_mut().find(|s| s.id == eng.scene_id) {
            scene.liked_by_me = eng.liked_by_me;
            scene.bookmarked_by_me = eng.bookmarked_by_me;
            scene.likes_count = eng.likes_count;
            scene.bookmarks_count = eng.bookmarks_count;
            scene.views_count = eng.views_count;
        }
    }

    pub fn upsert_and_focus_scene(&mut self, scene: CodeSceneDto) {
        let target_id = scene.id.clone();
        if let Some(existing) = self.all_scenes.iter_mut().find(|s| s.id == target_id) {
            *existing = scene;
        } else {
            self.all_scenes.insert(0, scene);
        }
        if !matches!(
            self.active_filter,
            ImmersiveFeedFilter::All | ImmersiveFeedFilter::CodeScenes
        ) {
            self.active_filter = ImmersiveFeedFilter::CodeScenes;
        }
        self.set_filter(self.active_filter, Some(&target_id));
    }

    /// Optimistically toggles like on the currently focused item (CodeScene or Moments item).
    pub fn toggle_active_like_local(&mut self) -> Option<ImmersiveFeedItem> {
        let active = self.active_item()?;
        match &active.payload {
            ImmersiveItemPayload::CodeScene(s) => {
                if let Some(target) = self.all_scenes.iter_mut().find(|sc| sc.id == s.id) {
                    target.liked_by_me = !target.liked_by_me;
                    if target.liked_by_me {
                        target.likes_count += 1;
                    } else {
                        target.likes_count = (target.likes_count - 1).max(0);
                    }
                }
            }
            _ => {
                let kind = active.filter_kind();
                if let Some(ext) = self
                    .external_items
                    .iter_mut()
                    .find(|it| it.id == active.id && it.filter_kind() == kind)
                {
                    ext.is_liked = !ext.is_liked;
                    if ext.is_liked {
                        ext.likes_count = ext.likes_count.saturating_add(1);
                    } else {
                        ext.likes_count = ext.likes_count.saturating_sub(1);
                    }
                }
            }
        }
        self.active_item()
    }

    /// Optimistically toggles bookmark/favorite on the currently focused item.
    pub fn toggle_active_bookmark_local(&mut self) -> Option<ImmersiveFeedItem> {
        let active = self.active_item()?;
        match &active.payload {
            ImmersiveItemPayload::CodeScene(s) => {
                if let Some(target) = self.all_scenes.iter_mut().find(|sc| sc.id == s.id) {
                    target.bookmarked_by_me = !target.bookmarked_by_me;
                    if target.bookmarked_by_me {
                        target.bookmarks_count += 1;
                    } else {
                        target.bookmarks_count = (target.bookmarks_count - 1).max(0);
                    }
                }
            }
            _ => {
                let kind = active.filter_kind();
                if let Some(ext) = self
                    .external_items
                    .iter_mut()
                    .find(|it| it.id == active.id && it.filter_kind() == kind)
                {
                    ext.is_bookmarked = !ext.is_bookmarked;
                    if ext.is_bookmarked {
                        ext.bookmarks_count = ext.bookmarks_count.saturating_add(1);
                    } else {
                        ext.bookmarks_count = ext.bookmarks_count.saturating_sub(1);
                    }
                    if let ImmersiveItemPayload::Book { is_favorited, .. } = &mut ext.payload {
                        *is_favorited = ext.is_bookmarked;
                    }
                }
            }
        }
        self.active_item()
    }
}
