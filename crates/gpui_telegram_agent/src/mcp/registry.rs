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

/// Non-secret runtime metadata describing a live connected external integration or MCP server
/// (e.g. GitHub, Slack, Discord, or an MCP plugin) bridged into `McpRegistry`.
///
/// Exposed to `manage_connections(action="list")`, `mcp_list_tools`, and Tier-3 runtime prompt
/// context so every local & cloud bot immediately sees active integrations without leaking secrets.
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
}

impl ConnectedIntegrationSummary {
    /// Formats a concise one-line prompt summary (strictly non-secret) for Tier-3 runtime context.
    pub fn render_prompt_line(&self) -> String {
        let mut parts = Vec::new();
        if let Some(acct) = self.account_label.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            parts.push(acct.to_string());
        }
        if let Some(detail) = self.detail_summary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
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
        if parts.is_empty() {
            format!("{} ({})", self.name, self.status)
        } else {
            format!("{} ({}; {})", self.name, self.status, parts.join("; "))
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
        self.integrations.get(q).or_else(|| {
            self.integrations.values().find(|item| {
                item.app_id.eq_ignore_ascii_case(q)
                    || item.provider.eq_ignore_ascii_case(q)
                    || item.name.eq_ignore_ascii_case(q)
            })
        })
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
