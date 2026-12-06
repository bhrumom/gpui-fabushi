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
            tool_spec(
                "open_file",
                "Open a workspace file in the desktop editor at an optional line/column.",
                false,
                &["path"],
                json!({ "path": { "type": "string" }, "line": { "type": "integer" }, "column": { "type": "integer" } }),
            ),
            tool_spec(
                "open_diff",
                "Open a unified/split diff view in the desktop Review panel.",
                false,
                &["path"],
                json!({ "path": { "type": "string" }, "before": { "type": "string" }, "after": { "type": "string" }, "title": { "type": "string" } }),
            ),
            tool_spec(
                "open_terminal",
                "Open or focus an integrated workspace terminal pane.",
                false,
                &[],
                json!({ "cwd": { "type": "string" }, "command": { "type": "string" }, "title": { "type": "string" } }),
            ),
            tool_spec(
                "browser_open",
                "Open a URL or confined oc-preview:// workspace preview inside the built-in browser (requires BrowserGrant::Held).",
                true,
                &["url"],
                json!({ "url": { "type": "string" } }),
            ),
            tool_spec(
                "browser_navigate",
                "Navigate the active confined browser tab to an allowed URL (requires BrowserGrant::Held).",
                true,
                &["url"],
                json!({ "url": { "type": "string" } }),
            ),
            tool_spec(
                "browser_cdp",
                "Execute an allow-listed DevTools Protocol command on the confined browser tab (requires BrowserGrant::Held).",
                true,
                &["method"],
                json!({ "method": { "type": "string" }, "params": { "type": "object" } }),
            ),
            tool_spec(
                "browser_download",
                "Download a confined resource using a sanitized download filename (requires BrowserGrant::Held).",
                true,
                &["url", "filename"],
                json!({ "url": { "type": "string" }, "filename": { "type": "string" } }),
            ),
            tool_spec(
                "browser_snapshot",
                "Capture an accessibility/DOM snapshot of the confined browser pane (requires BrowserGrant::Held).",
                true,
                &[],
                json!({ "selector": { "type": "string" } }),
            ),
        ]
    }

    /// Executes a reverse desktop MCP [`McpCall`], enforcing workspace confinement,
    /// [`BrowserGrant::Held`], [`BrowserPolicy`], CDP allow-listing, and download filename
    /// sanitization.
    pub fn invoke(&self, call: McpCall) -> Result<ReverseMcpResult, McpBridgeError> {
        let tool = call.tool.trim().to_string();
        if tool.starts_with("browser_") {
            self.policy.require_grant(&self.current_grant())?;
        }
        let args = &call.arguments;

        let (action, payload) = match tool.as_str() {
            "open_file" => {
                let resolved = self.resolve_workspace_path(required_str(&tool, args, "path")?)?;
                let line = opt_u32(args, "line");
                let column = opt_u32(args, "column");
                (
                    DesktopBridgeAction::OpenFile {
                        path: resolved.clone(),
                        line,
                        column,
                    },
                    json!({ "opened": true, "path": resolved.display().to_string(), "line": line, "column": column }),
                )
            }
            "open_diff" => {
                let resolved = self.resolve_workspace_path(required_str(&tool, args, "path")?)?;
                let (before, after, title) = (
                    opt_str(args, "before"),
                    opt_str(args, "after"),
                    opt_str(args, "title"),
                );
                (
                    DesktopBridgeAction::OpenDiff {
                        path: resolved.clone(),
                        before,
                        after,
                        title: title.clone(),
                    },
                    json!({ "opened": true, "path": resolved.display().to_string(), "title": title }),
                )
            }
            "open_terminal" => {
                let cwd = match args.get("cwd").and_then(Value::as_str).map(str::trim) {
                    Some(raw) if !raw.is_empty() => self.resolve_workspace_path(raw)?,
                    _ => self.policy.workspace_root.clone(),
                };
                let (command, title) = (opt_str(args, "command"), opt_str(args, "title"));
                (
                    DesktopBridgeAction::OpenTerminal {
                        cwd: cwd.clone(),
                        command: command.clone(),
                        title: title.clone(),
                    },
                    json!({ "opened": true, "cwd": cwd.display().to_string(), "command": command, "title": title }),
                )
            }
            "browser_open" | "browser_navigate" => {
                let (verified_url, resolved_preview_path) =
                    match self.policy.check_url(required_str(&tool, args, "url")?)? {
                        AllowedUrl::OcPreview { url, resolved_path } => (url, Some(resolved_path)),
                        AllowedUrl::Https(url) | AllowedUrl::LoopbackHttp(url) => (url, None),
                    };
                (
                    DesktopBridgeAction::BrowserOpen {
                        url: verified_url.clone(),
                        resolved_preview_path: resolved_preview_path.clone(),
                    },
                    json!({ "navigated": true, "url": verified_url, "preview_path": resolved_preview_path.map(|p| p.display().to_string()) }),
                )
            }
            "browser_cdp" => {
                let method = required_str(&tool, args, "method")?;
                let params = args.get("params").cloned().unwrap_or_else(|| json!({}));
                self.policy.validate_cdp_command(method, &params)?;
                (
                    DesktopBridgeAction::BrowserCdp {
                        method: method.to_string(),
                        params: params.clone(),
                    },
                    json!({ "cdp_allowed": true, "method": method, "params": params }),
                )
            }
            "browser_download" => {
                let verified_url =
                    match self.policy.check_url(required_str(&tool, args, "url")?)? {
                        AllowedUrl::OcPreview { url, .. }
                        | AllowedUrl::Https(url)
                        | AllowedUrl::LoopbackHttp(url) => url,
                    };
                let sanitized =
                    BrowserPolicy::sanitize_download_filename(required_str(&tool, args, "filename")?);
                (
                    DesktopBridgeAction::BrowserDownload {
                        url: verified_url.clone(),
                        sanitized_filename: sanitized.clone(),
                    },
                    json!({ "downloaded": true, "url": verified_url, "filename": sanitized }),
                )
            }
            "browser_snapshot" => (
                DesktopBridgeAction::BrowserInteract {
                    tool: tool.clone(),
                    payload: args.clone(),
                },
                json!({ "captured": true, "tool": tool }),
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

fn tool_spec(
    name: &str,
    description: &str,
    requires_browser_grant: bool,
    required: &[&str],
    properties: Value,
) -> ReverseMcpToolSpec {
    let input_schema = if required.is_empty() {
        json!({ "type": "object", "properties": properties, "additionalProperties": false })
    } else {
        json!({ "type": "object", "required": required, "properties": properties, "additionalProperties": false })
    };
    ReverseMcpToolSpec {
        name: name.to_string(),
        description: description.to_string(),
        requires_browser_grant,
        input_schema,
    }
}

fn opt_str(args: &Value, key: &str) -> Option<String> {
    args.get(key).and_then(Value::as_str).map(ToString::to_string)
}

fn opt_u32(args: &Value, key: &str) -> Option<u32> {
    args.get(key).and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok())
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
