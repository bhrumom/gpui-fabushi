//! Capability-aware Computer-Use 2.0 backend router (`ComputerUseRouter`).
//!
//! Selects the optimal execution backend among:
//! - [`ComputerExecutionBackend::NativeRemoteEngine`] (Fabushi's native Rust engine)
//! - [`ComputerExecutionBackend::CuaDriverSidecar`] (optional MIT `cua-driver` MCP sidecar)
//! - [`ComputerExecutionBackend::LocalVmSandbox`] (`lume` / Docker / Podman sandbox)
//! - [`ComputerExecutionBackend::CloudComputer`] (registered remote/cloud node)
//!
//! Honest refusal guarantee:
//! - Never silently downgrades requested `Background` delivery into foreground focus theft.
//! - Never routes `LumeMacOs` VMs on non-macOS hosts.
//! - Never consumes single-use `ApprovalLedger` grants when a route is structurally impossible.
//! - Always blocks browser/CDP shadow tools before backend dispatch.

use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::policy::{
    ComputerDeliveryMode, ComputerPolicyDecision, ComputerToolEvalRequest, ComputerUsePolicyGate,
    CuaToolActionClass,
};
use super::sidecar_driver::SidecarAvailability;
use super::vm_sandbox::{HostSandboxRuntimes, SandboxRuntimeKind, validate_sandbox_name};

/// Execution backend selected for a Computer-Use invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "backend", rename_all = "snake_case")]
pub enum ComputerExecutionBackend {
    NativeRemoteEngine,
    CuaDriverSidecar,
    LocalVmSandbox { sandbox_name: String },
    CloudComputer { node_id: String },
}

/// Host operating system classification used for honest capability routing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostOs {
    MacOs,
    Linux,
    Windows,
    Other(String),
}

impl HostOs {
    pub fn current() -> Self {
        match std::env::consts::OS {
            "macos" => Self::MacOs,
            "linux" => Self::Linux,
            "windows" => Self::Windows,
            other => Self::Other(other.to_string()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::MacOs => "macos",
            Self::Linux => "linux",
            Self::Windows => "windows",
            Self::Other(name) => name.as_str(),
        }
    }
}

/// Snapshot of host Computer-Use capabilities consumed by [`ComputerUseRouter`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostComputerCapabilities {
    pub os: HostOs,
    pub native_engine_available: bool,
    pub native_a11y_supported: bool,
    pub native_background_input_supported: bool,
    pub native_window_capture_supported: bool,
    pub sidecar_availability: SidecarAvailability,
    pub sandbox_runtimes: HostSandboxRuntimes,
    #[serde(default)]
    pub available_cloud_nodes: Vec<String>,
}

/// Execution target requested by the caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "target_kind", rename_all = "snake_case")]
pub enum RouteTargetSpec {
    HostDesktop,
    HostWindow {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app_id: Option<String>,
        #[serde(default)]
        requires_background_delivery: bool,
    },
    LocalSandbox {
        sandbox_name: String,
        runtime: SandboxRuntimeKind,
    },
    CloudNode {
        node_id: String,
    },
}

/// Input request evaluated by [`ComputerUseRouter::plan_route`].
#[derive(Debug, Clone)]
pub struct RouteRequest {
    pub session_id: String,
    pub tool_name: String,
    pub raw_args: Value,
    pub target: RouteTargetSpec,
    pub delivery_mode: Option<ComputerDeliveryMode>,
    pub preferred_backend: Option<ComputerExecutionBackend>,
    pub require_isolation: bool,
    pub verify_predicate_count: Option<usize>,
    pub is_pixel_fallback: bool,
    pub requires_screenshot: bool,
}

impl RouteRequest {
    pub fn new(
        session_id: impl Into<String>,
        tool_name: impl Into<String>,
        raw_args: Value,
        target: RouteTargetSpec,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            tool_name: tool_name.into(),
            raw_args,
            target,
            delivery_mode: None,
            preferred_backend: None,
            require_isolation: false,
            verify_predicate_count: None,
            is_pixel_fallback: false,
            requires_screenshot: false,
        }
    }
}

/// Authorized routing decision returned by [`ComputerUseRouter::plan_route`].
#[derive(Debug, Clone, PartialEq)]
pub struct RouteDecision {
    pub backend: ComputerExecutionBackend,
    pub effective_delivery: Option<ComputerDeliveryMode>,
    pub action_class: CuaToolActionClass,
    pub sanitized_args: Value,
    pub stripped_fields: Vec<String>,
    pub args_sha256: String,
    pub reason: String,
}

/// Canonical machine-readable refusal codes returned when routing cannot proceed honestly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteRefusalCode {
    BlockedBrowserShadow,
    PolicyDenied,
    ApprovalRequired,
    UnsupportedBackgroundDelivery,
    UnsupportedPlatformRuntime,
    BackendUnavailable,
    UnknownCloudNode,
    IsolationRequired,
    InvalidTarget,
}

impl RouteRefusalCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BlockedBrowserShadow => "blocked_browser_shadow",
            Self::PolicyDenied => "policy_denied",
            Self::ApprovalRequired => "approval_required",
            Self::UnsupportedBackgroundDelivery => "unsupported_background_delivery",
            Self::UnsupportedPlatformRuntime => "unsupported_platform_runtime",
            Self::BackendUnavailable => "backend_unavailable",
            Self::UnknownCloudNode => "unknown_cloud_node",
            Self::IsolationRequired => "isolation_required",
            Self::InvalidTarget => "invalid_target",
        }
    }
}

/// Structured, actionable refusal emitted when a route is denied or unsupported.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteRefusal {
    pub code: RouteRefusalCode,
    pub detail_code: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remediation_hint: Option<String>,
}

impl fmt::Display for RouteRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code.as_str(), self.reason)?;
        if let Some(hint) = &self.remediation_hint {
            write!(f, " (hint: {hint})")?;
        }
        Ok(())
    }
}

impl std::error::Error for RouteRefusal {}

/// Policy-gated, capability-aware router selecting the safest viable Computer-Use backend.
pub struct ComputerUseRouter {
    policy_gate: Arc<ComputerUsePolicyGate>,
    host_caps: HostComputerCapabilities,
}

impl ComputerUseRouter {
    pub fn new(
        policy_gate: Arc<ComputerUsePolicyGate>,
        host_caps: HostComputerCapabilities,
    ) -> Self {
        Self {
            policy_gate,
            host_caps,
        }
    }

    pub fn policy_gate(&self) -> &Arc<ComputerUsePolicyGate> {
        &self.policy_gate
    }

    pub fn host_capabilities(&self) -> &HostComputerCapabilities {
        &self.host_caps
    }

    pub fn update_host_capabilities(&mut self, host_caps: HostComputerCapabilities) {
        self.host_caps = host_caps;
    }

    /// Evaluates policy preflight, selects a genuinely capable backend (or returns an exact honest
    /// refusal), and atomically checks/consumes value-bound approvals ONLY after backend feasibility
    /// is verified.
    pub fn plan_route(&self, req: &RouteRequest) -> Result<RouteDecision, RouteRefusal> {
        let effective_delivery = match (&req.delivery_mode, &req.target) {
            (Some(mode), _) => Some(*mode),
            (
                None,
                RouteTargetSpec::HostWindow {
                    requires_background_delivery: true,
                    ..
                },
            ) => Some(ComputerDeliveryMode::Background),
            _ => None,
        };

        let target_app = match &req.target {
            RouteTargetSpec::HostWindow { app_id, .. } => app_id.as_deref(),
            _ => None,
        };

        let mut eval_req =
            ComputerToolEvalRequest::new(&req.session_id, &req.tool_name, &req.raw_args)
                .with_pixel_fallback(req.is_pixel_fallback)
                .with_requires_screenshot(req.requires_screenshot);
        if let Some(app) = target_app {
            eval_req = eval_req.with_target_app(app);
        }
        if let Some(delivery) = effective_delivery {
            eval_req = eval_req.with_delivery_mode(delivery);
        }
        if let Some(count) = req.verify_predicate_count {
            eval_req = eval_req.with_verify_predicate_count(count);
        }

        // Step 1: Non-consuming policy preflight (browser-shadow block, sanitization, manifest checks).
        let preflight = self.policy_gate.preflight(&eval_req).map_err(|denied| {
            map_policy_decision_to_refusal(denied)
        })?;

        // Step 2: Honest backend resolution & capability validation before consuming approvals.
        let (backend, route_reason) = self.select_backend(req, effective_delivery)?;

        // Step 3: Atomic ApprovalLedger check/consumption (for Standard / PrivilegedHost calls).
        match self
            .policy_gate
            .finalize_preflight(&req.session_id, &req.tool_name, preflight)
        {
            ComputerPolicyDecision::Allowed {
                action_class,
                sanitized_args,
                stripped_fields,
                args_sha256,
                ..
            } => Ok(RouteDecision {
                backend,
                effective_delivery,
                action_class,
                sanitized_args,
                stripped_fields,
                args_sha256,
                reason: route_reason,
            }),
            other => Err(map_policy_decision_to_refusal(other)),
        }
    }

    fn select_backend(
        &self,
        req: &RouteRequest,
        effective_delivery: Option<ComputerDeliveryMode>,
    ) -> Result<(ComputerExecutionBackend, String), RouteRefusal> {
        match &req.target {
            RouteTargetSpec::LocalSandbox {
                sandbox_name,
                runtime,
            } => {
                validate_sandbox_name(sandbox_name).map_err(|err| RouteRefusal {
                    code: RouteRefusalCode::InvalidTarget,
                    detail_code: "invalid_sandbox_name".to_string(),
                    reason: err.to_string(),
                    args_sha256: None,
                    remediation_hint: Some(
                        "Use a sandbox name matching `^[a-z0-9][a-z0-9_-]{0,62}$`.".to_string(),
                    ),
                })?;
                if *runtime == SandboxRuntimeKind::LumeMacOs && self.host_caps.os != HostOs::MacOs {
                    return Err(RouteRefusal {
                        code: RouteRefusalCode::UnsupportedPlatformRuntime,
                        detail_code: "lume_macos_requires_macos_host".to_string(),
                        reason: format!(
                            "Local macOS VM runtime `lume_macos` requires macOS Apple Virtualization.framework; current host OS is `{}`.",
                            self.host_caps.os.as_str()
                        ),
                        args_sha256: None,
                        remediation_hint: Some(
                            "Use `docker_container` / `podman_container` on Linux or target a macOS cloud node."
                                .to_string(),
                        ),
                    });
                }
                if !self.host_caps.sandbox_runtimes.has_binary_for(*runtime) {
                    return Err(RouteRefusal {
                        code: RouteRefusalCode::BackendUnavailable,
                        detail_code: "sandbox_runtime_binary_missing".to_string(),
                        reason: format!(
                            "Sandbox runtime `{}` requires `{}` binary, which was not found on this host.",
                            runtime.as_str(),
                            runtime.binary_name()
                        ),
                        args_sha256: None,
                        remediation_hint: Some(format!(
                            "Install `{}` on PATH or route to an available runtime/cloud node.",
                            runtime.binary_name()
                        )),
                    });
                }
                Ok((
                    ComputerExecutionBackend::LocalVmSandbox {
                        sandbox_name: sandbox_name.clone(),
                    },
                    format!(
                        "Selected local sandbox `{sandbox_name}` via `{}` runtime",
                        runtime.as_str()
                    ),
                ))
            }
            RouteTargetSpec::CloudNode { node_id } => {
                let clean = node_id.trim();
                if clean.is_empty() {
                    return Err(RouteRefusal {
                        code: RouteRefusalCode::InvalidTarget,
                        detail_code: "empty_cloud_node_id".to_string(),
                        reason: "Cloud node_id must be non-empty".to_string(),
                        args_sha256: None,
                        remediation_hint: None,
                    });
                }
                if !self.host_caps.available_cloud_nodes.iter().any(|n| n == clean) {
                    return Err(RouteRefusal {
                        code: RouteRefusalCode::UnknownCloudNode,
                        detail_code: "cloud_node_not_available".to_string(),
                        reason: format!(
                            "Cloud computer node `{clean}` is not registered or online in this session."
                        ),
                        args_sha256: None,
                        remediation_hint: Some(
                            "Select an online cloud node ID from `available_cloud_nodes` or target a local backend."
                                .to_string(),
                        ),
                    });
                }
                Ok((
                    ComputerExecutionBackend::CloudComputer {
                        node_id: clean.to_string(),
                    },
                    format!("Selected registered cloud computer node `{clean}`"),
                ))
            }
            RouteTargetSpec::HostDesktop | RouteTargetSpec::HostWindow { .. } => {
                if req.require_isolation {
                    return Err(RouteRefusal {
                        code: RouteRefusalCode::IsolationRequired,
                        detail_code: "bare_host_disallowed_when_isolated".to_string(),
                        reason: "Caller requested sandboxed isolation (`require_isolation = true`), refusing bare-host execution.".to_string(),
                        args_sha256: None,
                        remediation_hint: Some(
                            "Specify `RouteTargetSpec::LocalSandbox` or `RouteTargetSpec::CloudNode`."
                                .to_string(),
                        ),
                    });
                }

                let needs_background = effective_delivery == Some(ComputerDeliveryMode::Background);
                if matches!(req.target, RouteTargetSpec::HostDesktop) && needs_background {
                    return Err(RouteRefusal {
                        code: RouteRefusalCode::UnsupportedBackgroundDelivery,
                        detail_code: "background_delivery_requires_window_target".to_string(),
                        reason: "Requested `background` delivery on `host_desktop` target is unsupported; background delivery requires an explicit window target (`HostWindow`).".to_string(),
                        args_sha256: None,
                        remediation_hint: Some(
                            "Target a specific window (`HostWindow`) for background delivery, or use `foreground` / `auto` delivery for full desktop actions."
                                .to_string(),
                        ),
                    });
                }

                let sidecar_supports_background =
                    self.host_caps.sidecar_availability.is_available()
                        && matches!(
                            self.host_caps.os,
                            HostOs::MacOs | HostOs::Windows | HostOs::Linux
                        );

                if let Some(preferred) = &req.preferred_backend {
                    return self.validate_preferred_host_backend(
                        preferred,
                        needs_background,
                        sidecar_supports_background,
                    );
                }

                if needs_background {
                    if self.host_caps.native_engine_available
                        && self.host_caps.native_background_input_supported
                    {
                        return Ok((
                            ComputerExecutionBackend::NativeRemoteEngine,
                            format!(
                                "Selected native Fabushi remote engine with {} background delivery support",
                                self.host_caps.os.as_str()
                            ),
                        ));
                    }
                    if sidecar_supports_background {
                        return Ok((
                            ComputerExecutionBackend::CuaDriverSidecar,
                            format!(
                                "Selected MIT cua-driver sidecar for {} background window delivery",
                                self.host_caps.os.as_str()
                            ),
                        ));
                    }
                    return Err(RouteRefusal {
                        code: RouteRefusalCode::UnsupportedBackgroundDelivery,
                        detail_code: "background_delivery_unsupported_on_host".to_string(),
                        reason: format!(
                            "Requested `background` delivery is unsupported on `{}` host (refusing to silently steal foreground focus).",
                            self.host_caps.os.as_str()
                        ),
                        args_sha256: None,
                        remediation_hint: Some(
                            "Retry with `foreground` delivery if user focus handoff is acceptable, or target an isolated VM/sandbox."
                                .to_string(),
                        ),
                    });
                }

                if self.host_caps.native_engine_available {
                    return Ok((
                        ComputerExecutionBackend::NativeRemoteEngine,
                        "Selected native Fabushi remote engine".to_string(),
                    ));
                }
                if self.host_caps.sidecar_availability.is_available() {
                    return Ok((
                        ComputerExecutionBackend::CuaDriverSidecar,
                        "Selected MIT cua-driver sidecar (native remote engine unavailable)"
                            .to_string(),
                    ));
                }

                Err(RouteRefusal {
                    code: RouteRefusalCode::BackendUnavailable,
                    detail_code: "no_host_computer_backend".to_string(),
                    reason: "Neither native Fabushi remote engine nor optional cua-driver sidecar is available on this host.".to_string(),
                    args_sha256: None,
                    remediation_hint: Some(
                        "Start `fabushi_remote_daemon`, install `cua-driver`, or route to a LocalSandbox / CloudNode."
                            .to_string(),
                    ),
                })
            }
        }
    }

    fn validate_preferred_host_backend(
        &self,
        preferred: &ComputerExecutionBackend,
        needs_background: bool,
        sidecar_supports_background: bool,
    ) -> Result<(ComputerExecutionBackend, String), RouteRefusal> {
        match preferred {
            ComputerExecutionBackend::NativeRemoteEngine => {
                if !self.host_caps.native_engine_available {
                    return Err(RouteRefusal {
                        code: RouteRefusalCode::BackendUnavailable,
                        detail_code: "native_engine_unavailable".to_string(),
                        reason: "Preferred backend `native_remote_engine` is unavailable on this host."
                            .to_string(),
                        args_sha256: None,
                        remediation_hint: None,
                    });
                }
                if needs_background && !self.host_caps.native_background_input_supported {
                    return Err(RouteRefusal {
                        code: RouteRefusalCode::UnsupportedBackgroundDelivery,
                        detail_code: "native_background_delivery_unsupported".to_string(),
                        reason: "Preferred backend `native_remote_engine` does not support background delivery on this host."
                            .to_string(),
                        args_sha256: None,
                        remediation_hint: Some(
                            "Use `foreground` delivery or select a backend supporting background delivery."
                                .to_string(),
                        ),
                    });
                }
                Ok((
                    ComputerExecutionBackend::NativeRemoteEngine,
                    "Selected caller-preferred native Fabushi remote engine".to_string(),
                ))
            }
            ComputerExecutionBackend::CuaDriverSidecar => {
                if !self.host_caps.sidecar_availability.is_available() {
                    return Err(RouteRefusal {
                        code: RouteRefusalCode::BackendUnavailable,
                        detail_code: "cua_driver_sidecar_unavailable".to_string(),
                        reason: "Preferred backend `cua_driver_sidecar` is not installed or unavailable."
                            .to_string(),
                        args_sha256: None,
                        remediation_hint: None,
                    });
                }
                if needs_background && !sidecar_supports_background {
                    return Err(RouteRefusal {
                        code: RouteRefusalCode::UnsupportedBackgroundDelivery,
                        detail_code: "sidecar_background_delivery_unsupported".to_string(),
                        reason: format!(
                            "Preferred backend `cua_driver_sidecar` does not support background delivery on `{}`.",
                            self.host_caps.os.as_str()
                        ),
                        args_sha256: None,
                        remediation_hint: None,
                    });
                }
                Ok((
                    ComputerExecutionBackend::CuaDriverSidecar,
                    "Selected caller-preferred MIT cua-driver sidecar".to_string(),
                ))
            }
            ComputerExecutionBackend::LocalVmSandbox { sandbox_name } => {
                validate_sandbox_name(sandbox_name).map_err(|err| RouteRefusal {
                    code: RouteRefusalCode::InvalidTarget,
                    detail_code: "invalid_sandbox_name".to_string(),
                    reason: err.to_string(),
                    args_sha256: None,
                    remediation_hint: None,
                })?;
                let any_runtime = self.host_caps.sandbox_runtimes.lume.is_some()
                    || self.host_caps.sandbox_runtimes.docker.is_some()
                    || self.host_caps.sandbox_runtimes.podman.is_some();
                if !any_runtime {
                    return Err(RouteRefusal {
                        code: RouteRefusalCode::BackendUnavailable,
                        detail_code: "no_local_sandbox_runtime".to_string(),
                        reason: "Preferred backend `local_vm_sandbox` has no installed runtime (lume/docker/podman)."
                            .to_string(),
                        args_sha256: None,
                        remediation_hint: None,
                    });
                }
                Ok((
                    ComputerExecutionBackend::LocalVmSandbox {
                        sandbox_name: sandbox_name.clone(),
                    },
                    format!("Selected caller-preferred local sandbox `{sandbox_name}`"),
                ))
            }
            ComputerExecutionBackend::CloudComputer { node_id } => {
                if !self
                    .host_caps
                    .available_cloud_nodes
                    .iter()
                    .any(|n| n == node_id)
                {
                    return Err(RouteRefusal {
                        code: RouteRefusalCode::UnknownCloudNode,
                        detail_code: "cloud_node_not_available".to_string(),
                        reason: format!("Preferred cloud computer node `{node_id}` is unavailable."),
                        args_sha256: None,
                        remediation_hint: None,
                    });
                }
                Ok((
                    ComputerExecutionBackend::CloudComputer {
                        node_id: node_id.clone(),
                    },
                    format!("Selected caller-preferred cloud computer node `{node_id}`"),
                ))
            }
        }
    }
}

fn map_policy_decision_to_refusal(decision: ComputerPolicyDecision) -> RouteRefusal {
    match decision {
        ComputerPolicyDecision::PolicyDenied { code, reason } => {
            if code == "blocked_browser_shadow" {
                RouteRefusal {
                    code: RouteRefusalCode::BlockedBrowserShadow,
                    detail_code: code,
                    reason,
                    args_sha256: None,
                    remediation_hint: Some(
                        "Use Fabushi's sole browser stack (`crates/bot-browser`) for all web/CDP actions."
                            .to_string(),
                    ),
                }
            } else {
                RouteRefusal {
                    code: RouteRefusalCode::PolicyDenied,
                    detail_code: code,
                    reason,
                    args_sha256: None,
                    remediation_hint: None,
                }
            }
        }
        ComputerPolicyDecision::ApprovalRequired {
            args_sha256,
            reason,
            ..
        } => RouteRefusal {
            code: RouteRefusalCode::ApprovalRequired,
            detail_code: "approval_required".to_string(),
            reason,
            args_sha256: Some(args_sha256),
            remediation_hint: Some(
                "Obtain explicit value-bound user approval for `args_sha256` in ApprovalLedger and retry."
                    .to_string(),
            ),
        },
        ComputerPolicyDecision::Allowed { .. } => RouteRefusal {
            code: RouteRefusalCode::PolicyDenied,
            detail_code: "unexpected_allowed_conversion".to_string(),
            reason: "internal routing invariant violation".to_string(),
            args_sha256: None,
            remediation_hint: None,
        },
    }
}
