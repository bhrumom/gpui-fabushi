//! State model & pure catalog filtering for the unified Fabushi Plugins Hub
//! (`插件 / 应用 / 助手 / 技能`).

use std::collections::{BTreeMap, HashSet};

use fabushi_harness::marketplace::{
    ConnectedAppRecord, OpenBotAgentCatalogItem, OpenBotCatalog, OpenBotConnectorCatalogItem,
    OpenBotPluginCatalogItem, OpenBotSkillCatalogItem, SKILL_CATEGORIES,
    openbot_marketplace_catalog,
};
use fabushi_harness::marketplace::{
    DEFAULT_GITHUB_APP_SLUG, DEFAULT_GITHUB_DEVICE_CLIENT_ID, GitHubRepoSummary,
    VaultCliProbeStatus,
};
use fabushi_harness::marketplace::{McpKeyValue, McpServerConfig, McpTransport};
use gpui_telegram_proto::marketplace::{
    MarketplaceAppListingDto, MarketplaceConnectionDto, MarketplaceOAuthConfigResponse,
    MarketplaceToolSchemaDto,
};

use crate::i18n::tr_str;
use crate::views::content_hub::EditableFieldState;

/// Top-level Plugins Hub navigation tabs (`插件 / 应用 / 助手 / 技能`).
///
/// Legacy `MiniApps`, `Books`, and `Games` variants are kept for internal and deep-link
/// compatibility while standalone media verticals live inside Moments (`动态`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MarketplaceNavTab {
    Apps,
    Agents,
    Skills,
    MiniApps,
    #[default]
    Plugins,
    Books,
    Games,
}

impl MarketplaceNavTab {
    pub const PRIMARY_TABS: [Self; 4] = [Self::Plugins, Self::Apps, Self::Agents, Self::Skills];
    pub const MEDIA_STORE_TABS: [Self; 2] = [Self::MiniApps, Self::Plugins];

    pub const fn slug(self) -> &'static str {
        match self {
            Self::Apps => "apps",
            Self::Agents => "agents",
            Self::Skills => "skills",
            Self::MiniApps => "mini_apps",
            Self::Plugins => "plugins",
            Self::Books => "books",
            Self::Games => "games",
        }
    }

    pub fn localized_label(self, lang: &str) -> &'static str {
        match self {
            Self::Apps => tr_str(lang, "应用", "Apps"),
            Self::Agents => tr_str(lang, "助手", "Assistants"),
            Self::Skills => tr_str(lang, "技能", "Skills"),
            Self::MiniApps => tr_str(lang, "小程序", "Mini Apps"),
            Self::Plugins => tr_str(lang, "插件", "Plugins"),
            Self::Books => tr_str(lang, "图书", "Books"),
            Self::Games => tr_str(lang, "游戏", "Games"),
        }
    }
}

/// Source trust filter matching `SourceSwitch` (`全部 | 已验证 | 公开`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MarketplaceSourceChoice {
    #[default]
    All,
    Verified,
    Public,
}

/// Skill sort mode for the Plugins Hub catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MarketplaceSkillSortMode {
    #[default]
    Installs,
    Updated,
    Name,
}

/// Breadcrumb stack route for Plugins Hub detail and custom MCP views.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarketplaceRoute {
    Browse,
    AppGroup { category: String },
    AppDetail { app_id: String },
    CustomServerForm { edit_server_id: Option<String> },
    AgentGroup { category: String },
    AgentDetail { slug: String },
    SkillGroup { group: String },
    SkillDetail { slug: String },
}

/// Live assistant/bot summary synchronized from `AppShell` and local runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketplaceBotSummary {
    pub openbot_agent_id: String,
    pub fabushi_agent_id: Option<String>,
    pub username: Option<String>,
    pub name: String,
    pub title: String,
    pub avatar_shape: String,
    pub avatar_color: String,
    pub installed_skill_slugs: Vec<String>,
}

/// Personal / user-managed skill synchronized from workspace and local skill store.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MarketplacePersonalSkill {
    pub name: String,
    pub description: String,
    pub category: String,
    pub enabled: bool,
}

/// Unified connector/plugin/published/custom app item shown in the Marketplace `应用` tab.
#[derive(Debug, Clone)]
pub enum MarketplaceAppEntry {
    Connector(&'static OpenBotConnectorCatalogItem),
    Plugin(&'static OpenBotPluginCatalogItem),
    Published(MarketplaceAppListingDto),
    Custom(McpServerConfig),
}

impl MarketplaceAppEntry {
    pub fn id(&self) -> String {
        match self {
            Self::Connector(c) => c.id.clone(),
            Self::Plugin(p) => p.id.clone(),
            Self::Published(a) => a.app_id.clone(),
            Self::Custom(s) => format!("custom:{}", s.id),
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Connector(c) => &c.name,
            Self::Plugin(p) => &p.name,
            Self::Published(a) => &a.name,
            Self::Custom(s) => &s.name,
        }
    }

    pub fn category(&self) -> &str {
        match self {
            Self::Connector(c) => &c.category,
            Self::Plugin(p) => &p.category,
            Self::Published(a) => &a.category,
            Self::Custom(_) => "other",
        }
    }

    pub fn localized_tagline(&self, lang: &str) -> String {
        let is_zh = lang.starts_with("zh");
        match self {
            Self::Connector(c) => {
                if is_zh && !c.zh_tagline.is_empty() {
                    c.zh_tagline.clone()
                } else {
                    c.tagline.clone()
                }
            }
            Self::Plugin(p) => {
                if is_zh {
                    p.zh_tagline
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&p.tagline)
                        .to_string()
                } else {
                    p.tagline.clone()
                }
            }
            Self::Published(a) => {
                if is_zh {
                    if let Some(zh) = a.zh_tagline.as_deref().filter(|s| !s.is_empty()) {
                        return zh.to_string();
                    }
                }
                if !a.tagline.is_empty() {
                    a.tagline.clone()
                } else {
                    a.url
                        .clone()
                        .or_else(|| a.command.clone())
                        .unwrap_or_else(|| {
                            tr_str(lang, "已上架的 MCP 连接器", "Published MCP connector")
                                .to_string()
                        })
                }
            }
            Self::Custom(s) => match s.transport {
                McpTransport::Stdio => {
                    let cmd = s.command.as_deref().unwrap_or("").trim();
                    if cmd.is_empty() {
                        tr_str(lang, "自定义 STDIO MCP 服务器", "Custom STDIO MCP server")
                            .to_string()
                    } else {
                        format!("STDIO · {cmd}")
                    }
                }
                McpTransport::Http | McpTransport::Sse => {
                    let u = s.url.as_deref().unwrap_or("").trim();
                    if u.is_empty() {
                        tr_str(lang, "自定义 HTTP MCP 服务器", "Custom HTTP MCP server").to_string()
                    } else {
                        u.to_string()
                    }
                }
            },
        }
    }

    pub fn localized_description(&self, lang: &str) -> String {
        let is_zh = lang.starts_with("zh");
        match self {
            Self::Connector(c) => {
                if is_zh && !c.zh_description.is_empty() {
                    c.zh_description.clone()
                } else {
                    c.description.clone()
                }
            }
            Self::Plugin(p) => {
                if is_zh {
                    p.zh_description
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&p.description)
                        .to_string()
                } else {
                    p.description.clone()
                }
            }
            Self::Published(a) => {
                if is_zh {
                    if let Some(zh) = a.zh_description.as_deref().filter(|s| !s.is_empty()) {
                        return zh.to_string();
                    }
                }
                if !a.description.is_empty() {
                    a.description.clone()
                } else {
                    a.tagline.clone()
                }
            }
            Self::Custom(_) => tr_str(
                lang,
                "通过自定义 STDIO 或 Streamable HTTP 接入的 MCP 工具服务器。",
                "Custom MCP tool server connected over STDIO or Streamable HTTP.",
            )
            .to_string(),
        }
    }

    pub fn brand_hex(&self) -> &str {
        match self {
            Self::Connector(c) => &c.brand_hex,
            Self::Plugin(p) => &p.brand_hex,
            Self::Published(a) => {
                if a.brand_hex.is_empty() {
                    "#0A84FF"
                } else {
                    &a.brand_hex
                }
            }
            Self::Custom(_) => "#3F3F46",
        }
    }
}

/// Interactive credential/setup draft for connecting a native connector or plugin app.
#[derive(Debug, Clone, Default)]
pub struct ConnectorSetupDraft {
    pub app_id: String,
    pub primary: EditableFieldState,
    pub secondary: EditableFieldState,
    pub extra: Vec<(String, EditableFieldState)>,
    pub error: Option<String>,
    pub notice: Option<String>,
}

/// Complete `+ 添加自定义项` MCP server form draft mirroring OpenBot `McpServerForm.tsx`.
#[derive(Debug, Clone)]
pub struct CustomServerFormDraft {
    pub edit_server_id: Option<String>,
    pub transport: McpTransport,
    pub name: EditableFieldState,
    pub tagline: EditableFieldState,
    pub command: EditableFieldState,
    pub args: EditableFieldState,
    pub env_lines: EditableFieldState,
    pub working_dir: EditableFieldState,
    pub url: EditableFieldState,
    pub header_lines: EditableFieldState,
    pub error: Option<String>,
    pub test_result: Option<(bool, String)>,
}

impl Default for CustomServerFormDraft {
    fn default() -> Self {
        Self {
            edit_server_id: None,
            transport: McpTransport::Http,
            name: EditableFieldState::default(),
            tagline: EditableFieldState::default(),
            command: EditableFieldState::default(),
            args: EditableFieldState::default(),
            env_lines: EditableFieldState::default(),
            working_dir: EditableFieldState::default(),
            url: EditableFieldState::default(),
            header_lines: EditableFieldState::default(),
            error: None,
            test_result: None,
        }
    }
}

impl CustomServerFormDraft {
    pub fn reset_new(&mut self) {
        *self = Self::default();
    }

    pub fn load_from_server(&mut self, srv: &McpServerConfig) {
        self.edit_server_id = Some(srv.id.clone());
        self.transport = srv.transport;
        self.name = EditableFieldState::with_text(&srv.name);
        self.tagline = EditableFieldState::default();
        self.command = EditableFieldState::with_text(srv.command.as_deref().unwrap_or(""));
        self.args = EditableFieldState::with_text(srv.args.join(" "));
        let env_str = srv
            .env
            .iter()
            .map(|p| format!("{}={}", p.key, p.value))
            .collect::<Vec<_>>()
            .join("\n");
        self.env_lines = EditableFieldState::with_text(env_str);
        self.working_dir = EditableFieldState::with_text("");
        self.url = EditableFieldState::with_text(srv.url.as_deref().unwrap_or(""));
        let hdr_str = srv
            .headers
            .iter()
            .map(|p| format!("{}: {}", p.key, p.value))
            .collect::<Vec<_>>()
            .join("\n");
        self.header_lines = EditableFieldState::with_text(hdr_str);
        self.error = None;
        self.test_result = None;
    }

    pub fn parsed_args(&self) -> Vec<String> {
        self.args
            .text
            .split_whitespace()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    }

    pub fn parsed_env(&self) -> Vec<McpKeyValue> {
        parse_key_value_lines(&self.env_lines.text, '=')
    }

    pub fn parsed_headers(&self) -> Vec<McpKeyValue> {
        parse_key_value_lines(&self.header_lines.text, ':')
    }

    pub fn clear_all_preedits(&mut self) {
        self.name.set_ime_preedit(None);
        self.tagline.set_ime_preedit(None);
        self.command.set_ime_preedit(None);
        self.args.set_ime_preedit(None);
        self.env_lines.set_ime_preedit(None);
        self.working_dir.set_ime_preedit(None);
        self.url.set_ime_preedit(None);
        self.header_lines.set_ime_preedit(None);
    }
}

pub fn parse_key_value_lines(raw: &str, sep: char) -> Vec<McpKeyValue> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(sep) {
            let key = k.trim();
            if !key.is_empty() {
                out.push(McpKeyValue {
                    key: key.to_string(),
                    value: v.trim().to_string(),
                });
            }
        }
    }
    out
}

/// Phase of the OpenBot 1:1 GitHub Device Activation modal (`github.com/login/device`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitHubDevicePhase {
    RequestingCode,
    CodeReady,
    Connected,
    Error,
}

/// Phase of the OpenBot 1:1 MCP OAuth 2.1 browser sign-in modal (`McpSignInDialog`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpOAuthPhase {
    Discovering,
    WaitingBrowser,
    VerifyingTools,
    Connected,
    Error,
}

/// Phase of server-brokered Slack/Discord OAuth or Telegram deep-link modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectorOAuthPhase {
    Idle,
    WaitingBrowser,
    Connected,
    Error,
}

/// Centered OpenBot 1:1 connector wizard dialog rendered over the Marketplace canvas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectorWizardModal {
    /// One-click browser OAuth 2.0 Web Application Flow (no verification code needed).
    GitHubOAuth {
        phase: ConnectorOAuthPhase,
        authorize_url: Option<String>,
        login: Option<String>,
        repo_count: usize,
        error: Option<String>,
        show_pat_fallback: bool,
    },
    /// Fallback GitHub OAuth 2.0 Device Flow (8-char code) when server Web OAuth is unavailable.
    GitHubDevice {
        phase: GitHubDevicePhase,
        user_code: String,
        verification_uri: String,
        copied: bool,
        login: Option<String>,
        repo_count: usize,
        error: Option<String>,
        show_pat_fallback: bool,
    },
    McpOAuthSignIn {
        app_id: String,
        slug: String,
        name: String,
        brand_hex: String,
        phase: McpOAuthPhase,
        authorize_url: Option<String>,
        copied_link: bool,
        show_paste_callback: bool,
        show_token_fallback: bool,
        tool_count: usize,
        error: Option<String>,
    },
    McpKeySetup {
        app_id: String,
        slug: String,
        name: String,
        brand_hex: String,
        field1_id: String,
        field1_label: String,
        field1_placeholder: String,
        field1_hint: Option<String>,
        field2_id: Option<String>,
        field2_label: Option<String>,
        field2_placeholder: Option<String>,
        docs_url: Option<String>,
        docs_label: Option<String>,
        busy: bool,
        error: Option<String>,
    },
    McpLocalSetup {
        app_id: String,
        slug: String,
        name: String,
        brand_hex: String,
        steps: Vec<String>,
        note: Option<String>,
        default_url: String,
        busy: bool,
        error: Option<String>,
    },
    SlackOAuth {
        phase: ConnectorOAuthPhase,
        server_oauth_ready: bool,
        authorize_url: Option<String>,
        show_custom_oauth: bool,
        show_token_fallback: bool,
        workspace_name: Option<String>,
        error: Option<String>,
    },
    DiscordOAuth {
        phase: ConnectorOAuthPhase,
        server_oauth_ready: bool,
        authorize_url: Option<String>,
        show_custom_oauth: bool,
        show_token_fallback: bool,
        guild_name: Option<String>,
        error: Option<String>,
    },
    TelegramLink {
        phase: ConnectorOAuthPhase,
        hosted_bot_username: Option<String>,
        link_url: Option<String>,
        place_group: bool,
        show_botfather_token: bool,
        bot_label: Option<String>,
        error: Option<String>,
    },
    WhatsAppLink {
        busy: bool,
        error: Option<String>,
    },
    VaultCli {
        connector_id: String,
        name: String,
        brand_hex: String,
        probe: Option<VaultCliProbeStatus>,
        busy: bool,
        show_token_fallback: bool,
        error: Option<String>,
    },
    XSetup {
        busy: bool,
        show_api_token: bool,
        error: Option<String>,
    },
}

/// Complete Plugins Hub state owned by `ContentHubWorkspace`.
#[derive(Debug, Clone)]
pub struct MarketplaceHubState {
    pub active_tab: MarketplaceNavTab,
    pub stack: Vec<MarketplaceRoute>,
    pub search: EditableFieldState,
    pub add_menu_open: bool,
    pub agent_source: MarketplaceSourceChoice,
    pub skill_source: MarketplaceSourceChoice,
    pub skill_sort: MarketplaceSkillSortMode,
    pub connected_apps: Vec<ConnectedAppRecord>,
    pub mcp_servers: Vec<McpServerConfig>,
    pub server_access: BTreeMap<String, Option<Vec<String>>>,
    pub bots: Vec<MarketplaceBotSummary>,
    pub personal_skills: Vec<MarketplacePersonalSkill>,
    pub added_agent_slugs: HashSet<String>,
    pub skill_picker_slug: Option<String>,
    pub setup_draft: Option<ConnectorSetupDraft>,
    pub custom_form: CustomServerFormDraft,
    pub published_custom_apps: Vec<MarketplaceAppListingDto>,
    pub server_connections: BTreeMap<String, MarketplaceConnectionDto>,
    pub live_app_install_counts: BTreeMap<String, u64>,
    pub live_agent_install_counts: BTreeMap<String, u64>,
    pub live_skill_install_counts: BTreeMap<String, u64>,
    pub server_synced: bool,
    pub server_sync_loading: bool,
    pub server_total_apps: usize,
    pub oauth_config: Option<MarketplaceOAuthConfigResponse>,
    pub wizard_modal: Option<ConnectorWizardModal>,
    pub wizard_primary: EditableFieldState,
    pub wizard_secondary: EditableFieldState,
    pub wizard_callback: EditableFieldState,
    pub github_repo_filter: EditableFieldState,
    pub vault_probes: BTreeMap<String, VaultCliProbeStatus>,
    pub connecting_app_id: Option<String>,
    pub probing_app_id: Option<String>,
    pub notice_banner: Option<String>,
    pub error_banner: Option<String>,
}

impl Default for MarketplaceHubState {
    fn default() -> Self {
        Self::new()
    }
}

impl MarketplaceHubState {
    pub fn new() -> Self {
        Self {
            active_tab: MarketplaceNavTab::Plugins,
            stack: vec![MarketplaceRoute::Browse],
            search: EditableFieldState::default(),
            add_menu_open: false,
            agent_source: MarketplaceSourceChoice::All,
            skill_source: MarketplaceSourceChoice::All,
            skill_sort: MarketplaceSkillSortMode::Installs,
            connected_apps: Vec::new(),
            mcp_servers: Vec::new(),
            server_access: BTreeMap::new(),
            bots: Vec::new(),
            personal_skills: Vec::new(),
            added_agent_slugs: HashSet::new(),
            skill_picker_slug: None,
            setup_draft: None,
            custom_form: CustomServerFormDraft::default(),
            published_custom_apps: Vec::new(),
            server_connections: BTreeMap::new(),
            live_app_install_counts: BTreeMap::new(),
            live_agent_install_counts: BTreeMap::new(),
            live_skill_install_counts: BTreeMap::new(),
            server_synced: false,
            server_sync_loading: false,
            server_total_apps: 0,
            oauth_config: None,
            wizard_modal: None,
            wizard_primary: EditableFieldState::default(),
            wizard_secondary: EditableFieldState::default(),
            wizard_callback: EditableFieldState::default(),
            github_repo_filter: EditableFieldState::default(),
            vault_probes: BTreeMap::new(),
            connecting_app_id: None,
            probing_app_id: None,
            notice_banner: None,
            error_banner: None,
        }
    }

    pub fn catalog(&self) -> &'static OpenBotCatalog {
        openbot_marketplace_catalog()
    }

    pub fn current_route(&self) -> &MarketplaceRoute {
        self.stack.last().unwrap_or(&MarketplaceRoute::Browse)
    }

    pub fn close_wizard_modal(&mut self) {
        self.wizard_modal = None;
        self.wizard_primary.clear();
        self.wizard_secondary.clear();
        self.wizard_callback.clear();
        self.wizard_primary.set_ime_preedit(None);
        self.wizard_secondary.set_ime_preedit(None);
        self.wizard_callback.set_ime_preedit(None);
    }

    pub fn github_client_id(&self) -> String {
        self.oauth_config
            .as_ref()
            .map(|c| c.github_client_id.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| DEFAULT_GITHUB_DEVICE_CLIENT_ID.to_string())
    }

    pub fn github_app_slug(&self) -> String {
        self.oauth_config
            .as_ref()
            .map(|c| c.github_app_slug.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| DEFAULT_GITHUB_APP_SLUG.to_string())
    }

    pub fn github_oauth_enabled(&self) -> bool {
        self.oauth_config
            .as_ref()
            .is_some_and(|c| c.github_oauth_enabled)
    }

    fn server_connection_is_newer(&self, app_id: &str) -> bool {
        let Some(sc) = self.server_connections.get(app_id) else {
            return false;
        };
        let Some(rec) = self.connected_record(app_id) else {
            return true;
        };
        let server_ts = sc.verified_at_ms.unwrap_or(sc.connected_at_ms);
        let local_ts = rec
            .verified_at
            .as_deref()
            .or(Some(rec.connected_at.as_str()))
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.timestamp_millis())
            .unwrap_or(0);
        server_ts >= local_ts
    }

    pub fn connector_metadata(&self, app_id: &str) -> BTreeMap<String, String> {
        let mut merged = BTreeMap::new();
        let server_newer = self.server_connection_is_newer(app_id);
        if server_newer {
            if let Some(rec) = self.connected_record(app_id) {
                for (k, v) in &rec.metadata {
                    merged.insert(k.clone(), v.clone());
                }
            }
            if let Some(sc) = self.server_connections.get(app_id) {
                for (k, v) in &sc.metadata {
                    merged.insert(k.clone(), v.clone());
                }
            }
        } else {
            if let Some(sc) = self.server_connections.get(app_id) {
                for (k, v) in &sc.metadata {
                    merged.insert(k.clone(), v.clone());
                }
            }
            if let Some(rec) = self.connected_record(app_id) {
                for (k, v) in &rec.metadata {
                    let is_empty_repos = (k == "github_repos_json"
                        && (v.trim().is_empty() || v.trim() == "[]"))
                        || (k == "github_repo_count" && v.trim() == "0");
                    if is_empty_repos
                        && merged.get(k).is_some_and(|sv| {
                            !sv.trim().is_empty() && sv.trim() != "[]" && sv.trim() != "0"
                        })
                    {
                        continue;
                    }
                    merged.insert(k.clone(), v.clone());
                }
            }
        }
        merged
    }

    pub fn github_login_for_connected(&self) -> Option<String> {
        let meta = self.connector_metadata("connector:github");
        if let Some(login) = meta.get("github_login").filter(|s| !s.trim().is_empty()) {
            return Some(login.trim().trim_start_matches('@').to_string());
        }
        self.connection_account_label("connector:github")
            .map(|s| s.trim().trim_start_matches('@').to_string())
            .filter(|s| !s.is_empty())
    }

    pub fn github_repos_for_connected(&self) -> Vec<GitHubRepoSummary> {
        let meta = self.connector_metadata("connector:github");
        meta.get("github_repos_json")
            .and_then(|raw| serde_json::from_str::<Vec<GitHubRepoSummary>>(raw).ok())
            .unwrap_or_default()
    }

    pub fn select_tab(&mut self, tab: MarketplaceNavTab) {
        self.active_tab = tab;
        self.stack = vec![MarketplaceRoute::Browse];
        self.add_menu_open = false;
        self.skill_picker_slug = None;
        self.setup_draft = None;
        self.close_wizard_modal();
        self.error_banner = None;
    }

    pub fn push_route(&mut self, route: MarketplaceRoute) {
        self.stack.push(route);
        self.add_menu_open = false;
        self.skill_picker_slug = None;
        self.error_banner = None;
    }

    pub fn back_to(&mut self, index: usize) {
        let keep = (index + 1).max(1).min(self.stack.len());
        self.stack.truncate(keep);
        self.add_menu_open = false;
        self.skill_picker_slug = None;
        self.error_banner = None;
    }

    pub fn pop_route(&mut self) -> bool {
        if self.stack.len() > 1 {
            self.stack.pop();
            self.add_menu_open = false;
            self.skill_picker_slug = None;
            self.error_banner = None;
            true
        } else {
            false
        }
    }

    pub fn has_any_preedit(&self) -> bool {
        self.search.ime_preedit.is_some()
            || self.wizard_primary.ime_preedit.is_some()
            || self.wizard_secondary.ime_preedit.is_some()
            || self.wizard_callback.ime_preedit.is_some()
            || self.github_repo_filter.ime_preedit.is_some()
            || self.setup_draft.as_ref().is_some_and(|d| {
                d.primary.ime_preedit.is_some()
                    || d.secondary.ime_preedit.is_some()
                    || d.extra.iter().any(|(_, f)| f.ime_preedit.is_some())
            })
            || self.custom_form.name.ime_preedit.is_some()
            || self.custom_form.tagline.ime_preedit.is_some()
            || self.custom_form.command.ime_preedit.is_some()
            || self.custom_form.args.ime_preedit.is_some()
            || self.custom_form.env_lines.ime_preedit.is_some()
            || self.custom_form.working_dir.ime_preedit.is_some()
            || self.custom_form.url.ime_preedit.is_some()
            || self.custom_form.header_lines.ime_preedit.is_some()
    }

    pub fn clear_all_preedits(&mut self) {
        self.search.set_ime_preedit(None);
        self.wizard_primary.set_ime_preedit(None);
        self.wizard_secondary.set_ime_preedit(None);
        self.wizard_callback.set_ime_preedit(None);
        self.github_repo_filter.set_ime_preedit(None);
        if let Some(ref mut d) = self.setup_draft {
            d.primary.set_ime_preedit(None);
            d.secondary.set_ime_preedit(None);
            for (_, f) in &mut d.extra {
                f.set_ime_preedit(None);
            }
        }
        self.custom_form.clear_all_preedits();
    }

    /// Strict real verification check: returns `true` ONLY when an app's effective authoritative
    /// status is `"connected"` (never for `needs_reauth`, `needs_sign_in`, `expired`, or `error`).
    pub fn is_app_connected(&self, app_id: &str) -> bool {
        if let Some(custom_id) = app_id.strip_prefix("custom:") {
            return self
                .mcp_servers
                .iter()
                .any(|s| s.id == custom_id && s.enabled);
        }
        self.connection_status(app_id)
            .is_some_and(|st| st.eq_ignore_ascii_case("connected"))
    }

    pub fn connection_status(&self, app_id: &str) -> Option<&str> {
        let local = self.connected_record(app_id);
        let server = self.server_connections.get(app_id);
        match (local, server) {
            (Some(rec), Some(sc)) => {
                // If either side explicitly recorded `needs_reauth`, `needs_sign_in`, or `error`
                // and is at least as fresh (or the other is stale), surface that issue clearly.
                let local_unhealthy = !rec.status.eq_ignore_ascii_case("connected");
                let server_unhealthy = !sc.status.eq_ignore_ascii_case("connected");
                if self.server_connection_is_newer(app_id) {
                    if server_unhealthy || !local_unhealthy {
                        Some(sc.status.as_str())
                    } else {
                        Some(rec.status.as_str())
                    }
                } else if local_unhealthy || !server_unhealthy {
                    Some(rec.status.as_str())
                } else {
                    Some(sc.status.as_str())
                }
            }
            (Some(rec), None) => Some(rec.status.as_str()),
            (None, Some(sc)) => Some(sc.status.as_str()),
            (None, None) => None,
        }
    }

    pub fn connection_last_error(&self, app_id: &str) -> Option<&str> {
        if self.server_connection_is_newer(app_id) {
            return self
                .server_connections
                .get(app_id)
                .and_then(|c| c.last_error.as_deref())
                .or_else(|| {
                    self.connected_record(app_id)
                        .and_then(|r| r.last_error.as_deref())
                });
        }
        self.connected_record(app_id)
            .and_then(|r| r.last_error.as_deref())
            .or_else(|| {
                self.server_connections
                    .get(app_id)
                    .and_then(|c| c.last_error.as_deref())
            })
    }

    pub fn connection_account_label(&self, app_id: &str) -> Option<&str> {
        if self.server_connection_is_newer(app_id) {
            return self
                .server_connections
                .get(app_id)
                .and_then(|c| c.account_label.as_deref())
                .or_else(|| {
                    self.connected_record(app_id)
                        .and_then(|r| r.account_label.as_deref())
                });
        }
        self.connected_record(app_id)
            .and_then(|r| r.account_label.as_deref())
            .or_else(|| {
                self.server_connections
                    .get(app_id)
                    .and_then(|c| c.account_label.as_deref())
            })
    }

    pub fn discovered_tools_for_app(&self, app_id: &str) -> Vec<MarketplaceToolSchemaDto> {
        if let Some(sc) = self.server_connections.get(app_id) {
            if !sc.discovered_tools.is_empty() {
                return sc.discovered_tools.clone();
            }
        }
        if let Some(rec) = self.connected_record(app_id) {
            if !rec.discovered_tools.is_empty() {
                return rec
                    .discovered_tools
                    .iter()
                    .map(|t| MarketplaceToolSchemaDto {
                        name: t.name.clone(),
                        description: t.description.clone(),
                        input_schema: t.input_schema.clone(),
                    })
                    .collect();
            }
        }
        Vec::new()
    }

    pub fn app_install_count(&self, app_id: &str) -> u64 {
        self.live_app_install_counts
            .get(app_id)
            .copied()
            .unwrap_or(0)
    }

    pub fn skill_install_count(&self, slug: &str) -> u64 {
        self.live_skill_install_counts
            .get(slug)
            .copied()
            .unwrap_or(0)
    }

    pub fn connected_record(&self, app_id: &str) -> Option<&ConnectedAppRecord> {
        self.connected_apps.iter().find(|r| r.app_id == app_id)
    }

    pub fn linked_mcp_server_id(&self, app_id: &str) -> Option<String> {
        if let Some(custom_id) = app_id.strip_prefix("custom:") {
            return Some(custom_id.to_string());
        }
        self.connected_record(app_id)
            .and_then(|r| r.mcp_server_id.clone())
    }

    /// Returns all apps across native connectors (9), OpenBot plugins (257), real server-published
    /// team/community connectors, and local custom MCP servers (excluding servers already owned by
    /// a connected connector or plugin).
    pub fn all_apps(&self) -> Vec<MarketplaceAppEntry> {
        let cat = self.catalog();
        let managed_server_ids: HashSet<&str> = self
            .connected_apps
            .iter()
            .filter_map(|r| r.mcp_server_id.as_deref())
            .collect();
        let mut seen_ids: HashSet<String> = HashSet::with_capacity(
            cat.connectors.len() + cat.plugins.len() + self.published_custom_apps.len(),
        );

        let mut out = Vec::with_capacity(
            cat.connectors.len()
                + cat.plugins.len()
                + self.published_custom_apps.len()
                + self.mcp_servers.len(),
        );
        for c in &cat.connectors {
            seen_ids.insert(c.id.clone());
            out.push(MarketplaceAppEntry::Connector(c));
        }
        for p in &cat.plugins {
            seen_ids.insert(p.id.clone());
            out.push(MarketplaceAppEntry::Plugin(p));
        }
        for published in &self.published_custom_apps {
            if seen_ids.insert(published.app_id.clone()) {
                out.push(MarketplaceAppEntry::Published(published.clone()));
            }
        }
        for srv in &self.mcp_servers {
            if !managed_server_ids.contains(srv.id.as_str()) {
                out.push(MarketplaceAppEntry::Custom(srv.clone()));
            }
        }
        out
    }

    pub fn find_app(&self, app_id: &str) -> Option<MarketplaceAppEntry> {
        self.all_apps().into_iter().find(|a| a.id() == app_id)
    }

    /// Returns connected apps & custom MCP servers surfaced under `你的应用` (`Your apps`) in sidebar.
    pub fn your_connected_apps(&self) -> Vec<MarketplaceAppEntry> {
        self.all_apps()
            .into_iter()
            .filter(|a| match a {
                MarketplaceAppEntry::Custom(_) => true,
                other => self.is_app_connected(&other.id()),
            })
            .collect()
    }

    pub fn filtered_apps(&self, lang: &str) -> Vec<MarketplaceAppEntry> {
        let q = self.search.text.trim().to_lowercase();
        self.all_apps()
            .into_iter()
            .filter(|app| {
                if q.is_empty() {
                    return true;
                }
                app.name().to_lowercase().contains(&q)
                    || app.localized_tagline(lang).to_lowercase().contains(&q)
                    || app.category().to_lowercase().contains(&q)
                    || category_localized_label(app.category(), lang)
                        .to_lowercase()
                        .contains(&q)
            })
            .collect()
    }

    /// Groups apps by OpenBot's canonical `SKILL_CATEGORIES` order.
    pub fn grouped_apps(&self, lang: &str) -> Vec<(&'static str, Vec<MarketplaceAppEntry>)> {
        let apps = self.filtered_apps(lang);
        let mut groups = Vec::new();
        for &cat in &SKILL_CATEGORIES {
            let bucket: Vec<MarketplaceAppEntry> = apps
                .iter()
                .filter(|a| a.category().eq_ignore_ascii_case(cat))
                .cloned()
                .collect();
            if !bucket.is_empty() {
                groups.push((cat, bucket));
            }
        }
        groups
    }

    /// Returns MCP plugin integrations (`Plugin`, `Published`, `Custom`) filtered by search query.
    pub fn filtered_plugin_integrations(&self, lang: &str) -> Vec<MarketplaceAppEntry> {
        self.filtered_apps(lang)
            .into_iter()
            .filter(|entry| !matches!(entry, MarketplaceAppEntry::Connector(_)))
            .collect()
    }

    /// Returns first-party app connectors (`Connector`) filtered by search query.
    pub fn filtered_app_connectors(&self, lang: &str) -> Vec<MarketplaceAppEntry> {
        self.filtered_apps(lang)
            .into_iter()
            .filter(|entry| matches!(entry, MarketplaceAppEntry::Connector(_)))
            .collect()
    }

    /// Returns synced user/official assistant bots filtered by search query.
    pub fn filtered_bots(&self) -> Vec<&MarketplaceBotSummary> {
        let q = self.search.text.trim().to_lowercase();
        self.bots
            .iter()
            .filter(|b| {
                q.is_empty()
                    || b.name.to_lowercase().contains(&q)
                    || b.title.to_lowercase().contains(&q)
                    || b.username
                        .as_deref()
                        .is_some_and(|u| u.to_lowercase().contains(&q))
            })
            .collect()
    }

    /// Returns synced personal skills filtered by search query.
    pub fn filtered_personal_skills(&self) -> Vec<&MarketplacePersonalSkill> {
        let q = self.search.text.trim().to_lowercase();
        self.personal_skills
            .iter()
            .filter(|s| {
                q.is_empty()
                    || s.name.to_lowercase().contains(&q)
                    || s.description.to_lowercase().contains(&q)
                    || s.category.to_lowercase().contains(&q)
            })
            .collect()
    }

    pub fn filtered_agents(&self) -> Vec<&'static OpenBotAgentCatalogItem> {
        let q = self.search.text.trim().to_lowercase();
        self.catalog()
            .agents
            .iter()
            .filter(|a| match self.agent_source {
                MarketplaceSourceChoice::All => true,
                MarketplaceSourceChoice::Verified => a.verified,
                MarketplaceSourceChoice::Public => !a.verified,
            })
            .filter(|a| {
                q.is_empty()
                    || a.name.to_lowercase().contains(&q)
                    || a.title.to_lowercase().contains(&q)
                    || a.description.to_lowercase().contains(&q)
                    || a.category.to_lowercase().contains(&q)
            })
            .collect()
    }

    pub fn is_agent_added(&self, agent: &OpenBotAgentCatalogItem) -> bool {
        if self.added_agent_slugs.contains(&agent.slug) {
            return true;
        }
        let target_name = agent.name.trim().to_lowercase();
        self.bots.iter().any(|b| {
            b.name.trim().to_lowercase() == target_name
                || b.title.contains(&format!("marketplace:{}", agent.slug))
        })
    }

    pub fn filtered_skills(&self) -> Vec<&'static OpenBotSkillCatalogItem> {
        let q = self.search.text.trim().to_lowercase();
        let mut list: Vec<&'static OpenBotSkillCatalogItem> = self
            .catalog()
            .skills
            .iter()
            .filter(|s| match self.skill_source {
                MarketplaceSourceChoice::All => true,
                MarketplaceSourceChoice::Verified => s.verified,
                MarketplaceSourceChoice::Public => !s.verified,
            })
            .filter(|s| {
                q.is_empty()
                    || s.name.to_lowercase().contains(&q)
                    || s.slug.to_lowercase().contains(&q)
                    || s.description.to_lowercase().contains(&q)
                    || s.category.to_lowercase().contains(&q)
            })
            .collect();
        match self.skill_sort {
            MarketplaceSkillSortMode::Installs => {
                list.sort_by(|a, b| {
                    self.skill_install_count(&b.slug)
                        .cmp(&self.skill_install_count(&a.slug))
                        .then_with(|| a.name.cmp(&b.name))
                });
            }
            MarketplaceSkillSortMode::Updated => {
                list.sort_by(|a, b| {
                    b.version.cmp(&a.version).then_with(|| {
                        self.skill_install_count(&b.slug)
                            .cmp(&self.skill_install_count(&a.slug))
                    })
                });
            }
            MarketplaceSkillSortMode::Name => {
                list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
            }
        }
        list
    }

    pub fn agents_with_skill(&self, slug: &str) -> Vec<&MarketplaceBotSummary> {
        self.bots
            .iter()
            .filter(|b| {
                b.installed_skill_slugs
                    .iter()
                    .any(|s| s.eq_ignore_ascii_case(slug))
            })
            .collect()
    }

    pub fn open_setup_for_app(&mut self, app_id: &str) {
        let Some(app) = self.find_app(app_id) else {
            return;
        };
        let existing = self.connected_record(app_id).cloned();
        let mut draft = ConnectorSetupDraft {
            app_id: app_id.to_string(),
            ..Default::default()
        };
        match app {
            MarketplaceAppEntry::Connector(c) => {
                if let Some(ref rec) = existing {
                    if let Some(ref lbl) = rec.account_label {
                        draft.primary = EditableFieldState::with_text(lbl);
                    }
                } else {
                    draft.primary = EditableFieldState::default();
                }
                if c.setup_kind == "vault" {
                    if let Some(ref rec) = existing {
                        if let Some(v) = rec.metadata.get("vault") {
                            draft.secondary = EditableFieldState::with_text(v);
                        }
                    }
                }
            }
            MarketplaceAppEntry::Plugin(p) => {
                if p.auth_kind == "local" {
                    let default_url = existing
                        .as_ref()
                        .and_then(|r| r.endpoint.clone().or_else(|| r.account_label.clone()))
                        .or_else(|| p.url.clone())
                        .unwrap_or_default();
                    draft.primary = EditableFieldState::with_text(default_url);
                } else if !p.auth_fields.is_empty() {
                    for (idx, field) in p.auth_fields.iter().enumerate() {
                        if idx == 0 {
                            draft.primary = EditableFieldState::default();
                        } else if idx == 1 {
                            draft.secondary = EditableFieldState::default();
                        } else {
                            draft
                                .extra
                                .push((field.id.clone(), EditableFieldState::default()));
                        }
                    }
                }
            }
            MarketplaceAppEntry::Published(a) => {
                if a.auth_kind == "local" {
                    let default_url = existing
                        .as_ref()
                        .and_then(|r| r.endpoint.clone().or_else(|| r.account_label.clone()))
                        .or_else(|| a.url.clone())
                        .unwrap_or_default();
                    draft.primary = EditableFieldState::with_text(default_url);
                } else {
                    draft.primary = EditableFieldState::default();
                }
            }
            MarketplaceAppEntry::Custom(_) => {}
        }
        self.setup_draft = Some(draft);
    }
}

/// Canonical localized label for each of the 8 OpenBot Marketplace categories.
pub fn category_localized_label(category: &str, lang: &str) -> &'static str {
    match category.trim().to_ascii_lowercase().as_str() {
        "productivity" => tr_str(lang, "效率", "Productivity"),
        "documents" => tr_str(lang, "文档", "Documents"),
        "design" => tr_str(lang, "设计", "Design"),
        "research" => tr_str(lang, "研究", "Research"),
        "data-analytics" => tr_str(lang, "数据与分析", "Data & Analytics"),
        "automation" => tr_str(lang, "自动化", "Automation"),
        "coding" => tr_str(lang, "编程", "Coding"),
        _ => tr_str(lang, "其他", "Other"),
    }
}
