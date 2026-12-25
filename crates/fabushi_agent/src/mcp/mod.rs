pub mod permission_dock;
pub mod registry;

use std::sync::Arc;

pub use crate::opencode::mcp_bridge::{
    DesktopBridgeAction, DesktopMcpBridge, McpBridgeError, McpCall, ReverseMcpBridge,
    ReverseMcpBridge as McpRuntimeBridge, ReverseMcpResult, ReverseMcpToolSpec,
};
pub use permission_dock::{ToolPermissionDock, ToolPermissionRequest};
pub use registry::{
    CatalogPlugin, CatalogSkill, ConnectedIntegrationSummary, CoordinatorMcpLifecycleRelay,
    McpRegistry, McpServerSummary, McpToolDefinition, McpToolHandler, RoutedMcpBackend,
    RoutedMcpHttpOutcome, RoutedMcpProtocolBridge, RoutedTool, RoutedToolCall, ToolRiskLevel,
};

/// Registers all tools exposed by a [`ReverseMcpBridge`] (`open_file`, `open_diff`,
/// `open_terminal`, and confined `browser_*` tools) into an [`McpRegistry`] with live
/// handlers delegating straight to [`ReverseMcpBridge::invoke`].
///
/// Existing tools already registered under the same name are preserved so built-in
/// or explicitly configured MCP servers are never clobbered.
pub fn register_reverse_mcp_bridge_tools(
    registry: &mut McpRegistry,
    bridge: Arc<ReverseMcpBridge>,
) -> usize {
    let specs = bridge.tool_specs();
    let mut registered_names = Vec::new();
    for spec in specs {
        if registry.get(&spec.name).is_some() {
            continue;
        }
        let tool_name = spec.name.clone();
        let risk = if spec.requires_browser_grant {
            ToolRiskLevel::High
        } else {
            ToolRiskLevel::ReadOnly
        };
        let schema_json = serde_json::to_string(&spec.input_schema)
            .unwrap_or_else(|_| r#"{"type":"object","properties":{}}"#.to_string());
        let def = McpToolDefinition::new(tool_name.clone(), spec.description, schema_json, risk)
            .with_server_id("fabushi_desktop_bridge");
        let bridge_ref = Arc::clone(&bridge);
        let name_for_cb = tool_name.clone();
        let handler: McpToolHandler = Arc::new(move |args| {
            let call = McpCall {
                call_id: format!("mcp_{}", uuid::Uuid::new_v4().simple()),
                tool: name_for_cb.clone(),
                arguments: args,
            };
            bridge_ref
                .invoke(call)
                .map_err(|e| e.to_string())
                .and_then(|res| serde_json::to_value(res).map_err(|e| e.to_string()))
        });
        registry.register_with_handler(def, handler);
        registered_names.push(tool_name);
    }

    if !registered_names.is_empty() {
        registry.upsert_integration(ConnectedIntegrationSummary {
            app_id: "fabushi_desktop_bridge".to_string(),
            name: "Fabushi Desktop MCP Bridge".to_string(),
            provider: "fabushi".to_string(),
            kind: "reverse_mcp".to_string(),
            status: "connected".to_string(),
            account_label: Some("local_workspace".to_string()),
            endpoint: None,
            transport: "in_process".to_string(),
            tool_names: registered_names.clone(),
            detail_summary: Some(format!(
                "Confined desktop IDE & browser bridge ({} tools)",
                registered_names.len()
            )),
            updated_at_ms: chrono::Utc::now().timestamp_millis(),
            health_state: "healthy".to_string(),
            error_code: None,
            last_error: None,
            requires_reauth: false,
            recovery_hint: None,
        });
    }

    registered_names.len()
}
