use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;

pub use mahayana_host_runtime::extensions::mcp::coordinator_relay::CoordinatorMcpLifecycleRelay;
pub use mahayana_host_runtime::extensions::mcp::mcp_service::{
    CatalogPlugin, CatalogSkill, McpServerSummary,
};
pub use mahayana_node_agent_coordinator::routed_mcp_bridge::{
    RoutedMcpBackend, RoutedMcpHttpOutcome, RoutedMcpProtocolBridge, RoutedTool, RoutedToolCall,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolRiskLevel {
    ReadOnly,
    Low,
    Medium,
    High,
    CriticalDestructive,
}

impl ToolRiskLevel {
    pub const CRITICAL: Self = Self::CriticalDestructive;

    pub fn is_sensitive(&self) -> bool {
        matches!(self, Self::Medium | Self::High | Self::CriticalDestructive)
    }

    pub fn requires_explicit_confirmation(&self) -> bool {
        matches!(self, Self::High | Self::CriticalDestructive)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema_json: String,
    pub requires_approval: bool,
    pub risk_level: ToolRiskLevel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
}

impl McpToolDefinition {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema_json: impl Into<String>,
        risk_level: ToolRiskLevel,
    ) -> Self {
        let requires_approval = risk_level.requires_explicit_confirmation();
        Self {
            name: name.into(),
            description: description.into(),
            input_schema_json: input_schema_json.into(),
            requires_approval,
            risk_level,
            server_id: None,
        }
    }

    pub fn with_server_id(mut self, server_id: impl Into<String>) -> Self {
        self.server_id = Some(server_id.into());
        self
    }
}

fn default_integration_health_state() -> String {
    "healthy".to_string()
}

/// Non-secret runtime metadata describing a live external integration or MCP server
/// (e.g. GitHub, Slack, Discord, or an MCP plugin) bridged into `McpRegistry`,
/// including real-time health & re-authentication diagnostics.
///
/// Exposed to `manage_connections(action="list"|"diagnose"|"test")`, `mcp_list_tools`, and Tier-3
/// runtime prompt context so every local & cloud bot immediately sees both healthy integrations
/// and connector issues without leaking secrets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectedIntegrationSummary {
    pub app_id: String,
    pub name: String,
    pub provider: String,
    pub kind: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub transport: String,
    #[serde(default)]
    pub tool_names: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_summary: Option<String>,
    #[serde(default)]
    pub updated_at_ms: i64,
    #[serde(default = "default_integration_health_state")]
    pub health_state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub requires_reauth: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_hint: Option<String>,
}

impl ConnectedIntegrationSummary {
    /// Derives `(health_state, requires_reauth)` from a persisted connector `status` and optional
    /// `last_error` string so desktop and server bridges compute identical health semantics.
    pub fn derive_health(status: &str, last_error: Option<&str>) -> (String, bool) {
        let st = status.trim().to_ascii_lowercase();
        let err_lower = last_error
            .map(str::trim)
            .unwrap_or("")
            .to_ascii_lowercase();
        let err_looks_401 = err_lower.contains("401")
            || err_lower.contains("bad credentials")
            || err_lower.contains("unauthorized")
            || err_lower.contains("invalid_grant")
            || err_lower.contains("expired")
            || err_lower.contains("invalid_auth")
            || err_lower.contains("访问令牌缺失");
        match st.as_str() {
            "needs_reauth" | "expired" | "reauth_required" => ("needs_reauth".to_string(), true),
            "needs_sign_in" | "needs_key" | "disconnected" => ("needs_sign_in".to_string(), true),
            "needs_scope" => ("needs_scope".to_string(), true),
            "connected" | "ready" => {
                if err_looks_401 {
                    ("needs_reauth".to_string(), true)
                } else {
                    ("healthy".to_string(), false)
                }
            }
            _ => {
                if err_looks_401 {
                    ("needs_reauth".to_string(), true)
                } else {
                    ("error".to_string(), false)
                }
            }
        }
    }

    pub fn is_healthy(&self) -> bool {
        self.status.eq_ignore_ascii_case("connected")
            && !self.requires_reauth
            && (self.health_state.is_empty() || self.health_state.eq_ignore_ascii_case("healthy"))
            && self
                .last_error
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
    }

    pub fn has_issue(&self) -> bool {
        !self.is_healthy()
    }

    /// Formats a concise one-line prompt summary (strictly non-secret) for Tier-3 runtime context.
    pub fn render_prompt_line(&self) -> String {
        let mut parts = Vec::new();
        if let Some(acct) = self
            .account_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parts.push(acct.to_string());
        }
        if self.has_issue() {
            let state = if self.health_state.trim().is_empty() {
                self.status.as_str()
            } else {
                self.health_state.as_str()
            };
            let code_tag = self
                .error_code
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|c| format!("/{c}"))
                .unwrap_or_default();
            let err_brief = self
                .last_error
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("authorization or connection check required");
            let hint_suffix = self
                .recovery_hint
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|h| format!(" — {h}"))
                .unwrap_or_default();
            parts.push(format!("ISSUE[{state}{code_tag}]: {err_brief}{hint_suffix}"));
        } else if let Some(detail) = self
            .detail_summary
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parts.push(detail.to_string());
        }
        if !self.tool_names.is_empty() {
            let preview: Vec<&str> = self.tool_names.iter().take(6).map(String::as_str).collect();
            let suffix = if self.tool_names.len() > 6 {
                format!(", … +{} more", self.tool_names.len() - 6)
            } else {
                String::new()
            };
            parts.push(format!(
                "{} tools: {}{}",
                self.tool_names.len(),
                preview.join(", "),
                suffix
            ));
        }
        let status_label = if self.has_issue() && !self.health_state.trim().is_empty() {
            self.health_state.as_str()
        } else {
            self.status.as_str()
        };
        if parts.is_empty() {
            format!("{} ({})", self.name, status_label)
        } else {
            format!("{} ({}; {})", self.name, status_label, parts.join("; "))
        }
    }
}

pub type McpToolHandler =
    Arc<dyn Fn(Value) -> std::result::Result<Value, String> + Send + Sync>;

pub struct McpRegistry {
    pub tools: HashMap<String, McpToolDefinition>,
    bridge: RoutedMcpProtocolBridge,
    relay: Option<Arc<CoordinatorMcpLifecycleRelay>>,
    handlers: HashMap<String, McpToolHandler>,
    integrations: HashMap<String, ConnectedIntegrationSummary>,
}

impl std::fmt::Debug for McpRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpRegistry")
            .field("tools", &self.tools)
            .field("bridge", &self.bridge)
            .field("relay", &self.relay.is_some())
            .field("handlers", &self.handlers.len())
            .field("integrations", &self.integrations.len())
            .finish()
    }
}

impl Default for McpRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl McpRegistry {
    pub fn new() -> Self {
        Self {
            tools: HashMap::new(),
            bridge: RoutedMcpProtocolBridge::new(),
            relay: None,
            handlers: HashMap::new(),
            integrations: HashMap::new(),
        }
    }

    pub fn with_relay(relay: Arc<CoordinatorMcpLifecycleRelay>) -> Self {
        Self {
            tools: HashMap::new(),
            bridge: RoutedMcpProtocolBridge::new(),
            relay: Some(relay),
            handlers: HashMap::new(),
            integrations: HashMap::new(),
        }
    }

    pub fn register(&mut self, tool: McpToolDefinition) {
        self.tools.insert(tool.name.clone(), tool);
    }

    pub fn register_with_handler(&mut self, tool: McpToolDefinition, handler: McpToolHandler) {
        self.handlers.insert(tool.name.clone(), handler);
        self.tools.insert(tool.name.clone(), tool);
    }

    pub fn register_handler(&mut self, name: impl Into<String>, handler: McpToolHandler) {
        self.handlers.insert(name.into(), handler);
    }

    /// Resolves a cloned tool definition, optional local handler, and optional relay so callers
    /// can drop the `RwLock` read guard BEFORE executing blocking/network MCP calls.
    pub fn resolve_tool_execution(
        &self,
        name: &str,
    ) -> Option<(
        McpToolDefinition,
        Option<McpToolHandler>,
        Option<Arc<CoordinatorMcpLifecycleRelay>>,
    )> {
        let def = self.tools.get(name)?.clone();
        let handler = self.handlers.get(name).cloned();
        let relay = self.relay.clone();
        Some((def, handler, relay))
    }

    pub fn execute_tool(&self, name: &str, args: Value) -> std::result::Result<Value, String> {
        if let Some(handler) = self.handlers.get(name) {
            return handler(args);
        }
        let Some(def) = self.tools.get(name) else {
            return Err(format!("MCP tool '{name}' is not registered"));
        };
        if let Some(relay) = &self.relay {
            return relay
                .request(
                    "mcp.callTool",
                    serde_json::json!({
                        "name": name,
                        "arguments": args,
                        "serverId": def.server_id,
                    }),
                )
                .map_err(|err| format!("MCP relay error calling '{name}': {err:?}"));
        }
        Err(format!(
            "MCP tool '{name}' has no registered local handler or active host relay"
        ))
    }

    pub fn register_routed_tool(
        &mut self,
        routed_tool: RoutedTool,
        requires_approval: bool,
        risk_level: ToolRiskLevel,
        server_id: Option<String>,
    ) {
        let name = routed_tool.name.clone();
        let description = routed_tool.description.clone().unwrap_or_default();
        let input_schema_json = routed_tool
            .input_schema
            .as_ref()
            .map(|s| s.to_string())
            .unwrap_or_else(|| "{}".to_string());

        let def = McpToolDefinition {
            name: name.clone(),
            description,
            input_schema_json,
            requires_approval,
            risk_level,
            server_id,
        };
        self.tools.insert(name, def);
    }

    pub fn get(&self, name: &str) -> Option<&McpToolDefinition> {
        self.tools.get(name)
    }

    pub fn list_tools(&self) -> Vec<McpToolDefinition> {
        let mut list: Vec<McpToolDefinition> = self.tools.values().cloned().collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }

    pub fn remove(&mut self, name: &str) -> Option<McpToolDefinition> {
        self.handlers.remove(name);
        self.tools.remove(name)
    }

    pub fn remove_by_server_id(&mut self, server_id: &str) -> usize {
        let to_remove: Vec<String> = self
            .tools
            .iter()
            .filter_map(|(name, def)| {
                (def.server_id.as_deref() == Some(server_id)).then(|| name.clone())
            })
            .collect();
        let count = to_remove.len();
        for name in to_remove {
            self.tools.remove(&name);
            self.handlers.remove(&name);
        }
        count
    }

    pub fn clear_tools_and_integrations(&mut self) {
        self.tools.clear();
        self.handlers.clear();
        self.integrations.clear();
    }

    pub fn upsert_integration(&mut self, summary: ConnectedIntegrationSummary) {
        self.integrations.insert(summary.app_id.clone(), summary);
    }

    pub fn remove_integration(&mut self, app_id: &str) -> Option<ConnectedIntegrationSummary> {
        self.integrations.remove(app_id)
    }

    pub fn replace_integrations(&mut self, items: Vec<ConnectedIntegrationSummary>) {
        self.integrations.clear();
        for item in items {
            self.integrations.insert(item.app_id.clone(), item);
        }
    }

    pub fn list_integrations(&self) -> Vec<ConnectedIntegrationSummary> {
        let mut list: Vec<ConnectedIntegrationSummary> = self.integrations.values().cloned().collect();
        list.sort_by(|a, b| a.provider.cmp(&b.provider).then_with(|| a.app_id.cmp(&b.app_id)));
        list
    }

    pub fn get_integration(&self, query: &str) -> Option<&ConnectedIntegrationSummary> {
        let q = query.trim();
        let stripped = q.strip_prefix("connector:").unwrap_or(q);
        self.integrations.get(q).or_else(|| {
            self.integrations.values().find(|item| {
                item.app_id.eq_ignore_ascii_case(q)
                    || item.app_id.eq_ignore_ascii_case(&format!("connector:{stripped}"))
                    || item.provider.eq_ignore_ascii_case(q)
                    || item.provider.eq_ignore_ascii_case(stripped)
                    || item.name.eq_ignore_ascii_case(q)
            })
        })
    }

    pub fn find_integration_by_tool(&self, tool_name: &str) -> Option<ConnectedIntegrationSummary> {
        let needle = tool_name.trim();
        if needle.is_empty() {
            return None;
        }
        if let Some(found) = self.integrations.values().find(|item| {
            item.tool_names
                .iter()
                .any(|t| t.eq_ignore_ascii_case(needle))
        }) {
            return Some(found.clone());
        }
        if let Some(prefix) = needle.split('_').next() {
            if let Some(found) = self.get_integration(prefix) {
                return Some(found.clone());
            }
        }
        None
    }

    pub fn list_unhealthy_integrations(&self) -> Vec<ConnectedIntegrationSummary> {
        let mut list: Vec<ConnectedIntegrationSummary> = self
            .integrations
            .values()
            .filter(|item| item.has_issue())
            .cloned()
            .collect();
        list.sort_by(|a, b| a.provider.cmp(&b.provider).then_with(|| a.app_id.cmp(&b.app_id)));
        list
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_integration_issue(
        &mut self,
        query: &str,
        status: &str,
        health_state: &str,
        error_code: Option<String>,
        last_error: Option<String>,
        requires_reauth: bool,
        recovery_hint: Option<String>,
    ) -> Option<ConnectedIntegrationSummary> {
        let key = self.get_integration(query).map(|i| i.app_id.clone())?;
        let item = self.integrations.get_mut(&key)?;
        if !status.trim().is_empty() {
            item.status = status.trim().to_string();
        }
        item.health_state = health_state.trim().to_string();
        item.error_code = error_code;
        item.last_error = last_error;
        item.requires_reauth = requires_reauth;
        item.recovery_hint = recovery_hint;
        item.updated_at_ms = chrono::Utc::now().timestamp_millis();
        Some(item.clone())
    }

    pub fn mark_integration_healthy(&mut self, query: &str) -> Option<ConnectedIntegrationSummary> {
        let key = self.get_integration(query).map(|i| i.app_id.clone())?;
        let item = self.integrations.get_mut(&key)?;
        item.status = "connected".to_string();
        item.health_state = "healthy".to_string();
        item.error_code = None;
        item.last_error = None;
        item.requires_reauth = false;
        item.recovery_hint = None;
        item.updated_at_ms = chrono::Utc::now().timestamp_millis();
        Some(item.clone())
    }

    pub fn bridge(&mut self) -> &mut RoutedMcpProtocolBridge {
        &mut self.bridge
    }

    pub fn bridge_ref(&self) -> &RoutedMcpProtocolBridge {
        &self.bridge
    }

    pub fn relay(&self) -> Option<&Arc<CoordinatorMcpLifecycleRelay>> {
        self.relay.as_ref()
    }

    pub fn set_relay(&mut self, relay: Arc<CoordinatorMcpLifecycleRelay>) {
        self.relay = Some(relay);
    }
}
