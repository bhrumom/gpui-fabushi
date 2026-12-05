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

pub mod registry;
mod relay_http;
pub mod stdio_pool;
pub mod tool_relay;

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

/// Errors produced by [`FabushiMcpHub`].
#[derive(Debug, Error)]
pub enum McpHubError {
    #[error("stdio MCP error: {0}")]
    Stdio(#[from] StdioMcpError),
    #[error("loopback tool relay error: {0}")]
    Relay(#[from] RelayError),
    #[error("tool catalog registration error: {0}")]
    Catalog(#[from] CatalogError),
    #[error("MCP tool `{tool_name}` is not registered")]
    UnknownTool { tool_name: String },
    #[error("MCP tool `{tool_name}` requires user approval: {reason}")]
    ApprovalRequired {
        tool_name: String,
        args_sha256: String,
        reason: String,
    },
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
        let auth =
            self.registry
                .authorize_tool_call(&self.approvals, session_id, tool_name, raw_args);
        let clean_args = match auth {
            McpAuthorizationOutcome::UnknownTool => {
                return Err(McpHubError::UnknownTool {
                    tool_name: tool_name.to_string(),
                });
            }
            McpAuthorizationOutcome::RequiresApproval {
                args_sha256,
                reason,
                ..
            } => {
                return Err(McpHubError::ApprovalRequired {
                    tool_name: tool_name.to_string(),
                    args_sha256,
                    reason,
                });
            }
            McpAuthorizationOutcome::Allowed { sanitized_args, .. } => sanitized_args,
        };

        let rpc_params = serde_json::json!({
            "name": tool_name,
            "arguments": clean_args,
        });
        let result = self
            .stdio_pool
            .call_jsonrpc(logical_server_id, config, "tools/call", rpc_params)
            .await?;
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
