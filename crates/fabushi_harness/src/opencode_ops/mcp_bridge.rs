#![forbid(unsafe_code)]

//! Reverse Desktop MCP Tool Bridge (`OC-F27`, `tools.rune`).
//!
//! Exposes live desktop UI capabilities (`open_file`, `open_diff`, `open_terminal`, and confined
//! `browser_*` tools) back to coding agents while strictly enforcing [`BrowserPolicy`] and
//! [`BrowserGrant::Held`] confinement.

pub use super::browser_policy::{
    ALLOWED_CDP_METHODS, AllowedUrl, BrowserGrant, BrowserPolicy, MAX_DOWNLOAD_FILENAME_CHARS,
    Refusal, detect_dos_device_segment, is_cdp_method_allowed, sanitize_download_filename,
};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};
use thiserror::Error;
use uuid::Uuid;

/// Descriptor for a reverse desktop MCP tool exposed to agents (`tools.rune`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReverseMcpToolSpec {
    pub name: String,
    pub description: String,
    pub requires_browser_grant: bool,
    pub input_schema: Value,
}

/// Incoming reverse MCP tool call from an agent turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpCall {
    pub call_id: String,
    pub tool: String,
    pub arguments: Value,
}

/// Structured desktop UI action emitted when a reverse desktop MCP tool executes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum DesktopBridgeAction {
    OpenFile {
        path: PathBuf,
        line: Option<u32>,
        column: Option<u32>,
    },
    OpenDiff {
        path: PathBuf,
        before: Option<String>,
        after: Option<String>,
        title: Option<String>,
    },
    OpenTerminal {
        cwd: PathBuf,
        command: Option<String>,
        title: Option<String>,
    },
    BrowserOpen {
        url: String,
        resolved_preview_path: Option<PathBuf>,
    },
    BrowserCdp {
        method: String,
        params: Value,
    },
    BrowserDownload {
        url: String,
        sanitized_filename: String,
    },
    BrowserInteract {
        tool: String,
        payload: Value,
    },
}

/// Recorded execution result of a reverse desktop MCP tool call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReverseMcpResult {
    pub call_id: String,
    pub tool: String,
    pub ok: bool,
    pub action: DesktopBridgeAction,
    pub payload: Value,
    pub executed_at_ms: i64,
}

/// Errors / refusals emitted by [`ReverseMcpBridge`].
#[derive(Debug, Error, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum McpBridgeError {
    #[error("unknown reverse desktop MCP tool: '{0}'")]
    UnknownTool(String),
    #[error("invalid arguments for '{tool}': {reason}")]
    InvalidArguments { tool: String, reason: String },
    #[error("browser_mcp_refusal: {0}")]
    PolicyRefusal(#[from] Refusal),
    #[error("path '{0}' escapes configured workspace root")]
    WorkspaceEscape(String),
}

/// Reverse Desktop MCP Tool Bridge (`tools.rune`) exposing desktop IDE/terminal/browser tools back
/// to agents with strict [`BrowserPolicy`] and [`BrowserGrant::Held`] confinement.
#[derive(Debug, Clone)]
pub struct ReverseMcpBridge {
    policy: BrowserPolicy,
    grant: Arc<RwLock<BrowserGrant>>,
    dispatched: Arc<RwLock<Vec<ReverseMcpResult>>>,
}

/// Alias preserving `DesktopMcpBridge` naming alongside [`ReverseMcpBridge`].
pub type DesktopMcpBridge = ReverseMcpBridge;

impl ReverseMcpBridge {
    pub fn new(workspace_root: impl Into<PathBuf>, home_dir: Option<PathBuf>) -> Self {
        Self {
            policy: BrowserPolicy::new(workspace_root, home_dir),
            grant: Arc::new(RwLock::new(BrowserGrant::None)),
            dispatched: Arc::new(RwLock::new(Vec::new())),
        }
    }

    pub fn policy(&self) -> &BrowserPolicy {
        &self.policy
    }

    /// Grants an active [`BrowserGrant::Held`] lease for `session_id`.
    pub fn grant_browser_access(&self, session_id: impl Into<String>) -> BrowserGrant {
        let held = BrowserGrant::Held {
            grant_id: format!("bgrant_{}", Uuid::new_v4().simple()),
            session_id: session_id.into(),
            granted_at_ms: Utc::now().timestamp_millis(),
        };
        if let Ok(mut g) = self.grant.write() {
            *g = held.clone();
        }
        held
    }

    /// Revokes any active browser grant so subsequent `browser_*` calls are refused cleanly.
    pub fn revoke_browser_access(&self, reason: impl Into<String>) {
        if let Ok(mut g) = self.grant.write() {
            *g = BrowserGrant::Revoked {
                reason: reason.into(),
            };
        }
    }

    pub fn current_grant(&self) -> BrowserGrant {
        self.grant
            .read()
            .map(|g| g.clone())
            .unwrap_or(BrowserGrant::None)
    }

    /// Returns the full reverse desktop MCP tool catalog (`tools.rune`).
    pub fn tool_specs(&self) -> Vec<ReverseMcpToolSpec> {
        vec![
            ReverseMcpToolSpec {
                name: "open_file".to_string(),
                description: "Open a workspace file in the desktop editor at an optional line/column.".to_string(),
                requires_browser_grant: false,
                input_schema: json!({
                    "type": "object",
                    "required": ["path"],
                    "properties": {
                        "path": { "type": "string" },
                        "line": { "type": "integer" },
                        "column": { "type": "integer" }
                    },
                    "additionalProperties": false
                }),
            },
            ReverseMcpToolSpec {
                name: "open_diff".to_string(),
                description: "Open a unified/split diff view in the desktop Review panel.".to_string(),
                requires_browser_grant: false,
                input_schema: json!({
                    "type": "object",
                    "required": ["path"],
                    "properties": {
                        "path": { "type": "string" },
                        "before": { "type": "string" },
                        "after": { "type": "string" },
                        "title": { "type": "string" }
                    },
                    "additionalProperties": false
                }),
            },
            ReverseMcpToolSpec {
                name: "open_terminal".to_string(),
                description: "Open or focus an integrated workspace terminal pane.".to_string(),
                requires_browser_grant: false,
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "cwd": { "type": "string" },
                        "command": { "type": "string" },
                        "title": { "type": "string" }
                    },
                    "additionalProperties": false
                }),
            },
            ReverseMcpToolSpec {
                name: "browser_open".to_string(),
                description: "Open a URL or confined oc-preview:// workspace preview inside the built-in browser (requires BrowserGrant::Held).".to_string(),
                requires_browser_grant: true,
                input_schema: json!({
                    "type": "object",
                    "required": ["url"],
                    "properties": { "url": { "type": "string" } },
                    "additionalProperties": false
                }),
            },
            ReverseMcpToolSpec {
                name: "browser_navigate".to_string(),
                description: "Navigate the active confined browser tab to an allowed URL (requires BrowserGrant::Held).".to_string(),
                requires_browser_grant: true,
                input_schema: json!({
                    "type": "object",
                    "required": ["url"],
                    "properties": { "url": { "type": "string" } },
                    "additionalProperties": false
                }),
            },
            ReverseMcpToolSpec {
                name: "browser_cdp".to_string(),
                description: "Execute an allow-listed DevTools Protocol command on the confined browser tab (requires BrowserGrant::Held).".to_string(),
                requires_browser_grant: true,
                input_schema: json!({
                    "type": "object",
                    "required": ["method"],
                    "properties": {
                        "method": { "type": "string" },
                        "params": { "type": "object" }
                    },
                    "additionalProperties": false
                }),
            },
            ReverseMcpToolSpec {
                name: "browser_download".to_string(),
                description: "Download a confined resource using a sanitized download filename (requires BrowserGrant::Held).".to_string(),
                requires_browser_grant: true,
                input_schema: json!({
                    "type": "object",
                    "required": ["url", "filename"],
                    "properties": {
                        "url": { "type": "string" },
                        "filename": { "type": "string" }
                    },
                    "additionalProperties": false
                }),
            },
            ReverseMcpToolSpec {
                name: "browser_snapshot".to_string(),
                description: "Capture an accessibility/DOM snapshot of the confined browser pane (requires BrowserGrant::Held).".to_string(),
                requires_browser_grant: true,
                input_schema: json!({
                    "type": "object",
                    "properties": { "selector": { "type": "string" } },
                    "additionalProperties": false
                }),
            },
        ]
    }

    /// Executes a reverse desktop MCP [`McpCall`], enforcing workspace confinement,
    /// [`BrowserGrant::Held`], [`BrowserPolicy`], CDP allow-listing, and download filename
    /// sanitization.
    pub fn invoke(&self, call: McpCall) -> Result<ReverseMcpResult, McpBridgeError> {
        let tool = call.tool.trim().to_string();
        if tool.starts_with("browser_") {
            let grant = self.current_grant();
            self.policy.require_grant(&grant)?;
        }

        let (action, payload) = match tool.as_str() {
            "open_file" => {
                let raw_path = required_str(&tool, &call.arguments, "path")?;
                let resolved = self.resolve_workspace_path(raw_path)?;
                let line = call
                    .arguments
                    .get("line")
                    .and_then(Value::as_u64)
                    .map(|v| v as u32);
                let column = call
                    .arguments
                    .get("column")
                    .and_then(Value::as_u64)
                    .map(|v| v as u32);
                (
                    DesktopBridgeAction::OpenFile {
                        path: resolved.clone(),
                        line,
                        column,
                    },
                    json!({
                        "opened": true,
                        "path": resolved.display().to_string(),
                        "line": line,
                        "column": column,
                    }),
                )
            }
            "open_diff" => {
                let raw_path = required_str(&tool, &call.arguments, "path")?;
                let resolved = self.resolve_workspace_path(raw_path)?;
                let before = call
                    .arguments
                    .get("before")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let after = call
                    .arguments
                    .get("after")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let title = call
                    .arguments
                    .get("title")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                (
                    DesktopBridgeAction::OpenDiff {
                        path: resolved.clone(),
                        before,
                        after,
                        title: title.clone(),
                    },
                    json!({
                        "opened": true,
                        "path": resolved.display().to_string(),
                        "title": title,
                    }),
                )
            }
            "open_terminal" => {
                let cwd = match call.arguments.get("cwd").and_then(Value::as_str) {
                    Some(raw) if !raw.trim().is_empty() => self.resolve_workspace_path(raw)?,
                    _ => self.policy.workspace_root.clone(),
                };
                let command = call
                    .arguments
                    .get("command")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let title = call
                    .arguments
                    .get("title")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                (
                    DesktopBridgeAction::OpenTerminal {
                        cwd: cwd.clone(),
                        command: command.clone(),
                        title: title.clone(),
                    },
                    json!({
                        "opened": true,
                        "cwd": cwd.display().to_string(),
                        "command": command,
                        "title": title,
                    }),
                )
            }
            "browser_open" | "browser_navigate" => {
                let url = required_str(&tool, &call.arguments, "url")?;
                let allowed = self.policy.check_url(url)?;
                let (verified_url, resolved_preview_path) = match allowed {
                    AllowedUrl::OcPreview { url, resolved_path } => (url, Some(resolved_path)),
                    AllowedUrl::Https(url) | AllowedUrl::LoopbackHttp(url) => (url, None),
                };
                (
                    DesktopBridgeAction::BrowserOpen {
                        url: verified_url.clone(),
                        resolved_preview_path: resolved_preview_path.clone(),
                    },
                    json!({
                        "navigated": true,
                        "url": verified_url,
                        "preview_path": resolved_preview_path.map(|p| p.display().to_string()),
                    }),
                )
            }
            "browser_cdp" => {
                let method = required_str(&tool, &call.arguments, "method")?;
                let params = call
                    .arguments
                    .get("params")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                self.policy.validate_cdp_command(method, &params)?;
                (
                    DesktopBridgeAction::BrowserCdp {
                        method: method.to_string(),
                        params: params.clone(),
                    },
                    json!({
                        "cdp_allowed": true,
                        "method": method,
                        "params": params,
                    }),
                )
            }
            "browser_download" => {
                let url = required_str(&tool, &call.arguments, "url")?;
                let raw_name = required_str(&tool, &call.arguments, "filename")?;
                let allowed = self.policy.check_url(url)?;
                let verified_url = match allowed {
                    AllowedUrl::OcPreview { url, .. }
                    | AllowedUrl::Https(url)
                    | AllowedUrl::LoopbackHttp(url) => url,
                };
                let sanitized = BrowserPolicy::sanitize_download_filename(raw_name);
                (
                    DesktopBridgeAction::BrowserDownload {
                        url: verified_url.clone(),
                        sanitized_filename: sanitized.clone(),
                    },
                    json!({
                        "downloaded": true,
                        "url": verified_url,
                        "filename": sanitized,
                    }),
                )
            }
            "browser_snapshot" => (
                DesktopBridgeAction::BrowserInteract {
                    tool: tool.clone(),
                    payload: call.arguments.clone(),
                },
                json!({
                    "captured": true,
                    "tool": tool,
                }),
            ),
            other => return Err(McpBridgeError::UnknownTool(other.to_string())),
        };

        let result = ReverseMcpResult {
            call_id: if call.call_id.trim().is_empty() {
                format!("mcp_{}", Uuid::new_v4().simple())
            } else {
                call.call_id
            },
            tool,
            ok: true,
            action,
            payload,
            executed_at_ms: Utc::now().timestamp_millis(),
        };

        if let Ok(mut log) = self.dispatched.write() {
            log.push(result.clone());
        }
        Ok(result)
    }

    fn resolve_workspace_path(&self, raw_path: &str) -> Result<PathBuf, McpBridgeError> {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() || trimmed.contains('\0') {
            return Err(McpBridgeError::WorkspaceEscape(raw_path.to_string()));
        }
        if detect_dos_device_segment(trimmed).is_some() {
            return Err(McpBridgeError::PolicyRefusal(Refusal::Blocked(format!(
                "dos_device:{trimmed}"
            ))));
        }

        let candidate = Path::new(trimmed);
        if candidate
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(McpBridgeError::WorkspaceEscape(raw_path.to_string()));
        }

        let joined = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            self.policy.workspace_root.join(candidate)
        };

        if let Ok(canon_root) = fs::canonicalize(&self.policy.workspace_root) {
            if joined.exists() || joined.symlink_metadata().is_ok() {
                let canon_target = fs::canonicalize(&joined)
                    .map_err(|_| McpBridgeError::WorkspaceEscape(raw_path.to_string()))?;
                if !canon_target.starts_with(&canon_root) {
                    return Err(McpBridgeError::WorkspaceEscape(raw_path.to_string()));
                }
                return Ok(canon_target);
            }
            if !joined.starts_with(&self.policy.workspace_root) && !joined.starts_with(&canon_root)
            {
                return Err(McpBridgeError::WorkspaceEscape(raw_path.to_string()));
            }
        } else if !joined.starts_with(&self.policy.workspace_root) {
            return Err(McpBridgeError::WorkspaceEscape(raw_path.to_string()));
        }

        Ok(joined)
    }
}

fn required_str<'a>(tool: &str, args: &'a Value, key: &str) -> Result<&'a str, McpBridgeError> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| McpBridgeError::InvalidArguments {
            tool: tool.to_string(),
            reason: format!("missing required string field '{key}'"),
        })
}
