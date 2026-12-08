//! Optional MIT `cua-driver` external sidecar & MCP adapter (`CuaDriverMcpAdapter`).
//!
//! Zero Cargo dependency on any `cua` crate: interacts purely via direct subprocess launch
//! (inheriting macOS TCC Accessibility & Screen Recording permissions without `open(1)`) and
//! standard stdio MCP JSON-RPC multiplexed through [`FabushiMcpHub`].
//!
//! Security & architectural guarantees:
//! - Strictly filters out every [`CuaToolActionClass::BlockedBrowserShadow`] tool before
//!   registering into [`FabushiMcpHub`] or [`FabushiToolCatalog`] so `crates/bot-browser`
//!   remains the sole browser stack.
//! - Registers allowed sidecar tools strictly as `Deferred` tools.
//! - Gates every sidecar `tools/call` through [`ComputerUsePolicyGate`] before dispatch.
//! - Uses Unix `process_group(0)` + `kill_on_drop(true)` + `killpg` shutdown, bounded `stderr`
//!   ring diagnostics, minimal whitelisted environment, and private `0600` per-user sockets.
//! - Honest availability probing: never fakes availability when `cua-driver` is absent.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tokio::io::BufReader;
use tokio::process::{Child, Command};
use tokio::sync::Mutex as AsyncMutex;

use super::policy::{
    ComputerDeliveryMode, ComputerPolicyDecision, ComputerToolEvalRequest, ComputerUsePolicyGate,
    CuaToolActionClass, classify_computer_tool,
};
use super::{ComputerUsePermissionMode, PermissionLaunchError};
use crate::brand::BrandConfigPaths;
use crate::engine::p0::{bounded_diag_snippet, redact_sensitive_text};
use crate::marketplace::McpDiscoveredTool;
use crate::mcp::stdio_pool::kill_process_group;
use crate::mcp::{
    FabushiMcpHub, McpHubError, McpRegisteredTool, McpServerDescriptor, McpToolRiskLevel,
    StderrRingBuffer, StdioMcpError, StdioMcpServerConfig, parse_discovered_mcp_tools,
    read_line_bounded_or_discard, resolve_cli_binary,
};
use crate::security::sandbox::{SandboxProfile, SupervisedChild, SupervisedCommandSpec};
use crate::tools::catalog::FabushiToolCatalog;

/// Upstream external binary name for the optional MIT Computer-Use driver.
pub const CUA_DRIVER_BINARY_NAME: &str = "cua-driver";
/// Logical MCP server identifier registered inside [`FabushiMcpHub`].
pub const CUA_DRIVER_MCP_SERVER_ID: &str = "fabushi-cua-driver";
/// Canonical Fabushi environment variable overriding the `cua-driver` binary path.
pub const ENV_CUA_DRIVER_BIN: &str = "FABUSHI_CUA_DRIVER_BIN";
/// Upstream embedded-mode environment flag instructing `cua-driver` to inherit host TCC permissions.
pub const ENV_CUA_DRIVER_EMBEDDED: &str = "CUA_DRIVER_EMBEDDED";
/// Upstream advisory host bundle identifier passed when spawning embedded macOS sidecars.
pub const ENV_CUA_DRIVER_HOST_BUNDLE_ID: &str = "CUA_DRIVER_HOST_BUNDLE_ID";

const DEFAULT_SIDECAR_RPC_TIMEOUT_MS: u64 = 30_000;
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_MAX_OUTPUT_BYTES: usize = 8 * 1024;
const SIDECAR_INSTALL_HINT: &str = "Install the MIT-licensed `cua-driver` binary on PATH or set `FABUSHI_CUA_DRIVER_BIN=/path/to/cua-driver`, or continue using Fabushi's native `fabushi_remote_engine` backend.";

/// Minimal safe environment variables forwarded to the embedded `cua-driver` daemon.
/// Deliberately excludes all `FABUSHI_*`, `ORCA_*`, `GPUI_TELEGRAM_*`, and cloud/API secrets.
const SAFE_SIDECAR_ENV_PASSTHROUGH: &[&str] = &[
    "PATH", "LANG", "LC_ALL", "LC_CTYPE", "TERM", "TMPDIR", "TEMP", "TMP", "TZ", "HOME", "USER",
    "DISPLAY", "WAYLAND_DISPLAY", "XDG_RUNTIME_DIR",
];

/// Errors produced by the optional `cua-driver` sidecar process or MCP adapter.
#[derive(Debug, Error)]
pub enum SidecarDriverError {
    #[error("invalid cua-driver sidecar configuration: {0}")]
    InvalidConfig(String),
    #[error("invalid launch permission policy: {0}")]
    LaunchPolicy(#[from] PermissionLaunchError),
    #[error("cua-driver sidecar unavailable: {reason}. Hint: {install_hint}")]
    Unavailable { reason: String, install_hint: String },
    #[error("failed to spawn cua-driver binary `{binary:?}`: {reason}")]
    SpawnFailed { binary: PathBuf, reason: String },
    #[error("failed preparing private socket path `{path:?}`: {reason}")]
    SocketSetupFailed { path: PathBuf, reason: String },
    #[error("cua-driver socket `{path:?}` did not become ready within {timeout_ms}ms")]
    SocketTimeout { path: PathBuf, timeout_ms: u64 },
    #[error("Computer-Use policy denied ({code}): {reason}")]
    PolicyDenied { code: String, reason: String },
    #[error("Computer-Use tool `{tool_name}` requires approval (args_sha256={args_sha256}): {reason}")]
    ApprovalRequired {
        tool_name: String,
        args_sha256: String,
        reason: String,
    },
    #[error(
        "cua-driver tool `{tool_name}` is not registered (it may be absent or filtered by browser-shadow / manifest policy)"
    )]
    UnknownTool { tool_name: String },
    #[error("MCP hub error: {0}")]
    McpHub(#[from] McpHubError),
    #[error("stdio MCP transport error: {0}")]
    StdioMcp(#[from] StdioMcpError),
}

/// Honest probe result describing whether `cua-driver` is installed and executable on this host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SidecarAvailability {
    Available {
        binary_path: PathBuf,
        version: Option<String>,
    },
    Unavailable {
        reason: String,
        install_hint: String,
    },
}

impl SidecarAvailability {
    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available { .. })
    }
}

/// Configuration for the optional MIT `cua-driver` embedded daemon and stdio MCP adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CuaDriverSidecarConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<PathBuf>,
    pub socket_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_bundle_id: Option<String>,
    #[serde(default)]
    pub permission_mode: ComputerUsePermissionMode,
    #[serde(default)]
    pub text_only: bool,
    #[serde(default = "default_embedded_true")]
    pub embedded: bool,
    #[serde(default = "default_rpc_timeout_ms")]
    pub rpc_timeout_ms: u64,
}

fn default_embedded_true() -> bool {
    true
}

fn default_rpc_timeout_ms() -> u64 {
    DEFAULT_SIDECAR_RPC_TIMEOUT_MS
}

impl Default for CuaDriverSidecarConfig {
    fn default() -> Self {
        Self {
            binary_path: None,
            socket_path: Self::default_socket_path(),
            host_bundle_id: None,
            permission_mode: ComputerUsePermissionMode::Standard,
            text_only: false,
            embedded: true,
            rpc_timeout_ms: DEFAULT_SIDECAR_RPC_TIMEOUT_MS,
        }
    }
}

impl CuaDriverSidecarConfig {
    /// Returns the default private per-user UDS path under `~/.fabushi/run/cua-driver.sock`.
    pub fn default_socket_path() -> PathBuf {
        if let Some(paths) = BrandConfigPaths::detect() {
            return paths.primary_file_for_write("run/cua-driver.sock");
        }
        std::env::temp_dir().join("fabushi-run").join("cua-driver.sock")
    }

    pub fn new(
        socket_path: impl Into<PathBuf>,
        permission_mode: ComputerUsePermissionMode,
    ) -> Self {
        Self {
            socket_path: socket_path.into(),
            permission_mode,
            ..Self::default()
        }
    }

    /// Validates configuration invariants and launch permission policy fail-closed.
    pub fn validate(&self) -> Result<(), SidecarDriverError> {
        self.permission_mode.validate_launch()?;
        let sock_str = self.socket_path.to_string_lossy();
        if sock_str.trim().is_empty() || sock_str.contains('\0') {
            return Err(SidecarDriverError::InvalidConfig(
                "socket_path must be non-empty and free of NUL bytes".to_string(),
            ));
        }
        if self
            .socket_path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(SidecarDriverError::InvalidConfig(
                "socket_path must not contain `..` parent traversal segments".to_string(),
            ));
        }
        if let Some(bin) = &self.binary_path {
            let bin_str = bin.to_string_lossy();
            if bin_str.trim().is_empty() || bin_str.contains('\0') {
                return Err(SidecarDriverError::InvalidConfig(
                    "binary_path must be non-empty and free of NUL bytes".to_string(),
                ));
            }
        }
        if let Some(bid) = &self.host_bundle_id {
            if bid.trim().is_empty() || bid.contains('\0') || bid.chars().any(char::is_control) {
                return Err(SidecarDriverError::InvalidConfig(
                    "host_bundle_id must be a clean non-empty reverse-DNS identifier".to_string(),
                ));
            }
        }
        Ok(())
    }

    /// Discovers the `cua-driver` binary via explicit override, `FABUSHI_CUA_DRIVER_BIN`, or `PATH`.
    pub fn discover_binary(&self) -> Option<PathBuf> {
        self.discover_binary_with(|key| std::env::var(key).ok(), resolve_cli_binary)
    }

    /// Hermetic binary discovery helper supporting injected environment and PATH lookup closures.
    pub fn discover_binary_with<EnvF, PathF>(
        &self,
        lookup_env: EnvF,
        lookup_path: PathF,
    ) -> Option<PathBuf>
    where
        EnvF: Fn(&str) -> Option<String>,
        PathF: Fn(&str) -> Option<PathBuf>,
    {
        if let Some(explicit) = &self.binary_path {
            let s = explicit.to_string_lossy();
            if !s.trim().is_empty() && !s.contains('\0') {
                return lookup_path(&s).or_else(|| explicit.is_file().then(|| explicit.clone()));
            }
        }
        if let Some(from_env) = lookup_env(ENV_CUA_DRIVER_BIN)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && !s.contains('\0'))
        {
            if let Some(found) = lookup_path(&from_env) {
                return Some(found);
            }
            let p = PathBuf::from(&from_env);
            if p.is_file() {
                return Some(p);
            }
        }
        lookup_path(CUA_DRIVER_BINARY_NAME)
    }

    /// Builds shell-free argv for `cua-driver serve ...`.
    pub fn build_serve_argv(&self) -> Vec<String> {
        let mut args = vec!["serve".to_string()];
        if self.embedded {
            args.push("--embedded".to_string());
        }
        args.push("--socket".to_string());
        args.push(self.socket_path.to_string_lossy().into_owned());
        if self.text_only {
            args.push("--text-only".to_string());
        }
        if let Some(bid) = self
            .host_bundle_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            args.push("--host-bundle-id".to_string());
            args.push(bid.to_string());
        }
        args
    }

    /// Builds explicit sidecar environment variables for `cua-driver serve` / `mcp`.
    /// Never exposes `FABUSHI_*` secrets or host tokens.
    pub fn build_serve_env(&self) -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        if self.embedded {
            env.insert(ENV_CUA_DRIVER_EMBEDDED.to_string(), "1".to_string());
        }
        if let Some(bid) = self
            .host_bundle_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            env.insert(ENV_CUA_DRIVER_HOST_BUNDLE_ID.to_string(), bid.to_string());
        }
        env
    }

    /// Builds a validated [`StdioMcpServerConfig`] invoking `cua-driver mcp ...`.
    pub fn build_mcp_server_config(
        &self,
        resolved_binary: &Path,
    ) -> Result<StdioMcpServerConfig, SidecarDriverError> {
        self.validate()?;
        let mut args = vec!["mcp".to_string()];
        if self.embedded {
            args.push("--embedded".to_string());
        }
        args.push("--socket".to_string());
        args.push(self.socket_path.to_string_lossy().into_owned());
        if self.text_only {
            args.push("--text-only".to_string());
        }
        let mut cfg = StdioMcpServerConfig::new(resolved_binary.to_string_lossy(), args);
        cfg.env = self.build_serve_env();
        cfg.rpc_timeout_ms = self.rpc_timeout_ms.max(100);
        cfg.require_handshake = true;
        cfg.validate()?;
        Ok(cfg)
    }
}

/// Honestly probes whether the optional MIT `cua-driver` binary is installed and runnable.
/// Never fabricates availability when the binary is missing or fails `--version`.
pub async fn probe_cua_driver_sidecar(
    config: Option<&CuaDriverSidecarConfig>,
) -> SidecarAvailability {
    let resolved = match config {
        Some(cfg) => cfg.discover_binary(),
        None => CuaDriverSidecarConfig::default().discover_binary(),
    };
    let Some(binary_path) = resolved else {
        return unavailable(format!(
            "`{}` binary not found via `{}` or PATH",
            CUA_DRIVER_BINARY_NAME, ENV_CUA_DRIVER_BIN
        ));
    };
    if !binary_path.is_file() {
        return unavailable(format!(
            "`{}` does not exist or is not an executable file",
            binary_path.display()
        ));
    }

    let mut spec = SupervisedCommandSpec::new(
        binary_path.to_string_lossy(),
        ["--version"],
        std::env::temp_dir(),
        SandboxProfile::UnsandboxedApproved,
    );
    spec.total_timeout = PROBE_TIMEOUT;
    spec.max_stdout_bytes = PROBE_MAX_OUTPUT_BYTES;
    spec.max_stderr_bytes = PROBE_MAX_OUTPUT_BYTES;

    let child = match SupervisedChild::spawn(&spec) {
        Ok(c) => c,
        Err(err) => return unavailable(format!("failed to spawn `{}`: {err}", binary_path.display())),
    };
    match child.wait_with_bounded_output().await {
        Ok(output) if output.timed_out.is_none() && output.exit_code == Some(0) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let version = stdout
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map(|line| bounded_diag_snippet(&redact_sensitive_text(line), 120));
            SidecarAvailability::Available {
                binary_path,
                version,
            }
        }
        Ok(output) => {
            let detail = if output.timed_out.is_some() {
                format!("timed out after {}s", PROBE_TIMEOUT.as_secs())
            } else {
                let err_tail = bounded_diag_snippet(
                    &redact_sensitive_text(&String::from_utf8_lossy(&output.stderr)),
                    200,
                );
                format!("exited with code {:?} {err_tail}", output.exit_code)
            };
            unavailable(format!("`{}` --version failed ({})", binary_path.display(), detail.trim()))
        }
        Err(err) => unavailable(format!("probe wait failed for `{}`: {err}", binary_path.display())),
    }
}

fn unavailable(reason: String) -> SidecarAvailability {
    SidecarAvailability::Unavailable {
        reason,
        install_hint: SIDECAR_INSTALL_HINT.to_string(),
    }
}

/// Supervised embedded `cua-driver serve` child process spawned directly (never via `open(1)`)
/// so macOS inherits the host app's TCC Accessibility & Screen Recording permissions.
pub struct CuaDriverEmbeddedProcess {
    pid: Option<u32>,
    socket_path: PathBuf,
    stderr_ring: Arc<Mutex<StderrRingBuffer>>,
    child: AsyncMutex<Child>,
}

impl CuaDriverEmbeddedProcess {
    /// Spawns `cua-driver serve [--embedded] --socket <sock>` directly under a private process group.
    pub async fn spawn(config: &CuaDriverSidecarConfig) -> Result<Self, SidecarDriverError> {
        config.validate()?;
        let binary = config.discover_binary().ok_or_else(|| {
            SidecarDriverError::Unavailable {
                reason: format!("`{}` binary not found on host", CUA_DRIVER_BINARY_NAME),
                install_hint: SIDECAR_INSTALL_HINT.to_string(),
            }
        })?;
        prepare_private_socket_dir(&config.socket_path)?;

        let mut cmd = Command::new(&binary);
        cmd.args(config.build_serve_argv())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .env_clear();
        for key in SAFE_SIDECAR_ENV_PASSTHROUGH {
            if let Ok(val) = std::env::var(key) {
                cmd.env(key, val);
            }
        }
        for (key, val) in config.build_serve_env() {
            cmd.env(key, val);
        }
        #[cfg(unix)]
        {
            cmd.process_group(0);
        }

        let mut child = cmd.spawn().map_err(|err| SidecarDriverError::SpawnFailed {
            binary: binary.clone(),
            reason: err.to_string(),
        })?;
        let pid = child.id();
        let stderr_ring = Arc::new(Mutex::new(StderrRingBuffer::default()));
        if let Some(stderr) = child.stderr.take() {
            let ring_clone = Arc::clone(&stderr_ring);
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr);
                while let Ok(Some((bytes, _))) = read_line_bounded_or_discard(&mut reader, 2048).await
                {
                    ring_clone.lock().push_line(&String::from_utf8_lossy(&bytes));
                }
            });
        }

        tracing::info!(
            pid = pid.unwrap_or(0),
            socket = %config.socket_path.display(),
            embedded = config.embedded,
            text_only = config.text_only,
            phase = "cua_sidecar_spawned",
            "Spawned embedded cua-driver sidecar process"
        );
        Ok(Self {
            pid,
            socket_path: config.socket_path.clone(),
            stderr_ring,
            child: AsyncMutex::new(child),
        })
    }

    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn stderr_tail(&self) -> Vec<String> {
        self.stderr_ring.lock().snapshot()
    }

    /// Polls until the sidecar's private UDS accepts connections (hardening permissions to `0600`).
    pub async fn wait_for_socket_ready(&self, timeout: Duration) -> Result<(), SidecarDriverError> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            #[cfg(unix)]
            if self.socket_path.exists() {
                enforce_socket_0600(&self.socket_path);
                if tokio::net::UnixStream::connect(&self.socket_path).await.is_ok() {
                    return Ok(());
                }
            }
            #[cfg(not(unix))]
            if self.socket_path.exists() {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        Err(SidecarDriverError::SocketTimeout {
            path: self.socket_path.clone(),
            timeout_ms: timeout.as_millis() as u64,
        })
    }

    /// Gracefully terminates the entire sidecar process group (`SIGTERM` then `SIGKILL`) and
    /// cleans up its private UDS file.
    pub async fn stop(&self) {
        if let Some(pid) = self.pid {
            kill_process_group(pid, false);
        }
        let mut child = self.child.lock().await;
        if tokio::time::timeout(Duration::from_millis(250), child.wait())
            .await
            .is_err()
        {
            if let Some(pid) = self.pid {
                kill_process_group(pid, true);
            }
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_millis(250), child.wait()).await;
        }
        remove_stale_socket_if_non_dir(&self.socket_path);
    }
}

impl Drop for CuaDriverEmbeddedProcess {
    fn drop(&mut self) {
        if let Some(pid) = self.pid {
            kill_process_group(pid, true);
        }
    }
}

/// Summary of sidecar MCP tool discovery and security filtering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarRegistrationReport {
    pub server_id: String,
    pub registered_tools: Vec<String>,
    pub blocked_browser_tools: Vec<String>,
    pub filtered_by_manifest: Vec<String>,
}

/// Adapter registering optional MIT `cua-driver` MCP tools into [`FabushiMcpHub`] and
/// [`FabushiToolCatalog`] strictly as `Deferred` tools while blocking all browser/CDP shadows
/// and enforcing [`ComputerUsePolicyGate`] on every invocation.
pub struct CuaDriverMcpAdapter {
    server_id: String,
    mcp_config: StdioMcpServerConfig,
    policy_gate: Arc<ComputerUsePolicyGate>,
    hub: Arc<FabushiMcpHub>,
}

impl CuaDriverMcpAdapter {
    pub fn new(
        config: CuaDriverSidecarConfig,
        resolved_binary: &Path,
        policy_gate: Arc<ComputerUsePolicyGate>,
        hub: Arc<FabushiMcpHub>,
    ) -> Result<Self, SidecarDriverError> {
        let mcp_config = config.build_mcp_server_config(resolved_binary)?;
        Ok(Self {
            server_id: CUA_DRIVER_MCP_SERVER_ID.to_string(),
            mcp_config,
            policy_gate,
            hub,
        })
    }

    pub fn server_id(&self) -> &str {
        &self.server_id
    }

    pub fn mcp_config(&self) -> &StdioMcpServerConfig {
        &self.mcp_config
    }

    pub fn policy_gate(&self) -> &Arc<ComputerUsePolicyGate> {
        &self.policy_gate
    }

    /// Filters discovered `cua-driver` MCP tools (unconditionally stripping all
    /// [`CuaToolActionClass::BlockedBrowserShadow`] tools and out-of-manifest tools under
    /// `Bounded` mode) and registers surviving tools strictly as `Deferred`.
    pub fn filter_and_register_tools(
        &self,
        discovered: &[McpDiscoveredTool],
        catalog: &mut FabushiToolCatalog,
    ) -> Result<SidecarRegistrationReport, SidecarDriverError> {
        let mut allowed_tools = Vec::new();
        let mut registered_tools = Vec::new();
        let mut blocked_browser_tools = Vec::new();
        let mut filtered_by_manifest = Vec::new();

        for tool in discovered {
            let name = tool.name.trim();
            if name.is_empty() {
                continue;
            }
            let action_class = classify_computer_tool(name);
            if action_class == CuaToolActionClass::BlockedBrowserShadow {
                tracing::warn!(
                    server_id = %self.server_id,
                    tool = %name,
                    phase = "cua_sidecar_filter",
                    "Blocked browser/CDP shadow tool from cua-driver MCP discovery"
                );
                blocked_browser_tools.push(name.to_string());
                continue;
            }
            if let ComputerUsePermissionMode::Bounded { manifest } = self.policy_gate.mode() {
                if !manifest.is_tool_allowed(name) {
                    filtered_by_manifest.push(name.to_string());
                    continue;
                }
            }

            let risk_level = match action_class {
                CuaToolActionClass::ReadOnly => McpToolRiskLevel::ReadOnly,
                CuaToolActionClass::MutatingSemantic => McpToolRiskLevel::Medium,
                CuaToolActionClass::MutatingInput => McpToolRiskLevel::High,
                CuaToolActionClass::PrivilegedHost => McpToolRiskLevel::CriticalDestructive,
                CuaToolActionClass::BlockedBrowserShadow => continue,
            };
            let desc = tool.description.trim();
            let summary = if desc.is_empty() {
                format!("Fabushi cua-driver tool `{name}`")
            } else {
                bounded_diag_snippet(desc, 160)
            };
            let mut reg = McpRegisteredTool::new(
                name,
                self.server_id.clone(),
                summary.clone(),
                if desc.is_empty() { summary } else { desc.to_string() },
                tool.input_schema.clone(),
                risk_level,
            );
            reg.tags = vec!["computer_use".to_string(), "cua_driver".to_string()];
            registered_tools.push(name.to_string());
            allowed_tools.push(reg);
        }

        let server_desc = McpServerDescriptor::new(
            self.server_id.clone(),
            "Fabushi Computer-Use Sidecar (cua-driver)",
            "stdio",
            "connected",
        );
        self.hub
            .register_server_into_catalog(server_desc, allowed_tools, catalog)?;

        Ok(SidecarRegistrationReport {
            server_id: self.server_id.clone(),
            registered_tools,
            blocked_browser_tools,
            filtered_by_manifest,
        })
    }

    /// Queries `tools/list` on the `cua-driver mcp` child process via [`FabushiMcpHub`], filters
    /// out all browser/CDP tools, and registers surviving tools into `catalog` as `Deferred`.
    pub async fn discover_and_register(
        &self,
        catalog: &mut FabushiToolCatalog,
    ) -> Result<SidecarRegistrationReport, SidecarDriverError> {
        let raw_list = self
            .hub
            .stdio_pool()
            .call_jsonrpc(&self.server_id, &self.mcp_config, "tools/list", json!({}))
            .await?;
        let discovered = parse_discovered_mcp_tools(&raw_list);
        self.filter_and_register_tools(&discovered, catalog)
    }

    /// Evaluates [`ComputerUsePolicyGate`] and dispatches `tools/call` via [`FabushiMcpHub`].
    pub async fn call_tool(
        &self,
        session_id: &str,
        tool_name: &str,
        raw_args: &Value,
        target_app: Option<&str>,
        delivery_mode: Option<ComputerDeliveryMode>,
    ) -> Result<Value, SidecarDriverError> {
        let tool_clean = tool_name.trim();
        if classify_computer_tool(tool_clean) == CuaToolActionClass::BlockedBrowserShadow {
            return Err(SidecarDriverError::PolicyDenied {
                code: "blocked_browser_shadow".to_string(),
                reason: format!(
                    "Tool `{tool_clean}` is unconditionally blocked: use Fabushi's sole browser stack (`crates/bot-browser`)."
                ),
            });
        }
        if self.hub.registry().get_tool(tool_clean).is_none() {
            return Err(SidecarDriverError::UnknownTool {
                tool_name: tool_clean.to_string(),
            });
        }

        let mut req = ComputerToolEvalRequest::new(session_id, tool_clean, raw_args);
        if let Some(app) = target_app {
            req = req.with_target_app(app);
        }
        if let Some(delivery) = delivery_mode {
            req = req.with_delivery_mode(delivery);
        }
        let sanitized_args = match self.policy_gate.evaluate(&req) {
            ComputerPolicyDecision::Allowed { sanitized_args, .. } => sanitized_args,
            ComputerPolicyDecision::ApprovalRequired {
                tool_name,
                args_sha256,
                reason,
                ..
            } => {
                return Err(SidecarDriverError::ApprovalRequired {
                    tool_name,
                    args_sha256,
                    reason,
                });
            }
            ComputerPolicyDecision::PolicyDenied { code, reason } => {
                return Err(SidecarDriverError::PolicyDenied { code, reason });
            }
        };

        let result = self
            .hub
            .stdio_pool()
            .call_jsonrpc(
                &self.server_id,
                &self.mcp_config,
                "tools/call",
                json!({ "name": tool_clean, "arguments": sanitized_args }),
            )
            .await?;
        Ok(result)
    }
}

fn prepare_private_socket_dir(socket_path: &Path) -> Result<(), SidecarDriverError> {
    if let Some(parent) = socket_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|err| SidecarDriverError::SocketSetupFailed {
            path: parent.to_path_buf(),
            reason: err.to_string(),
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700)).map_err(
                |err| SidecarDriverError::SocketSetupFailed {
                    path: parent.to_path_buf(),
                    reason: format!("failed enforcing 0700 on socket dir: {err}"),
                },
            )?;
        }
    }
    remove_stale_socket_if_non_dir(socket_path);
    Ok(())
}

fn remove_stale_socket_if_non_dir(socket_path: &Path) {
    if let Ok(meta) = std::fs::symlink_metadata(socket_path) {
        if !meta.file_type().is_dir() {
            let _ = std::fs::remove_file(socket_path);
        }
    }
}

#[cfg(unix)]
fn enforce_socket_0600(socket_path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600));
}
