//! Unified Fabushi Marketplace catalog & connector setup helpers.
//!
//! Absorbs the pure catalog schema, embedded 266-app catalog, and connector URL/probe DTOs
//! formerly living inside `openbot_runtime::platform::{marketplace, connector_driver}` so
//! Desktop and Server never need `openbot_runtime` or `openbot_storage`.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::json;

pub const MARKETPLACE_TABS: [&str; 3] = ["apps", "agents", "skills"];
pub const SKILL_CATEGORIES: [&str; 8] = [
    "productivity",
    "documents",
    "design",
    "research",
    "data-analytics",
    "automation",
    "coding",
    "other",
];
pub const DEFAULT_GITHUB_DEVICE_CLIENT_ID: &str = "Iv23liL2h8S0YhSRlDgh";
pub const DEFAULT_GITHUB_APP_SLUG: &str = "fabushi-ai";
pub const GITHUB_OAUTH_AUTHORIZE_URL: &str = "https://github.com/login/oauth/authorize";
pub const GITHUB_DEVICE_CODE_URL: &str = "https://github.com/login/device/code";
pub const GITHUB_ACCESS_TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
pub const DISCORD_BOT_PERMISSIONS: &str = "274878024768";
pub const SLACK_BOT_SCOPES: [&str; 15] = [
    "app_mentions:read",
    "channels:history",
    "channels:join",
    "channels:read",
    "chat:write",
    "files:read",
    "files:write",
    "groups:history",
    "groups:read",
    "im:history",
    "im:read",
    "im:write",
    "mpim:history",
    "reactions:write",
    "users:read",
];

const EMBEDDED_CATALOG_JSON: &str = include_str!("../assets/fabushi_marketplace_catalog.json");
static FABUSHI_CATALOG: OnceLock<FabushiCatalog> = OnceLock::new();

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpDiscoveredTool {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub input_schema: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpKeyValue {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum McpTransport {
    #[default]
    Http,
    Stdio,
    Sse,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct McpServerConfig {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub transport: McpTransport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: Vec<McpKeyValue>,
    #[serde(default)]
    pub headers: Vec<McpKeyValue>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabushiConnectorCatalogItem {
    pub id: String,
    pub connector_id: String,
    pub slug: String,
    pub name: String,
    pub tagline: String,
    pub zh_tagline: String,
    pub description: String,
    pub zh_description: String,
    pub category: String,
    pub creator_name: String,
    pub brand_hex: String,
    pub setup_kind: String,
    #[serde(default)]
    pub website_url: Option<String>,
    #[serde(default)]
    pub privacy_policy_url: Option<String>,
    #[serde(default)]
    pub terms_url: Option<String>,
    pub installs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabushiPluginAuthField {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub env: Option<String>,
    #[serde(default)]
    pub header: Option<String>,
    #[serde(default)]
    pub prefix: Option<String>,
    #[serde(default)]
    pub placeholder: Option<String>,
    #[serde(default)]
    pub hint: Option<String>,
    #[serde(default)]
    pub optional: bool,
    #[serde(default)]
    pub url: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabushiPluginPrompt {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub zh_text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabushiPluginEnvPair {
    pub key: String,
    pub value: String,
}

pub const MAX_SUPPORTED_CATALOG_SCHEMA_VERSION: u32 = 2;
pub const MAX_PLUGIN_DEEP_LINK_SLUG_LEN: usize = 64;

fn default_catalog_schema_version() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabushiPluginCatalogItem {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub tagline: String,
    #[serde(default)]
    pub zh_tagline: Option<String>,
    pub description: String,
    #[serde(default)]
    pub zh_description: Option<String>,
    pub category: String,
    pub creator_name: String,
    pub version: String,
    #[serde(default = "default_catalog_schema_version")]
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_etag: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned_skills: Vec<String>,
    pub brand_hex: String,
    #[serde(default)]
    pub website_url: Option<String>,
    #[serde(default)]
    pub privacy_policy_url: Option<String>,
    #[serde(default)]
    pub terms_url: Option<String>,
    pub server_name: String,
    pub transport: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: Vec<FabushiPluginEnvPair>,
    pub auth_kind: String,
    #[serde(default)]
    pub auth_label: Option<String>,
    #[serde(default)]
    pub auth_fields: Vec<FabushiPluginAuthField>,
    #[serde(default)]
    pub auth_steps: Vec<String>,
    #[serde(default)]
    pub auth_note: Option<String>,
    #[serde(default)]
    pub auth_docs_url: Option<String>,
    #[serde(default)]
    pub auth_docs_label: Option<String>,
    #[serde(default)]
    pub prompts: Vec<FabushiPluginPrompt>,
    pub installs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabushiAgentRoutineSpec {
    pub name: String,
    pub instruction: String,
    pub active: bool,
    pub schedule_kind: String,
    pub schedule_time: String,
    pub schedule_summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabushiAgentCatalogItem {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub title: String,
    pub description: String,
    pub category: String,
    pub creator_name: String,
    pub avatar_hue: u16,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub routines: Vec<FabushiAgentRoutineSpec>,
    pub verified: bool,
    pub featured: bool,
    pub version: u32,
    pub installs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabushiSkillCatalogItem {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub category: String,
    pub creator_name: String,
    pub source: String,
    pub verified: bool,
    pub featured: bool,
    pub version: u32,
    pub installs: u64,
    pub skill_md: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabushiCatalog {
    #[serde(default = "default_catalog_schema_version")]
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_etag: Option<String>,
    pub source_repo: String,
    pub connectors: Vec<FabushiConnectorCatalogItem>,
    pub plugins: Vec<FabushiPluginCatalogItem>,
    pub agents: Vec<FabushiAgentCatalogItem>,
    pub skills: Vec<FabushiSkillCatalogItem>,
}

/// Validates that a catalog or plugin bundle schema version is supported by this build.
///
/// Fails closed when `catalog_version == 0`, `max_supported == 0`, or
/// `catalog_version > max_supported` so clients never silently misinterpret newer schemas.
pub fn validate_catalog_schema_version(
    catalog_version: u32,
    max_supported: u32,
) -> Result<(), String> {
    if max_supported == 0 {
        return Err("Invalid max_supported catalog schema version (must be >= 1)".to_string());
    }
    if catalog_version == 0 {
        return Err("Unsupported catalog schema_version 0 (must be >= 1)".to_string());
    }
    if catalog_version > max_supported {
        return Err(format!(
            "Unsupported catalog schema_version {catalog_version}: maximum supported version is {max_supported}; please upgrade Fabushi"
        ));
    }
    Ok(())
}

/// Parses and validates a marketplace catalog JSON payload against `max_supported`,
/// failing closed on unknown schema versions in either the root catalog or any plugin bundle.
pub fn parse_and_validate_catalog_json(
    raw_json: &str,
    max_supported: u32,
) -> Result<FabushiCatalog, String> {
    let catalog: FabushiCatalog = serde_json::from_str(raw_json)
        .map_err(|err| format!("Invalid marketplace catalog JSON: {err}"))?;
    validate_catalog_schema_version(catalog.schema_version, max_supported)?;
    for plugin in &catalog.plugins {
        validate_catalog_schema_version(plugin.schema_version, max_supported).map_err(|err| {
            format!("Plugin '{}' failed schema validation: {err}", plugin.slug)
        })?;
    }
    Ok(catalog)
}

/// Parses a plugin preview deep link (`fabushi://plugins/<slug>` or read-only legacy
/// `openbot://plugins/<slug>`) and returns the strictly sanitized slug.
///
/// Security invariants:
/// - Preview-only identifier extraction: NEVER triggers installation or side effects.
/// - Strict slug allowlist: `[a-z0-9-]`, length `1..=64`, no leading/trailing hyphen,
///   no extra path segments, query parameters, fragments, or percent-encoding.
pub fn parse_plugin_deep_link(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let (scheme, rest) = trimmed.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("fabushi") && !scheme.eq_ignore_ascii_case("openbot") {
        return None;
    }
    let (host, tail) = rest.split_once('/')?;
    if !host.eq_ignore_ascii_case("plugins") {
        return None;
    }
    let slug = tail.strip_suffix('/').unwrap_or(tail);
    if slug.is_empty()
        || slug.len() > MAX_PLUGIN_DEEP_LINK_SLUG_LEN
        || slug.starts_with('-')
        || slug.ends_with('-')
    {
        return None;
    }
    if !slug
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return None;
    }
    Some(slug.to_string())
}

/// Resolves a preview-only plugin catalog item from a `fabushi://plugins/<slug>` (or read-only
/// legacy `openbot://plugins/<slug>`) deep link without performing any installation.
pub fn preview_plugin_from_deep_link(raw: &str) -> Option<&'static FabushiPluginCatalogItem> {
    let slug = parse_plugin_deep_link(raw)?;
    fabushi_marketplace_catalog()
        .plugins
        .iter()
        .find(|p| p.slug == slug)
}

/// Returns the cached, statically embedded Fabushi Marketplace catalog.
pub fn fabushi_marketplace_catalog() -> &'static FabushiCatalog {
    FABUSHI_CATALOG.get_or_init(|| {
        parse_and_validate_catalog_json(
            EMBEDDED_CATALOG_JSON,
            MAX_SUPPORTED_CATALOG_SCHEMA_VERSION,
        )
        .expect("embedded fabushi_marketplace_catalog.json must be valid and schema-compatible")
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectedAppRecord {
    pub app_id: String,
    pub kind: String,
    pub name: String,
    pub status: String,
    pub connected_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_server_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discovered_tools: Vec<McpDiscoveredTool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubRepoSummary {
    pub full_name: String,
    pub private: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultCliProbeStatus {
    pub connector_id: String,
    pub binary: String,
    pub installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub authenticated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

pub fn resolve_github_app_config() -> (String, String) {
    let client_id = crate::brand::BrandEnvResolver::resolve("GITHUB_CLIENT_ID")
        .map(|r| r.value.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_GITHUB_DEVICE_CLIENT_ID.to_string());
    let slug = crate::brand::BrandEnvResolver::resolve("GITHUB_APP_SLUG")
        .map(|r| r.value.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_GITHUB_APP_SLUG.to_string());
    (client_id, slug)
}

pub fn github_app_install_url(slug: &str) -> String {
    let clean = slug.trim();
    let effective = if clean.is_empty() {
        DEFAULT_GITHUB_APP_SLUG
    } else {
        clean
    };
    format!("https://github.com/apps/{effective}/installations/new")
}

pub fn github_app_revoke_url(client_id: &str) -> String {
    format!(
        "https://github.com/settings/connections/applications/{}",
        url::form_urlencoded::byte_serialize(client_id.trim().as_bytes()).collect::<String>()
    )
}

pub fn build_slack_app_manifest_url(callback_redirect_url: Option<&str>) -> String {
    let mut redirect_urls =
        vec!["https://connect.ombhrum.com/api/v1/marketplace/oauth/slack/callback".to_string()];
    if let Some(cb) = callback_redirect_url
        .map(str::trim)
        .filter(|s| s.starts_with("https://") && !redirect_urls.iter().any(|u| u == s))
    {
        redirect_urls.insert(0, cb.to_string());
    }
    let manifest = json!({
        "display_information": {
            "name": "Fabushi Assistant",
            "description": "Connect Slack channels and DMs to your Fabushi assistants.",
            "background_color": "#4A154B"
        },
        "features": {
            "bot_user": {
                "display_name": "Fabushi",
                "always_online": true
            }
        },
        "oauth_config": {
            "redirect_urls": redirect_urls,
            "scopes": {
                "bot": SLACK_BOT_SCOPES
            }
        }
    });
    let encoded: String =
        url::form_urlencoded::byte_serialize(manifest.to_string().as_bytes()).collect();
    format!("https://api.slack.com/apps?new_app=1&manifest_json={encoded}")
}

/// Compatibility aliases preserving existing desktop marketplace imports during Wave 3 cutover.
pub type OpenBotCatalog = FabushiCatalog;
pub type OpenBotConnectorCatalogItem = FabushiConnectorCatalogItem;
pub type OpenBotPluginCatalogItem = FabushiPluginCatalogItem;
pub type OpenBotAgentCatalogItem = FabushiAgentCatalogItem;
pub type OpenBotSkillCatalogItem = FabushiSkillCatalogItem;
pub fn openbot_marketplace_catalog() -> &'static FabushiCatalog {
    fabushi_marketplace_catalog()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_catalog_loads_with_backward_compatible_bundle_defaults() {
        let catalog = fabushi_marketplace_catalog();
        assert!(catalog.schema_version >= 1);
        assert!(catalog.schema_version <= MAX_SUPPORTED_CATALOG_SCHEMA_VERSION);
        assert!(catalog.catalog_etag.is_none());
        assert!(!catalog.plugins.is_empty());
        let first = &catalog.plugins[0];
        assert_eq!(first.schema_version, 1);
        assert!(first.catalog_etag.is_none());
        assert!(first.pinned_skills.is_empty());
    }

    #[test]
    fn plugin_bundle_fields_roundtrip_with_etag_and_pinned_skills() {
        let raw = json!({
            "schemaVersion": 2,
            "catalogEtag": "\"fabushi-catalog-v2-abc123\"",
            "sourceRepo": "https://github.com/fabushi/catalog",
            "connectors": [],
            "plugins": [{
                "id": "plugin:demo",
                "slug": "demo-bundle",
                "name": "Demo Bundle",
                "tagline": "Test plugin bundle",
                "description": "Demonstrates pinned skills and schema versioning.",
                "category": "productivity",
                "creatorName": "Fabushi",
                "version": "1.2.0",
                "schemaVersion": 2,
                "catalogEtag": "\"plugin-demo-v2\"",
                "pinnedSkills": ["release-notes", "triage-issues"],
                "brandHex": "#3390EC",
                "serverName": "demo-mcp",
                "transport": "http",
                "url": "https://mcp.example.com",
                "authKind": "none",
                "installs": 42
            }],
            "agents": [],
            "skills": []
        })
        .to_string();

        let catalog =
            parse_and_validate_catalog_json(&raw, MAX_SUPPORTED_CATALOG_SCHEMA_VERSION)
                .expect("valid v2 catalog should parse");
        assert_eq!(catalog.schema_version, 2);
        assert_eq!(
            catalog.catalog_etag.as_deref(),
            Some("\"fabushi-catalog-v2-abc123\"")
        );
        assert_eq!(catalog.plugins.len(), 1);
        let plugin = &catalog.plugins[0];
        assert_eq!(plugin.schema_version, 2);
        assert_eq!(plugin.catalog_etag.as_deref(), Some("\"plugin-demo-v2\""));
        assert_eq!(plugin.pinned_skills, vec!["release-notes", "triage-issues"]);
    }

    #[test]
    fn validate_catalog_schema_version_fails_closed_on_unknown_versions() {
        assert!(validate_catalog_schema_version(1, 2).is_ok());
        assert!(validate_catalog_schema_version(2, 2).is_ok());
        assert!(validate_catalog_schema_version(0, 2).is_err());
        assert!(validate_catalog_schema_version(3, 2).is_err());
        assert!(validate_catalog_schema_version(1, 0).is_err());

        let future_root = json!({
            "schemaVersion": 99,
            "sourceRepo": "https://github.com/fabushi/catalog",
            "connectors": [],
            "plugins": [],
            "agents": [],
            "skills": []
        })
        .to_string();
        assert!(
            parse_and_validate_catalog_json(&future_root, MAX_SUPPORTED_CATALOG_SCHEMA_VERSION)
                .is_err()
        );

        let future_plugin = json!({
            "schemaVersion": 1,
            "sourceRepo": "https://github.com/fabushi/catalog",
            "connectors": [],
            "plugins": [{
                "id": "plugin:future",
                "slug": "future-plugin",
                "name": "Future",
                "tagline": "Too new",
                "description": "Unsupported bundle schema.",
                "category": "other",
                "creatorName": "Fabushi",
                "version": "9.0.0",
                "schemaVersion": 99,
                "brandHex": "#000000",
                "serverName": "future",
                "transport": "http",
                "authKind": "none",
                "installs": 0
            }],
            "agents": [],
            "skills": []
        })
        .to_string();
        assert!(
            parse_and_validate_catalog_json(&future_plugin, MAX_SUPPORTED_CATALOG_SCHEMA_VERSION)
                .is_err()
        );
    }

    #[test]
    fn parse_plugin_deep_link_sanitizes_strictly_and_supports_legacy_readonly() {
        assert_eq!(
            parse_plugin_deep_link("fabushi://plugins/github").as_deref(),
            Some("github")
        );
        assert_eq!(
            parse_plugin_deep_link("  FABUSHI://Plugins/google-calendar/  ").as_deref(),
            Some("google-calendar")
        );
        assert_eq!(
            parse_plugin_deep_link("openbot://plugins/linear-v2").as_deref(),
            Some("linear-v2")
        );

        let max_slug = "a".repeat(MAX_PLUGIN_DEEP_LINK_SLUG_LEN);
        assert_eq!(
            parse_plugin_deep_link(&format!("fabushi://plugins/{max_slug}")).as_deref(),
            Some(max_slug.as_str())
        );
        let too_long = "a".repeat(MAX_PLUGIN_DEEP_LINK_SLUG_LEN + 1);
        assert!(parse_plugin_deep_link(&format!("fabushi://plugins/{too_long}")).is_none());

        for rejected in [
            "",
            "fabushi://plugins/",
            "fabushi://plugins/-leading",
            "fabushi://plugins/trailing-",
            "fabushi://plugins/UpperCase",
            "fabushi://plugins/under_score",
            "fabushi://plugins/foo/install",
            "fabushi://plugins/../etc",
            "fabushi://plugins/github?auto_install=true",
            "fabushi://plugins/github#install",
            "fabushi://plugins/github%2finstall",
            "fabushi://agents/github",
            "https://plugins/github",
            "hermes://plugins/github",
            "javascript://plugins/github",
        ] {
            assert!(
                parse_plugin_deep_link(rejected).is_none(),
                "expected deep link '{rejected}' to be rejected"
            );
        }
    }

    #[test]
    fn preview_plugin_from_deep_link_resolves_embedded_plugin() {
        let first = &fabushi_marketplace_catalog().plugins[0];
        let link = format!("fabushi://plugins/{}", first.slug);
        let preview = preview_plugin_from_deep_link(&link).expect("known plugin should preview");
        assert_eq!(preview.slug, first.slug);
        assert!(preview_plugin_from_deep_link("fabushi://plugins/nonexistent-plugin-xyz").is_none());
    }
}

