//! Canonical domain types for Fabushi Federated Site-as-a-Bot & Open Ecosystem (`fabushi.site/v1`).
//!
//! Every onboarded external website becomes a first-class Fabushi Bot with:
//! - Verified domain identity (`FederatedBotIdentity` -> `BotRecord`)
//! - Security-scanned Skills & read-only API/OpenAPI capabilities (`FederatedSkillSpec`)
//! - External MiniApps, Web/3D Games & Interactive Scenes (`FederatedEcosystemApp` -> `FabushiAppManifestV1`)
//! - Unified Swipe Feed items (`FederatedFeedItem`: knowledge, products, miniapps, games, media)

use std::collections::BTreeMap;

use gpui_telegram_proto::miniapp_package_contracts::{
    AppAuthorSpec, AppDistributionKind, AppPlatform, AppSourceTrack, AppStoreListingSpec,
    AppTrustTier, FABUSHI_APP_SCHEMA_V1, FabushiAppManifestV1, HostedWebAppSpec,
    HostedWebBridgeMode, HostedWebOwnershipMode, InteractiveAssetKind, InteractivePluginSpec,
    InteractiveRenderEngine, normalize_miniapp_category,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

/// Canonical manifest schema identifier for `/.well-known/fabushi.json`.
pub const FABUSHI_SITE_SCHEMA_V1: &str = "fabushi.site/v1";

/// Maximum bounded HTTP response size accepted during discovery and feed sync (2 MiB).
pub const MAX_FEDERATION_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

/// Maximum feed items retained per onboarded site in local SQLite state.
pub const MAX_ITEMS_PER_FEDERATED_SITE: usize = 120;

/// Maximum skills bound per federated site bot.
pub const MAX_SKILLS_PER_FEDERATED_SITE: usize = 32;

/// Maximum ecosystem apps/games bound per federated site.
pub const MAX_APPS_PER_FEDERATED_SITE: usize = 32;

/// Errors emitted by the Fabushi Federation engine.
#[derive(Debug, Error)]
pub enum FederationError {
    #[error("invalid site URL `{url}`: {reason}")]
    InvalidUrl { url: String, reason: String },
    #[error("blocked unsafe or non-public URL `{url}`: {reason}")]
    UnsafeUrl { url: String, reason: String },
    #[error("same-origin violation: `{target}` is not within site origin `{origin}`")]
    OriginMismatch { origin: String, target: String },
    #[error("network discovery failed for `{url}`: {reason}")]
    Network { url: String, reason: String },
    #[error("manifest or feed parse error for `{source_url}`: {reason}")]
    Parse { source_url: String, reason: String },
    #[error("federated site `{domain}` not found")]
    NotFound { domain: String },
    #[error("skill `{slug}` not found on site `{domain}`")]
    SkillNotFound { domain: String, slug: String },
    #[error("skill `{slug}` has no callable read-only HTTP endpoint")]
    SkillNotCallable { slug: String },
    #[error("storage error: {0}")]
    Storage(#[from] crate::storage::StorageError),
    #[error("bot ops error: {0}")]
    ServerOps(#[from] crate::server_ops::ServerOpsError),
    #[error("JSON serialization error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// Auto-discovery tier achieved when onboarding an external site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryTier {
    /// Native `/.well-known/fabushi.json` (or `/.well-known/fabushi-feed.json`).
    NativeSiteV1,
    /// Zero-code AI/GEO knowledge graph (`/.well-known/ai-knowledge.json` + `/openapi.json` + Atom).
    ZeroCodeAiKnowledge,
    /// Zero-code Google/Shopify Universal Commerce Protocol (`/.well-known/ucp`).
    ZeroCodeUcpCommerce,
    /// Zero-code Shopify storefront (`/products.json`).
    ZeroCodeShopifyStore,
    /// Zero-code WooCommerce Store API (`/wp-json/wc/store/v1/products`).
    ZeroCodeWooCommerce,
    /// Zero-code standard web feed (JSON Feed 1.1 / Atom / RSS) or interactive web URL.
    #[default]
    ZeroCodeWebFeed,
}

impl DiscoveryTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NativeSiteV1 => "native_site_v1",
            Self::ZeroCodeAiKnowledge => "zero_code_ai_knowledge",
            Self::ZeroCodeUcpCommerce => "zero_code_ucp_commerce",
            Self::ZeroCodeShopifyStore => "zero_code_shopify_store",
            Self::ZeroCodeWooCommerce => "zero_code_woocommerce",
            Self::ZeroCodeWebFeed => "zero_code_web_feed",
        }
    }

    pub const fn is_native_verified(self) -> bool {
        matches!(self, Self::NativeSiteV1)
    }
}

/// Content / ecosystem classification for a single federated Swipe Feed card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FederatedItemKind {
    #[default]
    Knowledge,
    Product,
    MiniApp,
    Game,
    Scene3d,
    Media,
    Moment,
}

impl FederatedItemKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Knowledge => "knowledge",
            Self::Product => "product",
            Self::MiniApp => "miniapp",
            Self::Game => "game",
            Self::Scene3d => "scene_3d",
            Self::Media => "media",
            Self::Moment => "moment",
        }
    }

    pub fn parse_loose(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "product" | "goods" | "commerce" | "shop" => Self::Product,
            "miniapp" | "mini_app" | "app" | "plugin" | "ui_plugin" => Self::MiniApp,
            "game" | "games" | "web_game" | "game_2d" | "game_3d" => Self::Game,
            "scene_3d" | "scene3d" | "3d" | "world" => Self::Scene3d,
            "media" | "audio" | "video" | "podcast" => Self::Media,
            "moment" | "post" | "article" | "blog" => Self::Moment,
            _ => Self::Knowledge,
        }
    }

    pub const fn default_emoji(self) -> &'static str {
        match self {
            Self::Knowledge => "📚",
            Self::Product => "🛍️",
            Self::MiniApp => "🧩",
            Self::Game => "🎮",
            Self::Scene3d => "🌐",
            Self::Media => "🎧",
            Self::Moment => "✨",
        }
    }
}

/// Site-as-a-Bot identity card derived from a federated domain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederatedBotIdentity {
    /// Deterministic `BotRecord.id`, e.g. `site_bot_sarvakosa_com`.
    pub bot_id: String,
    /// Normalized lowercase host/domain, e.g. `sarvakosa.com`.
    pub domain: String,
    /// Canonical HTTPS origin, e.g. `https://sarvakosa.com`.
    pub origin: String,
    /// Public handle shown in Swipe Feed & Bot directory, e.g. `@sarvakosa.com`.
    pub handle: String,
    /// Human-friendly Bot name.
    pub display_name: String,
    /// Short bio / corpus summary.
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    pub homepage_url: String,
    /// Generated or site-authored `SOUL.md` persona injected into the bound `BotRecord`.
    #[serde(default)]
    pub soul_md: String,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default)]
    pub verified_manifest: bool,
}

/// Controlled read-only HTTP endpoint attached to a federated Bot Skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederatedSkillEndpoint {
    /// Currently strictly read-only `"GET"` to uphold fail-closed trust boundaries.
    #[serde(default = "default_get_method")]
    pub method: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query_param: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub static_params: BTreeMap<String, String>,
}

fn default_get_method() -> String {
    "GET".to_string()
}

/// Skill capability configured on a federated Site-as-a-Bot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederatedSkillSpec {
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub triggers: Vec<String>,
    #[serde(default)]
    pub instructions_md: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<FederatedSkillEndpoint>,
    #[serde(default)]
    pub source_standard: String,
}

impl FederatedSkillSpec {
    /// Renders a clean `SKILL.md` document suitable for static security scanning via
    /// [`crate::skills::scan_skill_content`] and progressive skill indexing.
    pub fn render_skill_md(&self, bot: &FederatedBotIdentity) -> String {
        let mut out = String::new();
        out.push_str("---\n");
        out.push_str(&format!("name: {}\n", self.slug));
        out.push_str(&format!(
            "description: {}\n",
            self.description.replace('\n', " ").trim()
        ));
        out.push_str(&format!("provider_domain: {}\n", bot.domain));
        out.push_str(&format!("provider_bot: {}\n", bot.bot_id));
        out.push_str("---\n\n");
        out.push_str(&format!("# {}\n\n", self.name));
        if !self.description.trim().is_empty() {
            out.push_str(self.description.trim());
            out.push_str("\n\n");
        }
        if !self.triggers.is_empty() {
            out.push_str("## Triggers\n");
            out.push_str(&self.triggers.join(", "));
            out.push_str("\n\n");
        }
        if !self.instructions_md.trim().is_empty() {
            out.push_str("## Instructions\n");
            out.push_str(self.instructions_md.trim());
            out.push_str("\n\n");
        }
        if let Some(ep) = &self.endpoint {
            out.push_str("## Read-Only API Contract\n");
            out.push_str(&format!("- Method: `{}`\n", ep.method));
            out.push_str(&format!("- Endpoint: `{}`\n", ep.url));
            if let Some(qp) = &ep.query_param {
                out.push_str(&format!("- Query parameter: `{qp}`\n"));
            }
        }
        out
    }
}

/// External MiniApp, Web Game, or 3D Scene published by a federated website.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederatedEcosystemApp {
    pub app_id: String,
    pub slug: String,
    pub name: String,
    #[serde(default = "default_app_version")]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_app_category")]
    pub category: String,
    /// `"hosted_url"` (default) or `"fapp_bundle"`.
    #[serde(default = "default_hosted_dist")]
    pub distribution_kind: String,
    pub launch_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fapp_download_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_emoji: Option<String>,
    /// `"ui_plugin" | "web_game" | "game_2d" | "game_3d" | "scene_3d" | "animation_2d"`.
    #[serde(default = "default_asset_kind")]
    pub asset_kind: String,
    #[serde(default = "default_true")]
    pub swipe_feed_eligible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controls_hint: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

fn default_app_version() -> String {
    "1.0.0".to_string()
}

fn default_app_category() -> String {
    "reference".to_string()
}

fn default_hosted_dist() -> String {
    "hosted_url".to_string()
}

fn default_asset_kind() -> String {
    "ui_plugin".to_string()
}

fn default_true() -> bool {
    true
}

impl FederatedEcosystemApp {
    /// Converts this federated app/game declaration into a canonical [`FabushiAppManifestV1`]
    /// so external MiniApps & Games seamlessly enter the Fabushi Plugin Market & Swipe Feed.
    pub fn to_fabushi_app_manifest_v1(&self, bot: &FederatedBotIdentity) -> FabushiAppManifestV1 {
        let normalized_cat = normalize_miniapp_category(&self.category);
        let asset_kind = parse_interactive_asset_kind(&self.asset_kind, &normalized_cat);
        let render_engine = if asset_kind.is_3d() {
            InteractiveRenderEngine::WebGl2
        } else {
            InteractiveRenderEngine::Dom
        };
        let dist_kind = if self.distribution_kind.eq_ignore_ascii_case("fapp_bundle")
            || self.distribution_kind.eq_ignore_ascii_case("fappBundle")
        {
            AppDistributionKind::FappBundle
        } else {
            AppDistributionKind::HostedUrl
        };
        let ownership_mode = if bot.verified_manifest {
            HostedWebOwnershipMode::VerifiedDomainOwner
        } else {
            HostedWebOwnershipMode::ThirdPartyDirectory
        };
        FabushiAppManifestV1 {
            schema: FABUSHI_APP_SCHEMA_V1.to_string(),
            id: self.app_id.clone(),
            slug: self.slug.clone(),
            name: self.name.clone(),
            version: self.version.clone(),
            description: self.description.clone(),
            author: AppAuthorSpec {
                name: bot.display_name.clone(),
                url: Some(bot.homepage_url.clone()),
                public_key_id: None,
                creator_bot_user_id: None,
            },
            license: None,
            icon: bot.avatar_url.clone(),
            icon_emoji: self.icon_emoji.clone(),
            category: normalized_cat,
            trust_tier: AppTrustTier::Community,
            platforms: vec![AppPlatform::Desktop, AppPlatform::Web],
            distribution_kind: dist_kind,
            hosted_web: Some(HostedWebAppSpec {
                launch_url: self.launch_url.clone(),
                canonical_origin: bot.origin.clone(),
                allowed_nav_origins: vec![bot.origin.clone()],
                ownership_mode,
                attribution_text: format!("{} ({})", bot.display_name, bot.domain),
                icon_url: bot.avatar_url.clone(),
                cover_image_url: self.cover_url.clone(),
                theme_color: None,
                pwa_manifest_url: None,
                embeddability: Default::default(),
                bridge_injection: HostedWebBridgeMode::None,
            }),
            listing: Some(AppStoreListingSpec {
                tagline: Some(self.description.clone()),
                tags: self.tags.clone(),
                screenshots: self.cover_url.iter().cloned().collect(),
                source_track: AppSourceTrack::ThirdPartyUrl,
                ..Default::default()
            }),
            interactive: Some(InteractivePluginSpec {
                has_ui: true,
                swipe_feed_eligible: self.swipe_feed_eligible,
                asset_kind,
                render_engine,
                cover_asset: self.cover_url.clone(),
                controls_hint: self.controls_hint.clone(),
                source_attribution: Some(bot.origin.clone()),
                ..Default::default()
            }),
            ..Default::default()
        }
    }
}

pub fn parse_interactive_asset_kind(raw: &str, category: &str) -> InteractiveAssetKind {
    match raw.trim().to_ascii_lowercase().as_str() {
        "scene_3d" | "scene3d" => InteractiveAssetKind::Scene3d,
        "game_3d" | "game3d" => InteractiveAssetKind::Game3d,
        "game_2d" | "game2d" => InteractiveAssetKind::Game2d,
        "animation_2d" | "animation2d" => InteractiveAssetKind::Animation2d,
        "web_game" | "webgame" => InteractiveAssetKind::WebGame,
        _ if category == "game" => InteractiveAssetKind::WebGame,
        _ => InteractiveAssetKind::UiPlugin,
    }
}

/// Commerce metadata for independent store product cards (Schema.org / Shopify / Woo / UCP).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederatedCommerceMeta {
    pub price_cents: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_price_cents: Option<i64>,
    pub currency: String,
    /// Schema.org availability URL or label, e.g. `https://schema.org/InStock`.
    pub availability: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sku: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ucp_profile: Option<String>,
}

/// Media and interactive stage bindings attached to a federated Swipe Feed item.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederatedMediaMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gallery_urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_url: Option<String>,
    /// Live interactive HTTPS page rendered inside Fabushi's sandboxed Swipe Stage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markdown_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controls_hint: Option<String>,
}

/// Action CTA button shown on a federated Swipe Feed card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederatedActionButton {
    pub kind: String,
    pub label: String,
    pub href: String,
}

/// Feed channel declared or discovered on a federated site.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederatedFeedChannel {
    pub id: String,
    pub title: String,
    pub url: String,
    /// `"json_feed" | "atom" | "rss" | "shopify" | "woocommerce" | "ucp" | "geo_search"`.
    pub format: String,
    #[serde(default)]
    pub default_kind: FederatedItemKind,
}

/// Normalized, decentralized Swipe Feed item ingested from any external site.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederatedFeedItem {
    /// Globally unique deterministic ID: `fed:{domain}:{local_id}`.
    pub id: String,
    pub source_domain: String,
    pub bot_id: String,
    pub bot_handle: String,
    pub bot_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_avatar_url: Option<String>,
    pub channel_id: String,
    pub kind: FederatedItemKind,
    pub title: String,
    #[serde(default)]
    pub summary: String,
    pub canonical_url: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub published_at_ms: i64,
    #[serde(default)]
    pub media: FederatedMediaMeta,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commerce: Option<FederatedCommerceMeta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<FederatedEcosystemApp>,
    #[serde(default)]
    pub actions: Vec<FederatedActionButton>,
    #[serde(default)]
    pub ttl_sec: u64,
}

/// Polite fetch cadence advertised by a federated site.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederatedFetchPolicy {
    #[serde(default = "default_poll_interval")]
    pub min_poll_interval_sec: u64,
    #[serde(default = "default_ttl_sec")]
    pub preferred_ttl_sec: u64,
}

fn default_poll_interval() -> u64 {
    900
}

fn default_ttl_sec() -> u64 {
    3600
}

impl Default for FederatedFetchPolicy {
    fn default() -> Self {
        Self {
            min_poll_interval_sec: default_poll_interval(),
            preferred_ttl_sec: default_ttl_sec(),
        }
    }
}

/// Persisted archive of an onboarded external website ("Site-as-a-Bot").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederatedSiteRecord {
    pub domain: String,
    pub origin: String,
    pub input_url: String,
    pub discovery_tier: DiscoveryTier,
    pub bot: FederatedBotIdentity,
    #[serde(default)]
    pub skills: Vec<FederatedSkillSpec>,
    #[serde(default)]
    pub blocked_skill_slugs: Vec<String>,
    #[serde(default)]
    pub apps: Vec<FederatedEcosystemApp>,
    #[serde(default)]
    pub channels: Vec<FederatedFeedChannel>,
    #[serde(default)]
    pub fetch_policy: FederatedFetchPolicy,
    #[serde(default)]
    pub item_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ucp_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub connected_at_ms: i64,
    pub last_synced_at_ms: i64,
}

/// Ephemeral bundle returned by live site discovery before or during persistence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredSiteBundle {
    pub input_url: String,
    pub discovery_tier: DiscoveryTier,
    pub bot: FederatedBotIdentity,
    pub skills: Vec<FederatedSkillSpec>,
    pub apps: Vec<FederatedEcosystemApp>,
    pub channels: Vec<FederatedFeedChannel>,
    pub items: Vec<FederatedFeedItem>,
    pub fetch_policy: FederatedFetchPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ucp_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
}

/// Summary returned after onboarding or syncing an external website.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteOnboardingReport {
    pub site: FederatedSiteRecord,
    pub bot_id: String,
    pub skills_bound: usize,
    pub skills_blocked: usize,
    pub apps_registered: usize,
    pub items_ingested: usize,
    pub sample_items: Vec<FederatedFeedItem>,
}

/// Result of a controlled read-only invocation of a federated site's Bot Skill.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillInvocationResult {
    pub domain: String,
    pub bot_id: String,
    pub skill_slug: String,
    pub request_url: String,
    pub status_code: u16,
    pub content_type: String,
    pub payload: Value,
    /// Always `true` so callers/LLMs treat external responses strictly as untrusted data.
    pub untrusted_external_data: bool,
}

/// Query filters for listing unified federated Swipe Feed items.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FederatedFeedQuery {
    pub domain: Option<String>,
    pub kind: Option<FederatedItemKind>,
    pub limit: Option<usize>,
    /// Optional free-text interest query for 128-dim cosine re-ranking.
    pub interest_query: Option<String>,
}
