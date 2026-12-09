//! Live Computer-Use 2.0 coordinator (`LiveComputerUseCoordinator`).
//!
//! Bridges [`ComputerUsePolicyGate`], [`ComputerUseRouter`], live host capabilities, and an
//! optional lazily-initialized MIT [`CuaDriverMcpAdapter`] sidecar into a single thread-safe
//! Layer-1 handle consumed by Desktop, Daemon, and Agent runtimes.
//!
//! Security & honesty invariants:
//! - Browser/CDP shadow tools are unconditionally blocked even if routed toward the sidecar.
//! - `CuaDriverMcpAdapter` is NEVER spawned eagerly; it initializes lazily ONLY when a route
//!   explicitly selects [`ComputerExecutionBackend::CuaDriverSidecar`].
//! - Never double-consumes single-use [`ApprovalLedger`] grants authorized by [`Self::plan_action`],
//!   yet fails closed via [`ComputerUsePolicyGate`] if called without a matching live decision.
//! - Always reports honest backend labels matching real probed host capabilities.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};
use serde_json::{Value, json};
use tokio::sync::Mutex as AsyncMutex;

use super::policy::{
    ComputerToolEvalRequest, ComputerUsePolicyGate, CuaToolActionClass, classify_computer_tool,
};
use super::router::{
    ComputerExecutionBackend, ComputerUseRouter, HostComputerCapabilities, HostOs, RouteDecision,
    RouteRefusal, RouteRequest, RouteTargetSpec,
};
use super::sidecar_driver::{
    CuaDriverMcpAdapter, CuaDriverSidecarConfig, ENV_CUA_DRIVER_BIN, SidecarAvailability,
    SidecarDriverError, probe_cua_driver_sidecar,
};
use super::vm_sandbox::LocalSandboxManager;
use super::ComputerUsePermissionMode;
use crate::mcp::FabushiMcpHub;
use crate::security::approval::ApprovalLedger;
use crate::tools::catalog::FabushiToolCatalog;

/// Error alias returned by [`LiveComputerUseCoordinator::plan_action`].
pub type RouteError = RouteRefusal;

const MAX_AUTHORIZED_SIDECAR_DECISIONS: usize = 256;

#[derive(Debug, Clone)]
struct AuthorizedSidecarTicket {
    tool_name: String,
    args_sha256: String,
}

/// Thread-safe live coordinator unifying Computer-Use policy enforcement, capability-aware backend
/// routing, dynamic host capability updates, and lazy `cua-driver` MCP sidecar execution.
pub struct LiveComputerUseCoordinator {
    policy_gate: Arc<ComputerUsePolicyGate>,
    router: RwLock<ComputerUseRouter>,
    host_caps: RwLock<HostComputerCapabilities>,
    sidecar_config: CuaDriverSidecarConfig,
    mcp_hub: Arc<FabushiMcpHub>,
    sidecar_catalog: Mutex<FabushiToolCatalog>,
    sidecar_adapter: AsyncMutex<Option<Arc<CuaDriverMcpAdapter>>>,
    authorized_sidecar_tickets: Mutex<VecDeque<AuthorizedSidecarTicket>>,
    prefer_sidecar: bool,
}

impl LiveComputerUseCoordinator {
    /// Creates a new live coordinator from an explicit policy gate, initial host capabilities,
    /// and sidecar configuration.
    pub fn new(
        policy_gate: Arc<ComputerUsePolicyGate>,
        host_caps: HostComputerCapabilities,
        sidecar_config: CuaDriverSidecarConfig,
    ) -> Self {
        let mcp_hub = Arc::new(FabushiMcpHub::new(Arc::clone(policy_gate.approvals())));
        Self::with_mcp_hub(policy_gate, host_caps, sidecar_config, mcp_hub)
    }

    /// Creates a new live coordinator sharing an existing [`FabushiMcpHub`].
    pub fn with_mcp_hub(
        policy_gate: Arc<ComputerUsePolicyGate>,
        host_caps: HostComputerCapabilities,
        sidecar_config: CuaDriverSidecarConfig,
        mcp_hub: Arc<FabushiMcpHub>,
    ) -> Self {
        let router = ComputerUseRouter::new(Arc::clone(&policy_gate), host_caps.clone());
        Self {
            policy_gate,
            router: RwLock::new(router),
            host_caps: RwLock::new(host_caps),
            sidecar_config,
            mcp_hub,
            sidecar_catalog: Mutex::new(FabushiToolCatalog::new()),
            sidecar_adapter: AsyncMutex::new(None),
            authorized_sidecar_tickets: Mutex::new(VecDeque::new()),
            prefer_sidecar: false,
        }
    }

    /// Builds a live coordinator from process environment (`FABUSHI_CUA_PERMISSION_MODE`,
    /// `FABUSHI_CUA_DRIVER_BIN`) and initial [`HostComputerCapabilities`].
    pub fn from_env_and_capabilities(host_caps: HostComputerCapabilities) -> Self {
        let approvals = Arc::new(ApprovalLedger::new());
        Self::from_env_with_approvals(approvals, host_caps)
    }

    /// Builds a live coordinator sharing a caller-owned [`ApprovalLedger`] (for example from
    /// `FabushiLocalHarness`) and resolving permission/sidecar defaults from environment.
    pub fn from_env_with_approvals(
        approvals: Arc<ApprovalLedger>,
        host_caps: HostComputerCapabilities,
    ) -> Self {
        let permission_mode = match ComputerUsePermissionMode::from_env(None) {
            Ok(mode) => mode,
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    phase = "cua_live_coordinator_init",
                    "Falling back to ComputerUsePermissionMode::Standard after invalid env mode"
                );
                ComputerUsePermissionMode::Standard
            }
        };
        let policy_gate = Arc::new(
            ComputerUsePolicyGate::new(permission_mode.clone(), approvals).unwrap_or_else(|_| {
                ComputerUsePolicyGate::new(
                    ComputerUsePermissionMode::Standard,
                    Arc::new(ApprovalLedger::new()),
                )
                .expect("Standard ComputerUsePolicyGate is always valid")
            }),
        );
        let sidecar_config = CuaDriverSidecarConfig {
            permission_mode,
            ..CuaDriverSidecarConfig::default()
        };
        let explicit_bin_configured = std::env::var(ENV_CUA_DRIVER_BIN)
            .ok()
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false);
        let prefer_sidecar =
            explicit_bin_configured && host_caps.sidecar_availability.is_available();
        Self::new(policy_gate, host_caps, sidecar_config).with_prefer_sidecar(prefer_sidecar)
    }

    /// Helper constructing a baseline [`HostComputerCapabilities`] for the current host OS.
    pub fn build_host_capabilities(
        native_engine_available: bool,
        native_a11y_supported: bool,
        native_background_input_supported: bool,
        native_window_capture_supported: bool,
        sidecar_availability: SidecarAvailability,
    ) -> HostComputerCapabilities {
        HostComputerCapabilities {
            os: HostOs::current(),
            native_engine_available,
            native_a11y_supported,
            native_background_input_supported,
            native_window_capture_supported,
            sidecar_availability,
            sandbox_runtimes: LocalSandboxManager::probe_runtimes(),
            available_cloud_nodes: Vec::new(),
        }
    }

    /// Configures whether an available `cua-driver` sidecar is preferred over the native engine
    /// when a host route leaves `preferred_backend` unset.
    pub fn with_prefer_sidecar(mut self, prefer_sidecar: bool) -> Self {
        self.prefer_sidecar = prefer_sidecar;
        self
    }

    /// Returns the underlying immutable [`ComputerUsePolicyGate`].
    pub fn policy_gate(&self) -> &Arc<ComputerUsePolicyGate> {
        &self.policy_gate
    }

    /// Returns the active [`CuaDriverSidecarConfig`].
    pub fn sidecar_config(&self) -> &CuaDriverSidecarConfig {
        &self.sidecar_config
    }

    /// Returns a cloned snapshot of current [`HostComputerCapabilities`].
    pub fn capabilities(&self) -> HostComputerCapabilities {
        self.host_caps.read().clone()
    }

    /// Returns whether the optional `cua-driver` sidecar is currently marked available.
    pub fn is_sidecar_available(&self) -> bool {
        self.host_caps.read().sidecar_availability.is_available()
    }

    /// Returns the number of tools currently indexed in the lazy sidecar deferred catalog.
    pub fn sidecar_catalog_len(&self) -> usize {
        self.sidecar_catalog.lock().len()
    }

    /// Updates probed native engine capabilities and refreshes the internal [`ComputerUseRouter`].
    pub fn update_native_capabilities(
        &self,
        native_a11y: bool,
        native_bg_input: bool,
        native_window_capture: bool,
    ) {
        let updated = {
            let mut caps = self.host_caps.write();
            caps.native_engine_available = true;
            caps.native_a11y_supported = native_a11y;
            caps.native_background_input_supported = native_bg_input;
            caps.native_window_capture_supported = native_window_capture;
            caps.clone()
        };
        self.router.write().update_host_capabilities(updated);
    }

    /// Updates probed `cua-driver` sidecar availability and refreshes the internal router.
    pub fn update_sidecar_availability(&self, availability: SidecarAvailability) {
        let updated = {
            let mut caps = self.host_caps.write();
            caps.sidecar_availability = availability;
            caps.clone()
        };
        self.router.write().update_host_capabilities(updated);
    }

    /// Updates the list of online registered cloud computer node IDs known to the router.
    pub fn update_cloud_nodes(&self, node_ids: Vec<String>) {
        let updated = {
            let mut caps = self.host_caps.write();
            caps.available_cloud_nodes = node_ids;
            caps.clone()
        };
        self.router.write().update_host_capabilities(updated);
    }

    /// Asynchronously probes the optional `cua-driver` binary (`FABUSHI_CUA_DRIVER_BIN` / PATH)
    /// and updates the coordinator's live capability snapshot.
    pub async fn probe_and_refresh_sidecar(&self) -> SidecarAvailability {
        let availability = probe_cua_driver_sidecar(Some(&self.sidecar_config)).await;
        self.update_sidecar_availability(availability.clone());
        availability
    }

    /// Evaluates policy preflight, selects the optimal backend, and consumes value-bound approvals
    /// only after backend feasibility is verified.
    pub fn plan_action(&self, req: &RouteRequest) -> Result<RouteDecision, RouteError> {
        let decision = if self.should_prefer_sidecar(req) {
            let mut preferred = req.clone();
            preferred.preferred_backend = Some(ComputerExecutionBackend::CuaDriverSidecar);
            self.router.read().plan_route(&preferred)?
        } else {
            self.router.read().plan_route(req)?
        };

        if decision.backend == ComputerExecutionBackend::CuaDriverSidecar {
            let mut tickets = self.authorized_sidecar_tickets.lock();
            if tickets.len() >= MAX_AUTHORIZED_SIDECAR_DECISIONS {
                tickets.pop_front();
            }
            tickets.push_back(AuthorizedSidecarTicket {
                tool_name: req.tool_name.trim().to_string(),
                args_sha256: decision.args_sha256.clone(),
            });
        }
        Ok(decision)
    }

    /// Dispatches a tool call to the optional `cua-driver` MCP sidecar ONLY when `decision`
    /// selected [`ComputerExecutionBackend::CuaDriverSidecar`].
    ///
    /// Returns `Ok(None)` immediately when `decision` targets any other backend (such as
    /// `NativeRemoteEngine`), ensuring the sidecar process is never started unless needed.
    pub async fn try_call_sidecar_if_routed(
        &self,
        decision: &RouteDecision,
        tool_name: &str,
        args: &Value,
    ) -> Result<Option<Value>, SidecarDriverError> {
        self.try_call_sidecar_with_session(decision, "fabushi-local", tool_name, args, None)
            .await
    }

    /// Session-aware variant of [`Self::try_call_sidecar_if_routed`] allowing callers to specify
    /// an explicit session ID and target app identifier for policy checks.
    pub async fn try_call_sidecar_with_session(
        &self,
        decision: &RouteDecision,
        session_id: &str,
        tool_name: &str,
        args: &Value,
        target_app: Option<&str>,
    ) -> Result<Option<Value>, SidecarDriverError> {
        let tool_clean = tool_name.trim();
        if classify_computer_tool(tool_clean) == CuaToolActionClass::BlockedBrowserShadow {
            return Err(SidecarDriverError::PolicyDenied {
                code: "blocked_browser_shadow".to_string(),
                reason: format!(
                    "Tool `{tool_clean}` is unconditionally blocked: use Fabushi's sole browser stack (`crates/bot-browser`)."
                ),
            });
        }
        if decision.backend != ComputerExecutionBackend::CuaDriverSidecar {
            return Ok(None);
        }

        let mut eval_req = ComputerToolEvalRequest::new(session_id, tool_clean, args);
        if let Some(app) = target_app {
            eval_req = eval_req.with_target_app(app);
        }
        if let Some(delivery) = decision.effective_delivery {
            eval_req = eval_req.with_delivery_mode(delivery);
        }
        let preflight = self.policy_gate.preflight(&eval_req).map_err(|denied| match denied {
            super::policy::ComputerPolicyDecision::PolicyDenied { code, reason } => {
                SidecarDriverError::PolicyDenied { code, reason }
            }
            super::policy::ComputerPolicyDecision::ApprovalRequired {
                tool_name,
                args_sha256,
                reason,
                ..
            } => SidecarDriverError::ApprovalRequired {
                tool_name,
                args_sha256,
                reason,
            },
            super::policy::ComputerPolicyDecision::Allowed { .. } => {
                SidecarDriverError::PolicyDenied {
                    code: "unexpected_policy_state".to_string(),
                    reason: "internal policy preflight invariant violation".to_string(),
                }
            }
        })?;

        let adapter = self.get_or_init_sidecar_adapter().await?;
        if self.mcp_hub.registry().get_tool(tool_clean).is_none() {
            return Err(SidecarDriverError::UnknownTool {
                tool_name: tool_clean.to_string(),
            });
        }

        // If `plan_action` already authorized and consumed any single-use approval for this exact
        // tool + sanitized args SHA-256, dispatch directly without double-consuming the grant.
        // Otherwise fail-closed through `adapter.call_tool(...)`.
        let matched_ticket = preflight.args_sha256 == decision.args_sha256
            && self.consume_authorized_sidecar_ticket(tool_clean, &preflight.args_sha256);

        let value = if matched_ticket {
            self.mcp_hub
                .stdio_pool()
                .call_jsonrpc(
                    adapter.server_id(),
                    adapter.mcp_config(),
                    "tools/call",
                    json!({ "name": tool_clean, "arguments": preflight.sanitized_args }),
                )
                .await?
        } else {
            adapter
                .call_tool(
                    session_id,
                    tool_clean,
                    args,
                    target_app,
                    decision.effective_delivery,
                )
                .await?
        };
        Ok(Some(value))
    }

    /// Returns a concise, honest human-readable label for the active host CUA backend.
    pub fn active_backend_label(&self) -> String {
        let caps = self.host_caps.read();
        let sidecar_bg = sidecar_supports_background(&caps);
        if self.prefer_sidecar && sidecar_bg {
            return "cua-driver Sidecar (Background)".to_string();
        }
        if caps.native_engine_available && caps.native_background_input_supported {
            return "Fabushi Native CUA 2.0 (Background)".to_string();
        }
        if sidecar_bg {
            return "cua-driver Sidecar (Background)".to_string();
        }
        if caps.native_engine_available {
            return "Fabushi Native CUA 2.0".to_string();
        }
        if caps.sidecar_availability.is_available() {
            return "cua-driver Sidecar".to_string();
        }
        "Fabushi CUA Unavailable".to_string()
    }

    fn should_prefer_sidecar(&self, req: &RouteRequest) -> bool {
        if !self.prefer_sidecar || req.preferred_backend.is_some() || req.require_isolation {
            return false;
        }
        if !matches!(
            req.target,
            RouteTargetSpec::HostDesktop | RouteTargetSpec::HostWindow { .. }
        ) {
            return false;
        }
        let caps = self.host_caps.read();
        caps.sidecar_availability.is_available()
    }

    fn consume_authorized_sidecar_ticket(&self, tool_name: &str, args_sha256: &str) -> bool {
        let mut tickets = self.authorized_sidecar_tickets.lock();
        if let Some(pos) = tickets
            .iter()
            .position(|t| t.tool_name == tool_name && t.args_sha256 == args_sha256)
        {
            tickets.remove(pos);
            return true;
        }
        false
    }

    async fn get_or_init_sidecar_adapter(
        &self,
    ) -> Result<Arc<CuaDriverMcpAdapter>, SidecarDriverError> {
        let mut slot = self.sidecar_adapter.lock().await;
        if let Some(existing) = slot.as_ref() {
            return Ok(Arc::clone(existing));
        }

        let resolved_binary = self.resolve_sidecar_binary().ok_or_else(|| {
            SidecarDriverError::Unavailable {
                reason: "`cua-driver` binary is not installed or unavailable on this host"
                    .to_string(),
                install_hint:
                    "Install `cua-driver` on PATH or set `FABUSHI_CUA_DRIVER_BIN`, or use Fabushi Native CUA 2.0."
                        .to_string(),
            }
        })?;

        let adapter = Arc::new(CuaDriverMcpAdapter::new(
            self.sidecar_config.clone(),
            &resolved_binary,
            Arc::clone(&self.policy_gate),
            Arc::clone(&self.mcp_hub),
        )?);

        // Discover and filter tools immediately so browser/CDP shadow tools are stripped before
        // any `tools/call` can execute.
        let mut catalog = FabushiToolCatalog::new();
        let report = adapter.discover_and_register(&mut catalog).await?;
        tracing::info!(
            server_id = %report.server_id,
            registered_tools = report.registered_tools.len(),
            blocked_browser_tools = report.blocked_browser_tools.len(),
            filtered_by_manifest = report.filtered_by_manifest.len(),
            phase = "cua_sidecar_lazy_init",
            "Lazily initialized cua-driver MCP sidecar adapter"
        );
        *self.sidecar_catalog.lock() = catalog;
        *slot = Some(Arc::clone(&adapter));
        Ok(adapter)
    }

    fn resolve_sidecar_binary(&self) -> Option<PathBuf> {
        if let SidecarAvailability::Available { binary_path, .. } =
            &self.host_caps.read().sidecar_availability
        {
            if binary_path.is_file() {
                return Some(binary_path.clone());
            }
        }
        self.sidecar_config.discover_binary()
    }
}

fn sidecar_supports_background(caps: &HostComputerCapabilities) -> bool {
    caps.sidecar_availability.is_available()
        && matches!(caps.os, HostOs::MacOs | HostOs::Windows | HostOs::Linux)
}
