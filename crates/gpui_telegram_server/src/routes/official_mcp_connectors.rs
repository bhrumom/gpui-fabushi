//! Account-scoped Marketplace MCP Connector aggregator for Fabushi Official MCP (`/mcp`).
//!
//! Exposes every connected cloud/HTTP MCP connector already linked to the authenticated user's
//! Fabushi account (e.g. GitHub, Slack, Discord, Telegram, WhatsApp, X, Linear, Notion, and
//! custom Streamable HTTP MCP plugins) directly through the single Official MCP endpoint with:
//! - strict per-user tenant isolation (reads `marketplace_user_connections` scoped by `user_id`),
//! - OAuth 2.1 scope (`connectors:read` / `connectors:use`) and connector allowlist enforcement,
//! - deterministic collision-free MCP tool naming (`<= 64` chars, `[a-zA-Z0-9_-]`),
//! - zero credential leakage in discovery/inventory/errors.

use crate::db::mcp_oauth_store::{McpVerifiedAccessToken, sha256_hex};
use crate::routes::marketplace::{
    connector_id_for_connection, effective_tools_for_connection, is_remote_executable_connector,
};
use crate::routes::marketplace_support::redact_secrets;
use crate::server::AppState;
use gpui_telegram_agent::mcp::ConnectedIntegrationSummary;
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::marketplace::MarketplaceConnectionDto;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

const MAX_MCP_TOOL_NAME_LEN: usize = 64;

#[derive(Debug, Clone)]
pub struct ExposedConnectorTool {
    pub exposed_name: String,
    pub upstream_name: String,
    pub app_id: String,
    pub connector_name: String,
    pub description: String,
    pub input_schema: Value,
    pub allowed: bool,
}

pub fn is_connector_allowed(verified: &McpVerifiedAccessToken, app_id: &str) -> bool {
    if verified.allowed_connector_ids.is_empty()
        || verified
            .allowed_connector_ids
            .iter()
            .any(|allowed| allowed == "*")
    {
        return true;
    }
    verified
        .allowed_connector_ids
        .iter()
        .any(|allowed| allowed == app_id)
}

pub fn has_any_connector_scope(verified: &McpVerifiedAccessToken) -> bool {
    verified
        .scopes
        .iter()
        .any(|s| s == "connectors:read" || s == "connectors:use")
}

pub fn connector_slug(conn: &MarketplaceConnectionDto) -> String {
    let raw = conn
        .app_id
        .strip_prefix("connector:")
        .or_else(|| conn.app_id.strip_prefix("plugin:"))
        .or_else(|| conn.app_id.strip_prefix("custom:"))
        .or_else(|| conn.app_id.strip_prefix("published:"))
        .unwrap_or(&conn.app_id);
    let mut out = String::with_capacity(raw.len());
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_').to_string();
    if trimmed.is_empty() {
        "mcp".to_string()
    } else {
        trimmed
    }
}

fn sanitize_mcp_ident(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches(|c| c == '_' || c == '-').to_string();
    if trimmed.is_empty() {
        "tool".to_string()
    } else {
        trimmed
    }
}

fn cap_tool_name(candidate: &str, seed: &str) -> String {
    if candidate.len() <= MAX_MCP_TOOL_NAME_LEN {
        return candidate.to_string();
    }
    let hash = sha256_hex(seed);
    let suffix = &hash[..8];
    let prefix_max = MAX_MCP_TOOL_NAME_LEN - 1 - suffix.len();
    let prefix = candidate
        .get(..prefix_max)
        .unwrap_or(candidate)
        .trim_end_matches(|c| c == '_' || c == '-');
    format!("{prefix}_{suffix}")
}

fn cap_with_numeric_suffix(base: &str, idx: usize) -> String {
    let suffix = format!("_{idx}");
    if base.len() + suffix.len() <= MAX_MCP_TOOL_NAME_LEN {
        return format!("{base}{suffix}");
    }
    let prefix_max = MAX_MCP_TOOL_NAME_LEN.saturating_sub(suffix.len());
    let prefix = base
        .get(..prefix_max)
        .unwrap_or(base)
        .trim_end_matches(|c| c == '_' || c == '-');
    format!("{prefix}{suffix}")
}

fn normalize_input_schema(schema: &Value) -> Value {
    match schema {
        Value::Object(map) => {
            let mut cloned = map.clone();
            if !cloned.contains_key("type") {
                cloned.insert("type".to_string(), Value::String("object".to_string()));
            }
            if cloned.get("type").and_then(Value::as_str) == Some("object")
                && !cloned.contains_key("properties")
            {
                cloned.insert("properties".to_string(), json!({}));
            }
            Value::Object(cloned)
        }
        _ => json!({ "type": "object", "properties": {} }),
    }
}

fn clean_account_badge(account_label: Option<&str>) -> Option<String> {
    account_label
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains("://") && s.len() <= 40)
        .map(ToString::to_string)
}

fn format_connector_tool_description(
    conn: &MarketplaceConnectionDto,
    upstream_name: &str,
    raw_desc: &str,
) -> String {
    let badge = match clean_account_badge(conn.account_label.as_deref()) {
        Some(acct) => format!("[{} ({acct})]", conn.name),
        None => format!("[{}]", conn.name),
    };
    let trimmed = raw_desc.trim();
    if trimmed.is_empty() {
        format!(
            "{badge} Invoke `{upstream_name}` on connected {} connector.",
            conn.name
        )
    } else {
        format!("{badge} {trimmed}")
    }
}

fn kind_sort_priority(kind: &str) -> u8 {
    match kind.trim().to_ascii_lowercase().as_str() {
        "connector" => 0,
        "plugin" => 1,
        _ => 2,
    }
}

/// Deterministically builds the full exposed connector tool catalog for a user's active
/// cloud/HTTP connections. Built across all active remote-executable connections of the user
/// before allowlist filtering so exposed names never shift when token allowlists differ.
pub fn build_user_connector_tool_catalog(
    connections: &[MarketplaceConnectionDto],
    verified: &McpVerifiedAccessToken,
    builtin_names: &HashSet<&str>,
) -> Vec<ExposedConnectorTool> {
    let mut sorted: Vec<&MarketplaceConnectionDto> = connections
        .iter()
        .filter(|c| {
            c.status.eq_ignore_ascii_case("connected") && is_remote_executable_connector(c)
        })
        .collect();
    sorted.sort_by(|a, b| {
        kind_sort_priority(&a.kind)
            .cmp(&kind_sort_priority(&b.kind))
            .then_with(|| a.app_id.cmp(&b.app_id))
    });

    let mut used_names: HashSet<String> =
        builtin_names.iter().map(|s| (*s).to_string()).collect();
    let mut catalog = Vec::new();

    for conn in sorted {
        let slug = connector_slug(conn);
        let slug_prefix_us = format!("{slug}_");
        let slug_prefix_dash = format!("{slug}-");
        let allowed = is_connector_allowed(verified, &conn.app_id);

        for tool in effective_tools_for_connection(conn) {
            let raw_ident = sanitize_mcp_ident(&tool.name);
            let raw_lower = raw_ident.to_ascii_lowercase();
            let already_namespaced = conn.kind.eq_ignore_ascii_case("connector")
                || raw_lower.starts_with(&slug_prefix_us)
                || raw_lower.starts_with(&slug_prefix_dash);

            let seed = format!("{}:{}", conn.app_id, tool.name);
            let preferred = if already_namespaced && !builtin_names.contains(raw_ident.as_str()) {
                cap_tool_name(&raw_ident, &seed)
            } else {
                cap_tool_name(&format!("{slug}__{raw_ident}"), &seed)
            };

            let mut exposed_name = preferred;
            if used_names.contains(&exposed_name) {
                let prefixed = cap_tool_name(&format!("{slug}__{raw_ident}"), &seed);
                if !used_names.contains(&prefixed) {
                    exposed_name = prefixed;
                } else {
                    let base = exposed_name.clone();
                    let mut idx = 2usize;
                    while used_names.contains(&cap_with_numeric_suffix(&base, idx)) {
                        idx += 1;
                    }
                    exposed_name = cap_with_numeric_suffix(&base, idx);
                }
            }
            used_names.insert(exposed_name.clone());

            catalog.push(ExposedConnectorTool {
                exposed_name,
                upstream_name: tool.name.clone(),
                app_id: conn.app_id.clone(),
                connector_name: conn.name.clone(),
                description: format_connector_tool_description(conn, &tool.name, &tool.description),
                input_schema: normalize_input_schema(&tool.input_schema),
                allowed,
            });
        }
    }

    catalog
}

/// Lists direct first-class MCP tool definitions from the user's connected, allowed connectors.
pub fn list_user_exposed_mcp_tools(
    state: &AppState,
    verified: &McpVerifiedAccessToken,
    builtin_names: &HashSet<&str>,
) -> Vec<Value> {
    if !has_any_connector_scope(verified) {
        return Vec::new();
    }
    let conns = state
        .db
        .list_marketplace_user_connections(UserId(verified.user_id))
        .unwrap_or_default();
    build_user_connector_tool_catalog(&conns, verified, builtin_names)
        .into_iter()
        .filter(|entry| entry.allowed)
        .map(|entry| {
            json!({
                "name": entry.exposed_name,
                "description": entry.description,
                "inputSchema": entry.input_schema,
            })
        })
        .collect()
}

/// Resolves a direct `tools/call` tool name against the user's connected connectors.
pub fn resolve_direct_connector_tool(
    state: &AppState,
    verified: &McpVerifiedAccessToken,
    builtin_names: &HashSet<&str>,
    tool_name: &str,
) -> Option<ExposedConnectorTool> {
    let conns = state
        .db
        .list_marketplace_user_connections(UserId(verified.user_id))
        .unwrap_or_default();
    build_user_connector_tool_catalog(&conns, verified, builtin_names)
        .into_iter()
        .find(|entry| entry.exposed_name == tool_name)
}

/// Resolves a connector query (`app_id`, slug, stripped connector_id, or display name) within
/// the authenticated user's connections for the `call_connector_tool` meta-dispatcher.
pub fn resolve_connector_for_meta_call(
    connections: &[MarketplaceConnectionDto],
    query: &str,
) -> Option<MarketplaceConnectionDto> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }
    let q_lower = q.to_ascii_lowercase();
    let q_slug: String = q_lower
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect::<String>()
        .trim_matches('_')
        .to_string();

    if let Some(exact) = connections
        .iter()
        .find(|c| c.app_id.eq_ignore_ascii_case(q))
    {
        return Some(exact.clone());
    }
    if let Some(by_slug) = connections.iter().find(|c| {
        let slug = connector_slug(c);
        let cid = connector_id_for_connection(c);
        slug == q_lower || slug == q_slug || cid == q_lower
    }) {
        return Some(by_slug.clone());
    }
    connections
        .iter()
        .find(|c| c.name.trim().eq_ignore_ascii_case(q))
        .cloned()
}

/// Maps either an `exposed_name` or raw `upstream_name` back to the connector's upstream tool name.
pub fn resolve_upstream_tool_name_for_connector(
    catalog: &[ExposedConnectorTool],
    app_id: &str,
    requested_tool_name: &str,
) -> String {
    let trimmed = requested_tool_name.trim();
    if let Some(entry) = catalog
        .iter()
        .find(|t| t.app_id == app_id && t.exposed_name == trimmed)
    {
        return entry.upstream_name.clone();
    }
    trimmed.to_string()
}

/// Builds a sanitized, non-secret inventory JSON payload for `list_connectors` and `fabushi://connectors`.
pub fn build_connectors_inventory_json(
    state: &AppState,
    verified: &McpVerifiedAccessToken,
    builtin_names: &HashSet<&str>,
) -> Value {
    let conns = state
        .db
        .list_marketplace_user_connections(UserId(verified.user_id))
        .unwrap_or_default();
    let catalog = build_user_connector_tool_catalog(&conns, verified, builtin_names);

    let mut tools_by_app: HashMap<&str, Vec<&ExposedConnectorTool>> = HashMap::new();
    for t in &catalog {
        tools_by_app.entry(t.app_id.as_str()).or_default().push(t);
    }

    let mut items = Vec::new();
    let mut connected_remote_count = 0usize;
    let mut exposed_tool_count = 0usize;

    for conn in &conns {
        if !is_connector_allowed(verified, &conn.app_id) {
            continue;
        }
        let remote_exec = is_remote_executable_connector(conn);
        let (health_state, requires_reauth) =
            ConnectedIntegrationSummary::derive_health(&conn.status, conn.last_error.as_deref());
        let recovery_hint = if requires_reauth {
            Some(format!(
                "Open Fabushi Marketplace > Apps > {} to refresh or re-authorize.",
                conn.name
            ))
        } else if !remote_exec {
            Some(
                "This connector uses local desktop STDIO/CLI and runs directly on the user's desktop client."
                    .to_string(),
            )
        } else if health_state != "healthy" {
            Some(format!(
                "Open Fabushi Marketplace > Apps > {} to inspect connection health.",
                conn.name
            ))
        } else {
            None
        };

        let exposed_tools: Vec<Value> = tools_by_app
            .get(conn.app_id.as_str())
            .map(|list| {
                list.iter()
                    .map(|t| {
                        json!({
                            "name": t.exposed_name,
                            "upstream_name": t.upstream_name,
                            "description": t.description,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        if conn.status.eq_ignore_ascii_case("connected") && remote_exec {
            connected_remote_count += 1;
            exposed_tool_count += exposed_tools.len();
        }

        items.push(json!({
            "app_id": conn.app_id,
            "slug": connector_slug(conn),
            "name": conn.name,
            "kind": conn.kind,
            "status": conn.status,
            "health_state": health_state,
            "requires_reauth": requires_reauth,
            "recovery_hint": recovery_hint,
            "last_error": conn.last_error.as_deref().map(redact_secrets),
            "account_label": conn.account_label,
            "transport": conn.transport,
            "remote_executable": remote_exec,
            "tool_count": exposed_tools.len(),
            "tools": exposed_tools,
        }));
    }

    json!({
        "connectors": items,
        "total": items.len(),
        "connected_remote_count": connected_remote_count,
        "exposed_tool_count": exposed_tool_count,
    })
}

/// Builds tailored MCP `initialize.instructions` reflecting the user's currently connected
/// account connectors alongside remote device & workspace capabilities.
pub fn build_initialize_instructions(
    state: &AppState,
    verified: &McpVerifiedAccessToken,
) -> String {
    if !has_any_connector_scope(verified) {
        return "Fabushi Remote Control & Workspace MCP. Tools enforce OAuth 2.1 scopes and device allowlists."
            .to_string();
    }
    let conns = state
        .db
        .list_marketplace_user_connections(UserId(verified.user_id))
        .unwrap_or_default();
    let mut active_labels: Vec<String> = conns
        .iter()
        .filter(|c| {
            c.status.eq_ignore_ascii_case("connected")
                && is_remote_executable_connector(c)
                && is_connector_allowed(verified, &c.app_id)
        })
        .map(|c| match clean_account_badge(c.account_label.as_deref()) {
            Some(acct) => format!("{} ({acct})", c.name),
            None => c.name.clone(),
        })
        .collect();
    active_labels.sort();
    active_labels.dedup();

    if active_labels.is_empty() {
        "Fabushi Unified Remote Control, Workspace & Connectors MCP. Tools enforce OAuth 2.1 scopes, device allowlists, and connector allowlists. Connect official MCP connectors (e.g. GitHub, Slack, Linear, Notion) in Fabushi Marketplace to use them automatically through this single MCP endpoint."
            .to_string()
    } else {
        format!(
            "Fabushi Unified Remote Control, Workspace & Connectors MCP. Connected account connectors currently exposed: {}. Call their tools directly or use `list_connectors` / `call_connector_tool`. Tools enforce OAuth 2.1 scopes, device allowlists, and connector allowlists.",
            active_labels.join(", ")
        )
    }
}

/// Normalizes an upstream connector response into a valid MCP `CallToolResult`.
/// Preserves native MCP `content` blocks (text/image/audio/resource) returned by upstream
/// Streamable HTTP MCP servers while wrapping plain JSON API responses cleanly.
pub fn format_connector_call_result(val: Value) -> Value {
    if let Value::Object(mut obj) = val {
        if obj.get("content").and_then(Value::as_array).is_some() {
            if !obj.contains_key("isError") {
                obj.insert("isError".to_string(), Value::Bool(false));
            }
            return Value::Object(obj);
        }
        let wrapped = Value::Object(obj);
        let text = serde_json::to_string_pretty(&wrapped).unwrap_or_else(|_| wrapped.to_string());
        return json!({
            "content": [{ "type": "text", "text": text }],
            "structuredContent": wrapped,
            "isError": false,
        });
    }
    let text = serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string());
    json!({
        "content": [{ "type": "text", "text": text }],
        "structuredContent": val,
        "isError": false,
    })
}

/// Formats an upstream connector execution failure as a spec-compliant MCP `CallToolResult`
/// with `isError: true` and all secrets redacted.
pub fn format_connector_call_error(app_id: &str, tool_name: &str, err_msg: &str) -> Value {
    let safe_err = redact_secrets(err_msg);
    json!({
        "content": [{ "type": "text", "text": safe_err }],
        "structuredContent": {
            "error": safe_err,
            "connector_app_id": app_id,
            "tool_name": tool_name,
        },
        "isError": true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_telegram_proto::marketplace::MarketplaceToolSchemaDto;
    use std::collections::BTreeMap;

    fn dummy_token(allowed_connectors: Vec<&str>) -> McpVerifiedAccessToken {
        McpVerifiedAccessToken {
            token_id: "at_test".into(),
            family_id: "fam_test".into(),
            client_id: "cli_test".into(),
            client_name: "Test Client".into(),
            user_id: 42,
            resource: "https://mcp.ombhrum.com/mcp".into(),
            scopes: vec!["connectors:read".into(), "connectors:use".into()],
            allowed_node_ids: vec!["*".into()],
            allowed_connector_ids: allowed_connectors.into_iter().map(String::from).collect(),
            expires_at_ms: i64::MAX,
        }
    }

    #[test]
    fn deterministic_naming_prevents_builtin_and_cross_plugin_collisions() {
        let builtins: HashSet<&str> = ["list_devices", "send_message", "list_connectors"]
            .into_iter()
            .collect();
        let conns = vec![
            MarketplaceConnectionDto {
                app_id: "connector:github".into(),
                kind: "connector".into(),
                name: "GitHub".into(),
                status: "connected".into(),
                account_label: Some("@octocat".into()),
                endpoint: Some("https://api.githubcopilot.com/mcp/".into()),
                transport: "http".into(),
                mcp_server_id: Some("mkt_u42_connector_github".into()),
                metadata: BTreeMap::from([("connector_id".into(), "github".into())]),
                discovered_tools: vec![],
                last_error: None,
                connected_at_ms: 1,
                verified_at_ms: Some(1),
            },
            MarketplaceConnectionDto {
                app_id: "plugin:linear".into(),
                kind: "plugin".into(),
                name: "Linear".into(),
                status: "connected".into(),
                account_label: None,
                endpoint: Some("https://mcp.linear.app/mcp".into()),
                transport: "http".into(),
                mcp_server_id: Some("mkt_u42_plugin_linear".into()),
                metadata: BTreeMap::new(),
                discovered_tools: vec![
                    MarketplaceToolSchemaDto {
                        name: "send_message".into(),
                        description: "Collides with built-in send_message".into(),
                        input_schema: json!({ "type": "object" }),
                    },
                    MarketplaceToolSchemaDto {
                        name: "create_issue".into(),
                        description: "Create Linear issue".into(),
                        input_schema: json!({ "type": "object", "properties": { "title": { "type": "string" } } }),
                    },
                ],
                last_error: None,
                connected_at_ms: 2,
                verified_at_ms: Some(2),
            },
            MarketplaceConnectionDto {
                app_id: "connector:onepassword".into(),
                kind: "connector".into(),
                name: "1Password".into(),
                status: "connected".into(),
                account_label: Some("local".into()),
                endpoint: Some("cli://op".into()),
                transport: "stdio".into(),
                mcp_server_id: None,
                metadata: BTreeMap::from([("connector_id".into(), "onepassword".into())]),
                discovered_tools: vec![],
                last_error: None,
                connected_at_ms: 3,
                verified_at_ms: Some(3),
            },
        ];

        let tok = dummy_token(vec!["*"]);
        let catalog = build_user_connector_tool_catalog(&conns, &tok, &builtins);

        assert!(
            catalog.iter().any(|t| t.exposed_name == "github_get_user"),
            "native GitHub tools keep clean canonical names"
        );
        assert!(
            catalog
                .iter()
                .any(|t| t.exposed_name == "linear__send_message" && t.upstream_name == "send_message"),
            "plugin tool colliding with built-in send_message is safely namespaced"
        );
        assert!(
            catalog
                .iter()
                .any(|t| t.exposed_name == "linear__create_issue"),
            "plugin tool is cleanly prefixed with slug"
        );
        assert!(
            !catalog
                .iter()
                .any(|t| t.app_id == "connector:onepassword"),
            "local stdio vault CLI connector must NOT be exposed on remote cloud MCP"
        );
        assert!(
            catalog.iter().all(|t| t.exposed_name.len() <= MAX_MCP_TOOL_NAME_LEN),
            "all exposed tool names respect 64-char MCP/LLM limit"
        );
    }

    #[test]
    fn format_connector_call_result_preserves_upstream_mcp_content() {
        let upstream = json!({
            "content": [
                { "type": "text", "text": "Sunny 24C" },
                { "type": "image", "data": "AAAA", "mimeType": "image/png" }
            ]
        });
        let formatted = format_connector_call_result(upstream);
        assert_eq!(formatted["isError"], false);
        assert_eq!(formatted["content"].as_array().unwrap().len(), 2);
        assert_eq!(formatted["content"][1]["type"], "image");
    }
}
