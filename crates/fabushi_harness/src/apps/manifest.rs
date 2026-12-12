//! `fabushi.app/v1` manifest types, strict validation, SemVer / Host-API compatibility,
//! capability negotiation, and Permission Diff Gate (`compute_permission_diff`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

/// Canonical manifest schema identifier.
pub const FABUSHI_APP_SCHEMA_V1: &str = "fabushi.app/v1";

/// Canonical Host Bridge JSON-RPC protocol identifier.
pub const FABUSHI_HOST_PROTOCOL_V1: &str = "fabushi.host.v1";

/// Current Host API SemVer supported by `fabushi_harness`.
pub const FABUSHI_HOST_API_VERSION: &str = "1.0.0";

/// Canonical MIME type for Fabushi standard plugin ZIP archives.
pub const FABUSHI_FAPP_MIME_TYPE: &str = "application/zip";

/// Canonical custom URI scheme for verified offline `.fapp` asset serving.
pub const FABUSHI_APP_URI_SCHEME: &str = "fabushi-app";

/// Canonical deny-by-default capability identifiers recognized by `fabushi.app/v1`.
pub const CANONICAL_APP_CAPABILITIES: &[&str] = &[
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
    "net.udp",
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

/// High-risk capabilities requiring value-bound `ApproveOnce` confirmation on sensitive invocations.
pub const HIGH_RISK_CAPABILITIES: &[&str] = &[
    "payments",
    "identity.email",
    "identity.phone",
    "chat.sendMessage",
    "workflow.trigger",
    "ui.openExternal",
];

fn default_schema_v1() -> String { FABUSHI_APP_SCHEMA_V1.to_string() }
fn default_host_api_v1() -> String { FABUSHI_HOST_API_VERSION.to_string() }
fn default_true() -> bool { true }

/// Errors produced when validating manifests, versions, or capability negotiation.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ManifestError {
    #[error("unsupported manifest schema `{found}` (expected `{expected}`)")]
    UnsupportedSchema { found: String, expected: String },
    #[error("invalid app id `{id}`: must be reverse-DNS `^[a-z][a-z0-9-]*(\\.[a-z0-9][a-z0-9-]*)+$` (3..=96 chars)")]
    InvalidAppId { id: String },
    #[error("invalid app slug `{slug}`: must match `^[a-z0-9][a-z0-9-]{{0,63}}$`")]
    InvalidSlug { slug: String },
    #[error("manifest field `{field}` cannot be empty")]
    EmptyField { field: &'static str },
    #[error("invalid SemVer `{value}` in field `{field}`")]
    InvalidSemVer { field: &'static str, value: String },
    #[error("minHostApi `{min}` exceeds targetHostApi `{target}`")]
    HostApiRangeInvalid { min: String, target: String },
    #[error("host API `{host}` does not satisfy app minHostApi `{required}`")]
    IncompatibleHostApi { required: String, host: String },
    #[error("manifest declares no supported platforms")]
    EmptyPlatforms,
    #[error("app does not support platform `{platform}`")]
    UnsupportedPlatform { platform: String },
    #[error("unknown or disallowed capability `{capability}`")]
    UnknownCapability { capability: String },
    #[error("duplicate capability `{capability}` declared in manifest")]
    DuplicateCapability { capability: String },
    #[error("missing required capability `{capability}` (host_supported={host_supported}, user_granted={user_granted})")]
    MissingRequiredCapability {
        capability: String,
        host_supported: bool,
        user_granted: bool,
    },
    #[error("disallowed network host `{host}`: {reason}")]
    InvalidNetworkHost { host: String, reason: String },
    #[error("unsafe relative path `{path}` in field `{field}`: {reason}")]
    UnsafeRelativePath {
        field: String,
        path: String,
        reason: String,
    },
    #[error("invalid fallbackWebUrl `{url}`: {reason}")]
    InvalidFallbackUrl { url: String, reason: String },
    #[error("invalid contribution in `{field}`: {reason}")]
    InvalidContribution { field: String, reason: String },
    #[error("distributionKind `hostedUrl` requires a `hostedWeb` specification")]
    MissingHostedWebSpec,
    #[error("distributionKind `fappBundle` must not define `hostedWeb`")]
    UnexpectedHostedWebSpec,
    #[error("invalid hostedWeb URL `{url}` in field `{field}`: {reason}")]
    InvalidHostedUrl {
        field: &'static str,
        url: String,
        reason: String,
    },
    #[error("hostedWeb policy violation: {reason}")]
    InvalidHostedWebPolicy { reason: String },
    #[error("invalid store listing field `{field}`: {reason}")]
    InvalidListing { field: &'static str, reason: String },
}

/// Parsed SemVer (`major.minor.patch[-prerelease][+build]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub prerelease: Option<String>,
    pub build: Option<String>,
}

impl SemVer {
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.len() > 128 {
            return None;
        }
        let (without_build, build) = match trimmed.split_once('+') {
            Some((left, b)) => {
                if b.is_empty()
                    || !b
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-')
                {
                    return None;
                }
                (left, Some(b.to_string()))
            }
            None => (trimmed, None),
        };
        let (core, prerelease) = match without_build.split_once('-') {
            Some((left, pre)) => {
                if pre.is_empty()
                    || pre.split('.').any(|seg| {
                        seg.is_empty()
                            || !seg
                                .bytes()
                                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
                    })
                {
                    return None;
                }
                (left, Some(pre.to_string()))
            }
            None => (without_build, None),
        };
        let mut parts = core.split('.');
        let major_s = parts.next()?;
        let minor_s = parts.next()?;
        let patch_s = parts.next()?;
        if parts.next().is_some() {
            return None;
        }
        let parse_num = |s: &str| -> Option<u64> {
            if s.is_empty() || (s.len() > 1 && s.starts_with('0')) {
                return None;
            }
            if !s.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            s.parse::<u64>().ok()
        };
        Some(Self {
            major: parse_num(major_s)?,
            minor: parse_num(minor_s)?,
            patch: parse_num(patch_s)?,
            prerelease,
            build,
        })
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.prerelease, &other.prerelease) {
                (None, None) => std::cmp::Ordering::Equal,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (Some(_), None) => std::cmp::Ordering::Less,
                (Some(a), Some(b)) => a.cmp(b),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(pre) = &self.prerelease {
            write!(f, "-{pre}")?;
        }
        if let Some(build) = &self.build {
            write!(f, "+{build}")?;
        }
        Ok(())
    }
}

/// Trust tier declared and verified for a `.fapp` package.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum AppTrustTier {
    #[default]
    LocalDev,
    Community,
    Verified,
    Official,
}

impl AppTrustTier {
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

/// Supported host platforms.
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

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "desktop" => Some(Self::Desktop),
            "ios" => Some(Self::Ios),
            "android" => Some(Self::Android),
            "web" => Some(Self::Web),
            "extension" => Some(Self::Extension),
            _ => None,
        }
    }
}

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppLocalizedStrings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppCapabilitiesSpec {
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

pub use super::runtime_types::AiToolExecutionMode;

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

/// Distribution model for a Fabushi MiniApp (offline signed `.fapp` bundle vs hosted HTTPS web app).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum AppDistributionKind {
    #[default]
    FappBundle,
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

/// Ownership and trust posture for a `hostedUrl` MiniApp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum HostedWebOwnershipMode {
    #[default]
    ThirdPartyDirectory,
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

/// Bridge injection posture for a `hostedUrl` MiniApp (strictly `None` for third-party websites).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum HostedWebBridgeMode {
    #[default]
    None,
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

/// Detected frame/WebView embeddability facts for a hosted website.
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

/// Canonical specification for a `hostedUrl` MiniApp (Track A third-party or verified website).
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

/// Provenance track indicating how the MiniApp was created or submitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum AppSourceTrack {
    ThirdPartyUrl,
    BotCoCreated,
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

/// Publicly displayable badge summarizing an official AI review pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppReviewBadgeSpec {
    pub rubric_version: String,
    pub overall_score: u8,
    pub reviewed_at: String,
    #[serde(default)]
    pub reviewer_model: String,
}

/// Provenance pointer identifying the upstream MiniApp from which a remix/fork was created.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppForkSourceSpec {
    pub app_id: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_name: Option<String>,
}

/// Optional store listing metadata shared across `.fapp` bundles and `hostedUrl` websites.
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

/// Wire-identical `fabushi.app/v1` manifest parsed and validated by the Layer-1 kernel.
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
    pub source_policy: Option<super::source_policy::AppSourcePolicySpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monetization: Option<super::source_policy::AppMonetizationSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interactive: Option<super::interactive_spec::InteractivePluginSpec>,
}

impl Default for FabushiAppManifestV1 {
    fn default() -> Self {
        Self {
            schema: FABUSHI_APP_SCHEMA_V1.to_string(),
            id: String::new(), slug: String::new(), name: String::new(),
            version: "0.1.0".to_string(), description: String::new(),
            author: AppAuthorSpec::default(), license: None, icon: None, icon_emoji: None,
            category: "productivity".to_string(), trust_tier: AppTrustTier::LocalDev,
            min_host_api: FABUSHI_HOST_API_VERSION.to_string(),
            target_host_api: FABUSHI_HOST_API_VERSION.to_string(),
            platforms: vec![
                AppPlatform::Desktop, AppPlatform::Ios, AppPlatform::Android,
                AppPlatform::Web, AppPlatform::Extension,
            ],
            i18n: BTreeMap::new(), entry: AppEntrypointsSpec::default(),
            capabilities: AppCapabilitiesSpec::default(), network: AppNetworkPolicy::default(),
            contributions: AppContributions::default(), compat: None,
            distribution_kind: AppDistributionKind::FappBundle,
            hosted_web: None, listing: None, source_policy: None, monetization: None,
            interactive: None,
        }
    }
}

impl FabushiAppManifestV1 {
    /// Returns `true` when this manifest exposes a renderable UI surface.
    pub fn has_ui(&self) -> bool { super::interactive_spec::manifest_has_ui(self) }

    /// Returns `true` when this manifest is eligible for the direct "刷一刷" swipe feed.
    pub fn is_swipe_feed_eligible(&self) -> bool {
        super::interactive_spec::manifest_is_swipe_feed_eligible(self)
    }
}

/// Cryptographic Ed25519 signature envelope stored at `signature.ed25519`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FappSignatureEnvelope {
    pub algorithm: String, pub key_id: String, pub public_key: String,
    pub signature: String, pub signed_target: String, pub signed_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustTierChange {
    pub from: AppTrustTier, pub to: AppTrustTier, pub downgraded: bool,
}

/// Upgrade delta produced by the Permission Diff Gate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionDiffReport {
    pub app_id: String, pub from_version: String, pub to_version: String,
    #[serde(default)] pub added_required: Vec<String>,
    #[serde(default)] pub added_optional: Vec<String>,
    #[serde(default)] pub removed_capabilities: Vec<String>,
    #[serde(default)] pub added_hosts: Vec<String>,
    #[serde(default)] pub removed_hosts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub trust_tier_changed: Option<TrustTierChange>,
    pub requires_user_approval: bool,
}

/// Result of negotiating manifest capabilities against host support and user grants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NegotiatedCapabilities {
    pub app_id: String, pub platform: AppPlatform, pub host_api_version: String,
    pub granted: BTreeSet<String>, pub degraded_optional: BTreeSet<String>,
    pub unsupported_by_host: BTreeSet<String>,
}

pub use super::interactive_spec::{
    CameraTourMode, CameraTourSpec, InteractiveAssetKind, InteractivePluginSpec,
    InteractiveRenderEngine,
};
pub use super::manifest_validation::*;
pub use super::source_policy::{
    AppMonetizationSpec, AppPricingModel, AppSourcePolicySpec, AppSourceVisibility,
    EffectiveAppSourcePolicy, is_permissive_spdx_license, is_proprietary_license,
    requires_entitlement_for_download, requires_entitlement_for_launch,
    resolve_effective_source_policy, validate_source_policy_and_monetization,
};
