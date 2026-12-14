//! Layer-1 Fabushi Computer-Use 2.0 orchestration, policy/manifest governance,
//! optional MIT `cua-driver` embedded MCP adapter, and daemon-agnostic local
//! VM/container sandbox management (`lume` + Docker/Podman).
//!
//! Architectural invariants enforced across every module:
//! - Single browser stack: all browser/CDP tools (`browser_*`, `cdp_*`, `chromium_*`,
//!   `attach_browser`, etc.) are classified as `BlockedBrowserShadow` and unconditionally
//!   denied/filtered so `crates/bot-browser` remains the sole browser engine.
//! - Non-invertible trust boundary: [`ComputerUsePermissionMode`] and
//!   [`ComputerCapabilityManifest`] are fixed at trusted runtime launch and can never be
//!   overridden by LLM tool arguments.
//! - MIT-only boundary: zero dependency on FSL (`cua-spacesd`) or AGPL (`cua-perception`)
//!   components; optional external binaries (`cua-driver`, `lume`, `docker`, `podman`) are
//!   probed honestly and invoked shell-free under process-group supervision.

pub mod batch;
mod budget_guard;
pub mod live_coordinator;
pub mod policy;
pub mod recovery_hint;
pub mod router;
pub mod sandbox_guest;
mod script_flow;
pub mod sidecar_driver;
pub mod stream_events;
pub mod teleport;
pub mod vm_sandbox;
mod vm_sandbox_runtime;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_cua_v2;
#[cfg(test)]
mod tests_cua_v2_parity;
#[cfg(test)]
mod tests_sandbox_router;
#[cfg(test)]
mod tests_trajectory_replay;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use batch::{
    BATCH_NUDGE_THRESHOLD, BatchNudgeTracker, CuaBatchExecutionPlan, CuaBatchInterruptReason,
    CuaBatchObserveConfig, CuaBatchRequest, CuaBatchResult, CuaBatchStep, CuaBatchStepOutcome,
    CuaBatchValidationError, CuaFlowOp, CuaScriptFlowRunner, MAX_BATCH_WAIT_MS,
    MAX_CUA_BATCH_STEPS, MAX_SCRIPT_FLOW_DEPTH, MAX_SCRIPT_FLOW_STEPS, PlannedBatchStep,
    detect_mid_batch_focus_or_dialog_shift, find_unique_stale_token_replacement,
    is_stale_element_token_error,
};
pub use live_coordinator::{LiveComputerUseCoordinator, RouteError};
pub use policy::{
    ComputerCapabilityManifest, ComputerDeliveryMode, ComputerPolicyDecision,
    ComputerToolEvalRequest, ComputerUsePolicyGate, CuaToolActionClass,
    FORBIDDEN_COMPUTER_TRUST_KEYS, MAX_VERIFY_PREDICATES, PreflightEvaluation,
    classify_computer_tool, sanitize_computer_tool_args,
};
pub use recovery_hint::{
    CoordGeometryHint, CuaActionEffect, CuaBudgetConfig, CuaBudgetExceeded, CuaBudgetSnapshot,
    CuaCommitState, CuaSessionBudgetRegistry, CuaTrajectoryBudgetGuard, ENV_CUA_MAX_IMAGE_TOKENS,
    ENV_CUA_MAX_STEPS, ENV_CUA_MAX_USD_BUDGET, MAX_RECOVERY_HINT_CHARS, NormalizedOperatorCall,
    OperatorNormalizer, RecoveryGuidance, RecoveryHintContext, build_recovery_hint_and_next_call,
    clamp_recovery_hint, normalize_action_name,
};
pub use router::{
    ComputerExecutionBackend, ComputerUseRouter, HostComputerCapabilities, HostOs, RouteDecision,
    RouteRefusal, RouteRefusalCode, RouteRequest, RouteTargetSpec,
};
pub use sandbox_guest::{
    DEFAULT_GUESTD_PORT, GUESTD_BINARY_NAME, GUESTD_CAPABILITIES_PATH, GUESTD_HEALTH_PATH,
    GUESTD_LISTEN_ENV, GUESTD_MEDIA_CLOSE_PREFIX, GUESTD_MEDIA_OPEN_PATH, GUESTD_MODE_ENV,
    GUESTD_TELEPORT_IMPORT_PATH, GUESTD_TELEPORT_INSPECT_PATH, GUESTD_TOKEN_ENV,
    GUESTD_WORKSPACE_ENV, SandboxGuestBootstrapConfig, SandboxGuestBootstrapPlan, SandboxGuestInfo,
    SandboxStreamOpenOptions, generate_sandbox_guest_token, normalize_ticket_ws_url_to_loopback,
};
pub use sidecar_driver::{
    CUA_DRIVER_BINARY_NAME, CUA_DRIVER_MCP_SERVER_ID, CuaDriverEmbeddedProcess,
    CuaDriverMcpAdapter, CuaDriverSidecarConfig, ENV_CUA_DRIVER_BIN, ENV_CUA_DRIVER_EMBEDDED,
    ENV_CUA_DRIVER_HOST_BUNDLE_ID, SidecarAvailability, SidecarDriverError,
    SidecarRegistrationReport, probe_cua_driver_sidecar,
};
pub use stream_events::{
    ComputerStreamEventBus, DEFAULT_MAX_STEPS_PER_TRAJECTORY, DEFAULT_MAX_TOTAL_TRAJECTORIES,
    DEFAULT_STREAM_EVENT_BUS_CAPACITY, MAX_RECENT_STREAM_EVENTS,
    MAX_TRAJECTORY_THUMBNAIL_B64_BYTES, TrajectoryStore, TrajectoryStoreError,
    trajectory_summary_json,
};
pub use teleport::{
    MAX_PENDING_TELEPORT_MANIFESTS, MAX_TELEPORT_ARCHIVE_BYTES, MAX_TELEPORT_MANIFEST_ITEMS,
    TELEPORT_APPROVAL_TOOL_NAME, TELEPORT_MANIFEST_TTL_MS, TeleportCandidateInput,
    TeleportCoordinator, TeleportError, TeleportManifestProposalRequest,
    build_teleport_tar_gz_archive, is_sensitive_teleport_path,
};
pub use vm_sandbox::{
    DEFAULT_SANDBOX_CMD_TIMEOUT_MS, FORBIDDEN_SANDBOX_ENV_KEYS, HostSandboxRuntimes,
    LocalSandboxInstance, LocalSandboxManager, LocalSandboxPhase, LocalSandboxSpec,
    MAX_READINESS_TIMEOUT_MS, SandboxError, SandboxReadinessProbe, SandboxRuntimeKind,
    validate_local_daemon_url, validate_sandbox_env, validate_sandbox_name,
};

/// Canonical environment variable configuring the immutable Computer-Use permission mode.
pub const ENV_CUA_PERMISSION_MODE: &str = "FABUSHI_CUA_PERMISSION_MODE";

/// Explicit dual-flag acknowledgement required alongside `FABUSHI_CUA_PERMISSION_MODE=unrestricted`.
pub const ENV_CUA_DANGEROUSLY_BYPASS_APPROVALS: &str = "FABUSHI_CUA_DANGEROUSLY_BYPASS_APPROVALS";

/// Compile-time-visible acknowledgement token required for programmatic `Unrestricted` launch.
///
/// The inner boolean is private so callers can only construct an acknowledged token through the
/// explicit [`LaunchAcknowledgement::DANGEROUSLY_BYPASS_APPROVALS`] constant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaunchAcknowledgement {
    acknowledged: bool,
}

impl LaunchAcknowledgement {
    /// Explicit acknowledgement permitting `ComputerUsePermissionMode::Unrestricted`.
    pub const DANGEROUSLY_BYPASS_APPROVALS: Self = Self { acknowledged: true };

    pub const fn is_acknowledged(self) -> bool {
        self.acknowledged
    }
}

/// Errors raised when validating an immutable Computer-Use launch permission contract.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum PermissionLaunchError {
    #[error(
        "unknown `FABUSHI_CUA_PERMISSION_MODE` value `{value}` (expected `standard`, `bounded`, or `unrestricted`). Fix: unset the variable for safe `standard` mode or set a valid launch mode"
    )]
    UnknownPermissionMode { value: String },
    #[error(
        "invalid `FABUSHI_CUA_DANGEROUSLY_BYPASS_APPROVALS` value `{value}` (expected `1` or `0`). Fix: unset the variable or pass `1` only with `FABUSHI_CUA_PERMISSION_MODE=unrestricted`"
    )]
    InvalidBypassFlag { value: String },
    #[error("unrestricted Computer-Use mode rejected (fail-closed): {reason}")]
    UnacknowledgedUnrestricted { reason: String },
    #[error(
        "contradictory Computer-Use launch flags (`FABUSHI_CUA_PERMISSION_MODE={mode}`, `FABUSHI_CUA_DANGEROUSLY_BYPASS_APPROVALS={bypass_flag}`). Fix: set `FABUSHI_CUA_DANGEROUSLY_BYPASS_APPROVALS=1` ONLY when `FABUSHI_CUA_PERMISSION_MODE=unrestricted`, and unset it otherwise"
    )]
    ContradictoryLaunchFlags { mode: String, bypass_flag: String },
    #[error(
        "`FABUSHI_CUA_PERMISSION_MODE=bounded` requires an explicit ComputerCapabilityManifest at launch. Fix: supply a validated `ComputerCapabilityManifest` or use `standard` mode"
    )]
    MissingBoundedManifest,
    #[error("invalid ComputerCapabilityManifest: {0}")]
    InvalidManifest(String),
}

/// Immutable Computer-Use permission mode fixed at trusted runtime launch.
///
/// Never exposed to or mutable via LLM tool arguments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ComputerUsePermissionMode {
    /// Default safe mode: read-only operations are permitted; mutating/high-risk operations are
    /// gated by value-bound single-use or exact-args approvals in `ApprovalLedger`.
    Standard,
    /// Strictly restricted mode: only apps, tools, and delivery modes enumerated in `manifest`
    /// are permitted.
    Bounded {
        manifest: ComputerCapabilityManifest,
    },
    /// Approval-bypass mode requiring explicit dual-flag launch confirmation or
    /// [`LaunchAcknowledgement::DANGEROUSLY_BYPASS_APPROVALS`]. Browser shadow tools remain
    /// unconditionally blocked even in `Unrestricted` mode.
    Unrestricted { acknowledged_at_launch: bool },
}

impl Default for ComputerUsePermissionMode {
    fn default() -> Self {
        Self::Standard
    }
}

impl ComputerUsePermissionMode {
    /// Constructs a validated `Bounded` mode from a trusted host manifest.
    pub fn bounded(manifest: ComputerCapabilityManifest) -> Result<Self, PermissionLaunchError> {
        manifest.validate()?;
        Ok(Self::Bounded { manifest })
    }

    /// Constructs a validated `Unrestricted` mode requiring explicit launch acknowledgement.
    pub fn unrestricted(ack: LaunchAcknowledgement) -> Result<Self, PermissionLaunchError> {
        if !ack.is_acknowledged() {
            return Err(PermissionLaunchError::UnacknowledgedUnrestricted {
                reason: "LaunchAcknowledgement::DANGEROUSLY_BYPASS_APPROVALS was not provided"
                    .to_string(),
            });
        }
        Ok(Self::Unrestricted {
            acknowledged_at_launch: true,
        })
    }

    /// Resolves and validates the immutable launch mode from the current process environment.
    pub fn from_env(
        bounded_manifest: Option<ComputerCapabilityManifest>,
    ) -> Result<Self, PermissionLaunchError> {
        Self::from_env_with_lookup(|key| std::env::var(key).ok(), bounded_manifest)
    }

    /// Resolves and validates the immutable launch mode using a custom environment lookup closure.
    ///
    /// Security-sensitive bypass flags deliberately read ONLY canonical `FABUSHI_*` keys (never
    /// legacy prefixes) and fail closed on any missing or contradictory flag combination.
    pub fn from_env_with_lookup<F>(
        lookup: F,
        bounded_manifest: Option<ComputerCapabilityManifest>,
    ) -> Result<Self, PermissionLaunchError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let raw_mode = lookup(ENV_CUA_PERMISSION_MODE)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());

        let raw_bypass = lookup(ENV_CUA_DANGEROUSLY_BYPASS_APPROVALS)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let bypass_state = match raw_bypass.as_deref() {
            None => None,
            Some("1") => Some(true),
            Some("0") => Some(false),
            Some(other) if other.eq_ignore_ascii_case("false") => Some(false),
            Some(other) => {
                return Err(PermissionLaunchError::InvalidBypassFlag {
                    value: other.to_string(),
                });
            }
        };

        match raw_mode.as_deref() {
            None | Some("standard") => {
                if bypass_state == Some(true) {
                    return Err(PermissionLaunchError::ContradictoryLaunchFlags {
                        mode: raw_mode.unwrap_or_else(|| "standard".to_string()),
                        bypass_flag: raw_bypass.unwrap_or_else(|| "1".to_string()),
                    });
                }
                Ok(Self::Standard)
            }
            Some("bounded") => {
                if bypass_state == Some(true) {
                    return Err(PermissionLaunchError::ContradictoryLaunchFlags {
                        mode: "bounded".to_string(),
                        bypass_flag: raw_bypass.unwrap_or_else(|| "1".to_string()),
                    });
                }
                let manifest =
                    bounded_manifest.ok_or(PermissionLaunchError::MissingBoundedManifest)?;
                Self::bounded(manifest)
            }
            Some("unrestricted") => match bypass_state {
                Some(true) => Ok(Self::Unrestricted {
                    acknowledged_at_launch: true,
                }),
                Some(false) => Err(PermissionLaunchError::ContradictoryLaunchFlags {
                    mode: "unrestricted".to_string(),
                    bypass_flag: raw_bypass.unwrap_or_else(|| "0".to_string()),
                }),
                None => Err(PermissionLaunchError::UnacknowledgedUnrestricted {
                    reason: format!(
                        "`{}=unrestricted` requires `{}=1` at launch",
                        ENV_CUA_PERMISSION_MODE, ENV_CUA_DANGEROUSLY_BYPASS_APPROVALS
                    ),
                }),
            },
            Some(other) => Err(PermissionLaunchError::UnknownPermissionMode {
                value: other.to_string(),
            }),
        }
    }

    /// Re-validates the launch contract (guards against deserialized or manually constructed
    /// `Unrestricted { acknowledged_at_launch: false }` or invalid manifests).
    pub fn validate_launch(&self) -> Result<(), PermissionLaunchError> {
        match self {
            Self::Standard => Ok(()),
            Self::Bounded { manifest } => manifest.validate(),
            Self::Unrestricted {
                acknowledged_at_launch: true,
            } => Ok(()),
            Self::Unrestricted {
                acknowledged_at_launch: false,
            } => Err(PermissionLaunchError::UnacknowledgedUnrestricted {
                reason: "Unrestricted mode has `acknowledged_at_launch = false`; dual-flag launch confirmation or LaunchAcknowledgement::DANGEROUSLY_BYPASS_APPROVALS is mandatory".to_string(),
            }),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Bounded { .. } => "bounded",
            Self::Unrestricted { .. } => "unrestricted",
        }
    }
}
