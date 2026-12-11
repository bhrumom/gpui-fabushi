#![forbid(unsafe_code)]

//! `fabushi.app/v1` manifest types, fluent builder, validator, and Permission Diff Gate.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{APP_SCHEMA_V1, HOST_API_V1};

/// Canonical deny-by-default capability identifiers locked in `fabushi.app/v1`.
pub const CANONICAL_CAPABILITIES: [&str; 26] = [
    "identity.read",
    "identity.profile",
    "identity.email",
    "identity.phone",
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

/// Alias matching `fabushi_harness::apps::manifest::CANONICAL_APP_CAPABILITIES`.
pub const CANONICAL_APP_CAPABILITIES: &[&str] = &CANONICAL_CAPABILITIES;

/// High-risk capabilities requiring value-bound `ApproveOnce` confirmation on sensitive invocations.
pub const HIGH_RISK_CAPABILITIES: [&str; 6] = [
    "payments",
    "identity.email",
    "identity.phone",
    "chat.sendMessage",
    "workflow.trigger",
    "ui.openExternal",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TrustTier {
    Official,
    Verified,
    Community,
    LocalDev,
}

impl TrustTier {
    fn rank(self) -> u8 {
        match self {
            Self::Official => 3,
            Self::Verified => 2,
            Self::Community => 1,
            Self::LocalDev => 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Desktop,
    Ios,
    Android,
    Web,
    Extension,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppAuthor {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppLocalization {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppEntry {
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppCapabilities {
    #[serde(default)]
    pub required: Vec<String>,
    #[serde(default)]
    pub optional: Vec<String>,
}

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NavRailItem {
    pub id: String,
    pub title: String,
    pub icon: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlashCommandItem {
    pub command: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args_hint: Option<String>,
    pub handler: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageCardItem {
    pub card_type: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextInspectorItem {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FloatingPipConfig {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_height: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AiToolExecutionMode {
    #[default]
    Auto,
    #[serde(alias = "wasmOnly")]
    WasmOnly,
    #[serde(alias = "webMcpOnly")]
    WebMcpOnly,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub output_schema: Value,
    pub risk_level: String,
    pub requires_approval: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_ui: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_mode: Option<AiToolExecutionMode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillRef {
    pub slug: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRef {
    pub id: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookRef {
    pub event: String,
    pub handler: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppContributions {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nav_rail: Vec<NavRailItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slash_commands: Vec<SlashCommandItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub message_cards: Vec<MessageCardItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_inspector: Vec<ContextInspectorItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floating_pip: Option<FloatingPipConfig>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ai_tools: Vec<AiToolSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<SkillRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workflows: Vec<WorkflowRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<HookRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CompatConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peer_types: Vec<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum AppDistributionKind {
    #[default]
    FappBundle,
    HostedUrl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum HostedWebOwnershipMode {
    #[default]
    ThirdPartyDirectory,
    VerifiedDomainOwner,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum HostedWebBridgeMode {
    #[default]
    None,
    CompatReadOnly,
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum AppSourceTrack {
    ThirdPartyUrl,
    BotCoCreated,
    #[default]
    SdkUploaded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppReviewBadgeSpec {
    pub rubric_version: String,
    pub overall_score: u8,
    pub reviewed_at: String,
    #[serde(default)]
    pub reviewer_model: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum AppSourceVisibility {
    #[default]
    Closed,
    InspectOnly,
    Open,
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum AppPricingModel {
    #[default]
    Free,
    OneTime,
    Subscription,
    Freemium,
}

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
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabushiAppManifest {
    pub schema: String,
    pub id: String,
    pub slug: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: AppAuthor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_emoji: Option<String>,
    pub category: String,
    pub trust_tier: TrustTier,
    pub min_host_api: String,
    pub target_host_api: String,
    pub platforms: Vec<Platform>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub i18n: BTreeMap<String, AppLocalization>,
    #[serde(default)]
    pub entry: AppEntry,
    #[serde(default)]
    pub capabilities: AppCapabilities,
    #[serde(default)]
    pub network: AppNetworkPolicy,
    #[serde(default)]
    pub contributions: AppContributions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compat: Option<CompatConfig>,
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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustTierChange {
    pub from: TrustTier,
    pub to: TrustTier,
    pub downgraded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionDiffReport {
    pub app_id: String,
    pub from_version: String,
    pub to_version: String,
    pub added_required: Vec<String>,
    pub added_optional: Vec<String>,
    pub removed_capabilities: Vec<String>,
    pub added_hosts: Vec<String>,
    pub removed_hosts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_tier_changed: Option<TrustTierChange>,
    pub requires_user_approval: bool,
}

pub fn is_valid_app_id(id: &str) -> bool {
    if !(3..=96).contains(&id.len()) {
        return false;
    }
    let parts: Vec<&str> = id.split('.').collect();
    if parts.len() < 2 {
        return false;
    }
    for (idx, seg) in parts.iter().enumerate() {
        let bytes = seg.as_bytes();
        if bytes.is_empty() || bytes.ends_with(b"-") {
            return false;
        }
        let first_ok = if idx == 0 {
            bytes[0].is_ascii_lowercase()
        } else {
            bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()
        };
        if !first_ok {
            return false;
        }
        if !bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        {
            return false;
        }
    }
    true
}

pub fn is_valid_slug(slug: &str) -> bool {
    if slug.is_empty() || slug.len() > 64 {
        return false;
    }
    let bytes = slug.as_bytes();
    (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && !bytes.ends_with(b"-")
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

pub fn is_valid_semver(version: &str) -> bool {
    let core = version.split(['-', '+']).next().unwrap_or("");
    let nums: Vec<&str> = core.split('.').collect();
    nums.len() == 3 && nums.iter().all(|n| !n.is_empty() && n.parse::<u64>().is_ok())
}

pub fn is_canonical_capability(cap: &str) -> bool {
    CANONICAL_CAPABILITIES.contains(&cap)
}

pub fn is_high_risk_capability(cap: &str) -> bool {
    HIGH_RISK_CAPABILITIES.contains(&cap)
}

fn is_numeric_or_hex_label(label: &str) -> bool {
    if label.is_empty() {
        return false;
    }
    if let Some(hex_body) = label.strip_prefix("0x") {
        return !hex_body.is_empty() && hex_body.bytes().all(|b| b.is_ascii_hexdigit());
    }
    label.bytes().all(|b| b.is_ascii_digit())
}

fn is_valid_allow_host(raw: &str, allow_localhost: bool) -> bool {
    let h = raw.trim().to_ascii_lowercase();
    if h.is_empty()
        || h.len() > 253
        || h.starts_with('.')
        || h.ends_with('.')
        || h.contains("://")
        || h.contains('/')
        || h.contains('*')
        || h.bytes().any(|b| b <= 0x20 || !b.is_ascii())
    {
        return false;
    }
    if h == "localhost"
        || h.ends_with(".localhost")
        || h == "127.0.0.1"
        || h == "::1"
        || h == "[::1]"
    {
        return allow_localhost;
    }
    // Reject IPv6 literals (including ::ffff: mapped addresses) and port suffixes.
    if h.contains(':') {
        return false;
    }
    let parts: Vec<&str> = h.split('.').collect();
    if parts.iter().any(|p| p.is_empty()) {
        return false;
    }
    // Single-label hosts (including single-int / hex IPv4 like `2130706433` or `0x7f000001`).
    if parts.len() == 1 {
        return false;
    }
    // All-numeric / hex / octal multi-label forms (2-part `127.1`, 3-part `127.0.1`, 4-part IPv4).
    if parts.iter().all(|p| is_numeric_or_hex_label(p)) {
        if parts.len() != 4 {
            return false;
        }
        // Reject hex (`0x..`) or leading-zero octal (`0177.0.0.1`).
        if parts
            .iter()
            .any(|p| p.starts_with("0x") || (p.len() > 1 && p.starts_with('0')))
        {
            return false;
        }
        let octets: Result<Vec<u8>, _> = parts.iter().map(|p| p.parse::<u8>()).collect();
        let Ok(o) = octets else { return false };
        let (a, b) = (o[0], o[1]);
        if a == 0
            || a == 10
            || a == 127
            || (a == 100 && (64..=127).contains(&b))
            || (a == 169 && b == 254)
            || (a == 172 && (16..=31).contains(&b))
            || (a == 192 && b == 168)
            || a >= 224
        {
            return false;
        }
        return true;
    }
    // Reject purely numeric or hex TLD (RFC 1123 / obfuscated IPv4 tail).
    let Some(tld) = parts.last() else {
        return false;
    };
    if is_numeric_or_hex_label(tld) {
        return false;
    }
    parts.iter().all(|label| {
        let bytes = label.as_bytes();
        bytes.len() <= 63
            && !bytes.starts_with(b"-")
            && !bytes.ends_with(b"-")
            && bytes
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
    })
}

fn has_control_or_bidi(raw: &str) -> bool {
    raw.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                '\u{200E}'
                    | '\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
            )
    })
}

/// Extracts the canonical `https://<host>[:port]` origin from a public HTTPS URL without credentials.
pub fn extract_public_https_origin(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.len() > 2048 || raw != raw.trim() || has_control_or_bidi(raw) {
        return None;
    }
    let rest = raw.strip_prefix("https://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('[')
        || authority.contains(']')
        || authority.bytes().any(|b| b <= 0x20 || !b.is_ascii())
    {
        return None;
    }
    let (host, port_opt) = match authority.split_once(':') {
        Some((h, p)) => {
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let port: u16 = p.parse().ok()?;
            if port == 0 {
                return None;
            }
            (h, Some(port))
        }
        None => (authority, None),
    };
    if !is_valid_allow_host(host, false) {
        return None;
    }
    let host_lower = host.to_ascii_lowercase();
    match port_opt {
        Some(port) if port != 443 => Some(format!("https://{host_lower}:{port}")),
        _ => Some(format!("https://{host_lower}")),
    }
}

pub fn is_public_https_url(raw: &str) -> bool {
    extract_public_https_origin(raw).is_some()
}

pub fn is_valid_public_https_origin(raw: &str) -> bool {
    let Some(canonical) = extract_public_https_origin(raw) else {
        return false;
    };
    raw == canonical
}

/// Validates a `FabushiAppManifest` against the locked `fabushi.app/v1` schema rules.
pub fn validate_manifest(m: &FabushiAppManifest) -> Result<(), Vec<String>> {
    let mut errs = Vec::new();
    if m.schema != APP_SCHEMA_V1 {
        errs.push(format!("schema must be '{APP_SCHEMA_V1}', got '{}'", m.schema));
    }
    if !is_valid_app_id(&m.id) {
        errs.push(format!("invalid reverse-DNS app id '{}'", m.id));
    }
    if !is_valid_slug(&m.slug) {
        errs.push(format!("invalid slug '{}'", m.slug));
    }
    if m.name.trim().is_empty() {
        errs.push("name cannot be empty".to_string());
    }
    if !is_valid_semver(&m.version) {
        errs.push(format!("invalid SemVer version '{}'", m.version));
    }
    if !is_valid_semver(&m.min_host_api) {
        errs.push(format!("invalid minHostApi '{}'", m.min_host_api));
    }
    if !is_valid_semver(&m.target_host_api) {
        errs.push(format!("invalid targetHostApi '{}'", m.target_host_api));
    }
    if m.author.name.trim().is_empty() {
        errs.push("author.name cannot be empty".to_string());
    }
    if m.platforms.is_empty() {
        errs.push("platforms must include at least one target platform".to_string());
    }
    for cap in m
        .capabilities
        .required
        .iter()
        .chain(m.capabilities.optional.iter())
    {
        if !is_canonical_capability(cap) {
            errs.push(format!("unknown capability '{cap}'"));
        }
    }
    for host in &m.network.allow_hosts {
        if !is_valid_allow_host(host, m.network.allow_localhost) {
            errs.push(format!("invalid network allowHosts entry '{host}'"));
        }
    }
    for cmd in &m.contributions.slash_commands {
        let body = cmd.command.strip_prefix('/').unwrap_or(&cmd.command);
        let valid_body = !body.is_empty()
            && body.len() <= 32
            && body
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'));
        if !valid_body {
            errs.push(format!(
                "invalid slashCommand '{}' (expected optional '/' followed by [a-z0-9_-])",
                cmd.command
            ));
        }
    }
    for tool in &m.contributions.ai_tools {
        if tool.requires_ui == Some(true)
            && tool.execution_mode == Some(AiToolExecutionMode::WasmOnly)
        {
            errs.push(format!(
                "aiTool '{}' cannot combine requiresUi=true with executionMode='wasm_only'",
                tool.name
            ));
        }
    }
    if m.distribution_kind == AppDistributionKind::HostedUrl {
        match &m.hosted_web {
            None => errs.push(
                "hostedWeb is required when distributionKind is 'hostedUrl'".to_string(),
            ),
            Some(hw) => {
                let launch_origin = extract_public_https_origin(&hw.launch_url);
                if launch_origin.is_none() {
                    errs.push(format!(
                        "hostedWeb.launchUrl '{}' must be a public https:// URL without credentials",
                        hw.launch_url
                    ));
                }
                if !is_valid_public_https_origin(&hw.canonical_origin) {
                    errs.push(format!(
                        "hostedWeb.canonicalOrigin '{}' must be a canonical public https:// origin",
                        hw.canonical_origin
                    ));
                } else if let Some(ref expected) = launch_origin {
                    if expected != &hw.canonical_origin {
                        errs.push(format!(
                            "hostedWeb.canonicalOrigin '{}' does not match launchUrl origin '{}'",
                            hw.canonical_origin, expected
                        ));
                    }
                }
                if hw.allowed_nav_origins.is_empty() {
                    errs.push(
                        "hostedWeb.allowedNavOrigins must include at least one public https:// origin"
                            .to_string(),
                    );
                } else {
                    for orig in &hw.allowed_nav_origins {
                        if !is_valid_public_https_origin(orig) {
                            errs.push(format!(
                                "invalid hostedWeb.allowedNavOrigins entry '{orig}'"
                            ));
                        }
                    }
                }
                for (field, opt_url) in [
                    ("iconUrl", &hw.icon_url),
                    ("coverImageUrl", &hw.cover_image_url),
                    ("pwaManifestUrl", &hw.pwa_manifest_url),
                ] {
                    if let Some(u) = opt_url {
                        if !is_public_https_url(u) {
                            errs.push(format!(
                                "hostedWeb.{field} '{u}' must be a public https:// URL"
                            ));
                        }
                    }
                }
                if hw.ownership_mode == HostedWebOwnershipMode::ThirdPartyDirectory {
                    if hw.bridge_injection != HostedWebBridgeMode::None {
                        errs.push(
                            "thirdPartyDirectory hostedUrl apps must set bridgeInjection to 'none'"
                                .to_string(),
                        );
                    }
                    if !m.capabilities.required.is_empty() || !m.capabilities.optional.is_empty() {
                        errs.push(
                            "thirdPartyDirectory hostedUrl apps cannot declare required or optional capabilities"
                                .to_string(),
                        );
                    }
                }
            }
        }
    }
    if let Some(ref listing) = m.listing {
        if let Some(ref tagline) = listing.tagline {
            if tagline.chars().count() > 160 {
                errs.push("listing.tagline must be at most 160 characters".to_string());
            }
        }
        if listing.tags.len() > 8 {
            errs.push("listing.tags must contain at most 8 tags".to_string());
        }
        for tag in &listing.tags {
            if tag.trim().is_empty() || tag.chars().count() > 40 {
                errs.push(format!("invalid listing tag '{tag}'"));
            }
        }
        if let Some(ref badge) = listing.review_badge {
            if badge.rubric_version.trim().is_empty()
                || badge.overall_score > 100
                || badge.reviewed_at.trim().is_empty()
            {
                errs.push("invalid listing.reviewBadge metadata".to_string());
            }
        }
    }
    if let Some(ref sp) = m.source_policy {
        if sp.allow_ai_derive && !sp.allow_ai_read {
            errs.push("sourcePolicy.allowAiDerive=true requires allowAiRead=true".to_string());
        }
        if sp.visibility == AppSourceVisibility::Closed && (sp.allow_ai_read || sp.allow_ai_derive) {
            errs.push(
                "sourcePolicy.visibility='closed' cannot enable allowAiRead or allowAiDerive"
                    .to_string(),
            );
        }
        if sp.visibility == AppSourceVisibility::InspectOnly && sp.allow_ai_derive {
            errs.push(
                "sourcePolicy.visibility='inspectOnly' cannot enable allowAiDerive".to_string(),
            );
        }
    }
    if let Some(ref mon) = m.monetization {
        if let Some(price) = mon.price_minor {
            if price < 0 {
                errs.push("monetization.priceMinor must be non-negative".to_string());
            }
        }
        if let Some(lease) = mon.entitlement_lease_secs {
            if !(3_600..=2_592_000).contains(&lease) {
                errs.push(
                    "monetization.entitlementLeaseSecs must be between 3600 and 2592000"
                        .to_string(),
                );
            }
        }
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs)
    }
}

/// Computes the Permission Diff Gate report between an installed version and an incoming upgrade.
pub fn compute_permission_diff(
    previous: &FabushiAppManifest,
    next: &FabushiAppManifest,
) -> PermissionDiffReport {
    let prev_req: BTreeSet<&str> = previous.capabilities.required.iter().map(String::as_str).collect();
    let prev_opt: BTreeSet<&str> = previous.capabilities.optional.iter().map(String::as_str).collect();
    let prev_all: BTreeSet<&str> = prev_req.union(&prev_opt).copied().collect();

    let next_req: BTreeSet<&str> = next.capabilities.required.iter().map(String::as_str).collect();
    let next_opt: BTreeSet<&str> = next.capabilities.optional.iter().map(String::as_str).collect();
    let next_all: BTreeSet<&str> = next_req.union(&next_opt).copied().collect();

    let added_required: Vec<String> = next_req
        .difference(&prev_req)
        .map(|s| (*s).to_string())
        .collect();
    let added_optional: Vec<String> = next_opt
        .difference(&prev_all)
        .map(|s| (*s).to_string())
        .collect();
    let removed_capabilities: Vec<String> = prev_all
        .difference(&next_all)
        .map(|s| (*s).to_string())
        .collect();

    let prev_hosts: BTreeSet<String> = previous
        .network
        .allow_hosts
        .iter()
        .map(|h| h.to_ascii_lowercase())
        .collect();
    let next_hosts: BTreeSet<String> = next
        .network
        .allow_hosts
        .iter()
        .map(|h| h.to_ascii_lowercase())
        .collect();
    let mut added_hosts: Vec<String> = next_hosts.difference(&prev_hosts).cloned().collect();
    if !previous.network.allow_subdomains && next.network.allow_subdomains {
        for host in &next_hosts {
            added_hosts.push(format!("*.{host}"));
        }
    }
    if !previous.network.allow_localhost && next.network.allow_localhost {
        added_hosts.push("localhost".to_string());
    }
    let removed_hosts: Vec<String> = prev_hosts.difference(&next_hosts).cloned().collect();

    let trust_downgraded = next.trust_tier.rank() < previous.trust_tier.rank();
    let trust_tier_changed = (previous.trust_tier != next.trust_tier).then_some(TrustTierChange {
        from: previous.trust_tier,
        to: next.trust_tier,
        downgraded: trust_downgraded,
    });

    let requires_user_approval = !added_required.is_empty()
        || !added_optional.is_empty()
        || !added_hosts.is_empty()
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

/// Fluent builder for constructing validated `fabushi.app/v1` manifests.
pub struct ManifestBuilder {
    inner: FabushiAppManifest,
}

impl ManifestBuilder {
    pub fn new(
        id: impl Into<String>,
        slug: impl Into<String>,
        name: impl Into<String>,
        version: impl Into<String>,
    ) -> Self {
        Self {
            inner: FabushiAppManifest {
                schema: APP_SCHEMA_V1.to_string(),
                id: id.into(),
                slug: slug.into(),
                name: name.into(),
                version: version.into(),
                description: String::new(),
                author: AppAuthor {
                    name: "Fabushi Developer".to_string(),
                    url: None,
                    public_key_id: None,
                },
                license: Some("Apache-2.0".to_string()),
                icon: None,
                icon_emoji: None,
                category: "utilities".to_string(),
                trust_tier: TrustTier::LocalDev,
                min_host_api: HOST_API_V1.to_string(),
                target_host_api: HOST_API_V1.to_string(),
                platforms: vec![
                    Platform::Desktop,
                    Platform::Ios,
                    Platform::Android,
                    Platform::Web,
                    Platform::Extension,
                ],
                i18n: BTreeMap::new(),
                entry: AppEntry::default(),
                capabilities: AppCapabilities::default(),
                network: AppNetworkPolicy::default(),
                contributions: AppContributions::default(),
                compat: None,
                distribution_kind: AppDistributionKind::FappBundle,
                hosted_web: None,
                listing: None,
                source_policy: None,
                monetization: None,
            },
        }
    }

    pub fn description(mut self, desc: impl Into<String>) -> Self {
        self.inner.description = desc.into();
        self
    }

    pub fn license(mut self, license: impl Into<String>) -> Self {
        self.inner.license = Some(license.into());
        self
    }

    pub fn source_policy(mut self, policy: AppSourcePolicySpec) -> Self {
        self.inner.source_policy = Some(policy);
        self
    }

    pub fn monetization(mut self, monetization: AppMonetizationSpec) -> Self {
        self.inner.monetization = Some(monetization);
        self
    }

    pub fn author(mut self, name: impl Into<String>, url: Option<&str>) -> Self {
        self.inner.author.name = name.into();
        self.inner.author.url = url.map(ToString::to_string);
        self
    }

    pub fn category(mut self, category: impl Into<String>) -> Self {
        self.inner.category = category.into();
        self
    }

    pub fn icon_emoji(mut self, emoji: impl Into<String>) -> Self {
        self.inner.icon_emoji = Some(emoji.into());
        self
    }

    pub fn trust_tier(mut self, tier: TrustTier) -> Self {
        self.inner.trust_tier = tier;
        self
    }

    pub fn distribution_kind(mut self, kind: AppDistributionKind) -> Self {
        self.inner.distribution_kind = kind;
        self
    }

    pub fn hosted_web(mut self, hosted_web: HostedWebAppSpec) -> Self {
        self.inner.distribution_kind = AppDistributionKind::HostedUrl;
        self.inner.hosted_web = Some(hosted_web);
        self
    }

    pub fn listing(mut self, listing: AppStoreListingSpec) -> Self {
        self.inner.listing = Some(listing);
        self
    }

    pub fn entry(mut self, entry: AppEntry) -> Self {
        self.inner.entry = entry;
        self
    }

    pub fn require_capability(mut self, cap: impl Into<String>) -> Self {
        let c = cap.into();
        if !self.inner.capabilities.required.contains(&c) {
            self.inner.capabilities.required.push(c);
        }
        self
    }

    pub fn optional_capability(mut self, cap: impl Into<String>) -> Self {
        let c = cap.into();
        if !self.inner.capabilities.optional.contains(&c) {
            self.inner.capabilities.optional.push(c);
        }
        self
    }

    pub fn allow_host(mut self, host: impl Into<String>) -> Self {
        let h = host.into();
        if !self.inner.network.allow_hosts.contains(&h) {
            self.inner.network.allow_hosts.push(h);
        }
        self
    }

    pub fn nav_rail_item(mut self, item: NavRailItem) -> Self {
        self.inner.contributions.nav_rail.push(item);
        self
    }

    pub fn slash_command(mut self, cmd: SlashCommandItem) -> Self {
        self.inner.contributions.slash_commands.push(cmd);
        self
    }

    pub fn ai_tool(mut self, tool: AiToolSpec) -> Self {
        self.inner.contributions.ai_tools.push(tool);
        self
    }

    pub fn build(self) -> FabushiAppManifest {
        self.inner
    }

    pub fn build_validated(self) -> Result<FabushiAppManifest, Vec<String>> {
        validate_manifest(&self.inner)?;
        Ok(self.inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosted_url_manifest_validates_and_enforces_third_party_isolation() {
        let valid = ManifestBuilder::new(
            "web.thirdparty.com.sarvakosa",
            "sarvakosa-com",
            "Sarvakosa",
            "1.0.0",
        )
        .description("Buddhist reference dictionary")
        .category("reference")
        .trust_tier(TrustTier::Community)
        .hosted_web(HostedWebAppSpec {
            launch_url: "https://sarvakosa.com/".to_string(),
            canonical_origin: "https://sarvakosa.com".to_string(),
            allowed_nav_origins: vec!["https://sarvakosa.com".to_string()],
            ownership_mode: HostedWebOwnershipMode::ThirdPartyDirectory,
            attribution_text:
                "Third-party website hosted at sarvakosa.com — not affiliated with Fabushi"
                    .to_string(),
            icon_url: Some("https://sarvakosa.com/apple-touch-icon.png".to_string()),
            cover_image_url: None,
            theme_color: Some("#111827".to_string()),
            pwa_manifest_url: Some("https://sarvakosa.com/manifest.json".to_string()),
            embeddability: HostedWebEmbeddability::default(),
            bridge_injection: HostedWebBridgeMode::None,
        })
        .listing(AppStoreListingSpec {
            tagline: Some("Open Buddhist lexicon".to_string()),
            tags: vec!["reference".to_string(), "dictionary".to_string()],
            screenshots: Vec::new(),
            release_notes: None,
            privacy_disclosure: Some("No user data shared.".to_string()),
            source_track: AppSourceTrack::ThirdPartyUrl,
            review_badge: Some(AppReviewBadgeSpec {
                rubric_version: "fabushi.review.v1".to_string(),
                overall_score: 92,
                reviewed_at: "2026-12-06T18:00:00Z".to_string(),
                reviewer_model: "claude-sonnet-4".to_string(),
            }),
            repository_url: None,
            allow_remix: false,
        })
        .build_validated()
        .expect("valid hostedUrl manifest");

        let wire = serde_json::to_value(&valid).expect("serialize");
        assert_eq!(wire["distributionKind"], "hostedUrl");
        assert_eq!(wire["hostedWeb"]["bridgeInjection"], "none");
        assert_eq!(wire["hostedWeb"]["embeddability"]["prefersNativeWebview"], true);
        let roundtrip: FabushiAppManifest = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(roundtrip, valid);

        // ThirdPartyDirectory must reject bridgeInjection != none and any host capabilities.
        let mut escalated = valid.clone();
        escalated.hosted_web.as_mut().unwrap().bridge_injection =
            HostedWebBridgeMode::CompatReadOnly;
        escalated.capabilities.required.push("identity.read".to_string());
        let errs = validate_manifest(&escalated).expect_err("must reject third-party escalation");
        assert!(errs.iter().any(|e| e.contains("bridgeInjection")));
        assert!(errs.iter().any(|e| e.contains("capabilities")));

        // Must reject non-HTTPS, credentialed, or private/loopback URLs.
        let mut bad_url = valid.clone();
        bad_url.hosted_web.as_mut().unwrap().launch_url =
            "https://user:pass@127.0.0.1/".to_string();
        bad_url.hosted_web.as_mut().unwrap().canonical_origin =
            "http://169.254.169.254".to_string();
        assert!(validate_manifest(&bad_url).is_err());
    }

    #[test]
    fn source_policy_and_monetization_builder_and_validation() {
        let valid = ManifestBuilder::new("com.acme.pro", "pro", "Acme Pro", "1.0.0")
            .description("Paid closed plugin")
            .license("LicenseRef-Proprietary")
            .source_policy(AppSourcePolicySpec {
                visibility: AppSourceVisibility::Closed,
                allow_ai_read: false,
                allow_ai_derive: false,
                require_attribution: true,
            })
            .monetization(AppMonetizationSpec {
                pricing_model: AppPricingModel::OneTime,
                price_minor: Some(1999),
                currency: Some("USD".to_string()),
                subscription_period_secs: None,
                require_entitlement_for_download: true,
                require_entitlement_for_launch: true,
                entitlement_lease_secs: Some(604_800),
            })
            .build_validated()
            .expect("valid closed paid manifest");

        let wire = serde_json::to_value(&valid).expect("serialize");
        assert_eq!(wire["sourcePolicy"]["visibility"], "closed");
        assert_eq!(wire["monetization"]["pricingModel"], "oneTime");

        let invalid = ManifestBuilder::new("com.acme.bad", "bad", "Bad", "1.0.0")
            .description("Contradictory sourcePolicy")
            .source_policy(AppSourcePolicySpec {
                visibility: AppSourceVisibility::Closed,
                allow_ai_read: true,
                allow_ai_derive: false,
                require_attribution: true,
            })
            .build_validated();
        assert!(invalid.is_err());
    }
}


