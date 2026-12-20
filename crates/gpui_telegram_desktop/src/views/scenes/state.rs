//! Pure state machine, polymorphic Douyin feed models, Bot-bound publish draft, and pending
//! dynamic bundle buffer for the unified Immersive Browse Stage (`ScenesWorkspace`).
//!
//! Zero fake/builtin seed scenes: fresh state starts genuinely empty and only displays real
//! server-loaded Code Scenes and real Moments items (Games, Books, Moments posts).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use fabushi_harness::scenes::{DynamicSceneRegistration, SceneInteractionMode};
use gpui_telegram_proto::fabushi_scenes_contracts::{
    CodeSceneCommentDto, CodeSceneDto, CodeSceneFeedTab, CodeScenePlaybackMode,
    CodeSceneRuntimeKind, CreateCodeSceneRequest, DEFAULT_SCENE_ASPECT_RATIO,
    SceneEngagementResponse,
};
use gpui_telegram_proto::miniapp_package_contracts::{
    AppDistributionKind, CameraTourMode, CameraTourSpec, InteractiveAssetKind,
    InteractivePluginSpec,
};
use gpui_telegram_proto::moderation_contracts::ContentVisibility;

use super::pool::{MAX_LIVE_POOL_SLOTS, ScenePerfTier, SwipeWheelController};

/// Minimum cooldown between consecutive Douyin-style wheel/trackpad item switches.
pub const DOUYIN_WHEEL_SWITCH_DEBOUNCE_MS: u64 = 300;

/// Maximum concurrent in-flight cloud `.fapp` lookahead prefetch downloads (`N+1`, `N+2`, `N+3`).
pub const MAX_CONCURRENT_CLOUD_PREFETCHES: usize = 3;

/// Live guided-camera-tour playback state synchronized from `window.__FABUSHI_SCENE_HOST__`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TourPlaybackState {
    #[default]
    None,
    Playing,
    Paused,
    Interactive,
}

impl TourPlaybackState {
    pub fn parse_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "playing" | "tour" | "running" | "active" => Self::Playing,
            "paused" | "pause" => Self::Paused,
            "interactive" | "explore" | "takeover" | "user" => Self::Interactive,
            _ => Self::None,
        }
    }
}

/// Target artifact mode inside the unified `+ 发布 / 接入` creator modal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PublishTargetMode {
    /// Package HTML/3D/Game/2D asset into a standard `.fapp` plugin, install locally, and
    /// optionally publish to the Plugin Market (appears immediately in both Market & 刷一刷).
    #[default]
    InteractivePlugin,
    /// Register an online Web App / Web Game (`HostedUrl`) into local apps & 刷一刷.
    OnlineWebGame,
    /// Onboard an external website via URL as a federated Site-as-a-Bot (identity + Skills +
    /// MiniApps/Games + Goods + Swipe Feed content).
    ExternalSiteBot,
    /// Publish a standalone live Code Scene to `/api/v1/fabushi/scenes`.
    CodeScene,
}

impl PublishTargetMode {
    pub const ALL: [Self; 4] = [
        Self::InteractivePlugin,
        Self::OnlineWebGame,
        Self::ExternalSiteBot,
        Self::CodeScene,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InteractivePlugin => "interactive_plugin",
            Self::OnlineWebGame => "online_web_game",
            Self::ExternalSiteBot => "external_site_bot",
            Self::CodeScene => "code_scene",
        }
    }
}

/// Legacy category filter enum retained for API/test compatibility; the unified 刷一刷 feed
/// streams all UI plugins, 3D worlds, games, and interactive code scenes without a category bar.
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

/// Polymorphic domain payload for a single full-screen item in the immersive swipe feed.
#[derive(Clone, Debug)]
pub enum ImmersiveItemPayload {
    /// Installable `.fapp` UI plugin / 3D world / game / 2D animation OR online `HostedUrl` Web Game.
    UiPlugin {
        app_id: String,
        slug: String,
        version: String,
        category: String,
        icon_emoji: Option<String>,
        distribution_kind: AppDistributionKind,
        launch_url: Option<String>,
        download_url: Option<String>,
        local_fapp_path: Option<String>,
        installed: bool,
        interactive: Option<InteractivePluginSpec>,
        featured_rank: Option<u32>,
    },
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

/// Unified vertical feed item for "刷一刷" (live UI plugins, 3D worlds, games, and Code Scenes).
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
            ImmersiveItemPayload::UiPlugin {
                category,
                interactive,
                ..
            } => {
                if interactive
                    .as_ref()
                    .is_some_and(|s| s.asset_kind.is_game())
                    || category.eq_ignore_ascii_case("game")
                {
                    ImmersiveFeedFilter::Games
                } else {
                    ImmersiveFeedFilter::CodeScenes
                }
            }
            ImmersiveItemPayload::CodeScene(_) => ImmersiveFeedFilter::CodeScenes,
            ImmersiveItemPayload::Game { .. } => ImmersiveFeedFilter::Games,
            ImmersiveItemPayload::Book { .. } => ImmersiveFeedFilter::Books,
            ImmersiveItemPayload::MomentPost { .. } => ImmersiveFeedFilter::Moments,
        }
    }

    /// Returns `true` for interactive UI plugins, 3D worlds, games, 2D animations, and Code Scenes
    /// eligible for the unified 刷一刷 feed (strictly excluding non-UI books & text/photo moments).
    pub fn is_swipe_ui_item(&self) -> bool {
        match &self.payload {
            ImmersiveItemPayload::UiPlugin { interactive, .. } => interactive
                .as_ref()
                .map_or(true, |spec| spec.has_ui && spec.swipe_feed_eligible),
            ImmersiveItemPayload::CodeScene(_) | ImmersiveItemPayload::Game { .. } => true,
            ImmersiveItemPayload::Book { .. } | ImmersiveItemPayload::MomentPost { .. } => false,
        }
    }

    pub fn kind_badge(&self, lang: &str) -> &'static str {
        let zh = lang.starts_with("zh");
        match &self.payload {
            ImmersiveItemPayload::UiPlugin {
                distribution_kind,
                interactive,
                category,
                ..
            } => {
                if let Some(spec) = interactive {
                    return match spec.asset_kind {
                        InteractiveAssetKind::Scene3d => {
                            if zh { "3D 场景" } else { "3D Scene" }
                        }
                        InteractiveAssetKind::Game3d => {
                            if zh { "3D 游戏" } else { "3D Game" }
                        }
                        InteractiveAssetKind::Game2d => {
                            if zh { "2D 游戏" } else { "2D Game" }
                        }
                        InteractiveAssetKind::Animation2d => {
                            if zh { "2D 动画" } else { "2D Animation" }
                        }
                        InteractiveAssetKind::WebGame => {
                            if zh { "在线 Web 游戏" } else { "Web Game" }
                        }
                        InteractiveAssetKind::UiPlugin => {
                            if *distribution_kind == AppDistributionKind::HostedUrl {
                                if zh { "在线 Web 应用" } else { "Web App" }
                            } else if zh {
                                "UI 插件"
                            } else {
                                "UI Plugin"
                            }
                        }
                    };
                }
                if *distribution_kind == AppDistributionKind::HostedUrl {
                    if category.eq_ignore_ascii_case("game") {
                        if zh { "在线 Web 游戏" } else { "Web Game" }
                    } else if zh {
                        "在线 Web 应用"
                    } else {
                        "Web App"
                    }
                } else if category.eq_ignore_ascii_case("game") {
                    if zh { "互动游戏" } else { "Game" }
                } else if zh {
                    "UI 插件"
                } else {
                    "UI Plugin"
                }
            }
            ImmersiveItemPayload::CodeScene(_) => {
                if zh { "3D 场景" } else { "Code Scene" }
            }
            ImmersiveItemPayload::Game { .. } => {
                if zh { "互动游戏" } else { "Game" }
            }
            ImmersiveItemPayload::Book { .. } => {
                if zh { "电子图书" } else { "Book" }
            }
            ImmersiveItemPayload::MomentPost { .. } => {
                if zh { "动态图文" } else { "Moment" }
            }
        }
    }

    pub fn code_scene(&self) -> Option<&CodeSceneDto> {
        match &self.payload {
            ImmersiveItemPayload::CodeScene(scene) => Some(scene),
            _ => None,
        }
    }

    pub fn ui_plugin_app_id(&self) -> Option<&str> {
        match &self.payload {
            ImmersiveItemPayload::UiPlugin { app_id, .. } => Some(app_id.as_str()),
            ImmersiveItemPayload::Game { app_id, .. } => app_id.as_deref(),
            _ => None,
        }
    }

    pub fn local_fapp_path(&self) -> Option<&str> {
        match &self.payload {
            ImmersiveItemPayload::UiPlugin {
                local_fapp_path, ..
            } => local_fapp_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            _ => None,
        }
    }

    /// Stable cache key used by `fabushi_harness::scenes::ScenePosterCache` to persist
    /// auto-captured first-frame JPEG posters across restarts.
    pub fn poster_cache_key(&self) -> String {
        match &self.payload {
            ImmersiveItemPayload::UiPlugin {
                app_id, version, ..
            } => format!(
                "fapp:{}@{}",
                app_id.trim().to_ascii_lowercase(),
                version.trim()
            ),
            ImmersiveItemPayload::CodeScene(scene) => {
                format!("scene:{}@{}", scene.id.trim(), scene.updated_at_ms)
            }
            ImmersiveItemPayload::Game { id, app_id, .. } => {
                if let Some(aid) = app_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    format!("game:{}", aid.to_ascii_lowercase())
                } else {
                    format!("game:{}", id.trim())
                }
            }
            _ => format!("item:{}", self.id.trim()),
        }
    }

    pub fn icon_emoji(&self) -> &str {
        match &self.payload {
            ImmersiveItemPayload::UiPlugin {
                icon_emoji,
                interactive,
                ..
            } => {
                if let Some(em) = icon_emoji.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    return em;
                }
                match interactive.as_ref().map(|s| s.asset_kind) {
                    Some(InteractiveAssetKind::Scene3d) => "🌍",
                    Some(InteractiveAssetKind::Game3d) => "🎮",
                    Some(InteractiveAssetKind::Game2d) => "🕹️",
                    Some(InteractiveAssetKind::Animation2d) => "🎬",
                    Some(InteractiveAssetKind::WebGame) => "🌐",
                    _ => "✨",
                }
            }
            ImmersiveItemPayload::CodeScene(_) => "✨",
            ImmersiveItemPayload::Game { .. } => "🎮",
            ImmersiveItemPayload::Book { .. } => "📖",
            ImmersiveItemPayload::MomentPost { .. } => "📝",
        }
    }

    pub fn tour_spec(&self) -> Option<&CameraTourSpec> {
        match &self.payload {
            ImmersiveItemPayload::UiPlugin { interactive, .. } => {
                interactive.as_ref().and_then(|s| s.tour.as_ref())
            }
            _ => None,
        }
    }

    pub fn supports_tour(&self) -> bool {
        match &self.payload {
            ImmersiveItemPayload::UiPlugin { interactive, .. } => interactive
                .as_ref()
                .and_then(|s| s.tour.as_ref())
                .is_some_and(|t| t.supported && t.mode != CameraTourMode::None),
            ImmersiveItemPayload::CodeScene(_) => true,
            _ => false,
        }
    }

    pub fn should_autoplay_tour(&self) -> bool {
        match &self.payload {
            ImmersiveItemPayload::UiPlugin {
                distribution_kind,
                interactive,
                ..
            } => {
                if *distribution_kind == AppDistributionKind::HostedUrl {
                    return false;
                }
                if let Some(spec) = interactive {
                    if let Some(ref tour) = spec.tour {
                        return tour.supported
                            && tour.auto_play_on_feed
                            && tour.mode != CameraTourMode::None;
                    }
                    return matches!(
                        spec.asset_kind,
                        InteractiveAssetKind::Scene3d | InteractiveAssetKind::Animation2d
                    );
                }
                false
            }
            ImmersiveItemPayload::CodeScene(_) => true,
            _ => false,
        }
    }

    /// Determines the initial interaction posture when this item swipes into view:
    /// - Guided-tour 3D scenes & animations start in `Browse` (tour auto-plays, wheel switches
    ///   cards, direct click/drag on canvas seamlessly switches to `Explore`).
    /// - Playable games, `HostedUrl` web games, and pure UI plugins (e.g. 全球法布施) start
    ///   directly in `Explore` so users can interact immediately with zero click gate.
    pub fn initial_interaction_mode(&self) -> SceneInteractionMode {
        if self.should_autoplay_tour() {
            SceneInteractionMode::Browse
        } else {
            SceneInteractionMode::Explore
        }
    }

    pub fn controls_hint(&self) -> Option<&str> {
        match &self.payload {
            ImmersiveItemPayload::UiPlugin { interactive, .. } => interactive
                .as_ref()
                .and_then(|s| s.controls_hint.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            ImmersiveItemPayload::CodeScene(s) => {
                let h = s.controls_hint.trim();
                (!h.is_empty()).then_some(h)
            }
            _ => None,
        }
    }

    /// Returns the declared cover asset path or cover URL for instant loading-card presentation.
    pub fn cover_asset(&self) -> Option<&str> {
        match &self.payload {
            ImmersiveItemPayload::UiPlugin { interactive, .. } => interactive
                .as_ref()
                .and_then(|s| s.cover_asset.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            ImmersiveItemPayload::CodeScene(s) => s
                .cover_image_url
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty()),
            ImmersiveItemPayload::Game { cover_url, .. } => cover_url
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty()),
            _ => None,
        }
    }

    /// Returns `true` when this item is an interactive 2D/3D/Web game where Arrow/WASD/Space
    /// keys belong strictly to gameplay rather than feed scrolling.
    pub fn is_playable_game(&self) -> bool {
        match &self.payload {
            ImmersiveItemPayload::UiPlugin {
                category,
                interactive,
                ..
            } => {
                interactive
                    .as_ref()
                    .is_some_and(|s| s.asset_kind.is_game())
                    || category.eq_ignore_ascii_case("game")
            }
            ImmersiveItemPayload::Game { .. } => true,
            _ => false,
        }
    }

    /// Canonical lowercase slug emitted by `window.__FABUSHI_SCENE_HOST__` bridge events for
    /// strict per-slide event filtering (eliminates cross-slide state contamination).
    pub fn stage_slug(&self) -> String {
        match &self.payload {
            ImmersiveItemPayload::UiPlugin { slug, app_id, .. } => {
                let s = slug.trim();
                if !s.is_empty() {
                    s.to_ascii_lowercase()
                } else {
                    app_id.trim().to_ascii_lowercase()
                }
            }
            ImmersiveItemPayload::CodeScene(scene) => scene.slug.trim().to_ascii_lowercase(),
            ImmersiveItemPayload::Game { id, .. } => id.trim().to_ascii_lowercase(),
            _ => self.id.trim().to_ascii_lowercase(),
        }
    }

    /// Returns `true` when gameplay/navigation keys (`Arrow*`, `WASD`, `Space`, `J`/`K`/`R`/`T`)
    /// must pass directly into the live WebView/CEF game rather than being hijacked by host UI.
    pub fn should_protect_game_keys(&self, current_mode: SceneInteractionMode) -> bool {
        current_mode == SceneInteractionMode::Explore
            || self.is_playable_game()
            || self.is_hosted_url_plugin()
    }

    pub fn is_hosted_url_plugin(&self) -> bool {
        match &self.payload {
            ImmersiveItemPayload::UiPlugin {
                distribution_kind,
                launch_url,
                ..
            } => {
                *distribution_kind == AppDistributionKind::HostedUrl
                    && launch_url.as_deref().is_some_and(|u| !u.trim().is_empty())
            }
            ImmersiveItemPayload::Game {
                launch_url,
                app_id,
                is_installed,
                ..
            } => {
                !*is_installed
                    && app_id.is_none()
                    && launch_url.as_deref().is_some_and(|u| !u.trim().is_empty())
            }
            _ => false,
        }
    }

    pub fn hosted_launch_url(&self) -> Option<&str> {
        match &self.payload {
            ImmersiveItemPayload::UiPlugin {
                distribution_kind: AppDistributionKind::HostedUrl,
                launch_url,
                ..
            } => launch_url.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            ImmersiveItemPayload::Game { launch_url, .. } => {
                launch_url.as_deref().map(str::trim).filter(|s| !s.is_empty())
            }
            _ => None,
        }
    }

    /// Returns `true` for EVERY UI plugin, 3D world, game, 2D animation, and Code Scene —
    /// eliminating static "▶ Play" gate cards so all swipe items render live immediately.
    pub fn uses_live_webview(&self) -> bool {
        matches!(
            self.payload,
            ImmersiveItemPayload::UiPlugin { .. }
                | ImmersiveItemPayload::CodeScene(_)
                | ImmersiveItemPayload::Game { .. }
        )
    }

    /// Resolves a verified `.fworld` v2 slug from `store` (bundled/local disk or cloud manifest)
    /// when this feed item has a real compiled `.fworld` archive. Returns `None` for non-compiled
    /// UI miniapps (e.g. `全球法布施`), 2D games, `HostedUrl` apps, Books, and Moments.
    pub fn resolve_fworld_slug(&self, store: &fabushi_harness::fworld::FWorldStore) -> Option<String> {
        if !self.uses_live_webview() || self.is_hosted_url_plugin() {
            return None;
        }
        match &self.payload {
            ImmersiveItemPayload::UiPlugin { app_id, slug, .. } => {
                store.resolve_fworld_slug_for_item(app_id, slug)
            }
            ImmersiveItemPayload::CodeScene(scene) => {
                store.resolve_fworld_slug_for_item("", &scene.slug)
            }
            ImmersiveItemPayload::Game { id, app_id, .. } => {
                store.resolve_fworld_slug_for_item(app_id.as_deref().unwrap_or(""), id)
            }
            _ => None,
        }
    }

    pub fn moderation_domain_and_target(
        &self,
    ) -> (
        gpui_telegram_proto::moderation_contracts::ModerationContentDomain,
        String,
    ) {
        use gpui_telegram_proto::moderation_contracts::ModerationContentDomain;
        match &self.payload {
            ImmersiveItemPayload::UiPlugin {
                app_id,
                category,
                interactive,
                ..
            } => {
                let is_game = interactive.as_ref().is_some_and(|s| s.asset_kind.is_game())
                    || category.eq_ignore_ascii_case("game");
                let domain = if is_game {
                    ModerationContentDomain::Game
                } else {
                    ModerationContentDomain::MiniApp
                };
                (domain, app_id.clone())
            }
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

/// Active keyboard text input field inside the Comments drawer or Publish modal.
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
    PublishLaunchUrl,
    PublishSiteUrl,
    PublishVideoUrl,
    PublishRepoUrl,
}

/// Summary of an onboarded external federated website ("Site-as-a-Bot") shown in the 刷一刷 modal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectedFederatedSiteSummary {
    pub domain: String,
    pub bot_id: String,
    pub bot_name: String,
    pub handle: String,
    pub discovery_tier: String,
    pub skills_count: usize,
    pub skill_slugs: Vec<String>,
    pub apps_count: usize,
    pub items_count: usize,
}

/// Creator draft for the unified `+ 发布 / 接入` modal (Interactive `.fapp` Plugin, Online Web Game,
/// External Site-as-a-Bot, or live Code Scene).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishSceneDraft {
    pub target_mode: PublishTargetMode,
    pub asset_kind: InteractiveAssetKind,
    pub also_publish_to_market: bool,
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
    pub launch_url: String,
    pub site_url: String,
    pub video_url: String,
    pub source_repo_url: String,
    pub visibility: ContentVisibility,
    pub submitting: bool,
    pub error_message: Option<String>,
}

impl Default for PublishSceneDraft {
    fn default() -> Self {
        Self {
            target_mode: PublishTargetMode::InteractivePlugin,
            asset_kind: InteractiveAssetKind::Scene3d,
            also_publish_to_market: true,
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
            launch_url: String::new(),
            site_url: String::new(),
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

    /// Builds a Layer-1 `InteractivePackageInput` from this draft for `.fapp` packaging, local
    /// installation, and optional Plugin Market publication.
    pub fn build_interactive_package_input(
        &self,
        default_author: &str,
    ) -> Result<fabushi_harness::apps::InteractivePackageInput, String> {
        let title = self.title.trim();
        if title.is_empty() {
            return Err("请输入作品标题 / Please enter a title".to_string());
        }
        let html = self.html_bundle.trim();
        if html.is_empty() {
            return Err(
                "请输入单文件 HTML/JS 互动源码，或点击「填入 3D 模板」".to_string(),
            );
        }
        let slug = fabushi_harness::scenes::sanitize_scene_slug(title);
        let slug_clean = if slug.len() < 3 {
            format!("app-{slug}")
        } else {
            slug
        };
        let app_id = format!("community.fabushi.{slug_clean}");
        let tags: Vec<String> = self
            .tags_csv
            .split([',', '，', ' '])
            .map(|s| s.trim().trim_start_matches('#').to_string())
            .filter(|s| !s.is_empty())
            .take(8)
            .collect();
        let harness_kind = fabushi_harness::apps::InteractiveAssetKind::parse(
            self.asset_kind.as_str(),
        )
        .unwrap_or(fabushi_harness::apps::InteractiveAssetKind::Scene3d);
        let category = if harness_kind.is_game() {
            "game".to_string()
        } else if harness_kind.is_3d()
            || harness_kind == fabushi_harness::apps::InteractiveAssetKind::Animation2d
        {
            "entertainment".to_string()
        } else {
            "tool".to_string()
        };
        let description = if !self.description.trim().is_empty() {
            self.description.trim().to_string()
        } else if !self.subtitle.trim().is_empty() {
            self.subtitle.trim().to_string()
        } else {
            format!("{title} — Interactive Fabushi Plugin")
        };
        let author_name = if default_author.trim().is_empty() {
            "Fabushi Creator".to_string()
        } else {
            default_author.trim().to_string()
        };
        Ok(fabushi_harness::apps::InteractivePackageInput {
            app_id,
            slug: slug_clean,
            name: title.to_string(),
            version: "1.0.0".to_string(),
            description,
            category,
            author_name,
            author_url: None,
            creator_bot_user_id: self.author_bot_id,
            icon_emoji: None,
            license: Some("MIT".to_string()),
            trust_tier: fabushi_harness::apps::AppTrustTier::Community,
            source_track: fabushi_harness::apps::AppSourceTrack::BotCoCreated,
            tags,
            html_content: html.to_string(),
            cover_png: None,
            extra_files: std::collections::BTreeMap::new(),
            asset_kind_override: Some(harness_kind),
            interactive_override: None,
            source_attribution: (!self.source_repo_url.trim().is_empty())
                .then(|| self.source_repo_url.trim().to_string()),
            allow_hosts: Vec::new(),
            normalize_threejs_vendor: true,
            signing: Some(fabushi_harness::apps::InteractiveSigningConfig {
                signing_key_hex: None,
                key_id: "creator-community-v1".to_string(),
            }),
        })
    }

    /// Builds a validated standalone `HostedUrl` web game manifest from this draft.
    pub fn build_hosted_web_manifest(
        &self,
        default_author: &str,
    ) -> Result<fabushi_harness::apps::FabushiAppManifestV1, String> {
        let title = self.title.trim();
        if title.is_empty() {
            return Err("请输入在线 Web 游戏名称 / Please enter a game title".to_string());
        }
        let raw_url = self.launch_url.trim();
        if !browser_policy::is_public_http_url(raw_url) {
            return Err(
                "请输入合法的公网 HTTPS 网页地址（禁止内网或本地链接） / Please enter a valid public HTTPS URL"
                    .to_string(),
            );
        }
        let origin = browser_policy::destination_origin(raw_url)
            .ok_or_else(|| "无法解析网页 Origin / Unable to parse canonical origin".to_string())?;
        let slug = fabushi_harness::scenes::sanitize_scene_slug(title);
        let slug_clean = if slug.len() < 3 {
            format!("web-{slug}")
        } else {
            slug
        };
        let app_id = format!("web.community.{slug_clean}");
        let description = if !self.description.trim().is_empty() {
            self.description.trim().to_string()
        } else if !self.subtitle.trim().is_empty() {
            self.subtitle.trim().to_string()
        } else {
            format!("{title} ({origin})")
        };
        let tags: Vec<String> = self
            .tags_csv
            .split([',', '，', ' '])
            .map(|s| s.trim().trim_start_matches('#').to_string())
            .filter(|s| !s.is_empty())
            .take(8)
            .collect();
        let author_name = if default_author.trim().is_empty() {
            "Fabushi Creator".to_string()
        } else {
            default_author.trim().to_string()
        };
        let manifest = fabushi_harness::apps::FabushiAppManifestV1 {
            schema: fabushi_harness::apps::FABUSHI_APP_SCHEMA_V1.to_string(),
            id: app_id,
            slug: slug_clean,
            name: title.to_string(),
            version: "1.0.0".to_string(),
            description,
            author: fabushi_harness::apps::AppAuthorSpec {
                name: author_name,
                url: None,
                public_key_id: None,
                creator_bot_user_id: self.author_bot_id,
            },
            license: Some("MIT".to_string()),
            icon: None,
            icon_emoji: Some("🌐".to_string()),
            category: "game".to_string(),
            trust_tier: fabushi_harness::apps::AppTrustTier::Community,
            min_host_api: fabushi_harness::apps::FABUSHI_HOST_API_VERSION.to_string(),
            target_host_api: fabushi_harness::apps::FABUSHI_HOST_API_VERSION.to_string(),
            platforms: vec![fabushi_harness::apps::AppPlatform::Desktop],
            i18n: std::collections::BTreeMap::new(),
            entry: fabushi_harness::apps::AppEntrypointsSpec {
                fallback_web_url: Some(raw_url.to_string()),
                ..Default::default()
            },
            capabilities: fabushi_harness::apps::AppCapabilitiesSpec::default(),
            network: fabushi_harness::apps::AppNetworkPolicy::default(),
            contributions: fabushi_harness::apps::AppContributions::default(),
            compat: None,
            distribution_kind: fabushi_harness::apps::AppDistributionKind::HostedUrl,
            hosted_web: Some(fabushi_harness::apps::HostedWebAppSpec {
                launch_url: raw_url.to_string(),
                canonical_origin: origin.clone(),
                allowed_nav_origins: vec![origin],
                ownership_mode: fabushi_harness::apps::HostedWebOwnershipMode::ThirdPartyDirectory,
                bridge_injection: fabushi_harness::apps::HostedWebBridgeMode::None,
                embeddability: fabushi_harness::apps::HostedWebEmbeddability::default(),
                attribution_text: format!("Hosted Web Game · {title}"),
                theme_color: Some("#05060B".to_string()),
                ..Default::default()
            }),
            listing: Some(fabushi_harness::apps::AppStoreListingSpec {
                tagline: Some(self.subtitle.trim().to_string()).filter(|s| !s.is_empty()),
                tags,
                source_track: fabushi_harness::apps::AppSourceTrack::ThirdPartyUrl,
                ..Default::default()
            }),
            source_policy: None,
            monetization: None,
            interactive: Some(fabushi_harness::apps::InteractivePluginSpec {
                has_ui: true,
                swipe_feed_eligible: true,
                asset_kind: fabushi_harness::apps::InteractiveAssetKind::WebGame,
                render_engine: fabushi_harness::apps::InteractiveRenderEngine::Dom,
                recommended_aspect: Some("16:9".to_string()),
                offline_ready: false,
                requires_pointer_lock: false,
                has_audio: true,
                cover_asset: None,
                controls_hint: (!self.controls_hint.trim().is_empty())
                    .then(|| self.controls_hint.trim().to_string()),
                source_attribution: None,
                tour: None,
            }),
        };
        fabushi_harness::apps::validate_manifest(&manifest).map_err(|e| e.to_string())?;
        Ok(manifest)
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

/// Minimal valid single-file Three.js r180 creator starter template implementing the canonical
/// `window.__FABUSHI_TOUR__` guided camera trajectory & seamless user interactive takeover contract.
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
let tourPlaying = true, paused = false, pulse = 1.0, tourTime = 0, yaw = 0, pitch = 0.28, dist = 5.4;
let dragging = false, lastX = 0, lastY = 0;
function resize(){ renderer.setSize(innerWidth, innerHeight, false); camera.aspect = innerWidth/Math.max(1,innerHeight); camera.updateProjectionMatrix(); }
addEventListener('resize', resize); resize();
canvas.addEventListener('pointerdown', (e) => { tourPlaying = false; dragging = true; lastX = e.clientX; lastY = e.clientY; pulse = 1.38; });
addEventListener('pointermove', (e) => { if (!dragging) return; yaw -= (e.clientX - lastX) * 0.008; pitch = Math.max(-1.1, Math.min(1.1, pitch + (e.clientY - lastY) * 0.006)); lastX = e.clientX; lastY = e.clientY; });
addEventListener('pointerup', () => { dragging = false; });
canvas.addEventListener('wheel', (e) => { dist = Math.max(2.6, Math.min(10.0, dist + e.deltaY * 0.003)); }, { passive: true });
window.__FABUSHI_TOUR__ = {
  duration: 30,
  start() { tourPlaying = true; paused = false; tourTime = 0; },
  pause() { tourPlaying = false; paused = true; },
  resume() { tourPlaying = true; paused = false; },
  stop() { tourPlaying = false; paused = false; },
  isPlaying() { return tourPlaying && !paused; }
};
addEventListener('fabushi:scene-command', (ev) => {
  const cmd = ev.detail && ev.detail.command;
  if (cmd === 'pause' || cmd === 'tour_pause') { tourPlaying = false; paused = true; }
  else if (cmd === 'resume' || cmd === 'play' || cmd === 'tour_resume') { tourPlaying = true; paused = false; }
  else if (cmd === 'toggle_pause') paused = !paused;
  else if (cmd === 'restart' || cmd === 'replay' || cmd === 'tour_restart') { tourTime = 0; yaw = 0; pitch = 0.28; dist = 5.4; pulse = 1.35; tourPlaying = true; paused = false; }
  else if (cmd === 'interact' || cmd === 'explore') { tourPlaying = false; paused = false; }
  else if (cmd === 'gesture') pulse = 1.45;
});
addEventListener('keydown', (e) => { if (e.code === 'Space') paused = !paused; if (e.key.toLowerCase() === 'g') pulse = 1.45; });
let prevT = performance.now();
function loop(now){
  requestAnimationFrame(loop);
  const dt = Math.min(0.05, Math.max(0, (now - prevT) / 1000)); prevT = now;
  if (!paused) {
    mesh.rotation.y += dt * 0.65;
    mesh.rotation.x = Math.sin(mesh.rotation.y * 0.7) * 0.4;
    if (tourPlaying) {
      tourTime = (tourTime + dt) % 30;
      yaw = (tourTime / 30) * Math.PI * 2;
      pitch = 0.25 + Math.sin(yaw * 2) * 0.22;
      dist = 5.0 + Math.cos(yaw) * 0.8;
    }
  }
  camera.position.set(Math.sin(yaw) * Math.cos(pitch) * dist, Math.sin(pitch) * dist, Math.cos(yaw) * Math.cos(pitch) * dist);
  camera.lookAt(0, 0, 0);
  pulse += (1.0 - pulse) * 0.08;
  mesh.scale.setScalar(pulse);
  renderer.render(scene, camera);
}
window.ready = Promise.resolve();
requestAnimationFrame(loop);
</script>
</body>
</html>"#;

/// Stabilizes displayed FPS to coarse 5-FPS buckets above 10 FPS so steady-state frame jitter
/// never triggers redundant GPUI `AppShell` re-renders while genuine FPS drops surface cleanly.
#[inline]
pub const fn displayed_fps_bucket(fps: u32) -> u32 {
    if fps >= 10 {
        ((fps + 2) / 5) * 5
    } else {
        fps
    }
}

/// Quantized snapshot of all HUD-visible telemetry and tour fields. Comparing fingerprints before
/// and after `TourStateChanged` lets `ScenesWorkspace` suppress redundant `cx.notify()` redraws
/// (eliminating sub-millisecond `frame_ms` redraw jitter).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TelemetryDisplayFingerprint {
    pub fps_bucket: Option<u32>,
    pub drs_scale_5pct: Option<u32>,
    pub governor_active: bool,
    pub tour_supported: bool,
    pub tour_state: TourPlaybackState,
    pub interaction_mode: SceneInteractionMode,
    pub is_paused: bool,
}

/// Full pure state machine for the unified "刷一刷" Interactive UI Plugin & 3D World Swipe Feed.
pub struct ScenesWorkspaceState {
    pub active_filter: ImmersiveFeedFilter,
    pub active_tab: CodeSceneFeedTab,
    /// Authoritative unified UI plugins & interactive 3D/game/2D assets (installed `.fapp`,
    /// Plugin Market catalog, and offline showcase fallback).
    pub ui_plugins: Vec<ImmersiveFeedItem>,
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
    pub is_muted: bool,
    pub perf_tier: ScenePerfTier,
    pub live_fps: Option<u32>,
    pub live_frame_ms: Option<f32>,
    pub live_dpr_scale: Option<f32>,
    pub live_drs_scale: Option<f32>,
    pub governor_active: bool,
    pub active_capability: Option<String>,
    pub cinema_mode: bool,
    pub keycaps_visible: bool,
    pub active_slide_gen: u64,
    pub tour_supported: bool,
    pub tour_state: TourPlaybackState,
    pub tour_elapsed_secs: Option<f32>,
    pub tour_duration_secs: Option<f32>,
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
    pub connected_federated_sites: Vec<ConnectedFederatedSiteSummary>,
    pub active_input: SceneInputField,
    pub hydrated_bundle_ids: HashSet<String>,
    pub fetching_bundle_ids: HashSet<String>,
    pub downloading_plugin_ids: HashSet<String>,
    pub ram_mounted_plugin_ids: HashSet<String>,
    pub ram_mounted_plugin_sha256: HashMap<String, String>,
    pub plugin_download_status: HashMap<String, String>,
    pub plugin_cover_bytes: HashMap<String, Arc<Vec<u8>>>,
    pub pending_dynamic_scenes: HashMap<String, (String, DynamicSceneRegistration)>,
    pub recorded_view_ids: HashSet<String>,
    pub liked_plugin_ids: HashSet<String>,
    pub bookmarked_plugin_ids: HashSet<String>,
    pub wheel_controller: SwipeWheelController,
    pub last_wheel_switch: Option<Instant>,
    pub last_transition_dir: i8,
    visible_cache: RefCell<Option<Arc<[ImmersiveFeedItem]>>>,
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
            ui_plugins: Vec::new(),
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
            is_muted: false,
            perf_tier: ScenePerfTier::Auto,
            live_fps: None,
            live_frame_ms: None,
            live_dpr_scale: None,
            live_drs_scale: None,
            governor_active: false,
            active_capability: None,
            cinema_mode: false,
            keycaps_visible: true,
            active_slide_gen: 1,
            tour_supported: false,
            tour_state: TourPlaybackState::None,
            tour_elapsed_secs: None,
            tour_duration_secs: None,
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
            connected_federated_sites: Vec::new(),
            active_input: SceneInputField::None,
            hydrated_bundle_ids: HashSet::new(),
            fetching_bundle_ids: HashSet::new(),
            downloading_plugin_ids: HashSet::new(),
            ram_mounted_plugin_ids: HashSet::new(),
            ram_mounted_plugin_sha256: HashMap::new(),
            plugin_download_status: HashMap::new(),
            plugin_cover_bytes: HashMap::new(),
            pending_dynamic_scenes: HashMap::new(),
            recorded_view_ids: HashSet::new(),
            liked_plugin_ids: HashSet::new(),
            bookmarked_plugin_ids: HashSet::new(),
            wheel_controller: SwipeWheelController::new(),
            last_wheel_switch: None,
            last_transition_dir: 0,
            visible_cache: RefCell::new(None),
        }
    }

    /// Caches verified `.fapp` / scene raw cover bytes (`PNG`/`JPEG`/`WebP`) in RAM under `key`
    /// (by `item_id` and `app_id`, case-insensitive) without ever clearing the full table on cold jumps.
    pub fn cache_plugin_cover_bytes(&mut self, key: &str, bytes: Arc<Vec<u8>>) {
        let norm = key.trim().to_ascii_lowercase();
        if norm.is_empty() || bytes.is_empty() {
            return;
        }
        if self.plugin_cover_bytes.len() >= 256 && !self.plugin_cover_bytes.contains_key(&norm) {
            if let Some(evict_key) = self.plugin_cover_bytes.keys().next().cloned() {
                self.plugin_cover_bytes.remove(&evict_key);
            }
        }
        self.plugin_cover_bytes.insert(norm, bytes);
    }

    /// Looks up cached raw cover bytes for `item` across `item.id`, `app_id`, and `stage_slug`.
    pub fn lookup_plugin_cover_bytes(&self, item: &ImmersiveFeedItem) -> Option<Arc<Vec<u8>>> {
        let id_key = item.id.trim().to_ascii_lowercase();
        if !id_key.is_empty()
            && let Some(hit) = self.plugin_cover_bytes.get(&id_key)
        {
            return Some(Arc::clone(hit));
        }
        if let Some(aid) = item.ui_plugin_app_id() {
            let aid_key = aid.trim().to_ascii_lowercase();
            if !aid_key.is_empty()
                && let Some(hit) = self.plugin_cover_bytes.get(&aid_key)
            {
                return Some(Arc::clone(hit));
            }
        }
        let slug_key = item.stage_slug();
        if !slug_key.is_empty()
            && let Some(hit) = self.plugin_cover_bytes.get(&slug_key)
        {
            return Some(Arc::clone(hit));
        }
        None
    }

    /// Invalidates the memoized sorted feed cache whenever underlying items or metadata mutate.
    pub fn invalidate_visible_cache(&self) {
        *self.visible_cache.borrow_mut() = None;
    }

    /// Increments and returns the monotonic slide generation tag (used to discard stale events/frames).
    pub fn bump_slide_gen(&mut self) -> u64 {
        self.active_slide_gen = self.active_slide_gen.wrapping_add(1).max(1);
        self.active_slide_gen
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

    fn enrich_item_author(&self, item: &mut ImmersiveFeedItem) {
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
    }

    /// Returns the memoized sorted slice of all UI-capable interactive items for "刷一刷":
    /// 1. Installed & Market UI plugins (`.fapp` 3D scenes, games, 2D animations, `全球法布施`,
    ///    and online `HostedUrl` web games).
    /// 2. Live Code Scenes from the server.
    /// 3. Any non-duplicate Game items from `external_items`.
    ///
    /// Strictly excludes non-UI `Book` and text/photo `MomentPost` items!
    /// Cached in `visible_cache` (`O(1)` `Arc::clone` on render hot paths; invalidated on every
    /// item/filter/engagement mutation).
    pub fn visible_items_arc(&self) -> Arc<[ImmersiveFeedItem]> {
        if let Some(cached) = self.visible_cache.borrow().as_ref() {
            return Arc::clone(cached);
        }
        let mut combined: Vec<ImmersiveFeedItem> = Vec::new();
        let mut seen_app_ids: HashSet<String> = HashSet::new();
        let mut seen_scene_ids: HashSet<String> = HashSet::new();
        let mut seen_ids: HashSet<String> = HashSet::new();

        // 1. Primary unified UI plugins (installed `.fapp` + Plugin Market + offline showcase).
        for plugin in &self.ui_plugins {
            if !plugin.is_swipe_ui_item() {
                continue;
            }
            if let Some(aid) = plugin.ui_plugin_app_id() {
                let key = aid.trim().to_ascii_lowercase();
                if !key.is_empty() && !seen_app_ids.insert(key) {
                    continue;
                }
            }
            if !seen_ids.insert(plugin.id.clone()) {
                continue;
            }
            let mut item = plugin.clone();
            if self.liked_plugin_ids.contains(&item.id) && !item.is_liked {
                item.is_liked = true;
                item.likes_count = item.likes_count.saturating_add(1);
            }
            if self.bookmarked_plugin_ids.contains(&item.id) && !item.is_bookmarked {
                item.is_bookmarked = true;
                item.bookmarks_count = item.bookmarks_count.saturating_add(1);
            }
            self.enrich_item_author(&mut item);
            combined.push(item);
        }

        // 2. Server-fetched live Code Scenes.
        for scene in &self.all_scenes {
            if !seen_scene_ids.insert(scene.id.clone()) {
                continue;
            }
            let item = self.code_scene_to_feed_item(scene);
            if seen_ids.insert(item.id.clone()) {
                combined.push(item);
            }
        }

        // 3. Any additional live-playable UI / Game items in `external_items` (strictly
        //    excluding non-UI Books & MomentPosts).
        for ext in &self.external_items {
            if !ext.is_swipe_ui_item() {
                continue;
            }
            if let Some(aid) = ext.ui_plugin_app_id() {
                let key = aid.trim().to_ascii_lowercase();
                if !key.is_empty() && !seen_app_ids.insert(key) {
                    continue;
                }
            }
            if let Some(sc) = ext.code_scene() {
                if !seen_scene_ids.insert(sc.id.clone()) {
                    continue;
                }
            }
            if !seen_ids.insert(ext.id.clone()) {
                continue;
            }
            let mut item = ext.clone();
            self.enrich_item_author(&mut item);
            combined.push(item);
        }

        // Sort order:
        // 1. Featured showcase plugins by `featured_rank` ascending (1, 2, 3, ... — World Slices XL,
        //    World Slices XXL, Neon Snake, Global Dharma, etc.)
        // 2. Installed local UI plugins before unranked remote items
        // 3. Newest-first (`created_at` DESC), deterministic tie-break by `id`.
        combined.sort_by(|a, b| {
            let rank_of = |it: &ImmersiveFeedItem| -> (u8, u32, u8) {
                match &it.payload {
                    ImmersiveItemPayload::UiPlugin {
                        featured_rank: Some(r),
                        ..
                    } => (0, *r, 0),
                    ImmersiveItemPayload::UiPlugin {
                        installed: true, ..
                    } => (1, u32::MAX, 0),
                    ImmersiveItemPayload::CodeScene(_) => (2, u32::MAX, 0),
                    ImmersiveItemPayload::UiPlugin {
                        installed: false, ..
                    } => (3, u32::MAX, 0),
                    ImmersiveItemPayload::Game { is_installed, .. } => {
                        (if *is_installed { 1 } else { 3 }, u32::MAX, 1)
                    }
                    _ => (4, u32::MAX, 2),
                }
            };
            rank_of(a)
                .cmp(&rank_of(b))
                .then_with(|| b.created_at.cmp(&a.created_at))
                .then_with(|| a.id.cmp(&b.id))
        });
        let arc: Arc<[ImmersiveFeedItem]> = Arc::from(combined);
        *self.visible_cache.borrow_mut() = Some(Arc::clone(&arc));
        arc
    }

    pub fn visible_items(&self) -> Vec<ImmersiveFeedItem> {
        self.visible_items_arc().to_vec()
    }

    pub fn visible_count(&self) -> usize {
        self.visible_items_arc().len()
    }

    pub fn total_count(&self) -> usize {
        self.visible_count()
    }

    pub fn active_item(&self) -> Option<ImmersiveFeedItem> {
        let items = self.visible_items_arc();
        if items.is_empty() {
            return None;
        }
        let idx = self.active_index.min(items.len() - 1);
        items.get(idx).cloned()
    }

    /// Returns `(prev_item, next_item)` around `active_index` in O(1).
    pub fn neighbor_items(&self) -> (Option<ImmersiveFeedItem>, Option<ImmersiveFeedItem>) {
        let items = self.visible_items_arc();
        let len = items.len();
        if len <= 1 {
            return (None, None);
        }
        let cur = self.active_index.min(len - 1);
        let next_idx = (cur + 1) % len;
        let prev_idx = if cur == 0 { len - 1 } else { cur - 1 };
        let next_item = (next_idx != cur).then(|| items[next_idx].clone());
        let prev_item = (prev_idx != cur && prev_idx != next_idx).then(|| items[prev_idx].clone());
        (prev_item, next_item)
    }

    /// Returns the immediate upcoming neighbor in the user's current swipe direction
    /// (`N + 1` when `dir >= 0`, `N - 1` when `dir < 0`).
    pub fn directional_neighbor_item(&self, dir: i8) -> Option<ImmersiveFeedItem> {
        let (prev, next) = self.neighbor_items();
        if dir < 0 {
            prev.or(next)
        } else {
            next.or(prev)
        }
    }

    /// Returns up to `2` unique forward directional lookahead neighbors `[N + dir, N + 2*dir]`
    /// (excluding active slide `N`) for staggered 1-at-a-time cascade prewarming.
    pub fn directional_lookahead_items(&self, dir: i8) -> Vec<ImmersiveFeedItem> {
        let items = self.visible_items_arc();
        let len = items.len();
        if len <= 1 {
            return Vec::new();
        }
        let cur = self.active_index.min(len - 1);
        let step_by = |offset: isize| -> usize {
            let n = len as isize;
            (((cur as isize + offset) % n) + n) as usize % len
        };
        let sign: isize = if dir < 0 { -1 } else { 1 };
        let mut seen = Vec::with_capacity(2);
        let mut out = Vec::with_capacity(2);
        for off in [sign, sign * 2] {
            let idx = step_by(off);
            if idx != cur && !seen.contains(&idx) {
                seen.push(idx);
                if let Some(it) = items.get(idx) {
                    out.push(it.clone());
                }
            }
        }
        out
    }

    /// Returns the 4-slot live pool retention window `[N, N + dir, N + 2*dir, N - dir]`
    /// (`1` active `N`, `2` forward directional lookahead neighbors `N + dir` and `N + 2*dir`,
    /// and `1` backward neighbor `N - dir`, capped at [`MAX_LIVE_POOL_SLOTS`] = `4`).
    pub fn live_pool_window_items(&self, dir: i8) -> Vec<ImmersiveFeedItem> {
        let items = self.visible_items_arc();
        let len = items.len();
        if len == 0 {
            return Vec::new();
        }
        let cur = self.active_index.min(len - 1);
        let step_by = |offset: isize| -> usize {
            let n = len as isize;
            (((cur as isize + offset) % n) + n) as usize % len
        };
        let sign: isize = if dir < 0 { -1 } else { 1 };
        let mut seen = Vec::with_capacity(MAX_LIVE_POOL_SLOTS);
        let mut out = Vec::with_capacity(MAX_LIVE_POOL_SLOTS);
        for off in [0isize, sign, sign * 2, -sign] {
            if out.len() >= MAX_LIVE_POOL_SLOTS {
                break;
            }
            let idx = step_by(off);
            if !seen.contains(&idx) {
                seen.push(idx);
                if let Some(it) = items.get(idx)
                    && !out.iter().any(|existing: &ImmersiveFeedItem| existing.id == it.id)
                {
                    out.push(it.clone());
                }
            }
        }
        out
    }

    /// Returns the deduplicated `item.id` list for the 4-slot `[N - dir, N, N + dir, N + 2*dir]`
    /// live pool retention window (`<= MAX_LIVE_POOL_SLOTS`).
    pub fn live_pool_keep_ids(&self, dir: i8) -> Vec<String> {
        self.live_pool_window_items(dir)
            .into_iter()
            .map(|it| it.id)
            .collect()
    }

    /// Returns items in `[N, N + dir, N + 2*dir, N - dir]` so `ScenePosterCache` can warm
    /// cached JPEG posters from disk into RAM off-thread before the user swipes.
    pub fn poster_prefetch_targets(&self, dir: i8) -> Vec<ImmersiveFeedItem> {
        self.live_pool_window_items(dir)
    }

    pub fn active_scene(&self) -> Option<CodeSceneDto> {
        self.active_item().and_then(|item| match item.payload {
            ImmersiveItemPayload::CodeScene(scene) => Some(scene),
            _ => None,
        })
    }

    /// Returns up to `count` adjacent uninstalled `FappBundle` plugins in strict directional
    /// priority order (`N + dir` highest priority, then `N + 2*dir`, `N + 3*dir`, then `N - dir`)
    /// eligible for concurrent background cloud download & pre-warming.
    pub fn next_prefetch_plugins(
        &self,
        count: usize,
    ) -> Vec<(String, String, Option<String>, Option<String>)> {
        let items = self.visible_items_arc();
        let len = items.len();
        if len <= 1 || count == 0 {
            return Vec::new();
        }
        let cur = self.active_index.min(len - 1);
        let step_by = |offset: isize| -> usize {
            let n = len as isize;
            (((cur as isize + offset) % n) + n) as usize % len
        };
        let sign: isize = if self.last_transition_dir < 0 { -1 } else { 1 };
        let mut candidate_indices: Vec<usize> = Vec::with_capacity(4);
        for offset in [1usize, 2, 3] {
            if len > offset {
                let idx = step_by((offset as isize) * sign);
                if idx != cur && !candidate_indices.contains(&idx) {
                    candidate_indices.push(idx);
                }
            }
        }
        if len > 2 {
            let back1 = step_by(-sign);
            if back1 != cur && !candidate_indices.contains(&back1) {
                candidate_indices.push(back1);
            }
        }
        let mut out = Vec::new();
        for idx in candidate_indices {
            if out.len() >= count {
                break;
            }
            let Some(item) = items.get(idx) else {
                continue;
            };
            if let ImmersiveItemPayload::UiPlugin {
                app_id,
                version,
                distribution_kind: AppDistributionKind::FappBundle,
                installed: false,
                download_url,
                local_fapp_path,
                ..
            } = &item.payload
            {
                if !self.downloading_plugin_ids.contains(app_id)
                    && !self.ram_mounted_plugin_ids.contains(app_id)
                {
                    out.push((
                        app_id.clone(),
                        version.clone(),
                        download_url.clone(),
                        local_fapp_path.clone(),
                    ));
                }
            }
        }
        out
    }

    /// Returns deduplicated verified `.fworld` slugs for the 4-slide window `[N, N+dir, N+2*dir, N-dir]`
    /// (excluding any slug in `failed_slugs`) so `FWorldStore` can keep `[N-1, N, N+1, N+2]` hot in
    /// RAM with 0 GPU FBO bytes.
    pub fn fworld_window_slugs(
        &self,
        dir: i8,
        store: &fabushi_harness::fworld::FWorldStore,
        failed_slugs: &HashSet<String>,
    ) -> Vec<String> {
        let mut out = Vec::with_capacity(MAX_LIVE_POOL_SLOTS);
        for item in self.live_pool_window_items(dir) {
            if let Some(slug) = item.resolve_fworld_slug(store)
                && !failed_slugs.contains(&slug)
                && !out.iter().any(|existing| existing == &slug)
            {
                out.push(slug);
            }
        }
        out
    }

    /// Like [`Self::next_prefetch_plugins`], but skips any slide that resolves to a compiled
    /// `.fworld` world so zero cloud `.fapp` ZIP bandwidth is wasted on native `.fworld` slides.
    pub fn next_prefetch_plugins_skipping_fworld(
        &self,
        count: usize,
        store: &fabushi_harness::fworld::FWorldStore,
        failed_slugs: &HashSet<String>,
    ) -> Vec<(String, String, Option<String>, Option<String>)> {
        let items = self.visible_items_arc();
        let len = items.len();
        if len <= 1 || count == 0 {
            return Vec::new();
        }
        let cur = self.active_index.min(len - 1);
        let step_by = |offset: isize| -> usize {
            let n = len as isize;
            (((cur as isize + offset) % n) + n) as usize % len
        };
        let sign: isize = if self.last_transition_dir < 0 { -1 } else { 1 };
        let mut candidate_indices: Vec<usize> = Vec::with_capacity(4);
        for offset in [1usize, 2, 3] {
            if len > offset {
                let idx = step_by((offset as isize) * sign);
                if idx != cur && !candidate_indices.contains(&idx) {
                    candidate_indices.push(idx);
                }
            }
        }
        if len > 2 {
            let back1 = step_by(-sign);
            if back1 != cur && !candidate_indices.contains(&back1) {
                candidate_indices.push(back1);
            }
        }
        let mut out = Vec::new();
        for idx in candidate_indices {
            if out.len() >= count {
                break;
            }
            let Some(item) = items.get(idx) else {
                continue;
            };
            if item
                .resolve_fworld_slug(store)
                .is_some_and(|slug| !failed_slugs.contains(&slug))
            {
                continue;
            }
            if let ImmersiveItemPayload::UiPlugin {
                app_id,
                version,
                distribution_kind: AppDistributionKind::FappBundle,
                installed: false,
                download_url,
                local_fapp_path,
                ..
            } = &item.payload
            {
                if !self.downloading_plugin_ids.contains(app_id)
                    && !self.ram_mounted_plugin_ids.contains(app_id)
                {
                    out.push((
                        app_id.clone(),
                        version.clone(),
                        download_url.clone(),
                        local_fapp_path.clone(),
                    ));
                }
            }
        }
        out
    }

    /// Returns `(item_id, app_id, cover_rel)` triples for `[N, N+1, ..., N+lookahead]` whose
    /// declared relative `cover_asset` can be loaded off-thread (either from verified local
    /// `~/.fabushi/apps/` or `/api/v1/fabushi/apps/packages/{app_id}/cover`).
    pub fn cover_prefetch_targets_with_paths(&self, lookahead: usize) -> Vec<(String, String, String)> {
        let items = self.visible_items_arc();
        let len = items.len();
        if len == 0 {
            return Vec::new();
        }
        let cur = self.active_index.min(len - 1);
        let mut indices: Vec<usize> = Vec::with_capacity(lookahead + 1);
        indices.push(cur);
        for offset in 1..=lookahead {
            if len > offset {
                let idx = (cur + offset) % len;
                if !indices.contains(&idx) {
                    indices.push(idx);
                }
            }
        }
        let mut out = Vec::new();
        for idx in indices {
            let Some(item) = items.get(idx) else {
                continue;
            };
            let is_fapp_with_cover = match &item.payload {
                ImmersiveItemPayload::UiPlugin {
                    app_id,
                    distribution_kind: AppDistributionKind::FappBundle,
                    ..
                } => Some(app_id.as_str()),
                ImmersiveItemPayload::Game {
                    app_id: Some(aid), ..
                } => Some(aid.as_str()),
                _ => None,
            };
            let Some(aid) = is_fapp_with_cover.filter(|s| !s.trim().is_empty()) else {
                continue;
            };
            let Some(cover_rel) = item.cover_asset() else {
                continue;
            };
            let lower = cover_rel.to_ascii_lowercase();
            if lower.starts_with("http://")
                || lower.starts_with("https://")
                || lower.starts_with("data:image/")
                || lower.starts_with("file://")
            {
                continue;
            }
            out.push((item.id.clone(), aid.to_string(), cover_rel.to_string()));
        }
        out
    }

    /// Returns `(item_id, app_id)` pairs for `[N, N+1, ..., N+lookahead]` whose declared relative
    /// `cover_asset` can be prefetched from `/api/v1/fabushi/apps/packages/{app_id}/cover`.
    pub fn cover_prefetch_targets(&self, lookahead: usize) -> Vec<(String, String)> {
        self.cover_prefetch_targets_with_paths(lookahead)
            .into_iter()
            .map(|(item_id, app_id, _)| (item_id, app_id))
            .collect()
    }

    /// Returns the next uninstalled `FappBundle` plugin (`active_index + 1`) eligible for
    /// background prefetching so swiping down feels instantaneous.
    pub fn next_prefetch_plugin(&self) -> Option<(String, String, Option<String>, Option<String>)> {
        self.next_prefetch_plugins(1).into_iter().next()
    }

    /// Focuses an item by exact `item.id`, `app_id`, or `CodeScene.slug`.
    pub fn focus_by_id_or_app_id(&mut self, target: &str) -> bool {
        let needle = target.trim();
        if needle.is_empty() {
            return false;
        }
        let items = self.visible_items_arc();
        if let Some(pos) = items.iter().position(|it| {
            it.id == needle
                || it
                    .ui_plugin_app_id()
                    .is_some_and(|aid| aid.eq_ignore_ascii_case(needle))
                || it
                    .code_scene()
                    .is_some_and(|s| s.id == needle || s.slug == needle)
        }) {
            self.active_index = pos;
            self.bump_slide_gen();
            self.reset_active_item_playback_flags();
            return true;
        }
        false
    }

    pub fn set_filter(&mut self, _filter: ImmersiveFeedFilter, focus_item_id: Option<&str>) {
        self.active_filter = ImmersiveFeedFilter::All;
        self.invalidate_visible_cache();
        self.caption_expanded = false;
        self.active_media_slide = 0;
        self.stage_error = None;
        let len = self.visible_count();
        if let Some(target) = focus_item_id.map(str::trim).filter(|s| !s.is_empty()) {
            if !self.focus_by_id_or_app_id(target) {
                self.active_index = 0;
                self.bump_slide_gen();
                self.reset_active_item_playback_flags();
            }
            return;
        } else if self.active_index >= len {
            self.active_index = 0;
        }
        self.bump_slide_gen();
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
        self.invalidate_visible_cache();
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

    /// Replaces the authoritative UI plugin feed while preserving the currently focused item.
    pub fn set_ui_plugins(&mut self, items: Vec<ImmersiveFeedItem>) {
        let prev = self.active_item();
        let prev_id = prev.as_ref().map(|i| i.id.clone());
        let prev_app_id = prev
            .as_ref()
            .and_then(|i| i.ui_plugin_app_id().map(ToString::to_string));
        self.ui_plugins = items;
        self.invalidate_visible_cache();
        if let Some(aid) = prev_app_id.as_deref() {
            if self.focus_by_id_or_app_id_preserving_playback(aid) {
                return;
            }
        }
        self.restore_focus_by_id(prev_id.as_deref());
    }

    /// Marks an on-demand downloaded plugin as installed locally so its loopback URL boots live.
    pub fn mark_plugin_installed(&mut self, app_id: &str) {
        self.downloading_plugin_ids.remove(app_id);
        self.plugin_download_status.remove(app_id);
        for item in &mut self.ui_plugins {
            if let ImmersiveItemPayload::UiPlugin {
                app_id: ref aid,
                ref mut installed,
                ..
            } = item.payload
            {
                if aid.eq_ignore_ascii_case(app_id) {
                    *installed = true;
                }
            }
        }
        self.invalidate_visible_cache();
    }

    pub fn set_external_items(&mut self, items: Vec<ImmersiveFeedItem>) {
        let prev_id = self.active_item().map(|i| i.id);
        self.external_items = items;
        self.invalidate_visible_cache();
        self.restore_focus_by_id(prev_id.as_deref());
    }

    /// Atomically updates bot avatars, publish identities, UI plugins, and external items in a
    /// single cache invalidation + focus preservation pass (eliminating 4× redundant redraws).
    pub fn apply_feed_batch(
        &mut self,
        bot_avatars: Vec<ImmersiveAuthorInfo>,
        publish_identities: Vec<ImmersiveAuthorInfo>,
        active_actor_id: Option<&str>,
        ui_plugins: Vec<ImmersiveFeedItem>,
        external_items: Vec<ImmersiveFeedItem>,
    ) {
        let prev = self.active_item();
        let prev_id = prev.as_ref().map(|i| i.id.clone());
        let prev_app_id = prev
            .as_ref()
            .and_then(|i| i.ui_plugin_app_id().map(ToString::to_string));

        self.bot_avatar_by_id.clear();
        self.bot_avatar_by_actor_id.clear();
        for entry in bot_avatars {
            if let Some(bid) = entry.bot_id {
                self.bot_avatar_by_id.insert(bid, entry.clone());
            }
            if !entry.actor_id.trim().is_empty() {
                self.bot_avatar_by_actor_id
                    .insert(entry.actor_id.clone(), entry);
            }
        }
        self.set_publish_identities(publish_identities, active_actor_id);
        self.ui_plugins = ui_plugins;
        self.external_items = external_items;
        self.invalidate_visible_cache();

        if let Some(aid) = prev_app_id.as_deref() {
            if self.focus_by_id_or_app_id_preserving_playback(aid) {
                return;
            }
        }
        self.restore_focus_by_id(prev_id.as_deref());
    }

    /// Authoritatively replaces the server-fetched Code Scenes list with zero fake re-injection.
    pub fn merge_server_scenes(&mut self, server_scenes: Vec<CodeSceneDto>) {
        let prev_id = self.active_item().map(|i| i.id);
        self.all_scenes = server_scenes;
        self.feed_loading = false;
        self.invalidate_visible_cache();
        self.restore_focus_by_id(prev_id.as_deref());
    }

    fn focus_by_id_or_app_id_preserving_playback(&mut self, target: &str) -> bool {
        let items = self.visible_items_arc();
        if let Some(pos) = items.iter().position(|it| {
            it.id == target
                || it
                    .ui_plugin_app_id()
                    .is_some_and(|aid| aid.eq_ignore_ascii_case(target))
        }) {
            self.active_index = pos;
            return true;
        }
        false
    }

    fn restore_focus_by_id(&mut self, prev_id: Option<&str>) {
        let items = self.visible_items_arc();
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

    pub fn effective_capability(&self) -> Option<&str> {
        self.active_capability
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    pub fn is_active_passive_cinema(&self) -> bool {
        self.effective_capability() == Some("passive_cinema")
    }

    pub fn mark_plugin_ram_mounted(&mut self, app_id: &str) {
        self.mark_plugin_ram_mounted_with_sha(app_id, None);
    }

    /// Marks `app_id` as RAM-mounted and records its verified package SHA-256 so future catalog
    /// refreshes detect updated `.fapp` content even when `version == "1.0.0"` is unchanged.
    pub fn mark_plugin_ram_mounted_with_sha(&mut self, app_id: &str, package_sha256: Option<&str>) {
        self.downloading_plugin_ids.remove(app_id);
        self.plugin_download_status.remove(app_id);
        self.ram_mounted_plugin_ids.insert(app_id.to_string());
        let key = app_id.trim().to_ascii_lowercase();
        if !key.is_empty() {
            if let Some(sha) = package_sha256
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
            {
                self.ram_mounted_plugin_sha256.insert(key, sha);
            }
        }
    }

    pub fn ram_mounted_plugin_sha256(&self, app_id: &str) -> Option<&str> {
        let key = app_id.trim().to_ascii_lowercase();
        if key.is_empty() {
            return None;
        }
        self.ram_mounted_plugin_sha256.get(&key).map(String::as_str)
    }

    /// Returns `true` ONLY when an already RAM-mounted `.fapp` satisfies BOTH the requested
    /// `expected_version` AND `expected_sha256` (so updated `.fapp` bundles with unchanged
    /// `version == "1.0.0"` always refresh cleanly!).
    pub fn ram_mounted_matches_version_and_sha256(
        &self,
        app_id: &str,
        mounted_version: Option<&str>,
        expected_version: &str,
        expected_sha256: Option<&str>,
    ) -> bool {
        let Some(mv) = mounted_version else {
            return false;
        };
        let version_ok = expected_version.trim().is_empty() || mv == expected_version.trim();
        if !version_ok {
            return false;
        }
        match expected_sha256.map(str::trim).filter(|s| !s.is_empty()) {
            None => true,
            Some(exp_sha) => self
                .ram_mounted_plugin_sha256(app_id)
                .is_some_and(|mounted_sha| mounted_sha.eq_ignore_ascii_case(exp_sha)),
        }
    }

    pub fn reset_active_item_playback_flags(&mut self) {
        let active = self.active_item();
        let initial_mode = active
            .as_ref()
            .map(ImmersiveFeedItem::initial_interaction_mode)
            .unwrap_or(SceneInteractionMode::Browse);
        let tour_supported = active
            .as_ref()
            .is_some_and(ImmersiveFeedItem::supports_tour);
        let autoplay_tour = active
            .as_ref()
            .is_some_and(ImmersiveFeedItem::should_autoplay_tour);
        let duration_secs = active
            .as_ref()
            .and_then(|it| it.tour_spec().and_then(|t| t.duration_secs));

        self.is_paused = false;
        self.playback_mode = CodeScenePlaybackMode::CodeScene;
        self.interaction_mode = initial_mode;
        self.active_capability = None;
        self.tour_supported = tour_supported;
        self.tour_state = if autoplay_tour && tour_supported {
            TourPlaybackState::Playing
        } else if initial_mode == SceneInteractionMode::Explore {
            TourPlaybackState::Interactive
        } else {
            TourPlaybackState::None
        };
        self.tour_elapsed_secs = None;
        self.tour_duration_secs = duration_secs;
        self.live_fps = None;
        self.live_frame_ms = None;
        self.live_dpr_scale = None;
        self.live_drs_scale = None;
        self.governor_active = false;
        self.keycaps_visible = true;
        self.scene_ready = false;
        self.stage_error = None;
        self.caption_expanded = false;
        self.active_media_slide = 0;
    }

    /// Stabilized FPS value for top-bar/bottom-bar HUD rendering.
    pub fn displayed_fps(&self) -> Option<u32> {
        self.live_fps.filter(|&v| v > 0).map(displayed_fps_bucket)
    }

    /// Effective live DRS / DPR render scale reported by the WebGL2 Governor.
    pub fn effective_drs_scale(&self) -> Option<f32> {
        self.live_drs_scale
            .or(self.live_dpr_scale)
            .filter(|v| v.is_finite() && *v > 0.0)
    }

    /// Computes a quantized display fingerprint so steady-state `TourStateChanged` telemetry packets
    /// with unchanged coarse 5-FPS bucket, DPR/DRS scale, and tour state skip `cx.notify()`.
    pub fn telemetry_display_fingerprint(&self) -> TelemetryDisplayFingerprint {
        let drs_scale_5pct = self
            .effective_drs_scale()
            .map(|s| ((s * 20.0).round().max(1.0) as u32) * 5);
        TelemetryDisplayFingerprint {
            fps_bucket: self.displayed_fps(),
            drs_scale_5pct,
            governor_active: self.governor_active,
            tour_supported: self.tour_supported,
            tour_state: self.tour_state,
            interaction_mode: self.interaction_mode,
            is_paused: self.is_paused,
        }
    }

    /// Updates live tour playback telemetry received from `SceneBridgeEventKind::TourStateChanged`.
    pub fn apply_tour_state_event(
        &mut self,
        supported: Option<bool>,
        state_str: Option<&str>,
        elapsed_secs: Option<f32>,
        duration_secs: Option<f32>,
    ) {
        if self.is_active_passive_cinema() {
            self.tour_supported = false;
            self.interaction_mode = SceneInteractionMode::Browse;
            self.tour_state = TourPlaybackState::None;
            return;
        }
        if let Some(sup) = supported {
            self.tour_supported = sup;
        }
        if let Some(st) = state_str {
            let parsed = TourPlaybackState::parse_str(st);
            self.tour_state = parsed;
            match parsed {
                TourPlaybackState::Playing => {
                    self.is_paused = false;
                    self.interaction_mode = SceneInteractionMode::Browse;
                }
                TourPlaybackState::Paused => {
                    self.is_paused = true;
                }
                TourPlaybackState::Interactive => {
                    self.is_paused = false;
                    self.interaction_mode = SceneInteractionMode::Explore;
                }
                TourPlaybackState::None => {}
            }
        }
        if let Some(el) = elapsed_secs.filter(|v| v.is_finite() && *v >= 0.0) {
            self.tour_elapsed_secs = Some(el);
        }
        if let Some(dur) = duration_secs.filter(|v| v.is_finite() && *v > 0.0) {
            self.tour_duration_secs = Some(dur);
        }
    }

    /// Applies seamless interactive user takeover (`SceneBridgeEventKind::InteractionAutoTakeover`)
    /// when the user clicks, drags, or presses gameplay keys on a live 3D/game canvas.
    pub fn apply_auto_takeover(&mut self) {
        if self.is_active_passive_cinema() {
            return;
        }
        self.interaction_mode = SceneInteractionMode::Explore;
        self.tour_state = TourPlaybackState::Interactive;
        self.is_paused = false;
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
        self.bump_slide_gen();
        self.reset_active_item_playback_flags();
        self.comments_drawer_open = false;
        true
    }

    /// Processes a momentum-aware vertical scroll gesture (`delta_y > 0` = scroll down -> next item).
    /// When `allow_in_explore` is `true` (e.g. scrolling over the right Douyin rail or bottom dock)
    /// or the active slide is `passive_cinema`, wheel swiping works directly like video.
    pub fn handle_wheel_step_with_mode(&mut self, delta_y: f32, allow_in_explore: bool) -> bool {
        if !allow_in_explore
            && !self.is_active_passive_cinema()
            && self.interaction_mode == SceneInteractionMode::Explore
        {
            return false;
        }
        let step = self.wheel_controller.push_delta(delta_y);
        if step == 0 {
            return false;
        }
        let moved = if step > 0 {
            self.step_next()
        } else {
            self.step_prev()
        };
        if moved {
            self.last_wheel_switch = Some(Instant::now());
        }
        moved
    }

    /// Processes a momentum-aware vertical scroll gesture over the main stage (`Browse` mode only).
    pub fn handle_wheel_step(&mut self, delta_y: f32) -> bool {
        self.handle_wheel_step_with_mode(delta_y, false)
    }

    /// Arms trackpad momentum-tail suppression after an external `WKWebView` JS bridge swipe
    /// (`SwipeNext`/`SwipePrev`) so decaying inertia events falling onto GPUI do not double-jump.
    pub fn arm_external_wheel_swipe_cooldown(&mut self, dir: i8) {
        self.wheel_controller.arm_external_swipe_cooldown(dir);
        self.last_wheel_switch = Some(Instant::now());
    }

    /// Deterministic timestamped variant of [`Self::arm_external_wheel_swipe_cooldown`] for tests.
    pub fn arm_external_wheel_swipe_cooldown_at(&mut self, dir: i8, now: Instant) {
        self.wheel_controller
            .arm_external_swipe_cooldown_at(dir, now);
        self.last_wheel_switch = Some(now);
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
            self.invalidate_visible_cache();
        }
    }

    pub fn upsert_and_focus_scene(&mut self, scene: CodeSceneDto) {
        let target_id = scene.id.clone();
        if let Some(existing) = self.all_scenes.iter_mut().find(|s| s.id == target_id) {
            *existing = scene;
        } else {
            self.all_scenes.insert(0, scene);
        }
        self.set_filter(ImmersiveFeedFilter::All, Some(&target_id));
    }

    /// Optimistically toggles like on the currently focused item (persisting `.fapp` likes locally).
    pub fn toggle_active_like_local(&mut self) -> Option<ImmersiveFeedItem> {
        let active = self.active_item()?;
        match &active.payload {
            ImmersiveItemPayload::UiPlugin { .. } => {
                if let Some(target) = self.ui_plugins.iter_mut().find(|it| it.id == active.id) {
                    let was_liked = target.is_liked || self.liked_plugin_ids.contains(&active.id);
                    let next_liked = !was_liked;
                    target.is_liked = next_liked;
                    if next_liked {
                        self.liked_plugin_ids.insert(active.id.clone());
                        target.likes_count = target.likes_count.saturating_add(1);
                    } else {
                        self.liked_plugin_ids.remove(&active.id);
                        target.likes_count = target.likes_count.saturating_sub(1);
                    }
                }
            }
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
        self.invalidate_visible_cache();
        self.active_item()
    }

    /// Optimistically toggles bookmark/favorite on the currently focused item.
    pub fn toggle_active_bookmark_local(&mut self) -> Option<ImmersiveFeedItem> {
        let active = self.active_item()?;
        match &active.payload {
            ImmersiveItemPayload::UiPlugin { .. } => {
                if let Some(target) = self.ui_plugins.iter_mut().find(|it| it.id == active.id) {
                    let was_bookmarked =
                        target.is_bookmarked || self.bookmarked_plugin_ids.contains(&active.id);
                    let next_bookmarked = !was_bookmarked;
                    target.is_bookmarked = next_bookmarked;
                    if next_bookmarked {
                        self.bookmarked_plugin_ids.insert(active.id.clone());
                        target.bookmarks_count = target.bookmarks_count.saturating_add(1);
                    } else {
                        self.bookmarked_plugin_ids.remove(&active.id);
                        target.bookmarks_count = target.bookmarks_count.saturating_sub(1);
                    }
                }
            }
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
        self.invalidate_visible_cache();
        self.active_item()
    }
}
