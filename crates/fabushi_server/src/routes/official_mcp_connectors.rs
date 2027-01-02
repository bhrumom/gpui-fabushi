//! Account-scoped Marketplace MCP Connector aggregator for Fabushi Official MCP (`/mcp`).
//!
//! Exposes every connected cloud/HTTP MCP connector already linked to the authenticated user's
//! Fabushi account (e.g. GitHub, Slack, Discord, Telegram, WhatsApp, X, Linear, Notion, and
//! custom Streamable HTTP MCP plugins) directly through the single Official MCP endpoint with:
//! - strict per-user tenant isolation (reads `marketplace_user_connections` scoped by `user_id`),
//! - multi-account connector aggregation: multiple accounts for the same connector (e.g.
//!   `connector:github` + `connector:github@work`) share one clean canonical toolset (zero tool
//!   explosion) with an injected optional `account` (or `connector_account`) selector parameter,
//! - OAuth 2.1 scope (`connectors:read` / `connectors:use`) and per-account connector allowlist
//!   enforcement,
//! - deterministic collision-free MCP tool naming (`<= 64` chars, `[a-zA-Z0-9_-]`),
//! - zero credential leakage in discovery/inventory/errors.

use crate::db::mcp_oauth_store::{McpVerifiedAccessToken, sha256_hex};
use crate::routes::marketplace::{
    account_alias_for, account_key_for, base_app_id_for, connection_matches_account_selector,
    connector_id_for_connection, effective_tools_for_connection, is_default_account_connection,
    normalize_account_identity,
};
use crate::routes::marketplace_support::redact_secrets;
use crate::server::AppState;
use fabushi_agent::mcp::ConnectedIntegrationSummary;
use fabushi_core::types::UserId;
use fabushi_proto::marketplace::{MarketplaceConnectionDto, MarketplaceToolSchemaDto};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

const MAX_MCP_TOOL_NAME_LEN: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExposedConnectorAccount {
    pub app_id: String,
    pub account_key: Option<String>,
    pub account_alias: Option<String>,
    pub account_label: Option<String>,
    pub is_default: bool,
    pub allowed: bool,
}

#[derive(Debug, Clone)]
pub struct ExposedConnectorTool {
    pub exposed_name: String,
    pub upstream_name: String,
    /// Default (primary) authorized `app_id` for this connector tool.
    pub app_id: String,
    /// Canonical base `app_id` shared across all accounts of this connector (e.g. `connector:github`).
    pub base_app_id: String,
    pub connector_name: String,
    pub description: String,
    pub input_schema: Value,
    pub allowed: bool,
    /// Sensitivity tier (`"Standard"` or `"Vault"`).
    pub sensitivity: String,
    /// Name of the injected account-routing parameter (`"account"` or `"connector_account"`)
    /// when `>= 2` authorized accounts are connected for this connector.
    pub account_param_name: Option<String>,
    /// Ordered accounts belonging to this connector (default account first).
    pub accounts: Vec<ExposedConnectorAccount>,
}

pub fn is_connector_allowed(verified: &McpVerifiedAccessToken, app_id: &str) -> bool {
    crate::routes::mcp_vault_policy::is_connector_allowed_with_vault_gate(verified, app_id, None)
}

pub fn is_marketplace_connection_allowed(
    verified: &McpVerifiedAccessToken,
    conn: &MarketplaceConnectionDto,
) -> bool {
    crate::routes::mcp_vault_policy::is_connector_allowed_with_vault_gate(
        verified,
        &conn.app_id,
        Some(&conn.metadata),
    )
}

pub fn has_any_connector_scope(verified: &McpVerifiedAccessToken) -> bool {
    verified
        .scopes
        .iter()
        .any(|s| s == "connectors:read" || s == "connectors:use")
}

pub fn connector_slug_from_app_id(app_id: &str) -> String {
    let base = base_app_id_for(app_id);
    let raw = base
        .strip_prefix("connector:")
        .or_else(|| base.strip_prefix("plugin:"))
        .or_else(|| base.strip_prefix("custom:"))
        .or_else(|| base.strip_prefix("published:"))
        .unwrap_or(base);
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

pub fn connector_slug(conn: &MarketplaceConnectionDto) -> String {
    connector_slug_from_app_id(&conn.app_id)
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

fn format_single_account_tag(acct: &ExposedConnectorAccount, include_default_tag: bool) -> String {
    let alias = acct
        .account_alias
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let label = clean_account_badge(acct.account_label.as_deref());
    let base = match (alias, label) {
        (Some(a), Some(l)) if normalize_account_identity(a) != normalize_account_identity(&l) => {
            format!("{a} ({l})")
        }
        (Some(a), _) => a.to_string(),
        (None, Some(l)) => l,
        (None, None) => acct
            .account_key
            .clone()
            .unwrap_or_else(|| acct.app_id.clone()),
    };
    if include_default_tag && acct.is_default {
        format!("{base} [default]")
    } else {
        base
    }
}

fn format_connector_tool_description(
    connector_name: &str,
    allowed_accounts: &[&ExposedConnectorAccount],
    primary_conn: &MarketplaceConnectionDto,
    upstream_name: &str,
    raw_desc: &str,
) -> String {
    let badge = if allowed_accounts.len() >= 2 {
        let tags: Vec<String> = allowed_accounts
            .iter()
            .map(|a| format_single_account_tag(a, true))
            .collect();
        format!("[{connector_name} (accounts: {})]", tags.join(", "))
    } else if let Some(only) = allowed_accounts.first() {
        let tag = format_single_account_tag(only, false);
        if tag.is_empty() || tag == only.app_id {
            format!("[{connector_name}]")
        } else {
            format!("[{connector_name} ({tag})]")
        }
    } else {
        match clean_account_badge(primary_conn.account_label.as_deref()) {
            Some(acct) => format!("[{connector_name} ({acct})]"),
            None => format!("[{connector_name}]"),
        }
    };
    let trimmed = raw_desc.trim();
    if trimmed.is_empty() {
        format!("{badge} Invoke `{upstream_name}` on connected {connector_name} connector.")
    } else {
        format!("{badge} {trimmed}")
    }
}

fn inject_account_selector_schema(
    mut schema: Value,
    connector_name: &str,
    allowed_accounts: &[&ExposedConnectorAccount],
) -> (Value, String) {
    let existing_has_account = schema
        .get("properties")
        .and_then(Value::as_object)
        .is_some_and(|props| props.contains_key("account"));
    let param_name = if existing_has_account {
        "connector_account".to_string()
    } else {
        "account".to_string()
    };

    let acct_list: Vec<String> = allowed_accounts
        .iter()
        .map(|a| format_single_account_tag(a, true))
        .collect();
    let default_tag = allowed_accounts
        .first()
        .map(|a| format_single_account_tag(a, false))
        .unwrap_or_else(|| "default".to_string());
    let param_desc = format!(
        "Optional target {connector_name} account (alias, @handle, or connection app_id). Connected accounts: {}. Omit to use default ({default_tag}).",
        acct_list.join(", ")
    );

    if let Some(obj) = schema.as_object_mut() {
        let props = obj
            .entry("properties".to_string())
            .or_insert_with(|| json!({}));
        if let Some(props_obj) = props.as_object_mut() {
            props_obj.insert(
                param_name.clone(),
                json!({
                    "type": "string",
                    "description": param_desc,
                }),
            );
        }
    }
    (schema, param_name)
}

fn kind_sort_priority(kind: &str) -> u8 {
    match kind.trim().to_ascii_lowercase().as_str() {
        "connector" => 0,
        "plugin" => 1,
        _ => 2,
    }
}

fn sort_group_connections<'a>(conns: &mut Vec<&'a MarketplaceConnectionDto>, base_app_id: &str) {
    conns.sort_by(|a, b| {
        is_default_account_connection(b)
            .cmp(&is_default_account_connection(a))
            .then_with(|| (b.app_id == base_app_id).cmp(&(a.app_id == base_app_id)))
            .then_with(|| a.connected_at_ms.cmp(&b.connected_at_ms))
            .then_with(|| a.app_id.cmp(&b.app_id))
    });
}

fn account_matches_selector(acct: &ExposedConnectorAccount, selector: &str) -> bool {
    let sel = selector.trim();
    if sel.is_empty() {
        return false;
    }
    let sel_norm = normalize_account_identity(sel);
    acct.app_id.eq_ignore_ascii_case(sel)
        || acct
            .account_alias
            .as_deref()
            .is_some_and(|a| normalize_account_identity(a) == sel_norm)
        || acct
            .account_key
            .as_deref()
            .is_some_and(|k| normalize_account_identity(k) == sel_norm)
        || acct
            .account_label
            .as_deref()
            .is_some_and(|l| normalize_account_identity(l) == sel_norm)
}

/// Resolves which connected account `app_id` should execute a direct MCP tool call and strips the
/// injected account-selector parameter from the arguments before forwarding to the upstream API.
pub fn resolve_account_for_exposed_tool(
    exposed: &ExposedConnectorTool,
    raw_args: &Value,
) -> std::result::Result<(String, Value), String> {
    if !exposed.allowed {
        return Err(format!(
            "Tool `{}` on connector `{}` (`{}`) is not authorized (requires explicit connector allowlist entry and matching `vault:*` OAuth scope when sensitivity is Vault).",
            exposed.exposed_name, exposed.connector_name, exposed.app_id
        ));
    }
    let mut forwarded = raw_args.clone();
    let selector_key = exposed.account_param_name.as_deref();
    let selector_val = if let Some(key) = selector_key {
        let val = forwarded
            .as_object_mut()
            .and_then(|obj| obj.remove(key))
            .and_then(|v| v.as_str().map(str::trim).map(ToString::to_string))
            .filter(|s| !s.is_empty());
        val
    } else {
        None
    };

    let allowed_accounts: Vec<&ExposedConnectorAccount> =
        exposed.accounts.iter().filter(|a| a.allowed).collect();
    if allowed_accounts.is_empty() {
        return Err(format!(
            "Connector `{}` (`{}`) is not in the authorized connector allowlist.",
            exposed.connector_name, exposed.app_id
        ));
    }

    let Some(sel) = selector_val else {
        return Ok((allowed_accounts[0].app_id.clone(), forwarded));
    };

    if let Some(matched) = allowed_accounts
        .iter()
        .find(|a| account_matches_selector(a, &sel))
    {
        return Ok((matched.app_id.clone(), forwarded));
    }

    let available: Vec<String> = allowed_accounts
        .iter()
        .map(|a| format!("`{}` ({})", format_single_account_tag(a, true), a.app_id))
        .collect();
    Err(format!(
        "Account `{sel}` was not found or is not authorized for `{}`. Available accounts: {}.",
        exposed.connector_name,
        available.join(", ")
    ))
}

/// Deterministically builds the full exposed connector tool catalog for a user's active
/// cloud/HTTP connections. Multiple accounts sharing the same `base_app_id` (e.g.
/// `connector:github` and `connector:github@work`) are aggregated into ONE clean canonical
/// toolset with an injected optional `account` (or `connector_account`) routing parameter.
pub fn build_user_connector_tool_catalog(
    connections: &[MarketplaceConnectionDto],
    verified: &McpVerifiedAccessToken,
    builtin_names: &HashSet<&str>,
    allow_private_nets: bool,
) -> Vec<ExposedConnectorTool> {
    let mut groups: BTreeMap<String, Vec<&MarketplaceConnectionDto>> = BTreeMap::new();
    for conn in connections {
        if conn.status.eq_ignore_ascii_case("connected")
            && crate::routes::marketplace::is_remote_executable_connector_for_server(
                conn,
                allow_private_nets,
            )
        {
            let base = base_app_id_for(&conn.app_id).to_string();
            groups.entry(base).or_default().push(conn);
        }
    }

    let mut ordered_groups: Vec<(String, Vec<&MarketplaceConnectionDto>)> =
        groups.into_iter().collect();
    for (base_id, conns) in &mut ordered_groups {
        sort_group_connections(conns, base_id);
    }
    ordered_groups.sort_by(|(base_a, conns_a), (base_b, conns_b)| {
        let kind_a = conns_a.first().map(|c| c.kind.as_str()).unwrap_or("");
        let kind_b = conns_b.first().map(|c| c.kind.as_str()).unwrap_or("");
        kind_sort_priority(kind_a)
            .cmp(&kind_sort_priority(kind_b))
            .then_with(|| base_a.cmp(base_b))
    });

    let mut used_names: HashSet<String> =
        builtin_names.iter().map(|s| (*s).to_string()).collect();
    let mut catalog = Vec::new();

    for (base_app_id, conns) in ordered_groups {
        let Some(&primary) = conns.first() else {
            continue;
        };
        let slug = connector_slug_from_app_id(&base_app_id);
        let slug_prefix_us = format!("{slug}_");
        let slug_prefix_dash = format!("{slug}-");

        let mut accounts: Vec<ExposedConnectorAccount> = conns
            .iter()
            .enumerate()
            .map(|(idx, c)| ExposedConnectorAccount {
                app_id: c.app_id.clone(),
                account_key: account_key_for(&c.app_id).map(ToString::to_string),
                account_alias: account_alias_for(c).map(ToString::to_string),
                account_label: c.account_label.clone(),
                is_default: is_default_account_connection(c)
                    || (idx == 0 && !conns.iter().any(|x| is_default_account_connection(x))),
                allowed: is_marketplace_connection_allowed(verified, c),
            })
            .collect();

        // Ensure exactly one default among allowed accounts if the group's primary is disallowed.
        let allowed_count = accounts.iter().filter(|a| a.allowed).count();
        if allowed_count > 0 && !accounts.iter().any(|a| a.allowed && a.is_default) {
            for a in &mut accounts {
                a.is_default = false;
            }
            if let Some(first_allowed) = accounts.iter_mut().find(|a| a.allowed) {
                first_allowed.is_default = true;
            }
        }

        let allowed_accounts: Vec<&ExposedConnectorAccount> =
            accounts.iter().filter(|a| a.allowed).collect();
        let allowed = !allowed_accounts.is_empty();
        let default_app_id = allowed_accounts
            .first()
            .map(|a| a.app_id.clone())
            .unwrap_or_else(|| primary.app_id.clone());

        // Merge tools across all accounts in the group, deduplicated by upstream tool name.
        let mut merged_tools: Vec<MarketplaceToolSchemaDto> = Vec::new();
        let mut seen_upstream: HashSet<String> = HashSet::new();
        for c in &conns {
            for tool in effective_tools_for_connection(c) {
                if seen_upstream.insert(tool.name.clone()) {
                    merged_tools.push(tool);
                }
            }
        }

        for tool in merged_tools {
            let raw_ident = sanitize_mcp_ident(&tool.name);
            let raw_lower = raw_ident.to_ascii_lowercase();
            let already_namespaced = primary.kind.eq_ignore_ascii_case("connector")
                || raw_lower.starts_with(&slug_prefix_us)
                || raw_lower.starts_with(&slug_prefix_dash);

            let seed = format!("{base_app_id}:{}", tool.name);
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

            let normalized_schema = normalize_input_schema(&tool.input_schema);
            let (final_schema, account_param_name) = if allowed_accounts.len() >= 2 {
                let (injected, param_name) = inject_account_selector_schema(
                    normalized_schema,
                    &primary.name,
                    &allowed_accounts,
                );
                (injected, Some(param_name))
            } else {
                (normalized_schema, None)
            };

            let group_is_vault = conns.iter().any(|c| {
                crate::routes::mcp_vault_policy::is_vault_sensitivity_connector(
                    &c.app_id,
                    None,
                    Some(&c.metadata),
                )
            });
            let tool_allowed = if group_is_vault {
                allowed
                    && crate::routes::mcp_vault_policy::has_required_vault_scope_for_tool(
                        &verified.scopes,
                        &tool.name,
                    )
            } else {
                allowed
            };
            let sensitivity_label = if group_is_vault { "Vault" } else { "Standard" };

            catalog.push(ExposedConnectorTool {
                exposed_name,
                upstream_name: tool.name.clone(),
                app_id: default_app_id.clone(),
                base_app_id: base_app_id.clone(),
                connector_name: primary.name.clone(),
                description: format_connector_tool_description(
                    &primary.name,
                    &allowed_accounts,
                    primary,
                    &tool.name,
                    &tool.description,
                ),
                input_schema: final_schema,
                allowed: tool_allowed,
                sensitivity: sensitivity_label.to_string(),
                account_param_name,
                accounts: accounts.clone(),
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
    build_user_connector_tool_catalog(
        &conns,
        verified,
        builtin_names,
        state.config.ssrf_allow_private_nets,
    )
        .into_iter()
        .filter(|entry| entry.allowed)
        .map(|entry| {
            if entry.sensitivity == "Vault" {
                json!({
                    "name": entry.exposed_name,
                    "description": entry.description,
                    "inputSchema": entry.input_schema,
                    "sensitivity": "Vault",
                    "annotations": { "sensitivity": "Vault" },
                })
            } else {
                json!({
                    "name": entry.exposed_name,
                    "description": entry.description,
                    "inputSchema": entry.input_schema,
                })
            }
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
    build_user_connector_tool_catalog(
        &conns,
        verified,
        builtin_names,
        state.config.ssrf_allow_private_nets,
    )
        .into_iter()
        .find(|entry| entry.exposed_name == tool_name)
}

/// Resolves a connector query (`app_id`, base `app_id`, slug, stripped `connector_id`, or display
/// name) and optional `account_selector` within the authenticated user's connections for the
/// `call_connector_tool` meta-dispatcher.
pub fn resolve_connector_for_meta_call(
    connections: &[MarketplaceConnectionDto],
    query: &str,
    account_selector: Option<&str>,
) -> Option<MarketplaceConnectionDto> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }
    let acct_sel = account_selector.map(str::trim).filter(|s| !s.is_empty());

    // 1. Exact scoped `app_id` match when no separate account override is requested.
    if acct_sel.is_none() {
        if let Some(exact) = connections
            .iter()
            .find(|c| c.app_id.eq_ignore_ascii_case(q))
        {
            return Some(exact.clone());
        }
    }

    let q_base = base_app_id_for(q);
    let q_lower = q_base.to_ascii_lowercase();
    let q_slug: String = q_lower
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect::<String>()
        .trim_matches('_')
        .to_string();

    // 2. Collect all candidate connections belonging to the matched connector family.
    let mut candidates: Vec<&MarketplaceConnectionDto> = connections
        .iter()
        .filter(|c| {
            let base = base_app_id_for(&c.app_id);
            let slug = connector_slug(c);
            let cid = connector_id_for_connection(c);
            base.eq_ignore_ascii_case(q_base)
                || slug == q_lower
                || slug == q_slug
                || cid == q_lower
                || c.name.trim().eq_ignore_ascii_case(q)
        })
        .collect();

    if candidates.is_empty() {
        return None;
    }

    let base_for_sort = base_app_id_for(&candidates[0].app_id).to_string();
    sort_group_connections(&mut candidates, &base_for_sort);

    if let Some(sel) = acct_sel {
        return candidates
            .into_iter()
            .find(|c| connection_matches_account_selector(c, sel))
            .cloned();
    }

    candidates.first().copied().cloned()
}

/// Maps either an `exposed_name` or raw `upstream_name` back to the connector's upstream tool name.
pub fn resolve_upstream_tool_name_for_connector(
    catalog: &[ExposedConnectorTool],
    app_id: &str,
    requested_tool_name: &str,
) -> String {
    let trimmed = requested_tool_name.trim();
    let base_id = base_app_id_for(app_id);
    if let Some(entry) = catalog.iter().find(|t| {
        (t.app_id == app_id || t.base_app_id == base_id) && t.exposed_name == trimmed
    }) {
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
    let catalog = build_user_connector_tool_catalog(
        &conns,
        verified,
        builtin_names,
        state.config.ssrf_allow_private_nets,
    );

    let mut tools_by_base: HashMap<&str, Vec<&ExposedConnectorTool>> = HashMap::new();
    for t in &catalog {
        if t.allowed {
            tools_by_base
                .entry(t.base_app_id.as_str())
                .or_default()
                .push(t);
        }
    }

    let mut items = Vec::new();
    let mut connected_remote_count = 0usize;
    let exposed_tool_count = catalog.iter().filter(|t| t.allowed).count();
    let mut groups_map: BTreeMap<String, Vec<&MarketplaceConnectionDto>> = BTreeMap::new();

    for conn in &conns {
        if !is_marketplace_connection_allowed(verified, conn) {
            continue;
        }
        let base_id = base_app_id_for(&conn.app_id);
        groups_map
            .entry(base_id.to_string())
            .or_default()
            .push(conn);

        let remote_exec = crate::routes::marketplace::is_remote_executable_connector_for_server(
            conn,
            state.config.ssrf_allow_private_nets,
        );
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

        let exposed_tools: Vec<Value> = if conn.status.eq_ignore_ascii_case("connected") && remote_exec {
            tools_by_base
                .get(base_id)
                .map(|list| {
                    list.iter()
                        .map(|t| {
                            json!({
                                "name": t.exposed_name,
                                "upstream_name": t.upstream_name,
                                "description": t.description,
                                "account_param": t.account_param_name,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        if conn.status.eq_ignore_ascii_case("connected") && remote_exec {
            connected_remote_count += 1;
        }

        items.push(json!({
            "app_id": conn.app_id,
            "base_app_id": base_id,
            "account_key": account_key_for(&conn.app_id),
            "account_alias": account_alias_for(conn),
            "is_default": is_default_account_connection(conn),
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

    let mut account_groups = Vec::new();
    for (base_id, mut group_conns) in groups_map {
        sort_group_connections(&mut group_conns, &base_id);
        let default_app_id = group_conns.first().map(|c| c.app_id.clone());
        let name = group_conns
            .first()
            .map(|c| c.name.clone())
            .unwrap_or_else(|| base_id.clone());
        let slug = connector_slug_from_app_id(&base_id);
        let accounts: Vec<Value> = group_conns
            .iter()
            .enumerate()
            .map(|(idx, c)| {
                let is_def = is_default_account_connection(c)
                    || (idx == 0 && !group_conns.iter().any(|x| is_default_account_connection(x)));
                json!({
                    "app_id": c.app_id,
                    "account_key": account_key_for(&c.app_id),
                    "account_alias": account_alias_for(c),
                    "account_label": c.account_label,
                    "status": c.status,
                    "is_default": is_def,
                })
            })
            .collect();
        account_groups.push(json!({
            "base_app_id": base_id,
            "slug": slug,
            "name": name,
            "account_count": accounts.len(),
            "default_app_id": default_app_id,
            "accounts": accounts,
        }));
    }

    json!({
        "connectors": items,
        "account_groups": account_groups,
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

    let mut groups: BTreeMap<String, Vec<&MarketplaceConnectionDto>> = BTreeMap::new();
    for c in &conns {
        if c.status.eq_ignore_ascii_case("connected")
            && crate::routes::marketplace::is_remote_executable_connector_for_server(
                c,
                state.config.ssrf_allow_private_nets,
            )
            && is_marketplace_connection_allowed(verified, c)
        {
            groups
                .entry(base_app_id_for(&c.app_id).to_string())
                .or_default()
                .push(c);
        }
    }

    let mut active_labels: Vec<String> = Vec::new();
    let mut has_multi_account = false;
    for (base_id, mut group) in groups {
        sort_group_connections(&mut group, &base_id);
        let Some(&primary) = group.first() else {
            continue;
        };
        if group.len() >= 2 {
            has_multi_account = true;
            let acct_tags: Vec<String> = group
                .iter()
                .enumerate()
                .map(|(idx, c)| {
                    let acct = ExposedConnectorAccount {
                        app_id: c.app_id.clone(),
                        account_key: account_key_for(&c.app_id).map(ToString::to_string),
                        account_alias: account_alias_for(c).map(ToString::to_string),
                        account_label: c.account_label.clone(),
                        is_default: is_default_account_connection(c)
                            || (idx == 0 && !group.iter().any(|x| is_default_account_connection(x))),
                        allowed: true,
                    };
                    format_single_account_tag(&acct, true)
                })
                .collect();
            active_labels.push(format!("{} ({})", primary.name, acct_tags.join(", ")));
        } else {
            let acct = ExposedConnectorAccount {
                app_id: primary.app_id.clone(),
                account_key: account_key_for(&primary.app_id).map(ToString::to_string),
                account_alias: account_alias_for(primary).map(ToString::to_string),
                account_label: primary.account_label.clone(),
                is_default: true,
                allowed: true,
            };
            let tag = format_single_account_tag(&acct, false);
            if tag.is_empty() || tag == primary.app_id {
                active_labels.push(primary.name.clone());
            } else {
                active_labels.push(format!("{} ({tag})", primary.name));
            }
        }
    }
    active_labels.sort();
    active_labels.dedup();

    if active_labels.is_empty() {
        "Fabushi Unified Remote Control, Workspace & Connectors MCP. Tools enforce OAuth 2.1 scopes, device allowlists, and connector allowlists. Connect official MCP connectors (e.g. GitHub, Slack, Linear, Notion) in Fabushi Marketplace to use them automatically through this single MCP endpoint."
            .to_string()
    } else if has_multi_account {
        format!(
            "Fabushi Unified Remote Control, Workspace & Connectors MCP. Connected account connectors currently exposed: {}. When a connector has multiple accounts, pass the optional `account` (or `connector_account`) parameter to target a specific account, or omit it to use the default account. Call their tools directly or use `list_connectors` / `call_connector_tool`. Tools enforce OAuth 2.1 scopes, device allowlists, and connector allowlists.",
            active_labels.join(", ")
        )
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
    use fabushi_proto::marketplace::MarketplaceToolSchemaDto;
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
        let catalog = build_user_connector_tool_catalog(&conns, &tok, &builtins, false);

        let gh_user = catalog
            .iter()
            .find(|t| t.exposed_name == "github_get_user")
            .expect("native GitHub tools keep clean canonical names");
        assert!(
            gh_user.account_param_name.is_none(),
            "single-account connector does not clutter schema with account param"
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
    fn multi_account_connector_deduplicates_tools_injects_account_param_and_routes() {
        let builtins: HashSet<&str> = ["list_devices", "list_connectors"].into_iter().collect();
        let conns = vec![
            MarketplaceConnectionDto {
                app_id: "connector:github".into(),
                kind: "connector".into(),
                name: "GitHub".into(),
                status: "connected".into(),
                account_label: Some("@personal-dev".into()),
                endpoint: Some("https://api.github.com".into()),
                transport: "http".into(),
                mcp_server_id: Some("mkt_u42_connector_github".into()),
                metadata: BTreeMap::from([
                    ("connector_id".into(), "github".into()),
                    ("account_alias".into(), "personal".into()),
                ]),
                discovered_tools: vec![],
                last_error: None,
                connected_at_ms: 1,
                verified_at_ms: Some(1),
            },
            MarketplaceConnectionDto {
                app_id: "connector:github@work".into(),
                kind: "connector".into(),
                name: "GitHub".into(),
                status: "connected".into(),
                account_label: Some("@corp-eng".into()),
                endpoint: Some("https://api.github.com".into()),
                transport: "http".into(),
                mcp_server_id: Some("mkt_u42_connector_github_work".into()),
                metadata: BTreeMap::from([
                    ("connector_id".into(), "github".into()),
                    ("account_alias".into(), "work".into()),
                    ("is_default".into(), "true".into()),
                ]),
                discovered_tools: vec![],
                last_error: None,
                connected_at_ms: 2,
                verified_at_ms: Some(2),
            },
        ];

        let tok = dummy_token(vec!["*"]);
        let catalog = build_user_connector_tool_catalog(&conns, &tok, &builtins, false);

        let gh_user_tools: Vec<&ExposedConnectorTool> = catalog
            .iter()
            .filter(|t| t.exposed_name == "github_get_user")
            .collect();
        assert_eq!(
            gh_user_tools.len(),
            1,
            "multiple GitHub accounts must expose ONE canonical github_get_user tool"
        );
        assert!(
            !catalog.iter().any(|t| t.exposed_name == "github_get_user_2"),
            "must never duplicate tool names across accounts"
        );

        let gh_user = gh_user_tools[0];
        assert_eq!(gh_user.app_id, "connector:github@work");
        assert_eq!(gh_user.account_param_name.as_deref(), Some("account"));
        assert!(gh_user.input_schema["properties"]["account"].is_object());
        assert!(gh_user.description.contains("work (@corp-eng) [default]"));
        assert!(gh_user.description.contains("personal (@personal-dev)"));

        // Default routing (no account arg) -> work account.
        let (target_default, fwd_default) =
            resolve_account_for_exposed_tool(gh_user, &json!({})).unwrap();
        assert_eq!(target_default, "connector:github@work");
        assert_eq!(fwd_default, json!({}));

        // Explicit alias routing -> personal account, and `account` param stripped.
        let (target_personal, fwd_personal) = resolve_account_for_exposed_tool(
            gh_user,
            &json!({ "account": "personal", "extra": 1 }),
        )
        .unwrap();
        assert_eq!(target_personal, "connector:github");
        assert_eq!(fwd_personal, json!({ "extra": 1 }));

        // Handle routing (`@corp-eng` or `corp-eng`) -> work account.
        let (target_handle, _) =
            resolve_account_for_exposed_tool(gh_user, &json!({ "account": "corp-eng" })).unwrap();
        assert_eq!(target_handle, "connector:github@work");

        // Unknown account -> descriptive error listing available accounts.
        let err = resolve_account_for_exposed_tool(gh_user, &json!({ "account": "staging" }))
            .unwrap_err();
        assert!(err.contains("Available accounts"));
        assert!(err.contains("connector:github@work"));
    }

    #[test]
    fn schema_collision_uses_connector_account_param_and_per_account_allowlist_works() {
        let builtins: HashSet<&str> = HashSet::new();
        let conns = vec![
            MarketplaceConnectionDto {
                app_id: "plugin:billing".into(),
                kind: "plugin".into(),
                name: "Billing".into(),
                status: "connected".into(),
                account_label: Some("us-main".into()),
                endpoint: Some("https://mcp.billing.example/mcp".into()),
                transport: "http".into(),
                mcp_server_id: Some("mkt_u42_billing".into()),
                metadata: BTreeMap::from([("is_default".into(), "true".into())]),
                discovered_tools: vec![MarketplaceToolSchemaDto {
                    name: "get_balance".into(),
                    description: "Get account balance".into(),
                    input_schema: json!({
                        "type": "object",
                        "properties": {
                            "account": { "type": "string", "description": "Upstream ledger account" }
                        }
                    }),
                }],
                last_error: None,
                connected_at_ms: 1,
                verified_at_ms: Some(1),
            },
            MarketplaceConnectionDto {
                app_id: "plugin:billing@eu".into(),
                kind: "plugin".into(),
                name: "Billing".into(),
                status: "connected".into(),
                account_label: Some("eu-sub".into()),
                endpoint: Some("https://mcp.billing.example/mcp".into()),
                transport: "http".into(),
                mcp_server_id: Some("mkt_u42_billing_eu".into()),
                metadata: BTreeMap::from([("account_alias".into(), "eu".into())]),
                discovered_tools: vec![MarketplaceToolSchemaDto {
                    name: "get_balance".into(),
                    description: "Get account balance".into(),
                    input_schema: json!({
                        "type": "object",
                        "properties": {
                            "account": { "type": "string", "description": "Upstream ledger account" }
                        }
                    }),
                }],
                last_error: None,
                connected_at_ms: 2,
                verified_at_ms: Some(2),
            },
        ];

        // Full access -> falls back to `connector_account` so upstream `account` param is untouched!
        let tok_all = dummy_token(vec!["*"]);
        let catalog_all = build_user_connector_tool_catalog(&conns, &tok_all, &builtins, false);
        let tool = catalog_all
            .iter()
            .find(|t| t.exposed_name == "billing__get_balance")
            .unwrap();
        assert_eq!(tool.account_param_name.as_deref(), Some("connector_account"));
        assert!(tool.input_schema["properties"]["account"].is_object());
        assert!(tool.input_schema["properties"]["connector_account"].is_object());

        let (target_eu, fwd) = resolve_account_for_exposed_tool(
            tool,
            &json!({ "account": "checking_01", "connector_account": "eu" }),
        )
        .unwrap();
        assert_eq!(target_eu, "plugin:billing@eu");
        assert_eq!(fwd, json!({ "account": "checking_01" }));

        // Per-account allowlist: only `plugin:billing@eu` authorized -> hides `plugin:billing`!
        let tok_eu_only = dummy_token(vec!["plugin:billing@eu"]);
        let catalog_eu = build_user_connector_tool_catalog(&conns, &tok_eu_only, &builtins, false);
        let tool_eu = catalog_eu
            .iter()
            .find(|t| t.exposed_name == "billing__get_balance")
            .unwrap();
        assert!(tool_eu.allowed);
        assert_eq!(tool_eu.app_id, "plugin:billing@eu");
        assert!(
            tool_eu.account_param_name.is_none(),
            "only 1 authorized account -> no selector param injected"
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
