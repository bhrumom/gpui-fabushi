#![forbid(unsafe_code)]

//! `fabushi.app/v1` manifest types, fluent builder, validator, and Permission Diff Gate.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{APP_SCHEMA_V1, HOST_API_V1};

/// Canonical deny-by-default capability identifiers locked in `fabushi.app/v1`.
pub const CANONICAL_CAPABILITIES: [&str; 23] = [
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub output_schema: Value,
    pub risk_level: String,
    pub requires_approval: bool,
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
    pub entry: AppEntry,
    pub capabilities: AppCapabilities,
    pub network: AppNetworkPolicy,
    #[serde(default)]
    pub contributions: AppContributions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compat: Option<CompatConfig>,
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
            },
        }
    }

    pub fn description(mut self, desc: impl Into<String>) -> Self {
        self.inner.description = desc.into();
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
