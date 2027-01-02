//! Vault sensitivity classification, wildcard allowlist exclusion, and default-off `vault:*`
//! OAuth scope enforcement for Official MCP and connected Marketplace connectors.

use std::collections::BTreeMap;

use fabushi_harness::mcp::{
    McpToolSensitivity, is_connector_allowed_under_allowlist, is_vault_connector_id,
};

use crate::db::mcp_oauth_store::McpVerifiedAccessToken;

/// Vault OAuth scopes supported by Official MCP.
///
/// Security invariant: These scopes are **never** part of `MCP_DEFAULT_SCOPES`, are **never**
/// auto-checked on the OAuth consent screen, and are **never** auto-granted when a user leaves
/// consent checkboxes unchecked.
pub const MCP_VAULT_SCOPES: &[&str] = &[
    "vault:read_meta",
    "vault:inject",
    "vault:manage",
];

/// Returns `true` when `scope` is one of the privileged `vault:*` OAuth scopes.
pub fn is_vault_oauth_scope(scope: &str) -> bool {
    let trimmed = scope.trim();
    trimmed.starts_with("vault:")
        || MCP_VAULT_SCOPES.contains(&trimmed)
}

/// Returns `true` if the token holds at least one `vault:*` OAuth scope.
pub fn has_any_vault_scope(scopes: &[String]) -> bool {
    scopes.iter().any(|s| is_vault_oauth_scope(s))
}

/// Determines the minimum required `vault:*` OAuth scope for an upstream Vault connector tool.
///
/// - Metadata/listing/lookup tools require `vault:read_meta` (also satisfied by `vault:inject` or `vault:manage`?
///   No: strict least-privilege — `vault:manage` satisfies all, `vault:read_meta` only satisfies read-only metadata,
///   `vault:inject` satisfies blind fill / credential injection).
pub fn required_vault_scope_for_upstream_tool(upstream_tool_name: &str) -> &'static str {
    let lower = upstream_tool_name.trim().to_ascii_lowercase();
    let is_inject = lower.contains("inject")
        || lower.contains("fill")
        || lower.contains("autofill")
        || lower.contains("blind_fill")
        || lower.contains("use_credential");
    if is_inject {
        return "vault:inject";
    }

    let is_read_meta = (lower.starts_with("list_")
        || lower.starts_with("get_")
        || lower.starts_with("search_")
        || lower.starts_with("find_")
        || lower.starts_with("lookup_")
        || lower.ends_with("_meta")
        || lower.ends_with("_status")
        || lower.contains("read_meta")
        || lower.contains("list_items")
        || lower.contains("list_vaults"))
        && !lower.contains("secret")
        && !lower.contains("password")
        && !lower.contains("decrypt")
        && !lower.contains("export");
    if is_read_meta {
        return "vault:read_meta";
    }

    "vault:manage"
}

/// Checks whether `scopes` satisfies the required `vault:*` scope for `upstream_tool_name`.
/// `vault:manage` acts as the administrative superset for Vault operations.
pub fn has_required_vault_scope_for_tool(scopes: &[String], upstream_tool_name: &str) -> bool {
    let required = required_vault_scope_for_upstream_tool(upstream_tool_name);
    scopes
        .iter()
        .any(|s| s.trim() == required || s.trim() == "vault:manage")
}

/// Classifies whether a Marketplace connection / connector carries `sensitivity: Vault`.
pub fn is_vault_sensitivity_connector(
    app_id: &str,
    setup_kind: Option<&str>,
    metadata: Option<&BTreeMap<String, String>>,
) -> bool {
    if is_vault_connector_id(app_id) {
        return true;
    }
    if setup_kind
        .map(str::trim)
        .is_some_and(|k| k.eq_ignore_ascii_case("vault"))
    {
        return true;
    }
    if let Some(meta) = metadata {
        if meta
            .get("setup_kind")
            .or_else(|| meta.get("setupKind"))
            .map(String::as_str)
            .map(str::trim)
            .is_some_and(|k| k.eq_ignore_ascii_case("vault"))
        {
            return true;
        }
        if meta
            .get("sensitivity")
            .map(String::as_str)
            .map(str::trim)
            .is_some_and(|s| s.eq_ignore_ascii_case("vault"))
        {
            return true;
        }
        if let Some(cid) = meta
            .get("connector_id")
            .or_else(|| meta.get("connectorId"))
        {
            if is_vault_connector_id(cid) {
                return true;
            }
        }
    }
    false
}

/// Evaluates whether an OAuth access token is permitted to access `app_id`.
///
/// Security rules:
/// 1. Any connector with `sensitivity: Vault` is **excluded** from empty or `"*"` wildcard
///    `allowed_connector_ids` expansion — it must be explicitly listed by ID.
/// 2. In addition to explicit connector allowlisting, Vault connectors require at least one
///    explicitly granted `vault:*` OAuth scope on the access token.
pub fn is_connector_allowed_with_vault_gate(
    verified: &McpVerifiedAccessToken,
    app_id: &str,
    metadata: Option<&BTreeMap<String, String>>,
) -> bool {
    let is_vault = is_vault_sensitivity_connector(app_id, None, metadata);
    let sensitivity = if is_vault {
        McpToolSensitivity::Vault
    } else {
        McpToolSensitivity::Standard
    };
    if !is_connector_allowed_under_allowlist(&verified.allowed_connector_ids, app_id, sensitivity) {
        return false;
    }
    if is_vault && !has_any_vault_scope(&verified.scopes) {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_token(allowed_connector_ids: Vec<&str>, scopes: Vec<&str>) -> McpVerifiedAccessToken {
        McpVerifiedAccessToken {
            token_id: "tok_1".into(),
            family_id: "fam_1".into(),
            client_id: "cli_1".into(),
            client_name: "Test MCP".into(),
            expires_at_ms: i64::MAX,
            user_id: 42,
            resource: "https://mcp.example.test/mcp".into(),
            scopes: scopes.into_iter().map(ToString::to_string).collect(),
            allowed_node_ids: vec!["*".into()],
            allowed_connector_ids: allowed_connector_ids
                .into_iter()
                .map(ToString::to_string)
                .collect(),
        }
    }

    #[test]
    fn vault_connectors_are_excluded_from_wildcard_and_require_explicit_vault_scopes() {
        // Wildcard "*" allows standard GitHub connector, even without vault:* scopes.
        let wildcard_default_tok =
            sample_token(vec!["*"], vec!["connectors:read", "connectors:use"]);
        assert!(is_connector_allowed_with_vault_gate(
            &wildcard_default_tok,
            "connector:github",
            None
        ));

        // Wildcard "*" MUST NOT expand to built-in or metadata-tagged Vault connectors!
        for vault_id in [
            "connector:onepassword",
            "connector:bitwarden@work",
            "connector:protonpass",
            "connector:fabushi_vault",
        ] {
            assert!(
                !is_connector_allowed_with_vault_gate(&wildcard_default_tok, vault_id, None),
                "wildcard must reject vault connector {vault_id}"
            );
        }

        let vault_meta = BTreeMap::from([("sensitivity".to_string(), "Vault".to_string())]);
        assert!(!is_connector_allowed_with_vault_gate(
            &wildcard_default_tok,
            "plugin:custom_vault_broker",
            Some(&vault_meta)
        ));

        // Even with vault:read_meta granted, wildcard "*" STILL must not match Vault connectors.
        let wildcard_with_vault_scope = sample_token(
            vec!["*"],
            vec!["connectors:read", "connectors:use", "vault:read_meta"],
        );
        assert!(!is_connector_allowed_with_vault_gate(
            &wildcard_with_vault_scope,
            "connector:bitwarden",
            None
        ));

        // Explicit connector ID WITHOUT vault:* scope is still rejected.
        let explicit_without_vault_scope = sample_token(
            vec!["connector:bitwarden"],
            vec!["connectors:read", "connectors:use"],
        );
        assert!(!is_connector_allowed_with_vault_gate(
            &explicit_without_vault_scope,
            "connector:bitwarden",
            None
        ));

        // Explicit connector ID + explicit vault:read_meta scope succeeds for read_meta tools only.
        let explicit_read_meta = sample_token(
            vec!["connector:bitwarden"],
            vec!["connectors:read", "connectors:use", "vault:read_meta"],
        );
        assert!(is_connector_allowed_with_vault_gate(
            &explicit_read_meta,
            "connector:bitwarden@work",
            None
        ));
        assert!(has_required_vault_scope_for_tool(
            &explicit_read_meta.scopes,
            "list_items"
        ));
        assert!(!has_required_vault_scope_for_tool(
            &explicit_read_meta.scopes,
            "blind_fill_login"
        ));
        assert!(!has_required_vault_scope_for_tool(
            &explicit_read_meta.scopes,
            "delete_credential"
        ));
    }
}
