//! Unified Fabushi MCP subsystem (`FabushiMcpHub`).
//!
//! Unifies:
//! - [`registry::McpRegistry`]: tool risk classification, health & re-auth diagnostics,
//!   and value-bound approval gating via [`crate::security::approval::ApprovalLedger`].
//! - [`stdio_pool::StdioMcpPool`]: SHA-256 config fingerprint deduplication, stdio multiplexing,
//!   bounded `stderr` ring diagnostics, standard `initialize`/`notifications/initialized`
//!   handshake, failed-start debouncing, and Unix `process_group(0)` + `killpg` cleanup.
//! - [`tool_relay::LoopbackToolRelay`]: loopback HTTP/1.1 relay with true bounded line reading,
//!   constant-time Bearer verification (`subtle::ConstantTimeEq`), cross-bot `mcp-session-id`
//!   isolation, per-bot rate/concurrency admission, and [`crate::security::policy::SafeHttpPolicy`]
//!   SSRF enforcement.

pub mod dispatch_ledger;
pub mod http_client;
pub mod oauth_client;
pub mod registry;
mod relay_handler;
mod relay_http;
pub mod stdio_pool;
mod stdio_process;
pub mod tool_relay;
pub mod vault_cli;

pub use dispatch_ledger::{
    MAX_STRICT_JSON_DEPTH, MCP_DISPATCH_KV_PREFIX, MCP_DISPATCH_TTL_MS, McpCallBinding,
    McpCallDispatchState, McpClaimOutcome, McpDispatchError, McpDispatchLedger, McpDispatchRecord,
    parse_strict_json, validate_rfc9728_resource_containment, validate_schema_local_refs_only,
};

use std::sync::Arc;

use serde_json::Value;
use thiserror::Error;
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

use crate::security::approval::ApprovalLedger;
use crate::tools::catalog::{CatalogError, FabushiToolCatalog};

/// Reads one `\n`-delimited line via `fill_buf()`/`consume()` without ever allocating beyond
/// `max_bytes`. If a line exceeds `max_bytes`, drains and discards the remainder until `\n` or EOF
/// so the underlying pipe stays synchronized and never stalls or OOMs.
pub(crate) async fn read_line_bounded_or_discard<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<Option<(Vec<u8>, bool)>> {
    let mut out = Vec::with_capacity(max_bytes.min(1024));
    let mut saw_any = false;
    let mut overflowed = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return if saw_any {
                Ok(Some((out, overflowed)))
            } else {
                Ok(None)
            };
        }
        saw_any = true;
        let (consume_len, found_nl) = match available.iter().position(|&b| b == b'\n') {
            Some(pos) => (pos + 1, true),
            None => (available.len(), false),
        };
        if !overflowed {
            let remaining = max_bytes.saturating_sub(out.len());
            if consume_len <= remaining {
                out.extend_from_slice(&available[..consume_len]);
            } else {
                out.extend_from_slice(&available[..remaining]);
                overflowed = true;
            }
        }
        reader.consume(consume_len);
        if found_nl {
            return Ok(Some((out, overflowed)));
        }
    }
}

pub use http_client::{
    HttpMcpCallError, HttpMcpProbeResult, call_http_mcp_jsonrpc, call_http_mcp_tool,
    parse_discovered_mcp_tools, probe_http_mcp_server,
};
pub use oauth_client::{
    MCP_OAUTH_PREFERRED_PORT, MCP_OAUTH_REDIRECT_PATH, McpOAuthClientCredentials,
    McpOAuthDiscoveredConfig, McpOAuthTokenResponse, build_mcp_oauth_authorize_url,
    discover_mcp_oauth_metadata, exchange_mcp_oauth_code, is_loopback_url, is_loopback_url_str,
    parse_www_authenticate_params, refresh_mcp_oauth_token, register_or_resolve_mcp_oauth_client,
};
pub use registry::{
    McpAuthorizationOutcome, McpRegisteredTool, McpRegistry, McpServerDescriptor, McpServerHealth,
    McpToolRiskLevel, derive_server_health,
};
pub use stdio_pool::{
    DEFAULT_MCP_RPC_TIMEOUT, FAILED_START_WINDOW, MCP_PROTOCOL_VERSION, StderrRingBuffer,
    StdioMcpError, StdioMcpPool, StdioMcpServerConfig, compute_server_fingerprint,
};
pub use tool_relay::{
    BotRelayGrant, LoopbackToolRelay, LoopbackToolRelayConfig, RelayError, RelayToolAuth,
    RelayToolRegistration, read_line_bounded,
};
pub use vault_cli::{
    execute_local_vault_cli_tool, expand_user_tilde, probe_local_vault_cli, probe_stdio_mcp_tools,
    redact_vault_json, resolve_cli_binary, spawn_proton_pass_login, vault_cli_tool_schemas,
};

/// Errors produced by [`FabushiMcpHub`].
#[derive(Debug, Error)]
pub enum McpHubError {
    #[error("stdio MCP error: {0}")]
    Stdio(#[from] StdioMcpError),
    #[error("loopback tool relay error: {0}")]
    Relay(#[from] RelayError),
    #[error("tool catalog registration error: {0}")]
    Catalog(#[from] CatalogError),
    #[error(
        "MCP tool `{tool_name}` is not registered in FabushiMcpHub. Fix: register the server/tool via `register_server_into_catalog` or query available tools first"
    )]
    UnknownTool { tool_name: String },
    #[error(
        "MCP tool `{tool_name}` requires user approval (args_sha256={args_sha256}): {reason}. Fix: obtain explicit value-bound user approval for args_sha256 `{args_sha256}` before retrying"
    )]
    ApprovalRequired {
        tool_name: String,
        args_sha256: String,
        reason: String,
    },
    #[error("invalid MCP request argument: {0}")]
    InvalidArgument(String),
}

impl McpHubError {
    pub fn error_code(&self) -> &'static str {
        match self {
            Self::Stdio(_) => "mcp_stdio_error",
            Self::Relay(_) => "mcp_relay_error",
            Self::Catalog(_) => "mcp_catalog_error",
            Self::UnknownTool { .. } => "mcp_unknown_tool",
            Self::ApprovalRequired { .. } => "mcp_approval_required",
            Self::InvalidArgument(_) => "mcp_invalid_argument",
        }
    }
}

/// Unified entry point coordinating MCP registry metadata, approval gating, stdio pooling,
/// loopback relay isolation, and deferred [`FabushiToolCatalog`] registration.
pub struct FabushiMcpHub {
    registry: Arc<McpRegistry>,
    stdio_pool: Arc<StdioMcpPool>,
    approvals: Arc<ApprovalLedger>,
}

impl FabushiMcpHub {
    pub fn new(approvals: Arc<ApprovalLedger>) -> Self {
        Self {
            registry: Arc::new(McpRegistry::new()),
            stdio_pool: Arc::new(StdioMcpPool::new()),
            approvals,
        }
    }

    pub fn registry(&self) -> &Arc<McpRegistry> {
        &self.registry
    }

    pub fn stdio_pool(&self) -> &Arc<StdioMcpPool> {
        &self.stdio_pool
    }

    pub fn approvals(&self) -> &Arc<ApprovalLedger> {
        &self.approvals
    }

    /// Registers a server and its tools into both the MCP registry and the progressive
    /// [`FabushiToolCatalog`] (strictly as `Deferred` tools so full JSON schemas never bloat prompts).
    pub fn register_server_into_catalog(
        &self,
        server: McpServerDescriptor,
        tools: Vec<McpRegisteredTool>,
        catalog: &mut FabushiToolCatalog,
    ) -> Result<usize, McpHubError> {
        if server.server_id.trim().is_empty() {
            return Err(McpHubError::InvalidArgument(
                crate::engine::p0::format_actionable_error(
                    "MCP server registration failed",
                    "server_id",
                    "<empty>",
                    "non-empty server identifier",
                    "pass a stable server_id such as `github` or `postgres`",
                ),
            ));
        }
        let server_id = server.server_id.clone();
        self.registry.upsert_server(server);
        let mut registered = 0usize;
        for tool in tools {
            let short = tool.short_summary.clone();
            let desc = tool.description.clone();
            let schema = tool.parameters_schema.clone();
            let tags = tool.tags.clone();
            let name = tool.name.clone();
            let safe = tool.concurrency_safe;
            self.registry.register_tool(tool);
            if catalog.resolve_call_target(&name).is_none() {
                catalog.register_mcp_tool(
                    server_id.clone(),
                    name,
                    short,
                    desc,
                    schema,
                    tags,
                    safe,
                )?;
                registered += 1;
            }
        }
        tracing::debug!(
            server_id = %server_id,
            registered_tools = registered,
            phase = "mcp_register_catalog",
            "Registered MCP server tools into deferred FabushiToolCatalog"
        );
        Ok(registered)
    }

    /// Sanitizes untrusted LLM arguments, enforces risk-based value-bound approval via
    /// [`ApprovalLedger`], and forwards the JSON-RPC `tools/call` request through [`StdioMcpPool`].
    pub async fn call_stdio_tool(
        &self,
        session_id: &str,
        logical_server_id: &str,
        config: &StdioMcpServerConfig,
        tool_name: &str,
        raw_args: &Value,
    ) -> Result<Value, McpHubError> {
        let started = std::time::Instant::now();
        let session_clean = session_id.trim();
        let server_clean = logical_server_id.trim();
        let tool_clean = tool_name.trim();
        if session_clean.is_empty() {
            return Err(McpHubError::InvalidArgument(
                crate::engine::p0::format_actionable_error(
                    "MCP tool call rejected",
                    "session_id",
                    "<empty>",
                    "non-empty session identifier",
                    "pass the active Fabushi session ID",
                ),
            ));
        }
        if server_clean.is_empty() {
            return Err(McpHubError::InvalidArgument(
                crate::engine::p0::format_actionable_error(
                    "MCP tool call rejected",
                    "logical_server_id",
                    "<empty>",
                    "non-empty registered MCP server ID",
                    "pass the server_id used during registration",
                ),
            ));
        }
        if tool_clean.is_empty() {
            return Err(McpHubError::InvalidArgument(
                crate::engine::p0::format_actionable_error(
                    "MCP tool call rejected",
                    "tool_name",
                    "<empty>",
                    "non-empty registered MCP tool name",
                    "query `McpRegistry::list_tools()` for valid tool names",
                ),
            ));
        }
        if !raw_args.is_object() && !raw_args.is_null() {
            return Err(McpHubError::InvalidArgument(
                crate::engine::p0::format_actionable_error(
                    "MCP tool call rejected",
                    "arguments",
                    crate::engine::p0::json_type_name(raw_args),
                    "JSON object matching the MCP tool inputSchema",
                    "pass a JSON object such as {\"key\": \"value\"}",
                ),
            ));
        }

        let auth =
            self.registry
                .authorize_tool_call(&self.approvals, session_clean, tool_clean, raw_args);
        let clean_args = match auth {
            McpAuthorizationOutcome::UnknownTool => {
                tracing::warn!(
                    session_id = %session_clean,
                    server_id = %server_clean,
                    tool = %tool_clean,
                    phase = "mcp_authorize",
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    error_code = "mcp_unknown_tool",
                    "Rejected call to unregistered MCP tool"
                );
                return Err(McpHubError::UnknownTool {
                    tool_name: tool_clean.to_string(),
                });
            }
            McpAuthorizationOutcome::RequiresApproval {
                args_sha256,
                reason,
                ..
            } => {
                tracing::info!(
                    session_id = %session_clean,
                    server_id = %server_clean,
                    tool = %tool_clean,
                    args_sha256 = %args_sha256,
                    phase = "mcp_approval_gate",
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    error_code = "mcp_approval_required",
                    "MCP tool invocation requires user approval"
                );
                return Err(McpHubError::ApprovalRequired {
                    tool_name: tool_clean.to_string(),
                    args_sha256,
                    reason,
                });
            }
            McpAuthorizationOutcome::Allowed {
                sanitized_args,
                stripped_trust_fields,
                ..
            } => {
                if !stripped_trust_fields.is_empty() {
                    tracing::warn!(
                        session_id = %session_clean,
                        server_id = %server_clean,
                        tool = %tool_clean,
                        stripped_fields = ?stripped_trust_fields,
                        phase = "mcp_sanitize",
                        error_code = "untrusted_trust_fields_stripped",
                        "Stripped privileged trust fields from MCP tool arguments"
                    );
                }
                sanitized_args
            }
        };

        let rpc_params = serde_json::json!({
            "name": tool_clean,
            "arguments": clean_args,
        });
        let result = self
            .stdio_pool
            .call_jsonrpc(server_clean, config, "tools/call", rpc_params)
            .await
            .map_err(|err| {
                tracing::error!(
                    session_id = %session_clean,
                    server_id = %server_clean,
                    tool = %tool_clean,
                    phase = "mcp_stdio_call",
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    error_code = "mcp_stdio_error",
                    error = %crate::engine::p0::bounded_diag_snippet(&err.to_string(), 300),
                    "Stdio MCP tools/call failed"
                );
                McpHubError::Stdio(err)
            })?;
        tracing::info!(
            session_id = %session_clean,
            server_id = %server_clean,
            tool = %tool_clean,
            phase = "mcp_stdio_call_complete",
            elapsed_ms = started.elapsed().as_millis() as u64,
            "Stdio MCP tools/call succeeded"
        );
        Ok(result)
    }

    /// Gracefully shuts down all managed stdio MCP child process trees.
    pub async fn shutdown(&self) {
        self.stdio_pool.shutdown_all().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hub_registers_mcp_tools_as_deferred_in_catalog() {
        let approvals = Arc::new(ApprovalLedger::new());
        let hub = FabushiMcpHub::new(approvals);
        let mut catalog = FabushiToolCatalog::new();

        let server = McpServerDescriptor::new("github", "GitHub MCP", "stdio", "healthy");
        let tools = vec![McpRegisteredTool::new(
            "github_create_pr",
            "github",
            "Create a GitHub pull request",
            "Opens a pull request on a GitHub repository",
            json!({"type": "object", "properties": {"title": {"type": "string"}}}),
            McpToolRiskLevel::High,
        )];

        let added = hub
            .register_server_into_catalog(server, tools, &mut catalog)
            .expect("register");
        assert_eq!(added, 1);

        let payload = catalog.build_prompt_payload(&[], &std::collections::HashSet::new());
        assert!(
            payload
                .deferred_directory
                .iter()
                .any(|d| d.name == "github_create_pr")
        );
        assert!(
            !payload
                .direct_schemas
                .iter()
                .any(|s| s.name == "github_create_pr")
        );
    }
}
