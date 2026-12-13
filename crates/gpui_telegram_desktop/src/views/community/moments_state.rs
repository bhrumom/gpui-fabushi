//! State models, cover presets, identity resolution, stats, and tab filtering
//! for the X/Twitter-style Fabushi Moments ("动态") workspace.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use fabushi_harness::feed::{
    DEFAULT_COVER_PRESET, FeedAuthorKind, FeedMomentComment, FeedMomentProfile, FeedPost,
    MAX_MOMENT_TAGS, MomentActorIdentity, MomentRankMode, UserRecommendationBrief,
};
use gpui_telegram_proto::fabushi_scenes_contracts::CodeSceneDto;
use gpui_telegram_proto::fabushi_shop_contracts::{
    DEFAULT_SHOP_GOODS_CATEGORY, FabushiShopGoodsDto, FabushiShopGoodsStatus,
};

/// How the user entered the Moments ("动态") surface.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum MomentsEntryContext {
    /// Global entry (left sidebar `动态` row / `+`, far-left `AppleAppSidebar` `动态` icon,
    /// or right-sidebar `动态` inside a non-bot chat). Defaults to the current human user
    /// with an explicit X-style `切换身份 ▾` switcher across self and all Bots.
    #[default]
    Global,
    /// Per-Bot entry (right-sidebar `动态` tab inside a Bot chat). Immediately binds the
    /// X/Twitter profile header, avatar, display name, `@handle`, bio, and posting actions
    /// to that specific Bot.
    Bot { chat_id: u64, bot_user_id: i64 },
}

/// Active screen within the Moments surface.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum MomentsSubView {
    /// Unified X/Twitter timeline displaying posts from self, other users, Bots, and curated briefings.
    #[default]
    Feed,
    /// X/Twitter Profile Home Page for a specific Human or Bot actor
    /// (`动态` / `图文` / `音乐` / `图书` / `游戏` / `商品` / `赞过`).
    ProfileAlbum { actor_id: String },
}

/// Active underline tab on an actor's X/Twitter Profile Home Page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MomentsProfileTab {
    #[default]
    Posts,
    Media,
    /// Integrated Code Scenes (`代码场景`) tab.
    CodeScenes,
    /// Integrated Music (`音乐`) works & albums tab.
    Music,
    /// Integrated Books (`图书`) library & reader tab.
    Books,
    /// Integrated Games (`游戏`) tab unified with MiniApps `category = "game"`.
    Games,
    /// Integrated WeChat-Shop-style Goods (`商品`) tab.
    Shop,
    Likes,
}

impl MomentsProfileTab {
    /// Returns `true` for the five integrated vertical tabs (`CodeScenes`, `Music`, `Books`, `Games`, `Shop`)
    /// that replace the post composer and post timeline with dedicated vertical surfaces.
    pub const fn is_vertical_tab(self) -> bool {
        matches!(
            self,
            Self::CodeScenes | Self::Music | Self::Books | Self::Games | Self::Shop
        )
    }

    /// Maps a [`MomentsFeedTab`] onto the corresponding [`MomentsProfileTab`] so deep links
    /// and view transitions stay aligned across Feed and Profile views.
    pub const fn from_feed_tab(tab: MomentsFeedTab) -> Self {
        match tab {
            MomentsFeedTab::Media => Self::Media,
            MomentsFeedTab::CodeScenes => Self::CodeScenes,
            MomentsFeedTab::Music => Self::Music,
            MomentsFeedTab::Books => Self::Books,
            MomentsFeedTab::Games => Self::Games,
            MomentsFeedTab::Shop => Self::Shop,
            MomentsFeedTab::Liked => Self::Likes,
            MomentsFeedTab::All | MomentsFeedTab::ActorPosts => Self::Posts,
        }
    }
}

/// Active underline tab on the main Moments (`动态`) timeline (Global or Per-Bot).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MomentsFeedTab {
    /// Unified stream across self, other users, Bots, and curated briefings.
    #[default]
    All,
    /// Posts containing image attachments (1–9 photos).
    Media,
    /// Integrated Code Scenes (`代码场景`) tab.
    CodeScenes,
    /// Integrated Music (`音乐`) works & albums tab.
    Music,
    /// Integrated Books (`图书`) library & reader tab.
    Books,
    /// Integrated Games (`游戏`) tab unified with MiniApps `category = "game"`.
    Games,
    /// Integrated WeChat-Shop-style Goods (`商品`) tab.
    Shop,
    /// Posts authored specifically by the active/bound identity.
    ActorPosts,
    /// Posts liked by the active/bound identity.
    Liked,
}

impl MomentsFeedTab {
    /// Returns `true` for the five integrated vertical tabs (`CodeScenes`, `Music`, `Books`, `Games`, `Shop`)
    /// that replace the post composer and post timeline with dedicated vertical surfaces.
    pub const fn is_vertical_tab(self) -> bool {
        matches!(
            self,
            Self::CodeScenes | Self::Music | Self::Books | Self::Games | Self::Shop
        )
    }
}

/// Ownership filter shared by the Moments `音乐`, `图书`, and `代码场景` tabs (`全部作品` / `我的作品`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MomentsWorksFilter {
    #[default]
    All,
    Mine,
}

/// Source filter for the Moments `游戏` tab (`全部` / `已安装` / `商店`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MomentsGamesFilter {
    #[default]
    All,
    Installed,
    Store,
}

/// Listing status filter for the Moments `商品` tab (`在售` / `已下架` / `全部`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MomentsShopFilter {
    #[default]
    OnSale,
    OffShelf,
    All,
}

/// Lightweight track ViewModel pushed from `AppShell` into the Moments `音乐` tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MomentsMusicTrackItem {
    pub creation_id: String,
    pub track_id: String,
    pub title: String,
    pub artist: String,
    pub album_title: String,
    pub duration_secs: u32,
    pub play_count: u64,
    pub release_year: u16,
    pub genre: String,
    pub cover_image_url: Option<String>,
    pub cover_emoji: String,
    pub cover_accent_hex: u32,
    pub is_mine: bool,
    pub status_label: Option<String>,
    pub loved: bool,
    pub creator_name: String,
    pub owner_user_id: i64,
    pub creator_bot_user_id: Option<i64>,
    pub creator_actor_id: Option<String>,
    pub bot_id: Option<i64>,
    pub bot_username: Option<String>,
    pub bot_display_name: Option<String>,
    pub bot_avatar_url: Option<String>,
    pub bot_avatar_seed: Option<String>,
    pub bot_avatar_shape: Option<String>,
    pub bot_avatar_color: Option<String>,
}

/// Lightweight album card ViewModel pushed from `AppShell` into the Moments `音乐` tab (`专辑`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MomentsMusicAlbumItem {
    pub creation_id: String,
    pub album_title: String,
    pub artist: String,
    pub release_year: u16,
    pub play_count: u64,
    pub track_count: usize,
    pub first_track_id: Option<String>,
    pub cover_image_url: Option<String>,
    pub cover_emoji: String,
    pub cover_accent_hex: u32,
    pub is_mine: bool,
    pub owner_user_id: i64,
    pub creator_bot_user_id: Option<i64>,
    pub creator_actor_id: Option<String>,
}

/// Inline `发表音乐` form draft inside the Moments `音乐` tab.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MomentsMusicPublishDraft {
    pub title: String,
    pub artist: String,
    pub album_title: String,
    pub genre: String,
    pub lyrics_or_style: String,
    pub visibility: gpui_telegram_proto::moderation_contracts::ContentVisibility,
    pub error: Option<String>,
    pub submitting: bool,
}

/// Lightweight book card ViewModel pushed from `AppShell` into the Moments `图书` tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MomentsBookItem {
    pub creation_id: String,
    pub title: String,
    pub author: String,
    pub summary: String,
    pub chapter_count: usize,
    pub word_count: u32,
    pub estimated_read_mins: u32,
    pub progress_percent: u8,
    pub finished: bool,
    pub favorited: bool,
    pub cover_image_url: Option<String>,
    pub cover_emoji: String,
    pub cover_accent_hex: u32,
    pub is_mine: bool,
    pub status_label: Option<String>,
    pub creator_name: String,
    pub read_count: u64,
    pub owner_user_id: i64,
    pub creator_bot_user_id: Option<i64>,
    pub creator_actor_id: Option<String>,
    pub bot_id: Option<i64>,
    pub bot_username: Option<String>,
    pub bot_display_name: Option<String>,
    pub bot_avatar_url: Option<String>,
    pub bot_avatar_seed: Option<String>,
    pub bot_avatar_shape: Option<String>,
    pub bot_avatar_color: Option<String>,
}

/// Inline `发表图书` form draft inside the Moments `图书` tab.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MomentsBookPublishDraft {
    pub title: String,
    pub author: String,
    pub summary: String,
    pub chapter_title: String,
    pub chapter_content: String,
    pub visibility: gpui_telegram_proto::moderation_contracts::ContentVisibility,
    pub error: Option<String>,
    pub submitting: bool,
}

/// Origin source of a unified game entry inside the Moments `游戏` tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MomentsGameSource {
    /// Locally installed or local-dev `.fapp` MiniApp (`category = "game"`).
    InstalledMiniApp,
    /// Hosted remote/bot MiniApp (`category = "game"`).
    HostedMiniApp,
    /// Remote MiniApp Store catalog entry (`category = "game"`).
    StoreMiniApp,
    /// Legacy catalog game (`CreationKind::Game`).
    LegacyCatalogGame,
}

/// Unified game card ViewModel pushed from `AppShell` into the Moments `游戏` tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MomentsGameItem {
    pub id: String,
    pub title: String,
    pub developer: String,
    pub description: String,
    pub category: String,
    pub source: MomentsGameSource,
    pub app_id: Option<String>,
    pub creation_id: Option<String>,
    pub launch_url: Option<String>,
    pub local_path: Option<String>,
    pub icon_url: Option<String>,
    pub icon_emoji: String,
    pub accent_hex: u32,
    pub is_installed: bool,
    pub play_count: u64,
    pub owner_user_id: Option<i64>,
    pub creator_bot_user_id: Option<i64>,
    pub creator_actor_id: Option<String>,
    pub creator_bot_username: Option<String>,
    pub bot_id: Option<i64>,
    pub bot_username: Option<String>,
    pub bot_display_name: Option<String>,
    pub bot_avatar_url: Option<String>,
    pub bot_avatar_seed: Option<String>,
    pub bot_avatar_shape: Option<String>,
    pub bot_avatar_color: Option<String>,
}

/// Inline WeChat-Shop-style publish/edit goods form state inside the Moments `商品` tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MomentsShopEditorState {
    pub open: bool,
    /// `None` when creating a new goods listing; `Some(goods_id)` when editing an existing listing.
    pub editing_goods_id: Option<String>,
    pub title: String,
    /// Decimal yuan string (e.g. `"19.90"`), parsed via `parse_price_to_cents`.
    pub price_yuan: String,
    /// Non-negative integer stock string (e.g. `"99"`).
    pub stock: String,
    pub category: String,
    pub cover_image_url: String,
    pub description: String,
    pub status: FabushiShopGoodsStatus,
    pub visibility: gpui_telegram_proto::moderation_contracts::ContentVisibility,
    pub error: Option<String>,
    pub submitting: bool,
}

impl Default for MomentsShopEditorState {
    fn default() -> Self {
        Self {
            open: false,
            editing_goods_id: None,
            title: String::new(),
            price_yuan: String::new(),
            stock: "1".to_string(),
            category: DEFAULT_SHOP_GOODS_CATEGORY.to_string(),
            cover_image_url: String::new(),
            description: String::new(),
            status: FabushiShopGoodsStatus::OnSale,
            visibility: gpui_telegram_proto::moderation_contracts::ContentVisibility::Public,
            error: None,
            submitting: false,
        }
    }
}

impl MomentsShopEditorState {
    pub fn reset_for_create(&mut self) {
        *self = Self {
            open: true,
            ..Self::default()
        };
    }

    pub fn load_from_goods(&mut self, goods: &FabushiShopGoodsDto) {
        let price_yuan = if goods.price_cents <= 0 {
            "0".to_string()
        } else {
            let major = goods.price_cents / 100;
            let minor = goods.price_cents % 100;
            format!("{major}.{minor:02}")
        };
        let editable_status = match goods.status {
            FabushiShopGoodsStatus::Draft => FabushiShopGoodsStatus::Draft,
            _ => FabushiShopGoodsStatus::OnSale,
        };
        self.open = true;
        self.editing_goods_id = Some(goods.id.clone());
        self.title = goods.title.clone();
        self.price_yuan = price_yuan;
        self.stock = goods.stock.max(0).to_string();
        self.category = if goods.category.trim().is_empty() {
            DEFAULT_SHOP_GOODS_CATEGORY.to_string()
        } else {
            goods.category.clone()
        };
        self.cover_image_url = goods.cover_image_url.clone().unwrap_or_default();
        self.description = goods.description.clone();
        self.status = editable_status;
        self.visibility = goods.visibility;
        self.error = None;
        self.submitting = false;
    }
}

/// Cleans a raw username/handle string by trimming whitespace and leading `@`.
pub fn clean_moment_handle(raw: &str) -> Option<String> {
    let cleaned = raw.trim().trim_start_matches('@').trim();
    (!cleaned.is_empty()).then(|| cleaned.to_string())
}

/// Switchable Human or Bot identity resolved from live `AppShell` session + `FabushiBotHost` data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MomentsIdentityOption {
    pub actor_id: String,
    pub actor_kind: FeedAuthorKind,
    pub display_name: String,
    pub handle: Option<String>,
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

    /// Formats a clean `@handle` for X/Twitter headers and post cards, deriving a deterministic
    /// fallback from `bot_id` / `actor_id` when no explicit username is available.
    pub fn display_handle(&self) -> String {
        if let Some(h) = self.handle.as_deref().and_then(clean_moment_handle) {
            return format!("@{h}");
        }
        if self.actor_id == "system:fabushi" {
            return "@fabushi".to_string();
        }
        if let Some(bid) = self.bot_id.filter(|&id| id > 0) {
            return format!("@bot_{bid}");
        }
        if let Some(rest) = self.actor_id.strip_prefix("user:") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                return format!("@user_{trimmed}");
            }
        }
        let safe: String = self
            .actor_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.' {
                    c.to_ascii_lowercase()
                } else {
                    '_'
                }
            })
            .collect();
        let trimmed = safe.trim_matches('_');
        if trimmed.is_empty() {
            "@fabushi".to_string()
        } else {
            format!("@{trimmed}")
        }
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
            handle: None,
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

/// Curated cover banner themes (`cosmic_nebula` is the default).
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

/// Live proactive butler agenda & Moments budget status surfaced in the Moments header & empty state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MomentsButlerStatusSummary {
    pub active_commitments: u32,
    pub waiting_user_commitments: u32,
    pub moments_today: u32,
    pub moments_cap: u32,
    pub quiet_hours_active: bool,
    pub quiet_window_label: String,
    pub proactive_enabled: bool,
    pub is_organizing: bool,
    pub last_status_note: Option<String>,
}

/// Normalizes a raw butler archetype string to one of the 5 canonical snake_case archetypes.
pub fn normalize_butler_archetype(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "milestone_artifact" | "milestone" => Some("milestone_artifact"),
        "quiet_observation" | "observation" => Some("quiet_observation"),
        "sleep_reflection" | "dreaming" | "reflection" => Some("sleep_reflection"),
        "soft_proposal" | "proposal" => Some("soft_proposal"),
        "intervention_notice" | "intervention" => Some("intervention_notice"),
        _ => None,
    }
}

/// Extracts the canonical butler archetype (`milestone_artifact`, `quiet_observation`,
/// `sleep_reflection`, `soft_proposal`, `intervention_notice`) from a [`FeedPost`].
pub fn infer_butler_archetype_from_post(post: &FeedPost) -> Option<String> {
    if let Some(norm) = normalize_butler_archetype(&post.category) {
        return Some(norm.to_string());
    }
    let why = post.why_shown.trim();
    if let Some(rest) = why.strip_prefix("butler:") {
        let token = rest
            .split(|c: char| c.is_whitespace() || c == '(' || c == ':')
            .next()
            .unwrap_or("");
        if let Some(norm) = normalize_butler_archetype(token) {
            return Some(norm.to_string());
        }
    }
    if post.source_origin.as_deref() == Some("butler_proactive") {
        return Some("quiet_observation".to_string());
    }
    None
}

/// Extracts the linked `commitment_id` (e.g. `pcmt_...`) from a butler Moment's `why_shown` metadata.
pub fn infer_commitment_id_from_post(post: &FeedPost) -> Option<String> {
    let why = post.why_shown.trim();
    let start = why.find('(')?;
    let end = why[start + 1..].find(')')?;
    let candidate = why[start + 1..start + 1 + end].trim();
    if candidate.is_empty() {
        None
    } else {
        Some(candidate.to_string())
    }
}

/// Maps a canonical butler archetype string to its localized badge label.
pub fn butler_archetype_badge_label(archetype: &str, lang: &str) -> Option<&'static str> {
    let is_zh = lang.starts_with("zh");
    match normalize_butler_archetype(archetype)? {
        "milestone_artifact" => Some(if is_zh { "进展里程碑" } else { "Milestone" }),
        "quiet_observation" => Some(if is_zh { "顺手留意" } else { "Observation" }),
        "sleep_reflection" => Some(if is_zh { "离线笔记" } else { "Reflection" }),
        "soft_proposal" => Some(if is_zh { "轻量提案" } else { "Proposal" }),
        "intervention_notice" => Some(if is_zh { "需要介入" } else { "Action Needed" }),
        _ => None,
    }
}

/// Complete client-side UI state for the X/Twitter-style `动态` surface.
#[derive(Debug, Clone, Default)]
pub struct MomentsUiState {
    pub entry_context: MomentsEntryContext,
    pub sub_view: MomentsSubView,
    pub feed_tab: MomentsFeedTab,
    pub profile_tab: MomentsProfileTab,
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
    pub composer_visibility: gpui_telegram_proto::moderation_contracts::ContentVisibility,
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
    pub is_syncing: bool,
    pub last_sync_ms: i64,
    pub sync_error: Option<String>,
    pub prefetching_media_ids: HashSet<String>,
    // Integrated Music (`音乐`) tab snapshot & inline publish form state
    pub music_tracks: Vec<MomentsMusicTrackItem>,
    pub music_albums: Vec<MomentsMusicAlbumItem>,
    pub active_music_creation_id: Option<String>,
    pub active_music_track_id: Option<String>,
    pub is_music_playing: bool,
    pub music_filter: MomentsWorksFilter,
    pub music_tracks_expanded: bool,
    pub music_albums_expanded: bool,
    pub music_publish_open: bool,
    pub music_publish_draft: MomentsMusicPublishDraft,
    // Integrated Books (`图书`) tab snapshot & inline publish form state
    pub books: Vec<MomentsBookItem>,
    pub active_book_creation_id: Option<String>,
    pub books_filter: MomentsWorksFilter,
    pub book_publish_open: bool,
    pub book_publish_draft: MomentsBookPublishDraft,
    // Integrated Games (`游戏`, MiniApps `category = "game"`) tab snapshot & filter
    pub games: Vec<MomentsGameItem>,
    pub active_game_id: Option<String>,
    pub games_filter: MomentsGamesFilter,
    // Integrated Code Scenes (`代码场景`) tab snapshot & filter
    pub code_scenes: Vec<gpui_telegram_proto::fabushi_scenes_contracts::CodeSceneDto>,
    pub code_scenes_loading: bool,
    pub code_scenes_filter: MomentsWorksFilter,
    // Integrated WeChat-Shop-style Goods (`商品`) tab snapshot & inline editor
    pub shop_goods: Vec<FabushiShopGoodsDto>,
    pub shop_filter: MomentsShopFilter,
    pub shop_editor: MomentsShopEditorState,
    pub shop_loading: bool,
    pub shop_error: Option<String>,
    pub viewer_user_id: Option<i64>,
    // Recommendation-driven ranking, explainability, profile drawer & lightweight telemetry
    pub rank_mode: MomentRankMode,
    pub recommendation_reasons: HashMap<String, String>,
    pub recommendation_scores: HashMap<String, f32>,
    pub recommendation_brief: Option<UserRecommendationBrief>,
    pub reco_profile_open: bool,
    pub seen_impression_post_ids: HashSet<String>,
    pub expanded_opened_at_ms: HashMap<String, i64>,
    pub last_community_snapshot_fp: Option<u64>,
    /// Live proactive butler status (active watches, daily Moments budget, quiet hours).
    pub butler_status: MomentsButlerStatusSummary,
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

    /// Returns the actor displayed in the X/Twitter Profile Header.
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
        let post_handle = self
            .posts
            .iter()
            .find(|p| is_actor_post(p, trimmed))
            .and_then(|p| p.author_handle.as_deref())
            .and_then(clean_moment_handle);
        if let Some(prof) = self.profiles.get(trimmed) {
            return MomentsIdentityOption {
                actor_id: prof.actor_id.clone(),
                actor_kind: prof.actor_kind,
                display_name: prof.display_name.clone(),
                handle: post_handle,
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
                    handle: post.author_handle.as_deref().and_then(clean_moment_handle),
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
                        handle: None,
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
                        handle: None,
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
                handle: Some("fabushi".to_string()),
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
            handle: None,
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

    /// Computes live honest profile metrics `(posts_count, media_posts_count, likes_received)`
    /// for `actor_id` from currently loaded non-dismissed posts.
    pub fn actor_stats(&self, actor_id: &str) -> (usize, usize, usize) {
        let mut posts_count = 0usize;
        let mut media_count = 0usize;
        let mut likes_received = 0usize;
        for post in &self.posts {
            if post.dismissed || !is_actor_post(post, actor_id) {
                continue;
            }
            posts_count += 1;
            if !post.media.is_empty() {
                media_count += 1;
            }
            let effective_likes = post.likes.len().max(post.like_count as usize);
            likes_received = likes_received.saturating_add(effective_likes);
        }
        (posts_count, media_count, likes_received)
    }

    /// Filters posts for an actor's X/Twitter Profile Home Page tabs (`动态` / `图文` / `赞过`)
    /// in reverse-chronological order. Returns an empty `Vec` for integrated vertical tabs
    /// (`音乐` / `图书` / `游戏` / `商品`).
    pub fn filter_profile_posts(&self, actor_id: &str, tab: MomentsProfileTab) -> Vec<&FeedPost> {
        if tab.is_vertical_tab() {
            return Vec::new();
        }
        let mut matched: Vec<&FeedPost> = self
            .posts
            .iter()
            .filter(|p| {
                if p.dismissed {
                    return false;
                }
                match tab {
                    MomentsProfileTab::Posts => is_actor_post(p, actor_id),
                    MomentsProfileTab::Media => is_actor_post(p, actor_id) && !p.media.is_empty(),
                    MomentsProfileTab::Likes => self.is_post_liked_by(p, actor_id),
                    MomentsProfileTab::CodeScenes
                    | MomentsProfileTab::Music
                    | MomentsProfileTab::Books
                    | MomentsProfileTab::Games
                    | MomentsProfileTab::Shop => false,
                }
            })
            .collect();
        matched.sort_by(|a, b| b.created_at_ms.cmp(&a.created_at_ms));
        matched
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

    /// Returns `true` when the given music track is the active track in the Global Floating Dock.
    pub fn is_music_track_active(&self, track: &MomentsMusicTrackItem) -> bool {
        if self.active_music_creation_id.as_deref() != Some(track.creation_id.as_str()) {
            return false;
        }
        match self.active_music_track_id.as_deref() {
            Some(tid) if !tid.is_empty() => tid == track.track_id,
            _ => true,
        }
    }

    /// Returns `true` when the given book is currently open in the Global Floating Dock reader.
    pub fn is_book_active(&self, creation_id: &str) -> bool {
        self.active_book_creation_id.as_deref() == Some(creation_id)
    }

    /// Returns `true` when the given game is currently running in the Global Floating Dock.
    pub fn is_game_active(&self, game: &MomentsGameItem) -> bool {
        let Some(active) = self.active_game_id.as_deref().filter(|s| !s.is_empty()) else {
            return false;
        };
        active == game.id
            || game.app_id.as_deref() == Some(active)
            || game.creation_id.as_deref() == Some(active)
    }

    /// Returns `true` if the current local user or one of their owned Bots owns this goods listing.
    pub fn can_manage_shop_goods(&self, goods: &FabushiShopGoodsDto) -> bool {
        if let Some(uid) = self.viewer_user_id.filter(|&u| u > 0) {
            if goods.owner_user_id == uid {
                return true;
            }
        }
        if let Some(ref human) = self.human_identity {
            if let Some(uid) = human
                .actor_id
                .strip_prefix("user:")
                .and_then(|s| s.parse::<i64>().ok())
                .filter(|&u| u > 0)
            {
                if goods.owner_user_id == uid {
                    return true;
                }
            }
        }
        if !goods.seller_actor_id.trim().is_empty()
            && self.is_controlled_actor(&goods.seller_actor_id)
        {
            return true;
        }
        goods.owner_user_id == 0 && goods.seller_actor_id.trim().is_empty()
    }

    /// Returns the specific actor whose homepage is currently being displayed for vertical works
    /// (`音乐` / `图书` / `游戏` / `商品`):
    /// - `Some(actor)` on `MomentsSubView::ProfileAlbum { actor_id }` (any Human or Bot homepage)
    /// - `Some(bot)` on `MomentsSubView::Feed` when docked inside a Bot chat (`MomentsEntryContext::Bot`)
    /// - `None` on the unscoped Global Moments feed (`MomentsEntryContext::Global`)
    pub fn scoped_works_actor(&self, is_zh: bool) -> Option<MomentsIdentityOption> {
        match &self.sub_view {
            MomentsSubView::ProfileAlbum { actor_id } => Some(self.resolve_actor(actor_id, is_zh)),
            MomentsSubView::Feed => match self.entry_context {
                MomentsEntryContext::Bot { .. } => Some(self.active_identity(is_zh)),
                MomentsEntryContext::Global => None,
            },
        }
    }

    /// Returns the actor identity that should author newly published vertical works (`音乐` /
    /// `图书` / `商品`) from the current Moments view. When viewing a controlled actor's homepage
    /// (`ProfileAlbum` or Per-Bot docked homepage), binds authorship strictly to that viewed actor.
    pub fn works_author_identity(&self, is_zh: bool) -> MomentsIdentityOption {
        if let Some(scoped) = self.scoped_works_actor(is_zh) {
            if self.is_controlled_actor(&scoped.actor_id) {
                return scoped;
            }
        }
        self.active_identity(is_zh)
    }

    /// Returns `true` when the local user is allowed to publish new works from the current view
    /// (`true` on Global Moments or on any self / owned-Bot homepage; `false` on another actor's homepage).
    pub fn can_author_works_in_current_view(&self, is_zh: bool) -> bool {
        match self.scoped_works_actor(is_zh) {
            Some(scoped) => self.is_controlled_actor(&scoped.actor_id),
            None => true,
        }
    }

    /// Filters music tracks for the current view (actor-scoped on Bot/Profile homepages;
    /// global + optional `Mine` filter on Global Moments).
    pub fn visible_music_tracks(&self, is_zh: bool) -> Vec<&MomentsMusicTrackItem> {
        let scoped = self.scoped_works_actor(is_zh);
        self.music_tracks
            .iter()
            .filter(|t| {
                if let Some(ref actor) = scoped {
                    music_track_belongs_to_actor(t, actor)
                } else {
                    self.music_filter == MomentsWorksFilter::All || t.is_mine
                }
            })
            .collect()
    }

    /// Filters music albums for the current view (actor-scoped on Bot/Profile homepages;
    /// global + optional `Mine` filter on Global Moments).
    pub fn visible_music_albums(&self, is_zh: bool) -> Vec<&MomentsMusicAlbumItem> {
        let scoped = self.scoped_works_actor(is_zh);
        self.music_albums
            .iter()
            .filter(|a| {
                if let Some(ref actor) = scoped {
                    music_album_belongs_to_actor(a, actor)
                } else {
                    self.music_filter == MomentsWorksFilter::All || a.is_mine
                }
            })
            .collect()
    }

    /// Filters books for the current view (actor-scoped on Bot/Profile homepages;
    /// global + optional `Mine` filter on Global Moments).
    pub fn visible_books(&self, is_zh: bool) -> Vec<&MomentsBookItem> {
        let scoped = self.scoped_works_actor(is_zh);
        self.books
            .iter()
            .filter(|b| {
                if let Some(ref actor) = scoped {
                    book_belongs_to_actor(b, actor)
                } else {
                    self.books_filter == MomentsWorksFilter::All || b.is_mine
                }
            })
            .collect()
    }

    /// Returns games belonging to the scoped actor (or all games on Global Moments), before
    /// applying the source pill filter (`全部` / `已安装` / `商店`).
    pub fn actor_scoped_games(&self, is_zh: bool) -> Vec<&MomentsGameItem> {
        let scoped = self.scoped_works_actor(is_zh);
        self.games
            .iter()
            .filter(|g| match scoped {
                Some(ref actor) => game_belongs_to_actor(g, actor),
                None => true,
            })
            .collect()
    }

    /// Returns shop goods belonging to the scoped actor (or all goods on Global Moments), before
    /// applying the listing status pill filter (`在售` / `已下架` / `全部`).
    pub fn actor_scoped_shop_goods(&self, is_zh: bool) -> Vec<&FabushiShopGoodsDto> {
        let scoped = self.scoped_works_actor(is_zh);
        self.shop_goods
            .iter()
            .filter(|g| match scoped {
                Some(ref actor) => shop_goods_belongs_to_actor(g, actor),
                None => true,
            })
            .collect()
    }

    /// Filters published Code Scenes for the current view (strictly actor-scoped on Bot/Profile
    /// homepages; global + optional `Mine` filter on Global Moments).
    pub fn visible_code_scenes(&self, is_zh: bool) -> Vec<&CodeSceneDto> {
        let scoped = self.scoped_works_actor(is_zh);
        self.code_scenes
            .iter()
            .filter(|scene| {
                if let Some(ref actor) = scoped {
                    code_scene_belongs_to_actor(scene, actor)
                } else {
                    self.code_scenes_filter == MomentsWorksFilter::All
                        || self.is_controlled_actor(&scene.author_actor_id)
                        || scene
                            .author_bot_id
                            .is_some_and(|bid| self.is_controlled_actor(&format!("bot:{bid}")))
                }
            })
            .collect()
    }
}

/// Normalizes actor IDs across Moments (`bot:<id>` / `user:<id>`) and Community/ATProto
/// (`b:<id>` / `u:<id>`) into canonical Moments format (`bot:<id>` / `user:<id>`).
pub fn normalize_moments_actor_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed
        .strip_prefix("bot:")
        .or_else(|| trimmed.strip_prefix("b:"))
        .or_else(|| trimmed.strip_prefix("bot_"))
        .or_else(|| trimmed.strip_prefix("bot-"))
    {
        if let Ok(bid) = rest.trim().parse::<i64>() {
            if bid > 0 {
                return Some(format!("bot:{bid}"));
            }
        }
    }
    if let Some(rest) = trimmed
        .strip_prefix("user:")
        .or_else(|| trimmed.strip_prefix("u:"))
    {
        if let Ok(uid) = rest.trim().parse::<i64>() {
            if uid > 0 {
                return Some(format!("user:{uid}"));
            }
        }
    }
    Some(trimmed.to_string())
}

/// Computes canonical creator actor ID (`bot:<bid>` when `creator_bot_user_id > 0`,
/// else `user:<owner_user_id>` when `owner_user_id > 0`).
pub fn canonical_creation_actor_id(
    owner_user_id: i64,
    creator_bot_user_id: Option<i64>,
) -> Option<String> {
    if let Some(bid) = creator_bot_user_id.filter(|&id| id > 0) {
        Some(format!("bot:{bid}"))
    } else if owner_user_id > 0 {
        Some(format!("user:{owner_user_id}"))
    } else {
        None
    }
}

pub fn parse_user_id_from_actor_id(actor_id: &str) -> Option<i64> {
    let trimmed = actor_id.trim();
    trimmed
        .strip_prefix("user:")
        .or_else(|| trimmed.strip_prefix("u:"))
        .and_then(|rest| rest.trim().parse::<i64>().ok())
        .filter(|&id| id > 0)
}

fn work_belongs_to_actor(
    actor: &MomentsIdentityOption,
    creator_actor_id: Option<&str>,
    creator_bot_user_id: Option<i64>,
    owner_user_id: Option<i64>,
    creator_bot_username: Option<&str>,
) -> bool {
    let target_bot_id = actor
        .bot_id
        .filter(|&id| id > 0)
        .or_else(|| parse_bot_id_from_actor_id(&actor.actor_id));
    let work_bot_id = creator_bot_user_id.filter(|&id| id > 0);
    let norm_work_actor = creator_actor_id.and_then(normalize_moments_actor_id);
    let norm_target_actor = normalize_moments_actor_id(&actor.actor_id);

    if actor.is_bot() || target_bot_id.is_some() {
        let Some(target_bid) = target_bot_id else {
            return false;
        };
        if let Some(wbid) = work_bot_id {
            return wbid == target_bid;
        }
        if let Some(ref norm) = norm_work_actor {
            if let Some(wbid) = parse_bot_id_from_actor_id(norm) {
                return wbid == target_bid;
            }
            if norm.starts_with("user:") {
                return false;
            }
            return norm_target_actor.as_deref() == Some(norm.as_str());
        }
        if let Some(work_un) = creator_bot_username.and_then(clean_moment_handle) {
            if let Some(actor_un) = actor.handle.as_deref().and_then(clean_moment_handle) {
                return actor_un.eq_ignore_ascii_case(&work_un);
            }
        }
        return false;
    }

    // Human actor homepage: exclude works attributed to any Bot; match strictly by human user ID.
    if work_bot_id.is_some() {
        return false;
    }
    let target_uid = parse_user_id_from_actor_id(&actor.actor_id);
    if let Some(ref norm) = norm_work_actor {
        if parse_bot_id_from_actor_id(norm).is_some() || norm.starts_with("bot:") {
            return false;
        }
        if let Some(wuid) = parse_user_id_from_actor_id(norm) {
            return target_uid == Some(wuid);
        }
        return norm_target_actor.as_deref() == Some(norm.as_str());
    }
    if let Some(wuid) = owner_user_id.filter(|&id| id > 0) {
        return target_uid == Some(wuid);
    }
    false
}

pub fn music_track_belongs_to_actor(
    track: &MomentsMusicTrackItem,
    actor: &MomentsIdentityOption,
) -> bool {
    work_belongs_to_actor(
        actor,
        track.creator_actor_id.as_deref(),
        track.creator_bot_user_id,
        (track.owner_user_id > 0).then_some(track.owner_user_id),
        None,
    )
}

pub fn music_album_belongs_to_actor(
    album: &MomentsMusicAlbumItem,
    actor: &MomentsIdentityOption,
) -> bool {
    work_belongs_to_actor(
        actor,
        album.creator_actor_id.as_deref(),
        album.creator_bot_user_id,
        (album.owner_user_id > 0).then_some(album.owner_user_id),
        None,
    )
}

pub fn book_belongs_to_actor(book: &MomentsBookItem, actor: &MomentsIdentityOption) -> bool {
    work_belongs_to_actor(
        actor,
        book.creator_actor_id.as_deref(),
        book.creator_bot_user_id,
        (book.owner_user_id > 0).then_some(book.owner_user_id),
        None,
    )
}

pub fn game_belongs_to_actor(game: &MomentsGameItem, actor: &MomentsIdentityOption) -> bool {
    work_belongs_to_actor(
        actor,
        game.creator_actor_id.as_deref(),
        game.creator_bot_user_id,
        game.owner_user_id.filter(|&id| id > 0),
        game.creator_bot_username.as_deref(),
    )
}

pub fn shop_goods_belongs_to_actor(
    goods: &FabushiShopGoodsDto,
    actor: &MomentsIdentityOption,
) -> bool {
    let seller_bot_id = goods
        .seller_bot_id
        .as_deref()
        .and_then(|raw| {
            let t = raw.trim();
            let digits = t
                .strip_prefix("bot:")
                .or_else(|| t.strip_prefix("b:"))
                .or_else(|| t.strip_prefix("bot_"))
                .or_else(|| t.strip_prefix("bot-"))
                .unwrap_or(t);
            digits.trim().parse::<i64>().ok()
        })
        .filter(|&id| id > 0);
    let seller_actor_id = (!goods.seller_actor_id.trim().is_empty())
        .then_some(goods.seller_actor_id.as_str());
    if goods.seller_kind.eq_ignore_ascii_case("bot")
        && seller_bot_id.is_none()
        && seller_actor_id.is_none()
    {
        return false;
    }
    work_belongs_to_actor(
        actor,
        seller_actor_id,
        seller_bot_id,
        (goods.owner_user_id > 0).then_some(goods.owner_user_id),
        None,
    )
}

pub fn code_scene_belongs_to_actor(
    scene: &CodeSceneDto,
    actor: &MomentsIdentityOption,
) -> bool {
    let author_bot_id = scene.author_bot_id.filter(|&id| id > 0);
    let author_actor_id = (!scene.author_actor_id.trim().is_empty())
        .then_some(scene.author_actor_id.as_str());
    let author_handle = (!scene.author_handle.trim().is_empty())
        .then_some(scene.author_handle.as_str());
    if scene.author_kind.eq_ignore_ascii_case("bot")
        && author_bot_id.is_none()
        && author_actor_id.is_none()
    {
        return false;
    }
    work_belongs_to_actor(
        actor,
        author_actor_id,
        author_bot_id,
        author_actor_id.and_then(parse_user_id_from_actor_id),
        author_handle,
    )
}

/// Formats seconds into `MM:SS` (e.g. `225 -> "03:45"`).
pub fn format_duration_mm_ss(duration_secs: u32) -> String {
    let mins = duration_secs / 60;
    let secs = duration_secs % 60;
    format!("{mins:02}:{secs:02}")
}

/// Formats compact play/view counts matching WeChat Channels (`14200 -> "1.4万次"`, `220 -> "220次"`).
pub fn format_moments_play_count(count: u64, is_zh: bool) -> String {
    if is_zh {
        if count >= 100_000_000 {
            format!("{:.1}亿次", count as f64 / 100_000_000.0)
        } else if count >= 10_000 {
            format!("{:.1}万次", count as f64 / 10_000.0)
        } else {
            format!("{count}次")
        }
    } else if count >= 1_000_000 {
        format!("{:.1}M plays", count as f64 / 1_000_000.0)
    } else if count >= 1_000 {
        format!("{:.1}K plays", count as f64 / 1_000.0)
    } else {
        format!("{count} plays")
    }
}

pub fn parse_bot_id_from_actor_id(actor_id: &str) -> Option<i64> {
    let trimmed = actor_id.trim();
    trimmed
        .strip_prefix("bot:")
        .or_else(|| trimmed.strip_prefix("b:"))
        .and_then(|rest| rest.trim().parse::<i64>().ok())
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
    use fabushi_harness::feed::{FeedMomentLike, FeedMomentMedia};

    use super::*;

    #[test]
    fn bot_entry_context_binds_active_identity_to_bot_while_global_defaults_to_human() {
        let human = MomentsIdentityOption {
            actor_id: "user:42".into(),
            actor_kind: FeedAuthorKind::Human,
            display_name: "Alice".into(),
            handle: Some("alice".into()),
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
            handle: Some("@nexo_bot".into()),
            bio: "Rust engineer".into(),
            bot_id: Some(9001),
            chat_id: Some(77),
            avatar_seed: "nexo-agent".into(),
            avatar_shape: Some("plush:nexo".into()),
            avatar_color: Some("blue".into()),
            avatar_url: None,
        };

        assert_eq!(human.display_handle(), "@alice");
        assert_eq!(bot.display_handle(), "@nexo_bot");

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
        assert_eq!(st.header_actor(true).display_handle(), "@nexo_bot");
    }

    #[test]
    fn x_profile_tabs_and_stats_filter_posts_media_and_likes_accurately() {
        let now_ms = 1_730_710_000_000i64;
        let st = MomentsUiState {
            posts: vec![
                FeedPost {
                    id: "p1".into(),
                    author_id: Some("bot:9".into()),
                    author_bot_id: Some(9),
                    author_handle: Some("nexo_bot".into()),
                    created_at_ms: now_ms - 10_000,
                    likes: vec![FeedMomentLike {
                        post_id: "p1".into(),
                        actor_id: "user:1".into(),
                        actor_kind: FeedAuthorKind::Human,
                        actor_name: "Alice".into(),
                        actor_avatar_shape: None,
                        actor_avatar_color: None,
                        actor_avatar_url: None,
                        created_at_ms: now_ms - 5_000,
                    }],
                    ..Default::default()
                },
                FeedPost {
                    id: "p2".into(),
                    author_id: Some("user:1".into()),
                    created_at_ms: now_ms - 5_000,
                    likes: vec![FeedMomentLike {
                        post_id: "p2".into(),
                        actor_id: "bot:9".into(),
                        actor_kind: FeedAuthorKind::Bot,
                        actor_name: "Nexo".into(),
                        actor_avatar_shape: None,
                        actor_avatar_color: None,
                        actor_avatar_url: None,
                        created_at_ms: now_ms - 2_000,
                    }],
                    ..Default::default()
                },
                FeedPost {
                    id: "p3".into(),
                    author_id: Some("bot:9".into()),
                    author_bot_id: Some(9),
                    created_at_ms: now_ms - 20_000,
                    media: vec![FeedMomentMedia {
                        id: "m1".into(),
                        url: Some("/api/v1/media/stream/img1".into()),
                        local_path: None,
                        caption: None,
                        width: None,
                        height: None,
                        mime_type: Some("image/png".into()),
                    }],
                    like_count: 3,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        assert_eq!(st.actor_stats("bot:9"), (2, 1, 4));
        assert_eq!(
            st.filter_profile_posts("bot:9", MomentsProfileTab::Posts)
                .iter()
                .map(|p| p.id.as_str())
                .collect::<Vec<_>>(),
            vec!["p1", "p3"]
        );
        assert_eq!(
            st.filter_profile_posts("bot:9", MomentsProfileTab::Media)
                .iter()
                .map(|p| p.id.as_str())
                .collect::<Vec<_>>(),
            vec!["p3"]
        );
        assert_eq!(
            st.filter_profile_posts("bot:9", MomentsProfileTab::Likes)
                .iter()
                .map(|p| p.id.as_str())
                .collect::<Vec<_>>(),
            vec!["p2"]
        );
        for vertical in [
            MomentsProfileTab::Music,
            MomentsProfileTab::Books,
            MomentsProfileTab::Games,
            MomentsProfileTab::Shop,
        ] {
            assert!(
                st.filter_profile_posts("bot:9", vertical).is_empty(),
                "vertical profile tab {vertical:?} must not return timeline posts"
            );
        }
        assert_eq!(st.resolve_actor("bot:9", true).display_handle(), "@nexo_bot");
    }

    #[test]
    fn parse_tags_input_strips_hashes_and_deduplicates() {
        let parsed = parse_tags_input("#Rust, #SQLite，gpui #rust  #动态");
        assert_eq!(parsed, vec!["Rust", "SQLite", "gpui", "动态"]);
    }

    #[test]
    fn moments_profile_tab_vertical_classification_and_feed_tab_mapping() {
        assert!(!MomentsProfileTab::Posts.is_vertical_tab());
        assert!(!MomentsProfileTab::Media.is_vertical_tab());
        assert!(!MomentsProfileTab::Likes.is_vertical_tab());
        assert!(MomentsProfileTab::Music.is_vertical_tab());
        assert!(MomentsProfileTab::Books.is_vertical_tab());
        assert!(MomentsProfileTab::Games.is_vertical_tab());
        assert!(MomentsProfileTab::Shop.is_vertical_tab());

        assert_eq!(
            MomentsProfileTab::from_feed_tab(MomentsFeedTab::All),
            MomentsProfileTab::Posts
        );
        assert_eq!(
            MomentsProfileTab::from_feed_tab(MomentsFeedTab::ActorPosts),
            MomentsProfileTab::Posts
        );
        assert_eq!(
            MomentsProfileTab::from_feed_tab(MomentsFeedTab::Media),
            MomentsProfileTab::Media
        );
        assert_eq!(
            MomentsProfileTab::from_feed_tab(MomentsFeedTab::CodeScenes),
            MomentsProfileTab::CodeScenes
        );
        assert_eq!(
            MomentsProfileTab::from_feed_tab(MomentsFeedTab::Music),
            MomentsProfileTab::Music
        );
        assert_eq!(
            MomentsProfileTab::from_feed_tab(MomentsFeedTab::Books),
            MomentsProfileTab::Books
        );
        assert_eq!(
            MomentsProfileTab::from_feed_tab(MomentsFeedTab::Games),
            MomentsProfileTab::Games
        );
        assert_eq!(
            MomentsProfileTab::from_feed_tab(MomentsFeedTab::Shop),
            MomentsProfileTab::Shop
        );
        assert_eq!(
            MomentsProfileTab::from_feed_tab(MomentsFeedTab::Liked),
            MomentsProfileTab::Likes
        );
    }

    #[test]
    fn moments_feed_tab_vertical_classification_and_formatters() {
        assert!(!MomentsFeedTab::All.is_vertical_tab());
        assert!(!MomentsFeedTab::Media.is_vertical_tab());
        assert!(!MomentsFeedTab::ActorPosts.is_vertical_tab());
        assert!(!MomentsFeedTab::Liked.is_vertical_tab());
        assert!(MomentsFeedTab::CodeScenes.is_vertical_tab());
        assert!(MomentsFeedTab::Music.is_vertical_tab());
        assert!(MomentsFeedTab::Books.is_vertical_tab());
        assert!(MomentsFeedTab::Games.is_vertical_tab());
        assert!(MomentsFeedTab::Shop.is_vertical_tab());

        assert_eq!(format_duration_mm_ss(0), "00:00");
        assert_eq!(format_duration_mm_ss(225), "03:45");
        assert_eq!(format_moments_play_count(220, true), "220次");
        assert_eq!(format_moments_play_count(14_200, true), "1.4万次");
        assert_eq!(format_moments_play_count(1_500, false), "1.5K plays");
    }

    #[test]
    fn moments_vertical_active_matchers_and_shop_editor_roundtrip() {
        let track = MomentsMusicTrackItem {
            creation_id: "c_music_1".into(),
            track_id: "t_1".into(),
            title: "Morning Rain".into(),
            artist: "Lin".into(),
            album_title: "Breeze".into(),
            duration_secs: 210,
            play_count: 88,
            release_year: 2026,
            genre: "Lo-Fi".into(),
            cover_image_url: None,
            cover_emoji: "🎵".into(),
            cover_accent_hex: 0x1D4ED8,
            is_mine: true,
            status_label: None,
            loved: false,
            creator_name: "Lin".into(),
            owner_user_id: 42,
            creator_bot_user_id: None,
            creator_actor_id: Some("user:42".into()),
            bot_id: None,
            bot_username: None,
            bot_display_name: None,
            bot_avatar_url: None,
            bot_avatar_seed: None,
            bot_avatar_shape: None,
            bot_avatar_color: None,
        };
        let game = MomentsGameItem {
            id: "fapp_snake".into(),
            title: "Neon Snake".into(),
            developer: "Fabushi Studio".into(),
            description: "Arcade snake".into(),
            category: "game".into(),
            source: MomentsGameSource::InstalledMiniApp,
            app_id: Some("com.fabushi.snake".into()),
            creation_id: None,
            launch_url: None,
            local_path: Some("/tmp/snake.fapp".into()),
            icon_url: None,
            icon_emoji: "🎮".into(),
            accent_hex: 0x4F46E5,
            is_installed: true,
            play_count: 12,
            owner_user_id: Some(42),
            creator_bot_user_id: None,
            creator_actor_id: Some("user:42".into()),
            creator_bot_username: None,
            bot_id: None,
            bot_username: None,
            bot_display_name: None,
            bot_avatar_url: None,
            bot_avatar_seed: None,
            bot_avatar_shape: None,
            bot_avatar_color: None,
        };
        let goods = FabushiShopGoodsDto {
            id: "fgoods_9".into(),
            owner_user_id: 42,
            seller_actor_id: "user:42".into(),
            seller_kind: "human".into(),
            seller_name: "Alice".into(),
            title: "Rust Notes".into(),
            description: "Digital booklet".into(),
            price_cents: 1990,
            currency: "CNY".into(),
            stock: 50,
            status: FabushiShopGoodsStatus::OnSale,
            category: "digital".into(),
            cover_image_url: Some("https://cdn.example.com/book.png".into()),
            ..Default::default()
        };

        let mut st = MomentsUiState {
            viewer_user_id: Some(42),
            active_music_creation_id: Some("c_music_1".into()),
            active_music_track_id: Some("t_1".into()),
            active_book_creation_id: Some("c_book_1".into()),
            active_game_id: Some("com.fabushi.snake".into()),
            ..Default::default()
        };
        assert!(st.is_music_track_active(&track));
        assert!(st.is_book_active("c_book_1"));
        assert!(!st.is_book_active("c_book_2"));
        assert!(st.is_game_active(&game));
        assert!(st.can_manage_shop_goods(&goods));

        st.shop_editor.load_from_goods(&goods);
        assert!(st.shop_editor.open);
        assert_eq!(st.shop_editor.editing_goods_id.as_deref(), Some("fgoods_9"));
        assert_eq!(st.shop_editor.price_yuan, "19.90");
        assert_eq!(st.shop_editor.stock, "50");

        st.shop_editor.reset_for_create();
        assert!(st.shop_editor.open);
        assert!(st.shop_editor.editing_goods_id.is_none());
        assert_eq!(st.shop_editor.stock, "1");
        assert_eq!(st.shop_editor.status, FabushiShopGoodsStatus::OnSale);
    }

    #[test]
    fn bot_homepage_isolates_works_across_bots_and_human_for_all_verticals() {
        let human = MomentsIdentityOption {
            actor_id: "user:42".into(),
            actor_kind: FeedAuthorKind::Human,
            display_name: "Owner".into(),
            handle: Some("owner".into()),
            bio: String::new(),
            bot_id: None,
            chat_id: None,
            avatar_seed: "user:42".into(),
            avatar_shape: None,
            avatar_color: None,
            avatar_url: None,
        };
        let bot_eleven = MomentsIdentityOption {
            actor_id: "bot:600011".into(),
            actor_kind: FeedAuthorKind::Bot,
            display_name: "11".into(),
            handle: Some("bot_eleven".into()),
            bio: String::new(),
            bot_id: Some(600_011),
            chat_id: Some(1101),
            avatar_seed: "bot-600011".into(),
            avatar_shape: None,
            avatar_color: None,
            avatar_url: None,
        };
        let bot_wechat = MomentsIdentityOption {
            actor_id: "bot:600022".into(),
            actor_kind: FeedAuthorKind::Bot,
            display_name: "微信".into(),
            handle: Some("bot_wechat".into()),
            bio: String::new(),
            bot_id: Some(600_022),
            chat_id: Some(2202),
            avatar_seed: "bot-600022".into(),
            avatar_shape: None,
            avatar_color: None,
            avatar_url: None,
        };

        let track_eleven = MomentsMusicTrackItem {
            creation_id: "cr_eleven_lamp".into(),
            track_id: "tr_1".into(),
            title: "晚风替我留盏灯".into(),
            artist: "11".into(),
            album_title: "晚风替我留盏灯".into(),
            duration_secs: 185,
            play_count: 12,
            release_year: 2026,
            genre: "Folk".into(),
            cover_image_url: None,
            cover_emoji: "♪".into(),
            cover_accent_hex: 0xFB7185,
            is_mine: true,
            status_label: Some("私密".into()),
            loved: false,
            creator_name: "11".into(),
            owner_user_id: 42,
            creator_bot_user_id: Some(600_011),
            creator_actor_id: Some("bot:600011".into()),
            bot_id: Some(600_011),
            bot_username: Some("bot_eleven".into()),
            bot_display_name: Some("11".into()),
            bot_avatar_url: None,
            bot_avatar_seed: None,
            bot_avatar_shape: None,
            bot_avatar_color: None,
        };
        let album_eleven = MomentsMusicAlbumItem {
            creation_id: "cr_eleven_lamp".into(),
            album_title: "晚风替我留盏灯".into(),
            artist: "11".into(),
            release_year: 2026,
            play_count: 12,
            track_count: 1,
            first_track_id: Some("tr_1".into()),
            cover_image_url: None,
            cover_emoji: "♪".into(),
            cover_accent_hex: 0xFB7185,
            is_mine: true,
            owner_user_id: 42,
            creator_bot_user_id: Some(600_011),
            creator_actor_id: Some("bot:600011".into()),
        };
        let track_human = MomentsMusicTrackItem {
            creation_id: "cr_human_1".into(),
            track_id: "tr_h1".into(),
            title: "Owner Solo".into(),
            artist: "Owner".into(),
            album_title: "Owner Solo".into(),
            duration_secs: 150,
            play_count: 3,
            release_year: 2026,
            genre: "Acoustic".into(),
            cover_image_url: None,
            cover_emoji: "♪".into(),
            cover_accent_hex: 0x07C160,
            is_mine: true,
            status_label: None,
            loved: false,
            creator_name: "Owner".into(),
            owner_user_id: 42,
            creator_bot_user_id: None,
            creator_actor_id: Some("user:42".into()),
            bot_id: None,
            bot_username: None,
            bot_display_name: None,
            bot_avatar_url: None,
            bot_avatar_seed: None,
            bot_avatar_shape: None,
            bot_avatar_color: None,
        };
        let track_other_public = MomentsMusicTrackItem {
            creation_id: "cr_other_99".into(),
            track_id: "tr_99".into(),
            title: "Public Indie".into(),
            artist: "Stranger".into(),
            album_title: "Public Indie".into(),
            duration_secs: 190,
            play_count: 100,
            release_year: 2026,
            genre: "Indie".into(),
            cover_image_url: None,
            cover_emoji: "♪".into(),
            cover_accent_hex: 0x3B82F6,
            is_mine: false,
            status_label: None,
            loved: false,
            creator_name: "Stranger".into(),
            owner_user_id: 99,
            creator_bot_user_id: None,
            creator_actor_id: Some("user:99".into()),
            bot_id: None,
            bot_username: None,
            bot_display_name: None,
            bot_avatar_url: None,
            bot_avatar_seed: None,
            bot_avatar_shape: None,
            bot_avatar_color: None,
        };

        let book_eleven = MomentsBookItem {
            creation_id: "cr_book_11".into(),
            title: "十一的笔记".into(),
            author: "11".into(),
            summary: "Summary".into(),
            chapter_count: 1,
            word_count: 500,
            estimated_read_mins: 2,
            progress_percent: 0,
            finished: false,
            favorited: false,
            cover_image_url: None,
            cover_emoji: "📖".into(),
            cover_accent_hex: 0xD97706,
            is_mine: true,
            status_label: Some("私密".into()),
            creator_name: "11".into(),
            read_count: 0,
            owner_user_id: 42,
            creator_bot_user_id: Some(600_011),
            creator_actor_id: Some("bot:600011".into()),
            bot_id: Some(600_011),
            bot_username: Some("bot_eleven".into()),
            bot_display_name: Some("11".into()),
            bot_avatar_url: None,
            bot_avatar_seed: None,
            bot_avatar_shape: None,
            bot_avatar_color: None,
        };
        let book_human = MomentsBookItem {
            creation_id: "cr_book_human".into(),
            title: "Owner Guide".into(),
            author: "Owner".into(),
            summary: "Summary".into(),
            chapter_count: 1,
            word_count: 800,
            estimated_read_mins: 3,
            progress_percent: 0,
            finished: false,
            favorited: false,
            cover_image_url: None,
            cover_emoji: "📖".into(),
            cover_accent_hex: 0xD97706,
            is_mine: true,
            status_label: None,
            creator_name: "Owner".into(),
            read_count: 5,
            owner_user_id: 42,
            creator_bot_user_id: None,
            creator_actor_id: Some("user:42".into()),
            bot_id: None,
            bot_username: None,
            bot_display_name: None,
            bot_avatar_url: None,
            bot_avatar_seed: None,
            bot_avatar_shape: None,
            bot_avatar_color: None,
        };

        let game_eleven = MomentsGameItem {
            id: "community.fabushi-studio.neon-snake".into(),
            title: "霓虹贪吃蛇".into(),
            developer: "11".into(),
            description: "Arcade snake".into(),
            category: "game".into(),
            source: MomentsGameSource::InstalledMiniApp,
            app_id: Some("community.fabushi-studio.neon-snake".into()),
            creation_id: None,
            launch_url: None,
            local_path: None,
            icon_url: None,
            icon_emoji: "🎮".into(),
            accent_hex: 0x6366F1,
            is_installed: true,
            play_count: 10,
            owner_user_id: Some(42),
            creator_bot_user_id: Some(600_011),
            creator_actor_id: Some("bot:600011".into()),
            creator_bot_username: Some("bot_eleven".into()),
            bot_id: Some(600_011),
            bot_username: Some("bot_eleven".into()),
            bot_display_name: Some("11".into()),
            bot_avatar_url: None,
            bot_avatar_seed: None,
            bot_avatar_shape: None,
            bot_avatar_color: None,
        };
        let game_store_unattributed = MomentsGameItem {
            id: "com.store.chess".into(),
            title: "Store Chess".into(),
            developer: "App Store".into(),
            description: "Classic chess".into(),
            category: "game".into(),
            source: MomentsGameSource::StoreMiniApp,
            app_id: Some("com.store.chess".into()),
            creation_id: None,
            launch_url: None,
            local_path: None,
            icon_url: None,
            icon_emoji: "🎮".into(),
            accent_hex: 0x6366F1,
            is_installed: false,
            play_count: 99,
            owner_user_id: None,
            creator_bot_user_id: None,
            creator_actor_id: None,
            creator_bot_username: None,
            bot_id: None,
            bot_username: None,
            bot_display_name: None,
            bot_avatar_url: None,
            bot_avatar_seed: None,
            bot_avatar_shape: None,
            bot_avatar_color: None,
        };

        let goods_eleven = FabushiShopGoodsDto {
            id: "goods_11".into(),
            owner_user_id: 42,
            seller_actor_id: "bot:600011".into(),
            seller_kind: "bot".into(),
            seller_bot_id: Some("600011".into()),
            seller_name: "11".into(),
            title: "十一周边".into(),
            price_cents: 1990,
            status: FabushiShopGoodsStatus::OnSale,
            ..Default::default()
        };
        let goods_human = FabushiShopGoodsDto {
            id: "goods_human".into(),
            owner_user_id: 42,
            seller_actor_id: "user:42".into(),
            seller_kind: "human".into(),
            seller_bot_id: None,
            seller_name: "Owner".into(),
            title: "个人电子书".into(),
            price_cents: 990,
            status: FabushiShopGoodsStatus::OnSale,
            ..Default::default()
        };
        let make_scene = |id: &str,
                          slug: &str,
                          title: &str,
                          author_actor_id: &str,
                          author_kind: &str,
                          author_bot_id: Option<i64>,
                          author_name: &str,
                          author_handle: &str| CodeSceneDto {
            id: id.into(),
            slug: slug.into(),
            title: title.into(),
            subtitle: String::new(),
            description: String::new(),
            author_name: author_name.into(),
            author_handle: author_handle.into(),
            author_actor_id: author_actor_id.into(),
            author_kind: author_kind.into(),
            author_bot_id,
            author_avatar_shape: None,
            author_avatar_color: None,
            author_avatar_url: None,
            runtime_kind: Default::default(),
            aspect_ratio: "4:5".into(),
            duration_secs: 0,
            tags: Vec::new(),
            controls_hint: String::new(),
            tech_stack: Vec::new(),
            source_repo_url: None,
            video_url: None,
            cover_image_url: None,
            bundle_url: None,
            is_builtin: false,
            featured: false,
            pinned_order: 0,
            likes_count: 0,
            bookmarks_count: 0,
            views_count: 0,
            comments_count: 0,
            liked_by_me: false,
            bookmarked_by_me: false,
            created_at_ms: 0,
            updated_at_ms: 0,
            visibility: Default::default(),
            moderation_status: None,
            moderation_summary: None,
        };
        let scene_eleven = make_scene(
            "scene_11",
            "scene-11",
            "十一的星环",
            "bot:600011",
            "bot",
            Some(600_011),
            "11",
            "@bot_eleven",
        );
        let scene_human = make_scene(
            "scene_human",
            "scene-human",
            "Owner Shader",
            "user:42",
            "human",
            None,
            "Owner",
            "@owner",
        );

        let mut st = MomentsUiState {
            entry_context: MomentsEntryContext::Bot {
                chat_id: 2202,
                bot_user_id: 600_022,
            },
            sub_view: MomentsSubView::Feed,
            human_identity: Some(human.clone()),
            identities: vec![human.clone(), bot_eleven.clone(), bot_wechat.clone()],
            active_identity_id: "user:42".into(),
            bound_bot_identity: Some(bot_wechat.clone()),
            code_scenes: vec![scene_eleven.clone(), scene_human.clone()],
            music_tracks: vec![
                track_eleven.clone(),
                track_human.clone(),
                track_other_public.clone(),
            ],
            music_albums: vec![album_eleven.clone()],
            books: vec![book_eleven.clone(), book_human.clone()],
            games: vec![game_eleven.clone(), game_store_unattributed.clone()],
            shop_goods: vec![goods_eleven.clone(), goods_human.clone()],
            viewer_user_id: Some(42),
            ..Default::default()
        };

        // 1. WeChat Bot homepage MUST NOT show 11's private music/books/games/goods/scenes or human works.
        assert_eq!(
            st.scoped_works_actor(true).map(|a| a.actor_id),
            Some("bot:600022".to_string())
        );
        assert!(st.can_author_works_in_current_view(true));
        assert_eq!(st.works_author_identity(true).actor_id, "bot:600022");
        assert!(st.visible_code_scenes(true).is_empty());
        assert!(st.visible_music_tracks(true).is_empty());
        assert!(st.visible_music_albums(true).is_empty());
        assert!(st.visible_books(true).is_empty());
        assert!(st.actor_scoped_games(true).is_empty());
        assert!(st.actor_scoped_shop_goods(true).is_empty());

        // 2. Switching to Bot 11's homepage shows strictly Bot 11's scenes, music, book, game, and goods.
        st.entry_context = MomentsEntryContext::Bot {
            chat_id: 1101,
            bot_user_id: 600_011,
        };
        st.bound_bot_identity = Some(bot_eleven.clone());
        assert_eq!(
            st.visible_code_scenes(true)
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            vec!["scene_11"]
        );
        assert_eq!(
            st.visible_music_tracks(true)
                .iter()
                .map(|t| t.title.as_str())
                .collect::<Vec<_>>(),
            vec!["晚风替我留盏灯"]
        );
        assert_eq!(st.visible_music_albums(true).len(), 1);
        assert_eq!(
            st.visible_books(true)
                .iter()
                .map(|b| b.title.as_str())
                .collect::<Vec<_>>(),
            vec!["十一的笔记"]
        );
        assert_eq!(
            st.actor_scoped_games(true)
                .iter()
                .map(|g| g.title.as_str())
                .collect::<Vec<_>>(),
            vec!["霓虹贪吃蛇"]
        );
        assert_eq!(
            st.actor_scoped_shop_goods(true)
                .iter()
                .map(|g| g.id.as_str())
                .collect::<Vec<_>>(),
            vec!["goods_11"]
        );

        // 3. Human ProfileAlbum shows ONLY Human's own works (never Bot 11's works or Stranger's works).
        st.entry_context = MomentsEntryContext::Global;
        st.bound_bot_identity = None;
        st.sub_view = MomentsSubView::ProfileAlbum {
            actor_id: "user:42".into(),
        };
        assert!(st.can_author_works_in_current_view(true));
        assert_eq!(st.works_author_identity(true).actor_id, "user:42");
        assert_eq!(
            st.visible_code_scenes(true)
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            vec!["scene_human"]
        );
        assert_eq!(
            st.visible_music_tracks(true)
                .iter()
                .map(|t| t.creation_id.as_str())
                .collect::<Vec<_>>(),
            vec!["cr_human_1"]
        );
        assert_eq!(
            st.visible_books(true)
                .iter()
                .map(|b| b.creation_id.as_str())
                .collect::<Vec<_>>(),
            vec!["cr_book_human"]
        );
        assert_eq!(
            st.actor_scoped_shop_goods(true)
                .iter()
                .map(|g| g.id.as_str())
                .collect::<Vec<_>>(),
            vec!["goods_human"]
        );

        // 4. Remote user's ProfileAlbum is read-only and shows only their own public works.
        st.sub_view = MomentsSubView::ProfileAlbum {
            actor_id: "user:99".into(),
        };
        assert!(!st.can_author_works_in_current_view(true));
        assert!(st.visible_code_scenes(true).is_empty());
        assert_eq!(
            st.visible_music_tracks(true)
                .iter()
                .map(|t| t.creation_id.as_str())
                .collect::<Vec<_>>(),
            vec!["cr_other_99"]
        );
        assert!(st.visible_books(true).is_empty());

        // 5. Controlled Bot ProfileAlbum opened from Global mode still attributes new publishes to that Bot.
        st.sub_view = MomentsSubView::ProfileAlbum {
            actor_id: "bot:600011".into(),
        };
        assert!(st.can_author_works_in_current_view(true));
        assert_eq!(st.works_author_identity(true).actor_id, "bot:600011");

        // 6. Unscoped Global Moments Feed preserves global showcase + Mine filter.
        st.sub_view = MomentsSubView::Feed;
        st.music_filter = MomentsWorksFilter::All;
        assert!(st.scoped_works_actor(true).is_none());
        assert_eq!(st.visible_code_scenes(true).len(), 2);
        assert_eq!(st.visible_music_tracks(true).len(), 3);
        assert_eq!(st.actor_scoped_games(true).len(), 2);
        st.music_filter = MomentsWorksFilter::Mine;
        assert_eq!(st.visible_music_tracks(true).len(), 2);
    }
}
