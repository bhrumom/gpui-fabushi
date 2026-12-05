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
    pub schema_version: u32,
    pub source_repo: String,
    pub connectors: Vec<FabushiConnectorCatalogItem>,
    pub plugins: Vec<FabushiPluginCatalogItem>,
    pub agents: Vec<FabushiAgentCatalogItem>,
    pub skills: Vec<FabushiSkillCatalogItem>,
}

/// Returns the cached, statically embedded Fabushi Marketplace catalog.
pub fn fabushi_marketplace_catalog() -> &'static FabushiCatalog {
    FABUSHI_CATALOG.get_or_init(|| {
        serde_json::from_str::<FabushiCatalog>(EMBEDDED_CATALOG_JSON)
            .expect("embedded fabushi_marketplace_catalog.json must be valid JSON")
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
