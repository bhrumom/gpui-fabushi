//! Unified MCP server registry, health diagnostics, risk classification, and value-bound approvals.

use std::collections::BTreeMap;

use chrono::Utc;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::security::approval::{
    ApprovalCheckResult, ApprovalLedger, canonical_args_sha256, sanitize_tool_arguments,
};

/// Sensitivity tier for an MCP connector or tool.
///
/// Connectors and tools classified as [`McpToolSensitivity::Vault`] are strictly excluded from
/// `allowed_connector_ids: ["*"]` wildcard expansion and require single-use value-bound approvals
/// for non-read-only operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
pub enum McpToolSensitivity {
    #[default]
    Standard,
    Sensitive,
    Vault,
}

impl McpToolSensitivity {
    pub fn is_excluded_from_connector_wildcard(self) -> bool {
        matches!(self, Self::Vault)
    }

    pub fn requires_single_use_approval(self) -> bool {
        matches!(self, Self::Vault)
    }
}

/// Strips an optional `@account` selector from a connector `app_id`.
pub fn canonical_base_connector_id(app_id: &str) -> &str {
    app_id
        .trim()
        .split_once('@')
        .map(|(base, _)| base)
        .unwrap_or_else(|| app_id.trim())
}

/// Returns `true` when `connector_id` refers to a built-in or namespaced Vault connector.
pub fn is_vault_connector_id(connector_id: &str) -> bool {
    let base = canonical_base_connector_id(connector_id).to_ascii_lowercase();
    let stripped = base
        .strip_prefix("connector:")
        .or_else(|| base.strip_prefix("plugin:"))
        .or_else(|| base.strip_prefix("custom:"))
        .unwrap_or(&base);
    matches!(
        stripped,
        "onepassword" | "1password" | "bitwarden" | "protonpass" | "proton_pass" | "fabushi_vault" | "vault"
    ) || stripped.starts_with("vault_")
        || stripped.starts_with("vault:")
}

/// Evaluates `allowed_connector_ids` with mandatory `sensitivity: Vault` wildcard exclusion.
///
/// - `Standard` / `Sensitive` connectors match empty `allowed_connector_ids`, `"*"`, or an
///   explicit `app_id` / canonical base `app_id` entry.
/// - `Vault` connectors NEVER match empty `allowed_connector_ids` or `"*"` — they must be
///   explicitly listed by `app_id` or canonical base `app_id`.
pub fn is_connector_allowed_under_allowlist(
    allowed_connector_ids: &[String],
    app_id: &str,
    sensitivity: McpToolSensitivity,
) -> bool {
    let trimmed_app = app_id.trim();
    if trimmed_app.is_empty() {
        return false;
    }
    let base_id = canonical_base_connector_id(trimmed_app);
    let effective_vault =
        sensitivity.is_excluded_from_connector_wildcard() || is_vault_connector_id(trimmed_app);
    if effective_vault {
        return allowed_connector_ids.iter().any(|allowed| {
            let a = allowed.trim();
            !a.is_empty()
                && a != "*"
                && (a.eq_ignore_ascii_case(trimmed_app) || a.eq_ignore_ascii_case(base_id))
        });
    }
    if allowed_connector_ids.is_empty()
        || allowed_connector_ids.iter().any(|allowed| allowed.trim() == "*")
    {
        return true;
    }
    allowed_connector_ids.iter().any(|allowed| {
        let a = allowed.trim();
        a == trimmed_app || a == base_id
    })
}

/// Risk level governing whether an MCP tool requires explicit value-bound user approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpToolRiskLevel {
    ReadOnly,
    Low,
    Medium,
    High,
    CriticalDestructive,
}

impl McpToolRiskLevel {
    pub fn requires_approval(self) -> bool {
        matches!(self, Self::Medium | Self::High | Self::CriticalDestructive)
    }

    pub fn is_concurrency_safe_default(self) -> bool {
        matches!(self, Self::ReadOnly)
    }
}

/// Real-time health state derived for an external MCP server or integration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpServerHealth {
    Healthy,
    Degraded,
    AuthRequired,
    Unhealthy,
}

/// Derives `(health, requires_reauth, recovery_hint)` deterministically from status + last error.
pub fn derive_server_health(
    status: &str,
    last_error: Option<&str>,
) -> (McpServerHealth, bool, Option<String>) {
    let st = status.trim().to_ascii_lowercase();
    let err = last_error.map(str::trim).unwrap_or("").to_ascii_lowercase();

    let auth_markers = [
        "401",
        "403",
        "unauthorized",
        "unauthenticated",
        "sign-in-needed",
        "token expired",
        "invalid_grant",
        "reauth",
    ];
    if st == "auth_required" || st == "expired" || auth_markers.iter().any(|m| err.contains(m)) {
        return (
            McpServerHealth::AuthRequired,
            true,
            Some("Re-authenticate connector credentials via host settings.".to_string()),
        );
    }

    if matches!(st.as_str(), "error" | "failed" | "offline" | "disconnected") {
        return (
            McpServerHealth::Unhealthy,
            false,
            Some("Inspect server stderr diagnostics and restart MCP connection.".to_string()),
        );
    }

    if !err.is_empty() || st == "degraded" {
        return (
            McpServerHealth::Degraded,
            false,
            Some("Recent error observed; verify upstream availability.".to_string()),
        );
    }

    (McpServerHealth::Healthy, false, None)
}

/// Non-secret runtime metadata for a registered MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerDescriptor {
    pub server_id: String,
    pub display_name: String,
    pub transport: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    pub health: McpServerHealth,
    pub requires_reauth: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_hint: Option<String>,
    #[serde(default)]
    pub sensitivity: McpToolSensitivity,
    pub updated_at_ms: i64,
}

impl McpServerDescriptor {
    pub fn new(
        server_id: impl Into<String>,
        display_name: impl Into<String>,
        transport: impl Into<String>,
        status: impl Into<String>,
    ) -> Self {
        let server_id_str = server_id.into();
        let sensitivity = if is_vault_connector_id(&server_id_str) {
            McpToolSensitivity::Vault
        } else {
            McpToolSensitivity::Standard
        };
        let status_str = status.into();
        let (health, requires_reauth, recovery_hint) = derive_server_health(&status_str, None);
        Self {
            server_id: server_id_str,
            display_name: display_name.into(),
            transport: transport.into(),
            status: status_str,
            endpoint: None,
            health,
            requires_reauth,
            last_error: None,
            recovery_hint,
            sensitivity,
            updated_at_ms: Utc::now().timestamp_millis(),
        }
    }

    pub fn with_sensitivity(mut self, sensitivity: McpToolSensitivity) -> Self {
        self.sensitivity = sensitivity;
        self
    }

    /// Updates status and optional last error, recomputing health diagnostics consistently.
    /// Secrets embedded in `last_error` are redacted and bounded before storage or logging.
    pub fn record_status(&mut self, status: impl Into<String>, last_error: Option<String>) {
        self.status = status.into();
        let safe_error = last_error.map(|e| crate::engine::p0::bounded_diag_snippet(&e, 512));
        let (health, requires_reauth, recovery_hint) =
            derive_server_health(&self.status, safe_error.as_deref());
        self.health = health;
        self.requires_reauth = requires_reauth;
        self.last_error = safe_error;
        self.recovery_hint = recovery_hint;
        self.updated_at_ms = Utc::now().timestamp_millis();
        if matches!(
            self.health,
            McpServerHealth::AuthRequired | McpServerHealth::Unhealthy
        ) {
            tracing::warn!(
                server_id = %self.server_id,
                transport = %self.transport,
                health = ?self.health,
                requires_reauth = self.requires_reauth,
                phase = "mcp_server_health",
                error_code = if self.requires_reauth { "mcp_auth_required" } else { "mcp_server_unhealthy" },
                error = self.last_error.as_deref().unwrap_or(""),
                "MCP server transitioned to unhealthy/auth-required state"
            );
        }
    }
}

/// Tool definition registered under a specific MCP server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpRegisteredTool {
    pub name: String,
    pub server_id: String,
    pub short_summary: String,
    pub description: String,
    pub parameters_schema: Value,
    pub risk_level: McpToolRiskLevel,
    #[serde(default)]
    pub sensitivity: McpToolSensitivity,
    pub tags: Vec<String>,
    pub concurrency_safe: bool,
}

impl McpRegisteredTool {
    pub fn new(
        name: impl Into<String>,
        server_id: impl Into<String>,
        short_summary: impl Into<String>,
        description: impl Into<String>,
        parameters_schema: Value,
        risk_level: McpToolRiskLevel,
    ) -> Self {
        let name_str = name.into();
        let server_id_str = server_id.into();
        let sensitivity = if is_vault_connector_id(&server_id_str)
            || name_str.to_ascii_lowercase().starts_with("vault_")
        {
            McpToolSensitivity::Vault
        } else {
            McpToolSensitivity::Standard
        };
        Self {
            name: name_str,
            server_id: server_id_str,
            short_summary: short_summary.into(),
            description: description.into(),
            parameters_schema,
            risk_level,
            sensitivity,
            tags: Vec::new(),
            concurrency_safe: risk_level.is_concurrency_safe_default(),
        }
    }

    pub fn with_sensitivity(mut self, sensitivity: McpToolSensitivity) -> Self {
        self.sensitivity = sensitivity;
        self
    }
}

/// Result of authorizing an MCP tool invocation against risk rules and [`ApprovalLedger`].
#[derive(Debug, Clone, PartialEq)]
pub enum McpAuthorizationOutcome {
    UnknownTool,
    Allowed {
        sanitized_args: Value,
        stripped_trust_fields: Vec<String>,
        args_sha256: String,
    },
    RequiresApproval {
        sanitized_args: Value,
        stripped_trust_fields: Vec<String>,
        args_sha256: String,
        risk_level: McpToolRiskLevel,
        reason: String,
    },
}

#[derive(Debug, Default)]
struct RegistryInner {
    servers: BTreeMap<String, McpServerDescriptor>,
    tools: BTreeMap<String, McpRegisteredTool>,
}

/// Thread-safe registry of MCP servers, health diagnostics, and risk-gated tool metadata.
#[derive(Debug, Default)]
pub struct McpRegistry {
    inner: RwLock<RegistryInner>,
}

impl McpRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn upsert_server(&self, descriptor: McpServerDescriptor) {
        let mut inner = self.inner.write();
        inner
            .servers
            .insert(descriptor.server_id.clone(), descriptor);
    }

    pub fn update_server_health(
        &self,
        server_id: &str,
        status: &str,
        last_error: Option<String>,
    ) -> bool {
        let mut inner = self.inner.write();
        if let Some(server) = inner.servers.get_mut(server_id) {
            server.record_status(status, last_error);
            true
        } else {
            false
        }
    }

    pub fn list_servers(&self) -> Vec<McpServerDescriptor> {
        self.inner.read().servers.values().cloned().collect()
    }

    pub fn diagnose_unhealthy_servers(&self) -> Vec<McpServerDescriptor> {
        self.inner
            .read()
            .servers
            .values()
            .filter(|s| s.health != McpServerHealth::Healthy)
            .cloned()
            .collect()
    }

    pub fn register_tool(&self, tool: McpRegisteredTool) {
        let mut inner = self.inner.write();
        inner.tools.insert(tool.name.clone(), tool);
    }

    pub fn remove_server(&self, server_id: &str) -> usize {
        let mut inner = self.inner.write();
        inner.servers.remove(server_id);
        let before = inner.tools.len();
        inner.tools.retain(|_, t| t.server_id != server_id);
        before - inner.tools.len()
    }

    pub fn get_tool(&self, name: &str) -> Option<McpRegisteredTool> {
        self.inner.read().tools.get(name.trim()).cloned()
    }

    pub fn list_tools(&self) -> Vec<McpRegisteredTool> {
        self.inner.read().tools.values().cloned().collect()
    }

    /// Sanitizes untrusted arguments and enforces value-bound approval for Medium+ risk tools.
    ///
    /// - `ReadOnly` / `Low` tools execute directly with sanitized arguments.
    /// - `Medium` / `High` / `CriticalDestructive` tools must match an atomic single-use grant
    ///   or exact session argument-hash grant inside `ledger` (never prefix-generalized).
    pub fn authorize_tool_call(
        &self,
        ledger: &ApprovalLedger,
        session_id: &str,
        tool_name: &str,
        raw_args: &Value,
    ) -> McpAuthorizationOutcome {
        let Some(tool) = self.get_tool(tool_name) else {
            return McpAuthorizationOutcome::UnknownTool;
        };

        let sanitized = sanitize_tool_arguments(raw_args);
        let args_sha256 = canonical_args_sha256(&sanitized.value);

        let vault_non_readonly = tool.sensitivity.requires_single_use_approval()
            && tool.risk_level != McpToolRiskLevel::ReadOnly;
        if !tool.risk_level.requires_approval() && !vault_non_readonly {
            return McpAuthorizationOutcome::Allowed {
                sanitized_args: sanitized.value,
                stripped_trust_fields: sanitized.stripped_fields,
                args_sha256,
            };
        }

        match ledger.check_and_consume(session_id, &tool.name, &sanitized.value, None) {
            ApprovalCheckResult::ApprovedOnceConsumed { .. } => {
                McpAuthorizationOutcome::Allowed {
                    sanitized_args: sanitized.value,
                    stripped_trust_fields: sanitized.stripped_fields,
                    args_sha256,
                }
            }
            ApprovalCheckResult::ApprovedSessionExact { .. }
                if !tool.sensitivity.requires_single_use_approval() =>
            {
                McpAuthorizationOutcome::Allowed {
                    sanitized_args: sanitized.value,
                    stripped_trust_fields: sanitized.stripped_fields,
                    args_sha256,
                }
            }
            ApprovalCheckResult::ApprovedSessionExact { .. }
            | ApprovalCheckResult::ApprovedSafeReadOnly { .. }
            | ApprovalCheckResult::ApprovedSessionPrefix { .. }
            | ApprovalCheckResult::RequiresApproval { .. } => {
                McpAuthorizationOutcome::RequiresApproval {
                    sanitized_args: sanitized.value,
                    stripped_trust_fields: sanitized.stripped_fields,
                    args_sha256,
                    risk_level: tool.risk_level,
                    reason: format!(
                        "MCP tool `{}` ({:?}) requires explicit value-bound approval",
                        tool.name, tool.risk_level
                    ),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn health_diagnostics_detect_auth_and_degraded_states() {
        let registry = McpRegistry::new();
        registry.upsert_server(McpServerDescriptor::new(
            "slack",
            "Slack",
            "http",
            "connected",
        ));
        assert!(registry.diagnose_unhealthy_servers().is_empty());

        registry.update_server_health(
            "slack",
            "connected",
            Some("HTTP 401 unauthorized: token expired".to_string()),
        );
        let issues = registry.diagnose_unhealthy_servers();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].health, McpServerHealth::AuthRequired);
        assert!(issues[0].requires_reauth);
    }

    #[test]
    fn high_risk_mcp_tool_enforces_sanitized_value_bound_single_use_approval() {
        let registry = McpRegistry::new();
        let ledger = ApprovalLedger::new();

        registry.register_tool(McpRegisteredTool::new(
            "db_read",
            "pg",
            "Read SQL rows",
            "Read-only query",
            json!({"type": "object"}),
            McpToolRiskLevel::ReadOnly,
        ));
        registry.register_tool(McpRegisteredTool::new(
            "db_drop_table",
            "pg",
            "Drop a table",
            "Destructive SQL DDL",
            json!({"type": "object"}),
            McpToolRiskLevel::CriticalDestructive,
        ));

        // ReadOnly executes without approval, while still stripping trust fields.
        let ro = registry.authorize_tool_call(
            &ledger,
            "sess-1",
            "db_read",
            &json!({"sql": "SELECT 1", "approveNode": true}),
        );
        match ro {
            McpAuthorizationOutcome::Allowed {
                sanitized_args,
                stripped_trust_fields,
                ..
            } => {
                assert_eq!(sanitized_args, json!({"sql": "SELECT 1"}));
                assert_eq!(stripped_trust_fields, vec!["approveNode".to_string()]);
            }
            other => panic!("unexpected outcome: {other:?}"),
        }

        // Critical tool blocked initially.
        let raw_drop = json!({"table": "users", "userControlled": true});
        let blocked = registry.authorize_tool_call(&ledger, "sess-1", "db_drop_table", &raw_drop);
        assert!(matches!(
            blocked,
            McpAuthorizationOutcome::RequiresApproval { .. }
        ));

        // Approve once against sanitized args: first call passes, second call is blocked again.
        ledger.grant_once("sess-1", "db_drop_table", &json!({"table": "users"}));
        let first = registry.authorize_tool_call(&ledger, "sess-1", "db_drop_table", &raw_drop);
        assert!(matches!(first, McpAuthorizationOutcome::Allowed { .. }));

        let second = registry.authorize_tool_call(&ledger, "sess-1", "db_drop_table", &raw_drop);
        assert!(matches!(
            second,
            McpAuthorizationOutcome::RequiresApproval { .. }
        ));
    }
    #[test]
    fn vault_sensitivity_excludes_wildcard_and_rejects_session_reusable_approval() {
        assert!(is_connector_allowed_under_allowlist(
            &["*".to_string()],
            "connector:github",
            McpToolSensitivity::Standard,
        ));
        assert!(!is_connector_allowed_under_allowlist(
            &["*".to_string()],
            "connector:onepassword",
            McpToolSensitivity::Vault,
        ));
        assert!(!is_connector_allowed_under_allowlist(
            &[],
            "connector:bitwarden@work",
            McpToolSensitivity::Standard,
        ));
        assert!(is_connector_allowed_under_allowlist(
            &["connector:bitwarden".to_string()],
            "connector:bitwarden@work",
            McpToolSensitivity::Vault,
        ));

        let registry = McpRegistry::new();
        let ledger = ApprovalLedger::new();
        registry.register_tool(
            McpRegisteredTool::new(
                "vault_blind_fill",
                "connector:fabushi_vault",
                "Blind-fill credential",
                "Brokered blind fill",
                json!({"type": "object"}),
                McpToolRiskLevel::High,
            )
            .with_sensitivity(McpToolSensitivity::Vault),
        );

        let args = json!({"account_id": "acct_1", "origin": "https://github.com"});
        // Session-reusable approval MUST NOT satisfy a Vault-sensitivity tool!
        ledger.grant_session_exact("sess-v", "vault_blind_fill", &args);
        let denied_session =
            registry.authorize_tool_call(&ledger, "sess-v", "vault_blind_fill", &args);
        assert!(matches!(
            denied_session,
            McpAuthorizationOutcome::RequiresApproval { .. }
        ));

        // Single-batch-single-use grant_once succeeds once and is immediately consumed.
        let ledger_once = ApprovalLedger::new();
        ledger_once.grant_once("sess-v", "vault_blind_fill", &args);
        assert!(matches!(
            registry.authorize_tool_call(&ledger_once, "sess-v", "vault_blind_fill", &args),
            McpAuthorizationOutcome::Allowed { .. }
        ));
        assert!(matches!(
            registry.authorize_tool_call(&ledger_once, "sess-v", "vault_blind_fill", &args),
            McpAuthorizationOutcome::RequiresApproval { .. }
        ));
    }
}
