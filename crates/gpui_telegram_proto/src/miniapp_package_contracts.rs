//! Canonical Installable Mini-App (`.fapp`) Protocol Contracts (`fabushi.app/v1` & `fabushi.host.v1`).
//!
//! Defines wire-compatible DTOs shared across Desktop, Server, CLI, Mobile (UniFFI),
//! Web, and Chrome Extension hosts:
//! - [`FabushiAppManifestV1`] (`schema: "fabushi.app/v1"`) with compatibility conversions
//!   to/from [`MiniAppManifestDto`] and [`AgentManifest`].
//! - [`HostBridgeRequest`], [`HostBridgeResponse`], [`HostBridgeEvent`], and
//!   [`HostCapabilitiesSnapshot`] (`fabushi.host.v1` JSON-RPC bridge).
//! - [`PermissionDiffReport`] & [`compute_permission_diff`] (Permission Diff Gate).
//! - [`InstalledAppDesiredState`], [`AppSyncEntry`], [`AppSyncDeltaBatch`], and
//!   `/api/v1/fabushi/apps/*` catalog & sync wire contracts.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::miniapp_contracts::{
    AgentManifest, MiniAppActionSpec, MiniAppManifestDto, MiniAppPermission, MiniAppUiSchema,
};
use crate::moderation_contracts::{ContentVisibility, ModerationVerdictDto};

/// Canonical manifest schema identifier.
pub const FABUSHI_APP_SCHEMA_V1: &str = "fabushi.app/v1";

/// Canonical Host Bridge JSON-RPC protocol identifier.
pub const FABUSHI_HOST_PROTOCOL_V1: &str = "fabushi.host.v1";

/// Current Host API SemVer supported by this workspace.
pub const FABUSHI_HOST_API_VERSION: &str = "1.0.0";

/// Canonical MIME type for Fabushi standard plugin ZIP archive downloads and uploads.
pub const FABUSHI_FAPP_MIME_TYPE: &str = "application/zip";

/// Legacy `.fapp` MIME type still accepted for backward compatibility.
pub const FABUSHI_LEGACY_FAPP_MIME_TYPE: &str = "application/vnd.fabushi.app+zip";

/// Canonical custom URI scheme for verified offline `.fapp` asset serving.
pub const FABUSHI_APP_URI_SCHEME: &str = "fabushi-app";

/// Flagship Global Dharma Offering / Zen Room `.fapp` identity constants.
pub const FLAGSHIP_DHARMA_APP_ID: &str = "com.fabushi.global-dharma";
pub const FLAGSHIP_DHARMA_APP_SLUG: &str = "global-dharma";
pub const FLAGSHIP_DHARMA_APP_VERSION: &str = "1.4.0";

/// Canonical deny-by-default capability identifiers recognized by `fabushi.app/v1`.
pub const CANONICAL_APP_CAPABILITIES: &[&str] = &[
    "identity.read",
    "theme.read",
    "ui.toast",
    "ui.modal",
    "ui.chrome",
    "ui.haptics",
    "ui.openExternal",
    "storage.local",
    "storage.sync",
    "vault.secrets",
    "net.fetch",
    "chat.readContext",
    "chat.sendCard",
    "chat.sendMessage",
    "ai.tools",
    "ai.invoke",
    "workflow.trigger",
    "clipboard.read",
    "clipboard.write",
    "media.camera",
    "media.microphone",
    "device.location",
    "payments",
];

/// Default canonical MiniApp category slug when omitted or blank.
pub const DEFAULT_MINIAPP_CATEGORY: &str = "productivity";

/// Canonical `(slug, Chinese display label)` pairs for Fabushi MiniApps (unifying Games as `"game"`).
pub const CANONICAL_MINIAPP_CATEGORIES: &[(&str, &str)] = &[
    ("game", "游戏"),
    ("tool", "工具"),
    ("productivity", "效率"),
    ("ai", "AI 助手"),
    ("entertainment", "娱乐"),
    ("education", "教育"),
    ("reference", "参考"),
    ("social", "社交"),
    ("finance", "金融"),
    ("commerce", "商业"),
    ("lifestyle", "生活"),
    ("developer", "开发"),
];

/// Normalizes a raw MiniApp category string (EN/CN aliases, casing, whitespace) to its canonical slug.
///
/// - Empty input falls back to `"productivity"` (preserving existing defaults).
/// - Game aliases (`game`, `games`, `gaming`, `arcade`, `puzzle`, `minigame`, `mini-game`,
///   `mini_game`, `游戏`, `小游戏`) normalize to `"game"`.
/// - Tool aliases (`tool`, `tools`, `utility`, `utilities`, `工具`, `实用工具`) normalize to `"tool"`.
/// - Unknown non-empty slugs are returned trimmed & lowercased (preserving custom categories such as
///   `__bot_inline_webapp__` or `wellness`).
pub fn normalize_miniapp_category(raw: &str) -> String {
    let trimmed = raw.trim().to_lowercase();
    if trimmed.is_empty() {
        return DEFAULT_MINIAPP_CATEGORY.to_string();
    }
    match trimmed.as_str() {
        "game" | "games" | "gaming" | "arcade" | "puzzle" | "minigame" | "mini-game"
        | "mini_game" | "游戏" | "小游戏" => "game".to_string(),
        "tool" | "tools" | "utility" | "utilities" | "工具" | "实用工具" => "tool".to_string(),
        "productivity" | "效率" => "productivity".to_string(),
        "ai" | "ai 助手" | "ai助手" => "ai".to_string(),
        "entertainment" | "娱乐" => "entertainment".to_string(),
        "education" | "教育" => "education".to_string(),
        "reference" | "参考" => "reference".to_string(),
        "social" | "社交" => "social".to_string(),
        "finance" | "金融" => "finance".to_string(),
        "commerce" | "商业" | "电商" => "commerce".to_string(),
        "lifestyle" | "生活" => "lifestyle".to_string(),
        "developer" | "开发" => "developer".to_string(),
        _ => trimmed,
    }
}

/// Returns `true` when `raw` normalizes to the canonical `"game"` MiniApp category.
pub fn is_game_miniapp_category(raw: &str) -> bool {
    normalize_miniapp_category(raw) == "game"
}

/// Returns `true` when `item_category` matches `filter_category` under canonical normalization.
///
/// Blank, `"all"`, or `"全部"` filters match every category.
pub fn miniapp_category_matches_filter(item_category: &str, filter_category: &str) -> bool {
    let filter_trimmed = filter_category.trim().to_lowercase();
    if filter_trimmed.is_empty() || matches!(filter_trimmed.as_str(), "all" | "全部") {
        return true;
    }
    normalize_miniapp_category(item_category) == normalize_miniapp_category(&filter_trimmed)
}

/// Returns the Chinese storefront display label for a MiniApp category, defaulting to `"应用"`.
pub fn miniapp_category_display_label(raw: &str) -> &'static str {
    let normalized = normalize_miniapp_category(raw);
    for &(slug, label) in CANONICAL_MINIAPP_CATEGORIES {
        if slug == normalized {
            return label;
        }
    }
    "应用"
}

/// Canonical `fabushi.host.v1` JSON-RPC error codes.
pub const RPC_ERR_INVALID_REQUEST: i32 = -32600;
pub const RPC_ERR_METHOD_NOT_FOUND: i32 = -32601;
pub const RPC_ERR_INVALID_PARAMS: i32 = -32602;
pub const RPC_ERR_INTERNAL_ERROR: i32 = -32603;
pub const RPC_ERR_PERMISSION_DENIED: i32 = -32001;
pub const RPC_ERR_APPROVAL_REQUIRED: i32 = -32002;
pub const RPC_ERR_CAPABILITY_UNSUPPORTED: i32 = -32003;
pub const RPC_ERR_NETWORK_BLOCKED: i32 = -32004;
pub const RPC_ERR_QUOTA_EXCEEDED: i32 = -32005;
pub const RPC_ERR_APP_QUARANTINED: i32 = -32006;
pub const RPC_ERR_INTEGRITY_FAILED: i32 = -32007;
pub const RPC_ERR_TIMEOUT: i32 = -32008;
pub const RPC_ERR_OFFLINE_UNAVAILABLE: i32 = -32009;

fn default_schema_v1() -> String {
    FABUSHI_APP_SCHEMA_V1.to_string()
}

fn default_host_api_v1() -> String {
    FABUSHI_HOST_API_VERSION.to_string()
}

fn default_host_protocol_v1() -> String {
    FABUSHI_HOST_PROTOCOL_V1.to_string()
}

fn default_true() -> bool {
    true
}

fn default_catalog_status_published() -> String {
    "published".to_string()
}

/// Distribution track for a `fabushi.app/v1` MiniApp (`fappBundle` vs `hostedUrl`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum AppDistributionKind {
    /// Packaged offline-first `.fapp` archive (`fappBundle`).
    #[default]
    FappBundle,
    /// Third-party or first-party public HTTPS website (`hostedUrl`).
    HostedUrl,
}

impl AppDistributionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FappBundle => "fappBundle",
            Self::HostedUrl => "hostedUrl",
        }
    }
}

/// Ownership mode for a `hostedUrl` MiniApp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum HostedWebOwnershipMode {
    /// Community-submitted third-party website directory listing (`thirdPartyDirectory`).
    #[default]
    ThirdPartyDirectory,
    /// Verified domain owner with domain control attestation (`verifiedDomainOwner`).
    VerifiedDomainOwner,
}

impl HostedWebOwnershipMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ThirdPartyDirectory => "thirdPartyDirectory",
            Self::VerifiedDomainOwner => "verifiedDomainOwner",
        }
    }
}

/// Host bridge injection policy for a `hostedUrl` MiniApp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum HostedWebBridgeMode {
    /// Zero bridge injection (mandatory default for `thirdPartyDirectory`).
    #[default]
    None,
    /// Read-only compatibility bridge for verified domain owners (`compatReadOnly`).
    CompatReadOnly,
}

impl HostedWebBridgeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::CompatReadOnly => "compatReadOnly",
        }
    }
}

/// Observed embeddability and viewport headers for a `hostedUrl` website.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostedWebEmbeddability {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x_frame_options: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub csp_frame_ancestors: Option<String>,
    #[serde(default = "default_true", alias = "prefersNativeWebView")]
    pub prefers_native_webview: bool,
    #[serde(default = "default_true")]
    pub viewport_responsive: bool,
}

impl Default for HostedWebEmbeddability {
    fn default() -> Self {
        Self {
            x_frame_options: None,
            csp_frame_ancestors: None,
            prefers_native_webview: true,
            viewport_responsive: true,
        }
    }
}

/// Specification for a public HTTPS website distributed via `distributionKind = "hostedUrl"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HostedWebAppSpec {
    pub launch_url: String,
    pub canonical_origin: String,
    #[serde(default)]
    pub allowed_nav_origins: Vec<String>,
    #[serde(default)]
    pub ownership_mode: HostedWebOwnershipMode,
    #[serde(default)]
    pub attribution_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_image_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pwa_manifest_url: Option<String>,
    #[serde(default)]
    pub embeddability: HostedWebEmbeddability,
    #[serde(default)]
    pub bridge_injection: HostedWebBridgeMode,
}

/// Creation / submission source track for store listings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum AppSourceTrack {
    /// Submitted third-party public HTTPS website (`thirdPartyUrl`).
    ThirdPartyUrl,
    /// Co-created with a Fabushi Bot (`botCoCreated`).
    BotCoCreated,
    /// Built and uploaded via SDK/CLI (`sdkUploaded`).
    #[default]
    SdkUploaded,
}

impl AppSourceTrack {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ThirdPartyUrl => "thirdPartyUrl",
            Self::BotCoCreated => "botCoCreated",
            Self::SdkUploaded => "sdkUploaded",
        }
    }
}

/// Summary badge of an official AI review attached to a published listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppReviewBadgeSpec {
    pub rubric_version: String,
    pub overall_score: u8,
    pub reviewed_at: String,
    #[serde(default)]
    pub reviewer_model: String,
}

/// Provenance metadata identifying the upstream MiniApp from which a listing was forked/remixed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppForkSourceSpec {
    pub app_id: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_name: Option<String>,
}

/// Storefront listing metadata shared by both `fappBundle` and `hostedUrl` tracks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppStoreListingSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tagline: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub screenshots: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_notes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub privacy_disclosure: Option<String>,
    #[serde(default)]
    pub source_track: AppSourceTrack,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_badge: Option<AppReviewBadgeSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_url: Option<String>,
    #[serde(default)]
    pub allow_remix: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<AppForkSourceSpec>,
}

/// Trust tier declared and cryptographically verified for a `.fapp` package.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum AppTrustTier {
    /// Local developer unpacked/unsigned build (`localDev`).
    #[default]
    LocalDev,
    /// Third-party community signed package (`community`).
    Community,
    /// Marketplace-reviewed & cosigned publisher (`verified`).
    Verified,
    /// First-party Fabushi official signed package (`official`).
    Official,
}

impl AppTrustTier {
    /// Higher numeric rank means higher trust (`Official > Verified > Community > LocalDev`).
    pub fn trust_rank(self) -> u8 {
        match self {
            Self::LocalDev => 0,
            Self::Community => 1,
            Self::Verified => 2,
            Self::Official => 3,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::LocalDev => "localDev",
            Self::Community => "community",
            Self::Verified => "verified",
            Self::Official => "official",
        }
    }
}

/// Supported target host platforms declared in `manifest.platforms`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AppPlatform {
    Desktop,
    Ios,
    Android,
    Web,
    Extension,
}

impl AppPlatform {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Ios => "ios",
            Self::Android => "android",
            Self::Web => "web",
            Self::Extension => "extension",
        }
    }
}

/// Publisher identity metadata inside `manifest.author`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppAuthorSpec {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator_bot_user_id: Option<i64>,
}

/// Per-locale display name and description overrides (`manifest.i18n[locale]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppLocalizedStrings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Bundle entrypoints inside a `.fapp` archive (`manifest.entry`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppEntrypointsSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logic_wasm: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_schema: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_index: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_web_url: Option<String>,
}

/// Required and optional capability declarations (`manifest.capabilities`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppCapabilitiesSpec {
    #[serde(default)]
    pub required: Vec<String>,
    #[serde(default)]
    pub optional: Vec<String>,
}

/// Outbound network allowlist enforced on `net.fetch` and CSP (`manifest.network`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppNetworkPolicy {
    #[serde(default)]
    pub allow_hosts: Vec<String>,
    #[serde(default)]
    pub allow_subdomains: bool,
    #[serde(default)]
    pub allow_localhost: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct NavRailContribution {
    pub id: String,
    pub title: String,
    pub icon: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SlashCommandContribution {
    pub command: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args_hint: Option<String>,
    pub handler: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MessageCardContribution {
    pub card_type: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ContextInspectorContribution {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct FloatingPipContribution {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_height: Option<u32>,
}

/// Preferred execution mode for an installed `.fapp` AI tool contribution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AiToolExecutionMode {
    #[default]
    Auto,
    #[serde(alias = "wasmOnly")]
    WasmOnly,
    #[serde(alias = "webMcpOnly")]
    WebMcpOnly,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AiToolContribution {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub input_schema: Value,
    #[serde(default)]
    pub output_schema: Value,
    #[serde(default)]
    pub risk_level: String,
    #[serde(default)]
    pub requires_approval: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_ui: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_mode: Option<AiToolExecutionMode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SkillContribution {
    pub slug: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowContribution {
    pub id: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HookContribution {
    pub event: String,
    pub handler: String,
}

/// Host extension points contributed by an installed `.fapp` (`manifest.contributions`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppContributions {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nav_rail: Vec<NavRailContribution>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slash_commands: Vec<SlashCommandContribution>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub message_cards: Vec<MessageCardContribution>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_inspector: Vec<ContextInspectorContribution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floating_pip: Option<FloatingPipContribution>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ai_tools: Vec<AiToolContribution>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<SkillContribution>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workflows: Vec<WorkflowContribution>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<HookContribution>,
}

/// Backward-compatibility metadata bridging legacy Mini App bot launchers (`manifest.compat`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppCompatSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peer_types: Vec<String>,
}

/// Machine-readable source-code visibility posture declared in `manifest.sourcePolicy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum AppSourceVisibility {
    /// Closed / proprietary source: installed files are protected from AI inspection & derivation.
    #[default]
    Closed,
    /// Human/AI inspection permitted for auditing/learning, but derivation/cloning is forbidden.
    InspectOnly,
    /// Open for inspection and Remix/derivative creation subject to license & attribution.
    Open,
}

impl AppSourceVisibility {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::InspectOnly => "inspectOnly",
            Self::Open => "open",
        }
    }
}

/// Machine-readable source protection & AI access policy (`manifest.sourcePolicy`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSourcePolicySpec {
    #[serde(default)]
    pub visibility: AppSourceVisibility,
    #[serde(default)]
    pub allow_ai_read: bool,
    #[serde(default)]
    pub allow_ai_derive: bool,
    #[serde(default = "default_true")]
    pub require_attribution: bool,
}

impl Default for AppSourcePolicySpec {
    fn default() -> Self {
        Self {
            visibility: AppSourceVisibility::Closed,
            allow_ai_read: false,
            allow_ai_derive: false,
            require_attribution: true,
        }
    }
}

/// Commercial pricing model declared by a Fabushi MiniApp (`manifest.monetization.pricingModel`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum AppPricingModel {
    #[default]
    Free,
    OneTime,
    Subscription,
    Freemium,
}

impl AppPricingModel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Free => "free",
            Self::OneTime => "oneTime",
            Self::Subscription => "subscription",
            Self::Freemium => "freemium",
        }
    }
}

/// Monetization, gated-download, and offline entitlement-lease contract (`manifest.monetization`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppMonetizationSpec {
    #[serde(default)]
    pub pricing_model: AppPricingModel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_minor: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription_period_secs: Option<i64>,
    #[serde(default)]
    pub require_entitlement_for_download: bool,
    #[serde(default)]
    pub require_entitlement_for_launch: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entitlement_lease_secs: Option<i64>,
}

/// High-level interactive asset taxonomy for Fabushi UI plugins, 3D worlds, games, and animations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum InteractiveAssetKind {
    #[default]
    UiPlugin,
    #[serde(alias = "scene_3d")]
    Scene3d,
    #[serde(alias = "game_3d")]
    Game3d,
    #[serde(alias = "game_2d")]
    Game2d,
    #[serde(alias = "animation_2d")]
    Animation2d,
    WebGame,
}

impl InteractiveAssetKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UiPlugin => "ui_plugin",
            Self::Scene3d => "scene3d",
            Self::Game3d => "game3d",
            Self::Game2d => "game2d",
            Self::Animation2d => "animation2d",
            Self::WebGame => "web_game",
        }
    }

    pub const fn display_label_zh(self) -> &'static str {
        match self {
            Self::UiPlugin => "UI 插件",
            Self::Scene3d => "3D 场景",
            Self::Game3d => "3D 游戏",
            Self::Game2d => "2D 游戏",
            Self::Animation2d => "2D 动画",
            Self::WebGame => "在线 Web 游戏",
        }
    }

    pub const fn is_3d(self) -> bool {
        matches!(self, Self::Scene3d | Self::Game3d)
    }

    pub const fn is_game(self) -> bool {
        matches!(self, Self::Game3d | Self::Game2d | Self::WebGame)
    }
}

/// Primary rendering engine used by an interactive Fabushi plugin or 3D asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum InteractiveRenderEngine {
    #[default]
    Dom,
    #[serde(alias = "threejs")]
    ThreeJs,
    #[serde(alias = "webgl2", alias = "web_gl_2")]
    WebGl2,
    #[serde(alias = "webgpu")]
    WebGpu,
    #[serde(alias = "canvas_2d")]
    Canvas2d,
    WasmUi,
}

impl InteractiveRenderEngine {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dom => "dom",
            Self::ThreeJs => "three_js",
            Self::WebGl2 => "web_gl2",
            Self::WebGpu => "web_gpu",
            Self::Canvas2d => "canvas2d",
            Self::WasmUi => "wasm_ui",
        }
    }

    pub const fn is_3d(self) -> bool {
        matches!(self, Self::ThreeJs | Self::WebGl2 | Self::WebGpu)
    }
}

/// Strategy used by the Fabushi runtime to start, loop, pause, and hand off camera tours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CameraTourMode {
    #[default]
    None,
    AutoDetect,
    DirectorApi,
    Hotkey,
    PlayButton,
    AutoLoop,
    CustomHook,
}

impl CameraTourMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::AutoDetect => "auto_detect",
            Self::DirectorApi => "director_api",
            Self::Hotkey => "hotkey",
            Self::PlayButton => "play_button",
            Self::AutoLoop => "auto_loop",
            Self::CustomHook => "custom_hook",
        }
    }
}

/// Guided camera trajectory / automated flythrough declaration (`manifest.interactive.tour`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraTourSpec {
    #[serde(default)]
    pub supported: bool,
    #[serde(default)]
    pub auto_play_on_feed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<f32>,
    #[serde(default)]
    pub loops: bool,
    #[serde(default)]
    pub mode: CameraTourMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hotkey: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_selector: Option<String>,
    #[serde(default = "default_true")]
    pub stops_on_user_input: bool,
}

impl Default for CameraTourSpec {
    fn default() -> Self {
        Self {
            supported: false,
            auto_play_on_feed: false,
            duration_secs: None,
            loops: false,
            mode: CameraTourMode::None,
            hotkey: None,
            trigger_selector: None,
            pause_selector: None,
            stops_on_user_input: true,
        }
    }
}

/// Interactive UI plugin, game, and 3D/2D asset metadata (`manifest.interactive`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InteractivePluginSpec {
    #[serde(default = "default_true")]
    pub has_ui: bool,
    #[serde(default = "default_true")]
    pub swipe_feed_eligible: bool,
    #[serde(default)]
    pub asset_kind: InteractiveAssetKind,
    #[serde(default)]
    pub render_engine: InteractiveRenderEngine,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_aspect: Option<String>,
    #[serde(default)]
    pub offline_ready: bool,
    #[serde(default)]
    pub requires_pointer_lock: bool,
    #[serde(default)]
    pub has_audio: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_asset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controls_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_attribution: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tour: Option<CameraTourSpec>,
}

impl Default for InteractivePluginSpec {
    fn default() -> Self {
        Self {
            has_ui: true,
            swipe_feed_eligible: true,
            asset_kind: InteractiveAssetKind::UiPlugin,
            render_engine: InteractiveRenderEngine::Dom,
            recommended_aspect: None,
            offline_ready: false,
            requires_pointer_lock: false,
            has_audio: false,
            cover_asset: None,
            controls_hint: None,
            source_attribution: None,
            tour: None,
        }
    }
}

/// Canonical `fabushi.app/v1` manifest embedded as `manifest.json` inside every `.fapp` package.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabushiAppManifestV1 {
    #[serde(default = "default_schema_v1")]
    pub schema: String,
    pub id: String,
    pub slug: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: AppAuthorSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_emoji: Option<String>,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub trust_tier: AppTrustTier,
    #[serde(default = "default_host_api_v1")]
    pub min_host_api: String,
    #[serde(default = "default_host_api_v1")]
    pub target_host_api: String,
    #[serde(default)]
    pub platforms: Vec<AppPlatform>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub i18n: BTreeMap<String, AppLocalizedStrings>,
    #[serde(default)]
    pub entry: AppEntrypointsSpec,
    #[serde(default)]
    pub capabilities: AppCapabilitiesSpec,
    #[serde(default)]
    pub network: AppNetworkPolicy,
    #[serde(default)]
    pub contributions: AppContributions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compat: Option<AppCompatSpec>,
    #[serde(default)]
    pub distribution_kind: AppDistributionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hosted_web: Option<HostedWebAppSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listing: Option<AppStoreListingSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_policy: Option<AppSourcePolicySpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monetization: Option<AppMonetizationSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interactive: Option<InteractivePluginSpec>,
}

impl Default for FabushiAppManifestV1 {
    fn default() -> Self {
        Self {
            schema: FABUSHI_APP_SCHEMA_V1.to_string(),
            id: String::new(),
            slug: String::new(),
            name: String::new(),
            version: "0.1.0".to_string(),
            description: String::new(),
            author: AppAuthorSpec::default(),
            license: None,
            icon: None,
            icon_emoji: None,
            category: "productivity".to_string(),
            trust_tier: AppTrustTier::LocalDev,
            min_host_api: FABUSHI_HOST_API_VERSION.to_string(),
            target_host_api: FABUSHI_HOST_API_VERSION.to_string(),
            platforms: vec![
                AppPlatform::Desktop,
                AppPlatform::Ios,
                AppPlatform::Android,
                AppPlatform::Web,
                AppPlatform::Extension,
            ],
            i18n: BTreeMap::new(),
            entry: AppEntrypointsSpec::default(),
            capabilities: AppCapabilitiesSpec::default(),
            network: AppNetworkPolicy::default(),
            contributions: AppContributions::default(),
            compat: None,
            distribution_kind: AppDistributionKind::FappBundle,
            hosted_web: None,
            listing: None,
            source_policy: None,
            monetization: None,
            interactive: None,
        }
    }
}

/// Maps a legacy [`MiniAppPermission`] to its canonical `fabushi.app/v1` capability string.
pub fn miniapp_permission_to_capability(perm: MiniAppPermission) -> &'static str {
    match perm {
        MiniAppPermission::Identity | MiniAppPermission::Contacts => "identity.read",
        MiniAppPermission::Theme => "theme.read",
        MiniAppPermission::ClipboardRead => "clipboard.read",
        MiniAppPermission::ClipboardWrite => "clipboard.write",
        MiniAppPermission::Camera => "media.camera",
        MiniAppPermission::Microphone => "media.microphone",
        MiniAppPermission::Location => "device.location",
        MiniAppPermission::Files => "storage.local",
        MiniAppPermission::Notifications => "ui.toast",
        MiniAppPermission::Haptics => "ui.haptics",
        MiniAppPermission::Payments => "payments",
        MiniAppPermission::OpenExternal => "ui.openExternal",
        MiniAppPermission::SendMessage => "chat.sendMessage",
        MiniAppPermission::ReadConversation => "chat.readContext",
        MiniAppPermission::ServiceCall => "ai.invoke",
    }
}

/// Maps a canonical `fabushi.app/v1` capability string back to a legacy [`MiniAppPermission`] if applicable.
pub fn capability_to_miniapp_permission(cap: &str) -> Option<MiniAppPermission> {
    match cap {
        "identity.read" => Some(MiniAppPermission::Identity),
        "theme.read" => Some(MiniAppPermission::Theme),
        "clipboard.read" => Some(MiniAppPermission::ClipboardRead),
        "clipboard.write" => Some(MiniAppPermission::ClipboardWrite),
        "media.camera" => Some(MiniAppPermission::Camera),
        "media.microphone" => Some(MiniAppPermission::Microphone),
        "device.location" => Some(MiniAppPermission::Location),
        "storage.local" => Some(MiniAppPermission::Files),
        "ui.toast" => Some(MiniAppPermission::Notifications),
        "ui.haptics" => Some(MiniAppPermission::Haptics),
        "payments" => Some(MiniAppPermission::Payments),
        "ui.openExternal" => Some(MiniAppPermission::OpenExternal),
        "chat.sendMessage" | "chat.sendCard" => Some(MiniAppPermission::SendMessage),
        "chat.readContext" => Some(MiniAppPermission::ReadConversation),
        "ai.invoke" | "ai.tools" => Some(MiniAppPermission::ServiceCall),
        _ => None,
    }
}

impl FabushiAppManifestV1 {
    /// Returns `true` when this manifest exposes a renderable UI surface (backwards-compatible
    /// with legacy manifests lacking `manifest.interactive`).
    pub fn has_ui(&self) -> bool {
        if let Some(spec) = &self.interactive {
            return spec.has_ui;
        }
        self.entry
            .web_index
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            || self
                .entry
                .web_dir
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            || self.distribution_kind == AppDistributionKind::HostedUrl
            || self
                .entry
                .fallback_web_url
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
    }

    /// Returns `true` when this manifest is eligible for the direct "刷一刷" swipe feed.
    pub fn is_swipe_feed_eligible(&self) -> bool {
        if let Some(spec) = &self.interactive {
            return spec.has_ui && spec.swipe_feed_eligible;
        }
        self.has_ui()
    }

    /// Projects this `.fapp` manifest into the legacy [`MiniAppManifestDto`] for backward-compatible
    /// launchers, BotFather directories, and existing Desktop/Server surfaces.
    pub fn to_miniapp_manifest_dto(&self, ui_schema: Option<MiniAppUiSchema>) -> MiniAppManifestDto {
        let mut perms: BTreeSet<MiniAppPermission> = BTreeSet::new();
        for cap in self
            .capabilities
            .required
            .iter()
            .chain(self.capabilities.optional.iter())
        {
            if let Some(p) = capability_to_miniapp_permission(cap) {
                perms.insert(p);
            }
        }
        let bot_username = self
            .compat
            .as_ref()
            .and_then(|c| c.bot_username.clone())
            .unwrap_or_else(|| format!("{}_bot", self.slug.replace('-', "_")));
        let short_name = self
            .compat
            .as_ref()
            .and_then(|c| c.short_name.clone())
            .unwrap_or_else(|| self.slug.clone());
        let peer_types = self
            .compat
            .as_ref()
            .map(|c| c.peer_types.clone())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| vec!["users".to_string(), "groups".to_string()]);
        let web_url = self
            .hosted_web
            .as_ref()
            .map(|hw| hw.launch_url.trim())
            .filter(|u| !u.is_empty())
            .map(str::to_string)
            .or_else(|| self.entry.fallback_web_url.clone())
            .unwrap_or_else(|| format!("{FABUSHI_APP_URI_SCHEME}://{}/", self.id));

        MiniAppManifestDto {
            app_id: self.id.clone(),
            bot_username,
            short_name,
            title: self.name.clone(),
            description: self.description.clone(),
            category: self.category.clone(),
            icon_emoji: self.icon_emoji.clone().unwrap_or_default(),
            web_url,
            version: self.version.clone(),
            peer_types,
            requested_permissions: perms.into_iter().collect(),
            ui_schema: ui_schema.unwrap_or_default(),
        }
    }

    /// Converts a legacy [`MiniAppManifestDto`] into a canonical [`FabushiAppManifestV1`].
    pub fn from_miniapp_manifest_dto(dto: &MiniAppManifestDto, trust_tier: AppTrustTier) -> Self {
        let slug = sanitize_slug(if dto.short_name.trim().is_empty() {
            &dto.app_id
        } else {
            &dto.short_name
        });
        let id = if dto.app_id.contains('.') {
            dto.app_id.to_ascii_lowercase()
        } else {
            format!("app.fabushi.{slug}")
        };
        let mut required: BTreeSet<String> = BTreeSet::new();
        for perm in &dto.requested_permissions {
            required.insert(miniapp_permission_to_capability(*perm).to_string());
        }
        let version = if dto.version.trim().is_empty() {
            "1.0.0".to_string()
        } else {
            dto.version.trim().to_string()
        };
        let agent = dto.to_agent_manifest();
        let ai_tools = agent
            .actions
            .into_iter()
            .map(|a| AiToolContribution {
                name: a.name,
                description: a.description,
                input_schema: a.input_schema,
                output_schema: a.output_schema,
                risk_level: a.risk_level,
                requires_approval: a.requires_approval,
                requires_ui: None,
                execution_mode: None,
            })
            .collect();

        Self {
            schema: FABUSHI_APP_SCHEMA_V1.to_string(),
            id,
            slug,
            name: if dto.title.trim().is_empty() {
                dto.app_id.clone()
            } else {
                dto.title.clone()
            },
            version,
            description: dto.description.clone(),
            author: AppAuthorSpec {
                name: dto.bot_username.clone(),
                url: None,
                public_key_id: None,
                creator_bot_user_id: None,
            },
            license: None,
            icon: None,
            icon_emoji: (!dto.icon_emoji.trim().is_empty()).then(|| dto.icon_emoji.clone()),
            category: if dto.category.trim().is_empty() {
                "productivity".to_string()
            } else {
                dto.category.clone()
            },
            trust_tier,
            min_host_api: FABUSHI_HOST_API_VERSION.to_string(),
            target_host_api: FABUSHI_HOST_API_VERSION.to_string(),
            platforms: vec![
                AppPlatform::Desktop,
                AppPlatform::Ios,
                AppPlatform::Android,
                AppPlatform::Web,
                AppPlatform::Extension,
            ],
            i18n: BTreeMap::new(),
            entry: AppEntrypointsSpec {
                fallback_web_url: (!dto.web_url.trim().is_empty()).then(|| dto.web_url.clone()),
                ..AppEntrypointsSpec::default()
            },
            capabilities: AppCapabilitiesSpec {
                required: required.into_iter().collect(),
                optional: Vec::new(),
            },
            network: AppNetworkPolicy::default(),
            contributions: AppContributions {
                ai_tools,
                ..AppContributions::default()
            },
            compat: Some(AppCompatSpec {
                bot_username: (!dto.bot_username.trim().is_empty())
                    .then(|| dto.bot_username.clone()),
                short_name: (!dto.short_name.trim().is_empty()).then(|| dto.short_name.clone()),
                peer_types: dto.peer_types.clone(),
            }),
            distribution_kind: AppDistributionKind::FappBundle,
            hosted_web: None,
            listing: None,
            source_policy: None,
            monetization: None,
            interactive: None,
        }
    }

    /// Projects declared `contributions.ai_tools` into an [`AgentManifest`] for AI copilot dispatch.
    pub fn to_agent_manifest(&self) -> AgentManifest {
        let actions = self
            .contributions
            .ai_tools
            .iter()
            .map(|t| MiniAppActionSpec {
                name: t.name.clone(),
                description: t.description.clone(),
                input_schema: if t.input_schema.is_null() {
                    serde_json::json!({ "type": "object" })
                } else {
                    t.input_schema.clone()
                },
                output_schema: if t.output_schema.is_null() {
                    serde_json::json!({ "type": "object" })
                } else {
                    t.output_schema.clone()
                },
                risk_level: if t.risk_level.is_empty() {
                    "low".to_string()
                } else {
                    t.risk_level.clone()
                },
                requires_approval: t.requires_approval,
            })
            .collect();
        AgentManifest {
            app_id: self.id.clone(),
            version: self.version.clone(),
            readable_state_schema: serde_json::json!({ "type": "object" }),
            actions,
        }
    }

    /// Merges actions from an [`AgentManifest`] into `contributions.ai_tools` without duplicates.
    pub fn merge_agent_manifest(&mut self, agent: &AgentManifest) {
        let mut seen: BTreeSet<String> = self
            .contributions
            .ai_tools
            .iter()
            .map(|t| t.name.clone())
            .collect();
        for action in &agent.actions {
            if seen.insert(action.name.clone()) {
                self.contributions.ai_tools.push(AiToolContribution {
                    name: action.name.clone(),
                    description: action.description.clone(),
                    input_schema: action.input_schema.clone(),
                    output_schema: action.output_schema.clone(),
                    risk_level: action.risk_level.clone(),
                    requires_approval: action.requires_approval,
                    requires_ui: None,
                    execution_mode: None,
                });
            }
        }
    }
}

fn sanitize_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            out.push(ch);
            prev_dash = false;
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 64 {
            break;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "miniapp".to_string()
    } else {
        out
    }
}

/// Cryptographic Ed25519 signature envelope stored at `signature.ed25519` inside `.fapp`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FappSignatureEnvelope {
    pub algorithm: String,
    pub key_id: String,
    pub public_key: String,
    pub signature: String,
    pub signed_target: String,
    pub signed_at: String,
}

// ---------------------------------------------------------------------------
// Host Bridge JSON-RPC Contracts (`fabushi.host.v1`)
// ---------------------------------------------------------------------------

/// App -> Host JSON-RPC request envelope (`fabushi.host.v1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostBridgeRequest {
    #[serde(default = "default_host_protocol_v1")]
    pub protocol: String,
    pub id: String,
    pub app_id: String,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// Structured error payload inside [`HostBridgeResponse`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostBridgeError {
    pub code: i32,
    pub kind: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

/// Host -> App JSON-RPC response envelope (`fabushi.host.v1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostBridgeResponse {
    #[serde(default = "default_host_protocol_v1")]
    pub protocol: String,
    pub id: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<HostBridgeError>,
}

impl HostBridgeResponse {
    pub fn ok(id: impl Into<String>, result: Value) -> Self {
        Self {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: id.into(),
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(
        id: impl Into<String>,
        code: i32,
        kind: impl Into<String>,
        message: impl Into<String>,
        details: Option<Value>,
    ) -> Self {
        Self {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: id.into(),
            ok: false,
            result: None,
            error: Some(HostBridgeError {
                code,
                kind: kind.into(),
                message: message.into(),
                details,
            }),
        }
    }
}

/// Host -> App unidirectional push event (`fabushi.host.v1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostBridgeEvent {
    #[serde(default = "default_host_protocol_v1")]
    pub protocol: String,
    pub event: String,
    #[serde(default)]
    pub payload: Value,
}

/// Snapshot returned by `host.getCapabilities` describing the runtime host surface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostCapabilitiesSnapshot {
    #[serde(default = "default_host_protocol_v1")]
    pub protocol: String,
    pub host_api_version: String,
    pub platform: AppPlatform,
    pub offline_mode: bool,
    #[serde(default)]
    pub granted_capabilities: Vec<String>,
    #[serde(default)]
    pub unsupported_capabilities: Vec<String>,
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    #[serde(default)]
    pub ai_tools_enabled: bool,
    #[serde(default)]
    pub takeover_active: bool,
}

// ---------------------------------------------------------------------------
// Permission Diff Gate Contracts
// ---------------------------------------------------------------------------

/// Records a trust-tier change across an app upgrade.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustTierChange {
    pub from: AppTrustTier,
    pub to: AppTrustTier,
    pub downgraded: bool,
}

/// Permission & network delta computed across an app upgrade (`Permission Diff Gate`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionDiffReport {
    pub app_id: String,
    pub from_version: String,
    pub to_version: String,
    #[serde(default)]
    pub added_required: Vec<String>,
    #[serde(default)]
    pub added_optional: Vec<String>,
    #[serde(default)]
    pub removed_capabilities: Vec<String>,
    #[serde(default)]
    pub added_hosts: Vec<String>,
    #[serde(default)]
    pub removed_hosts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_tier_changed: Option<TrustTierChange>,
    pub requires_user_approval: bool,
}

/// Computes the canonical [`PermissionDiffReport`] between two manifest versions.
///
/// Sets `requires_user_approval = true` whenever any required/optional capability is added,
/// any network host is added, or the package trust tier downgrades.
pub fn compute_permission_diff(
    previous: &FabushiAppManifestV1,
    next: &FabushiAppManifestV1,
) -> PermissionDiffReport {
    let old_req: BTreeSet<&str> = previous
        .capabilities
        .required
        .iter()
        .map(String::as_str)
        .collect();
    let old_opt: BTreeSet<&str> = previous
        .capabilities
        .optional
        .iter()
        .map(String::as_str)
        .collect();
    let old_all: BTreeSet<&str> = old_req.union(&old_opt).copied().collect();

    let new_req: BTreeSet<&str> = next
        .capabilities
        .required
        .iter()
        .map(String::as_str)
        .collect();
    let new_opt: BTreeSet<&str> = next
        .capabilities
        .optional
        .iter()
        .map(String::as_str)
        .collect();
    let new_all: BTreeSet<&str> = new_req.union(&new_opt).copied().collect();

    let added_required: Vec<String> = new_req
        .difference(&old_req)
        .map(|s| (*s).to_string())
        .collect();
    let added_optional: Vec<String> = new_opt
        .difference(&old_all)
        .map(|s| (*s).to_string())
        .collect();
    let removed_capabilities: Vec<String> = old_all
        .difference(&new_all)
        .map(|s| (*s).to_string())
        .collect();

    let old_hosts: BTreeSet<String> = previous
        .network
        .allow_hosts
        .iter()
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| !h.is_empty())
        .collect();
    let new_hosts: BTreeSet<String> = next
        .network
        .allow_hosts
        .iter()
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| !h.is_empty())
        .collect();

    let mut added_hosts_set: BTreeSet<String> = new_hosts.difference(&old_hosts).cloned().collect();
    let removed_hosts: Vec<String> = old_hosts.difference(&new_hosts).cloned().collect();

    let trust_tier_changed = if previous.trust_tier != next.trust_tier {
        Some(TrustTierChange {
            from: previous.trust_tier,
            to: next.trust_tier,
            downgraded: next.trust_tier.trust_rank() < previous.trust_tier.trust_rank(),
        })
    } else {
        None
    };

    let subdomain_widened = next.network.allow_subdomains && !previous.network.allow_subdomains;
    let localhost_widened = next.network.allow_localhost && !previous.network.allow_localhost;
    if subdomain_widened {
        for host in &new_hosts {
            added_hosts_set.insert(format!("*.{host}"));
        }
    }
    if localhost_widened {
        added_hosts_set.insert("localhost".to_string());
    }
    let added_hosts: Vec<String> = added_hosts_set.into_iter().collect();
    let trust_downgraded = trust_tier_changed.as_ref().is_some_and(|c| c.downgraded);

    let requires_user_approval = !added_required.is_empty()
        || !added_optional.is_empty()
        || !added_hosts.is_empty()
        || subdomain_widened
        || localhost_widened
        || trust_downgraded;

    PermissionDiffReport {
        app_id: next.id.clone(),
        from_version: previous.version.clone(),
        to_version: next.version.clone(),
        added_required,
        added_optional,
        removed_capabilities,
        added_hosts,
        removed_hosts,
        trust_tier_changed,
        requires_user_approval,
    }
}

// ---------------------------------------------------------------------------
// Multi-Device Desired-State, syncStorage Delta & Catalog Server DTOs
// ---------------------------------------------------------------------------

/// Per-user cross-device desired installation record synced via `/api/v1/fabushi/apps/installed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledAppDesiredState {
    pub app_id: String,
    pub version: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub pinned_nav_rail: bool,
    #[serde(default)]
    pub granted_capabilities: Vec<String>,
    #[serde(default)]
    pub trust_tier: AppTrustTier,
    #[serde(default)]
    pub updated_at_ms: i64,
    #[serde(default)]
    pub deleted: bool,
}

/// Response body for `GET /api/v1/fabushi/apps/installed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct InstalledAppsStateResponse {
    pub revision: u64,
    pub updated_at: String,
    #[serde(default)]
    pub apps: Vec<InstalledAppDesiredState>,
}

/// Request body for `PUT /api/v1/fabushi/apps/installed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UpsertInstalledAppsRequest {
    pub base_revision: u64,
    #[serde(default)]
    pub apps: Vec<InstalledAppDesiredState>,
}

/// Single LWW key/value (or tombstone) mutation in `storage.sync`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSyncEntry {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default)]
    pub deleted: bool,
    pub revision: u64,
    pub updated_at_ms: i64,
    pub device_id: String,
}

/// Incremental `storage.sync` delta batch exchanged via `/api/v1/fabushi/apps/{app_id}/sync`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppSyncDeltaBatch {
    pub app_id: String,
    pub base_revision: u64,
    pub head_revision: u64,
    #[serde(default)]
    pub entries: Vec<AppSyncEntry>,
}

/// Published version metadata for an installable `.fapp` in the server catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppCatalogVersionSummary {
    pub version: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub download_url: String,
    pub published_at: String,
    #[serde(default = "default_host_api_v1")]
    pub min_host_api: String,
}

/// Single installable `.fapp` or `hostedUrl` catalog listing returned by `/api/v1/fabushi/apps/catalog`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppCatalogItemDto {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub category: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_emoji: Option<String>,
    #[serde(default)]
    pub trust_tier: AppTrustTier,
    #[serde(default)]
    pub platforms: Vec<AppPlatform>,
    pub sha256: String,
    pub download_url: String,
    #[serde(default)]
    pub install_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<FabushiAppManifestV1>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub versions: Vec<AppCatalogVersionSummary>,
    #[serde(default)]
    pub distribution_kind: AppDistributionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hosted_web: Option<HostedWebAppSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listing: Option<AppStoreListingSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_badge: Option<AppReviewBadgeSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher_user_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher_username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher_display_name: Option<String>,
    #[serde(default)]
    pub domain_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain_verified_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain_verification_method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reverify_due_at: Option<String>,
    #[serde(default = "default_catalog_status_published")]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beta_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_url: Option<String>,
    #[serde(default)]
    pub allow_remix: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<AppForkSourceSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_notes: Option<String>,
    #[serde(default)]
    pub visibility: ContentVisibility,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moderation_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moderation_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moderation_verdict: Option<ModerationVerdictDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_policy: Option<AppSourcePolicySpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monetization: Option<AppMonetizationSpec>,
    #[serde(default)]
    pub has_ui: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interactive: Option<InteractivePluginSpec>,
}

impl AppCatalogItemDto {
    /// Returns `true` when this catalog listing is eligible for direct playback in the "刷一刷" feed.
    pub fn is_swipe_feed_eligible(&self) -> bool {
        if let Some(spec) = &self.interactive {
            return spec.has_ui && spec.swipe_feed_eligible;
        }
        self.has_ui
            || self.distribution_kind == AppDistributionKind::HostedUrl
            || self
                .manifest
                .as_ref()
                .is_some_and(FabushiAppManifestV1::is_swipe_feed_eligible)
    }
}

impl Default for AppCatalogItemDto {
    fn default() -> Self {
        Self {
            id: String::new(),
            slug: String::new(),
            name: String::new(),
            version: "1.0.0".to_string(),
            description: String::new(),
            category: "productivity".to_string(),
            icon_emoji: None,
            trust_tier: AppTrustTier::Community,
            platforms: Vec::new(),
            sha256: String::new(),
            download_url: String::new(),
            install_count: 0,
            manifest: None,
            versions: Vec::new(),
            distribution_kind: AppDistributionKind::FappBundle,
            hosted_web: None,
            listing: None,
            review_badge: None,
            publisher_user_id: None,
            publisher_username: None,
            publisher_display_name: None,
            domain_verified: false,
            verified_domain: None,
            domain_verified_at: None,
            domain_verification_method: None,
            reverify_due_at: None,
            status: default_catalog_status_published(),
            active_channel: None,
            beta_version: None,
            repository_url: None,
            allow_remix: false,
            forked_from: None,
            release_notes: None,
            visibility: ContentVisibility::Public,
            moderation_status: None,
            moderation_summary: None,
            moderation_verdict: None,
            source_policy: None,
            monetization: None,
            has_ui: false,
            interactive: None,
        }
    }
}

/// Private per-user web shortcut (bookmark) synced across the user's own devices without
/// entering the public Fabushi App Store catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PersonalWebShortcutDto {
    pub shortcut_id: String,
    pub title: String,
    pub url: String,
    pub canonical_origin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_emoji: Option<String>,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub updated_at_ms: i64,
}

/// Request body for `PUT /api/v1/fabushi/apps/shortcuts` (create or update a personal private web shortcut).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UpsertPersonalWebShortcutRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortcut_id: Option<String>,
    pub title: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_emoji: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
}

/// Response body for `GET /api/v1/fabushi/apps/shortcuts` and mutation endpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PersonalWebShortcutsResponse {
    #[serde(default)]
    pub shortcuts: Vec<PersonalWebShortcutDto>,
}

/// Response body for `GET /api/v1/fabushi/apps/catalog`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppCatalogResponse {
    pub schema_version: u32,
    pub etag: String,
    #[serde(default)]
    pub items: Vec<AppCatalogItemDto>,
}

/// Response body for `POST /api/v1/fabushi/apps/packages`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishAppPackageResponse {
    pub app_id: String,
    pub version: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub download_url: String,
    pub trust_tier: AppTrustTier,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_round_trip_and_legacy_conversions() {
        let mut manifest = FabushiAppManifestV1 {
            id: FLAGSHIP_DHARMA_APP_ID.to_string(),
            slug: FLAGSHIP_DHARMA_APP_SLUG.to_string(),
            name: "Global Dharma".to_string(),
            version: FLAGSHIP_DHARMA_APP_VERSION.to_string(),
            description: "Global Dharma Offering & Zen Room".to_string(),
            trust_tier: AppTrustTier::Official,
            capabilities: AppCapabilitiesSpec {
                required: vec!["storage.local".to_string(), "storage.sync".to_string()],
                optional: vec!["ui.haptics".to_string(), "ai.tools".to_string()],
            },
            ..FabushiAppManifestV1::default()
        };
        manifest.contributions.ai_tools.push(AiToolContribution {
            name: "dedicate_merit".to_string(),
            description: "Record merit dedication".to_string(),
            input_schema: serde_json::json!({ "type": "object" }),
            output_schema: serde_json::json!({ "type": "object" }),
            risk_level: "low".to_string(),
            requires_approval: false,
            requires_ui: None,
            execution_mode: None,
        });

        let json = serde_json::to_string(&manifest).expect("serialize manifest");
        assert!(json.contains("\"schema\":\"fabushi.app/v1\""));
        assert!(json.contains("\"trustTier\":\"official\""));
        assert!(json.contains("\"minHostApi\":\"1.0.0\""));
        assert!(json.contains("\"distributionKind\":\"fappBundle\""));
        let decoded: FabushiAppManifestV1 = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(decoded, manifest);

        let legacy = manifest.to_miniapp_manifest_dto(None);
        assert_eq!(legacy.app_id, FLAGSHIP_DHARMA_APP_ID);
        assert!(legacy.requested_permissions.contains(&MiniAppPermission::Haptics));
        assert!(legacy.requested_permissions.contains(&MiniAppPermission::Files));

        let agent = manifest.to_agent_manifest();
        assert_eq!(agent.actions.len(), 1);
        assert_eq!(agent.actions[0].name, "dedicate_merit");

        let back = FabushiAppManifestV1::from_miniapp_manifest_dto(&legacy, AppTrustTier::Official);
        assert_eq!(back.id, FLAGSHIP_DHARMA_APP_ID);
        assert_eq!(back.version, FLAGSHIP_DHARMA_APP_VERSION);
        assert_eq!(back.distribution_kind, AppDistributionKind::FappBundle);
    }

    #[test]
    fn dual_track_hosted_url_manifest_and_legacy_catalog_deserialization() {
        // Legacy manifest JSON lacking additive fields still deserializes with canonical defaults.
        let legacy_manifest_json = r#"{
            "schema": "fabushi.app/v1",
            "id": "com.example.legacy",
            "slug": "legacy",
            "name": "Legacy App",
            "version": "1.0.0"
        }"#;
        let parsed_legacy: FabushiAppManifestV1 =
            serde_json::from_str(legacy_manifest_json).expect("legacy manifest");
        assert_eq!(parsed_legacy.distribution_kind, AppDistributionKind::FappBundle);
        assert!(parsed_legacy.hosted_web.is_none());
        assert!(parsed_legacy.listing.is_none());

        // HostedUrl manifest round-trips cleanly and projects launch_url into legacy DTO.
        let hosted_manifest = FabushiAppManifestV1 {
            id: "web.thirdparty.com.sarvakosa".to_string(),
            slug: "sarvakosa-com".to_string(),
            name: "Sarvakosa".to_string(),
            version: "1.0.0".to_string(),
            description: "Buddhist dictionary and reference portal".to_string(),
            category: "reference".to_string(),
            trust_tier: AppTrustTier::Community,
            distribution_kind: AppDistributionKind::HostedUrl,
            hosted_web: Some(HostedWebAppSpec {
                launch_url: "https://sarvakosa.com/".to_string(),
                canonical_origin: "https://sarvakosa.com".to_string(),
                allowed_nav_origins: vec!["https://sarvakosa.com".to_string()],
                ownership_mode: HostedWebOwnershipMode::ThirdPartyDirectory,
                attribution_text:
                    "Third-party website hosted at sarvakosa.com — not affiliated with Fabushi"
                        .to_string(),
                icon_url: Some("https://sarvakosa.com/apple-touch-icon.png".to_string()),
                cover_image_url: Some("https://sarvakosa.com/og.png".to_string()),
                theme_color: Some("#111827".to_string()),
                pwa_manifest_url: Some("https://sarvakosa.com/manifest.json".to_string()),
                embeddability: HostedWebEmbeddability {
                    x_frame_options: Some("SAMEORIGIN".to_string()),
                    csp_frame_ancestors: None,
                    prefers_native_webview: true,
                    viewport_responsive: true,
                },
                bridge_injection: HostedWebBridgeMode::None,
            }),
            listing: Some(AppStoreListingSpec {
                tagline: Some("Open Buddhist lexicon".to_string()),
                tags: vec!["reference".to_string(), "dictionary".to_string()],
                screenshots: Vec::new(),
                release_notes: Some("Initial directory listing".to_string()),
                privacy_disclosure: Some("No user data shared with host.".to_string()),
                source_track: AppSourceTrack::ThirdPartyUrl,
                review_badge: Some(AppReviewBadgeSpec {
                    rubric_version: "fabushi.review.v1".to_string(),
                    overall_score: 92,
                    reviewed_at: "2026-12-06T18:00:00Z".to_string(),
                    reviewer_model: "claude-sonnet-4".to_string(),
                }),
                repository_url: Some("https://github.com/fabushi-labs/sarvakosa".to_string()),
                allow_remix: true,
                forked_from: Some(AppForkSourceSpec {
                    app_id: "com.fabushi.lexicon-template".to_string(),
                    version: "1.0.0".to_string(),
                    author_name: Some("Fabushi".to_string()),
                }),
            }),
            ..FabushiAppManifestV1::default()
        };

        let wire = serde_json::to_value(&hosted_manifest).expect("serialize hosted manifest");
        assert_eq!(wire["distributionKind"], "hostedUrl");
        assert_eq!(wire["hostedWeb"]["ownershipMode"], "thirdPartyDirectory");
        assert_eq!(wire["hostedWeb"]["bridgeInjection"], "none");
        assert_eq!(wire["hostedWeb"]["embeddability"]["prefersNativeWebview"], true);
        assert_eq!(wire["hostedWeb"]["embeddability"]["viewportResponsive"], true);
        assert_eq!(wire["listing"]["sourceTrack"], "thirdPartyUrl");
        assert_eq!(wire["listing"]["reviewBadge"]["overallScore"], 92);
        assert_eq!(
            wire["listing"]["repositoryUrl"],
            "https://github.com/fabushi-labs/sarvakosa"
        );
        assert_eq!(wire["listing"]["allowRemix"], true);
        assert_eq!(
            wire["listing"]["forkedFrom"]["appId"],
            "com.fabushi.lexicon-template"
        );

        let decoded_hosted: FabushiAppManifestV1 =
            serde_json::from_value(wire).expect("deserialize hosted manifest");
        assert_eq!(decoded_hosted, hosted_manifest);
        assert_eq!(
            decoded_hosted.to_miniapp_manifest_dto(None).web_url,
            "https://sarvakosa.com/"
        );

        // Legacy AppStoreListingSpec JSON lacking remix/repo fields defaults safely.
        let legacy_listing: AppStoreListingSpec =
            serde_json::from_str(r#"{"tagline":"Classic"}"#).expect("legacy listing");
        assert!(legacy_listing.repository_url.is_none());
        assert!(!legacy_listing.allow_remix);
        assert!(legacy_listing.forked_from.is_none());

        // Legacy AppCatalogItemDto without additive fields deserializes with defaults.
        let legacy_catalog_json = r#"{
            "id": "com.fabushi.global-dharma",
            "slug": "global-dharma",
            "name": "Global Dharma",
            "version": "1.4.0",
            "sha256": "abc",
            "downloadUrl": "/api/v1/fabushi/apps/packages/com.fabushi.global-dharma/1.4.0.fapp"
        }"#;
        let parsed_item: AppCatalogItemDto =
            serde_json::from_str(legacy_catalog_json).expect("legacy catalog item");
        assert_eq!(parsed_item.distribution_kind, AppDistributionKind::FappBundle);
        assert_eq!(parsed_item.status, "published");
        assert!(parsed_item.hosted_web.is_none());
        assert!(parsed_item.listing.is_none());
        assert!(parsed_item.review_badge.is_none());
        assert!(parsed_item.publisher_user_id.is_none());
        assert!(parsed_item.active_channel.is_none());
        assert!(parsed_item.beta_version.is_none());
        assert!(parsed_item.repository_url.is_none());
        assert!(!parsed_item.allow_remix);
        assert!(parsed_item.forked_from.is_none());
        assert!(parsed_item.release_notes.is_none());

        // Round-trip AppCatalogItemDto with new channel/remix/fork/releaseNotes fields.
        let enriched_item = AppCatalogItemDto {
            id: "com.fabushi.global-dharma".to_string(),
            slug: "global-dharma".to_string(),
            name: "Global Dharma".to_string(),
            version: "1.4.0".to_string(),
            sha256: "abc".to_string(),
            download_url: "/api/v1/fabushi/apps/packages/com.fabushi.global-dharma/1.4.0.fapp"
                .to_string(),
            active_channel: Some("stable".to_string()),
            beta_version: Some("1.5.0".to_string()),
            repository_url: Some("https://github.com/fabushi-labs/global-dharma".to_string()),
            allow_remix: true,
            forked_from: Some(AppForkSourceSpec {
                app_id: "com.fabushi.zen-base".to_string(),
                version: "1.0.0".to_string(),
                author_name: None,
            }),
            release_notes: Some("Improved chant timer accuracy.".to_string()),
            ..AppCatalogItemDto::default()
        };
        let enriched_wire = serde_json::to_value(&enriched_item).expect("serialize enriched item");
        assert_eq!(enriched_wire["activeChannel"], "stable");
        assert_eq!(enriched_wire["betaVersion"], "1.5.0");
        assert_eq!(enriched_wire["allowRemix"], true);
        assert_eq!(enriched_wire["releaseNotes"], "Improved chant timer accuracy.");
        assert_eq!(
            serde_json::from_value::<AppCatalogItemDto>(enriched_wire).expect("roundtrip item"),
            enriched_item
        );

        // HostedWebEmbeddability defaults to true/true when omitted in JSON.
        let embed_default: HostedWebEmbeddability =
            serde_json::from_str("{}").expect("default embeddability");
        assert!(embed_default.prefers_native_webview);
        assert!(embed_default.viewport_responsive);
    }

    #[test]
    fn permission_diff_flags_privilege_or_host_or_trust_escalation() {
        let prev = FabushiAppManifestV1 {
            id: "com.example.notes".to_string(),
            slug: "notes".to_string(),
            name: "Notes".to_string(),
            version: "1.0.0".to_string(),
            trust_tier: AppTrustTier::Verified,
            capabilities: AppCapabilitiesSpec {
                required: vec!["storage.local".to_string()],
                optional: vec!["theme.read".to_string()],
            },
            network: AppNetworkPolicy {
                allow_hosts: vec!["api.example.com".to_string()],
                allow_subdomains: false,
                allow_localhost: false,
            },
            ..FabushiAppManifestV1::default()
        };

        let same_perms = FabushiAppManifestV1 {
            version: "1.0.1".to_string(),
            ..prev.clone()
        };
        let clean = compute_permission_diff(&prev, &same_perms);
        assert!(!clean.requires_user_approval);

        let escalated = FabushiAppManifestV1 {
            version: "1.1.0".to_string(),
            trust_tier: AppTrustTier::Community,
            capabilities: AppCapabilitiesSpec {
                required: vec!["storage.local".to_string(), "net.fetch".to_string()],
                optional: vec!["theme.read".to_string(), "vault.secrets".to_string()],
            },
            network: AppNetworkPolicy {
                allow_hosts: vec!["api.example.com".to_string(), "evil.example.org".to_string()],
                allow_subdomains: false,
                allow_localhost: false,
            },
            ..prev.clone()
        };
        let diff = compute_permission_diff(&prev, &escalated);
        assert!(diff.requires_user_approval);
        assert_eq!(diff.added_required, vec!["net.fetch".to_string()]);
        assert_eq!(diff.added_optional, vec!["vault.secrets".to_string()]);
        assert_eq!(diff.added_hosts, vec!["evil.example.org".to_string()]);
        assert!(diff.trust_tier_changed.as_ref().is_some_and(|c| c.downgraded));
    }

    #[test]
    fn source_policy_and_monetization_round_trip() {
        let sp = AppSourcePolicySpec {
            visibility: AppSourceVisibility::Closed,
            allow_ai_read: false,
            allow_ai_derive: false,
            require_attribution: true,
        };
        let mon = AppMonetizationSpec {
            pricing_model: AppPricingModel::Subscription,
            price_minor: Some(999),
            currency: Some("USD".to_string()),
            subscription_period_secs: Some(2_592_000),
            require_entitlement_for_download: true,
            require_entitlement_for_launch: true,
            entitlement_lease_secs: Some(604_800),
        };
        let manifest = FabushiAppManifestV1 {
            id: "com.acme.paid-pro".to_string(),
            slug: "paid-pro".to_string(),
            name: "Paid Pro".to_string(),
            version: "2.0.0".to_string(),
            license: Some("LicenseRef-Proprietary".to_string()),
            source_policy: Some(sp.clone()),
            monetization: Some(mon.clone()),
            ..FabushiAppManifestV1::default()
        };
        let wire = serde_json::to_value(&manifest).expect("serialize");
        assert_eq!(wire["sourcePolicy"]["visibility"], "closed");
        assert_eq!(wire["sourcePolicy"]["allowAiRead"], false);
        assert_eq!(wire["sourcePolicy"]["allowAiDerive"], false);
        assert_eq!(wire["monetization"]["pricingModel"], "subscription");
        assert_eq!(wire["monetization"]["priceMinor"], 999);
        assert_eq!(wire["monetization"]["subscriptionPeriodSecs"], 2_592_000);
        assert_eq!(wire["monetization"]["requireEntitlementForDownload"], true);
        assert_eq!(wire["monetization"]["requireEntitlementForLaunch"], true);
        assert_eq!(wire["monetization"]["entitlementLeaseSecs"], 604_800);
        let decoded: FabushiAppManifestV1 = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(decoded, manifest);

        let item = AppCatalogItemDto {
            id: manifest.id.clone(),
            slug: manifest.slug.clone(),
            name: manifest.name.clone(),
            version: manifest.version.clone(),
            source_policy: Some(sp),
            monetization: Some(mon),
            ..AppCatalogItemDto::default()
        };
        let item_wire = serde_json::to_value(&item).expect("serialize item");
        assert_eq!(item_wire["sourcePolicy"]["visibility"], "closed");
        assert_eq!(item_wire["monetization"]["pricingModel"], "subscription");
        assert_eq!(
            serde_json::from_value::<AppCatalogItemDto>(item_wire).expect("roundtrip"),
            item
        );
    }

    #[test]
    fn canonical_miniapp_category_normalization_and_matching() {
        assert_eq!(normalize_miniapp_category(""), "productivity");
        assert_eq!(normalize_miniapp_category("   "), "productivity");

        for alias in [
            "game",
            "GAMES",
            "gaming",
            "Arcade",
            "puzzle",
            "minigame",
            "mini-game",
            "mini_game",
            "游戏",
            "小游戏",
        ] {
            assert_eq!(normalize_miniapp_category(alias), "game", "alias={alias}");
            assert!(is_game_miniapp_category(alias), "alias={alias}");
            assert_eq!(miniapp_category_display_label(alias), "游戏");
            assert!(miniapp_category_matches_filter(alias, "game"));
            assert!(miniapp_category_matches_filter("游戏", alias));
        }

        for alias in ["tool", "Tools", "utility", "utilities", "工具", "实用工具"] {
            assert_eq!(normalize_miniapp_category(alias), "tool");
            assert!(!is_game_miniapp_category(alias));
            assert_eq!(miniapp_category_display_label(alias), "工具");
            assert!(miniapp_category_matches_filter(alias, "tool"));
        }

        for (raw, expected_slug, expected_label) in [
            ("效率", "productivity", "效率"),
            ("AI", "ai", "AI 助手"),
            ("娱乐", "entertainment", "娱乐"),
            ("教育", "education", "教育"),
            ("参考", "reference", "参考"),
            ("社交", "social", "社交"),
            ("金融", "finance", "金融"),
            ("商业", "commerce", "商业"),
            ("电商", "commerce", "商业"),
            ("生活", "lifestyle", "生活"),
            ("开发", "developer", "开发"),
        ] {
            assert_eq!(normalize_miniapp_category(raw), expected_slug);
            assert_eq!(miniapp_category_display_label(raw), expected_label);
        }

        assert_eq!(
            normalize_miniapp_category("__bot_inline_webapp__"),
            "__bot_inline_webapp__"
        );
        assert_eq!(miniapp_category_display_label("wellness"), "应用");
        assert!(miniapp_category_matches_filter("game", ""));
        assert!(miniapp_category_matches_filter("game", "all"));
        assert!(miniapp_category_matches_filter("game", "全部"));
        assert!(!miniapp_category_matches_filter("game", "tool"));
        assert_eq!(CANONICAL_MINIAPP_CATEGORIES.len(), 12);
    }

    #[test]
    fn catalog_domain_verification_and_personal_shortcuts_roundtrip() {
        let legacy_json = r#"{
            "id": "web.thirdparty.com.sarvakosa",
            "slug": "sarvakosa-com",
            "name": "Sarvakosa",
            "version": "1.0.0",
            "sha256": "deadbeef",
            "downloadUrl": ""
        }"#;
        let legacy: AppCatalogItemDto = serde_json::from_str(legacy_json).expect("legacy");
        assert!(!legacy.domain_verified);
        assert!(legacy.publisher_username.is_none());
        assert!(legacy.verified_domain.is_none());

        let verified = AppCatalogItemDto {
            id: "web.thirdparty.com.sarvakosa".to_string(),
            slug: "sarvakosa-com".to_string(),
            name: "Sarvakosa".to_string(),
            version: "1.0.0".to_string(),
            sha256: "deadbeef".to_string(),
            publisher_user_id: Some(42),
            publisher_username: Some("dharma_dev".to_string()),
            publisher_display_name: Some("Dharma Labs".to_string()),
            domain_verified: true,
            verified_domain: Some("sarvakosa.com".to_string()),
            domain_verified_at: Some("2026-12-09T07:00:00Z".to_string()),
            domain_verification_method: Some("well_known_file".to_string()),
            reverify_due_at: Some("2027-03-09T07:00:00Z".to_string()),
            ..AppCatalogItemDto::default()
        };
        let wire = serde_json::to_value(&verified).expect("serialize");
        assert_eq!(wire["publisherUsername"], "dharma_dev");
        assert_eq!(wire["domainVerified"], true);
        assert_eq!(wire["verifiedDomain"], "sarvakosa.com");
        assert_eq!(
            serde_json::from_value::<AppCatalogItemDto>(wire).expect("roundtrip"),
            verified
        );

        let shortcut_req = UpsertPersonalWebShortcutRequest {
            shortcut_id: None,
            title: "Sarvakosa".to_string(),
            url: "https://sarvakosa.com/".to_string(),
            icon_url: Some("https://sarvakosa.com/favicon.ico".to_string()),
            icon_emoji: Some("🌐".to_string()),
            category: Some("reference".to_string()),
            description: Some("Personal bookmark".to_string()),
            pinned: Some(true),
        };
        let shortcuts = PersonalWebShortcutsResponse {
            shortcuts: vec![PersonalWebShortcutDto {
                shortcut_id: "sc_01".to_string(),
                title: shortcut_req.title.clone(),
                url: shortcut_req.url.clone(),
                canonical_origin: "https://sarvakosa.com".to_string(),
                icon_url: shortcut_req.icon_url.clone(),
                icon_emoji: shortcut_req.icon_emoji.clone(),
                category: "reference".to_string(),
                description: "Personal bookmark".to_string(),
                pinned: true,
                created_at_ms: 1_700_000_000_000,
                updated_at_ms: 1_700_000_000_000,
            }],
        };
        assert_eq!(
            serde_json::from_str::<PersonalWebShortcutsResponse>(
                &serde_json::to_string(&shortcuts).unwrap()
            )
            .unwrap(),
            shortcuts
        );
    }

    #[test]
    fn interactive_plugin_spec_and_catalog_round_trip() {
        let legacy = FabushiAppManifestV1 {
            id: "com.fabushi.global-dharma".to_string(),
            slug: "global-dharma".to_string(),
            name: "Global Dharma".to_string(),
            entry: AppEntrypointsSpec {
                web_index: Some("ui/web/index.html".to_string()),
                ..AppEntrypointsSpec::default()
            },
            ..FabushiAppManifestV1::default()
        };
        assert!(legacy.has_ui());
        assert!(legacy.is_swipe_feed_eligible());

        let headless = FabushiAppManifestV1::default();
        assert!(!headless.has_ui());
        assert!(!headless.is_swipe_feed_eligible());

        let hosted = FabushiAppManifestV1 {
            distribution_kind: AppDistributionKind::HostedUrl,
            ..FabushiAppManifestV1::default()
        };
        assert!(hosted.has_ui());
        assert!(hosted.is_swipe_feed_eligible());

        let spec = InteractivePluginSpec {
            has_ui: true,
            swipe_feed_eligible: true,
            asset_kind: InteractiveAssetKind::Scene3d,
            render_engine: InteractiveRenderEngine::ThreeJs,
            recommended_aspect: Some("16:9".to_string()),
            offline_ready: true,
            requires_pointer_lock: false,
            has_audio: true,
            cover_asset: Some("assets/cover.png".to_string()),
            controls_hint: Some("Drag to orbit".to_string()),
            source_attribution: Some("RezAIT00/agent-demos".to_string()),
            tour: Some(CameraTourSpec {
                supported: true,
                auto_play_on_feed: true,
                duration_secs: Some(100.0),
                loops: true,
                mode: CameraTourMode::DirectorApi,
                hotkey: Some("KeyT".to_string()),
                trigger_selector: None,
                pause_selector: None,
                stops_on_user_input: true,
            }),
        };
        let manifest = FabushiAppManifestV1 {
            id: "io.fabushi.showcase.world-slices-xl".to_string(),
            slug: "world-slices-xl".to_string(),
            name: "World Slices XL".to_string(),
            interactive: Some(spec.clone()),
            ..FabushiAppManifestV1::default()
        };
        let wire = serde_json::to_value(&manifest).expect("serialize interactive manifest");
        assert_eq!(wire["interactive"]["hasUi"], true);
        assert_eq!(wire["interactive"]["assetKind"], "scene3d");
        assert_eq!(wire["interactive"]["renderEngine"], "three_js");
        assert_eq!(wire["interactive"]["tour"]["durationSecs"], 100.0);
        assert_eq!(wire["interactive"]["tour"]["mode"], "director_api");
        assert_eq!(wire["interactive"]["tour"]["stopsOnUserInput"], true);
        let decoded: FabushiAppManifestV1 = serde_json::from_value(wire).expect("decode");
        assert_eq!(decoded, manifest);

        // Compact aliases (`threejs`, `webgl2`, `webgpu`) deserialize cleanly.
        let compact: InteractivePluginSpec = serde_json::from_str(
            r#"{"assetKind":"game3d","renderEngine":"webgl2","tour":{"supported":true,"mode":"hotkey"}}"#,
        )
        .expect("compact alias");
        assert_eq!(compact.asset_kind, InteractiveAssetKind::Game3d);
        assert_eq!(compact.render_engine, InteractiveRenderEngine::WebGl2);
        assert!(compact.has_ui && compact.swipe_feed_eligible);
        assert!(compact.tour.as_ref().unwrap().stops_on_user_input);

        let catalog_item = AppCatalogItemDto {
            id: manifest.id.clone(),
            slug: manifest.slug.clone(),
            name: manifest.name.clone(),
            has_ui: true,
            interactive: Some(spec),
            ..AppCatalogItemDto::default()
        };
        assert!(catalog_item.is_swipe_feed_eligible());
        let item_wire = serde_json::to_value(&catalog_item).expect("serialize catalog item");
        assert_eq!(item_wire["hasUi"], true);
        assert_eq!(item_wire["interactive"]["assetKind"], "scene3d");
        assert_eq!(
            serde_json::from_value::<AppCatalogItemDto>(item_wire).expect("roundtrip catalog item"),
            catalog_item
        );
    }
}

