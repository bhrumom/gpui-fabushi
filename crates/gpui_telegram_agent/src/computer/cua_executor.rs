use std::collections::BTreeMap;

use fabushi_harness::computer_use::{
    ComputerPolicyDecision, CuaToolActionClass, DEFAULT_GUESTD_PORT, LiveComputerUseCoordinator,
    LocalSandboxManager, LocalSandboxSpec, SandboxGuestBootstrapConfig, SandboxRuntimeKind,
    TeleportManifestProposalRequest, classify_computer_tool, trajectory_summary_json,
};
use gpui_telegram_core::error::{Result, TelegramError};
use gpui_telegram_proto::computer_contracts::{
    ActionTarget, InputDeliveryMode, RichCuaAction, StatePredicateDto, TeleportManifestDto,
    WindowCaptureMode,
};
use gpui_telegram_proto::remote_control_contracts::StreamTargetKind;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub use mahayana_host_protocol::{
    ComputerAction, ComputerActionKind, ComputerMouseButton, ComputerPoint, ComputerActionResult,
};
pub use mahayana_node_agent_coordinator::gateway::box_vnc_proxy::{
    VncProxyDescriptor, FORK_NOVNC_PORT, PRIMARY_NOVNC_PORT, proxify_box_vnc_url,
};

use super::cloud_bridge::{
    AgentComputerExecInput, AgentComputerExecOutput, AgentComputerNodeSummary,
    ComputerCloudProvider,
};
use super::lease::ComputerControlLease;

/// Honest error returned when CUA actions are invoked without a bound remote computer backend.
pub const CUA_BACKEND_UNAVAILABLE_ERR: &str =
    "CUA backend unavailable: ensure local desktop computer control is enabled or bind an online computer via computer_bind";

/// Canonical structured refusal decoded from a CUA driver/runtime error for actionable LLM recovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructuredCuaRefusal {
    pub code: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_escalation: Option<String>,
    pub guidance: String,
}

/// Parses canonical CUA background/runtime refusal codes from raw driver/provider error messages.
pub fn parse_structured_cua_refusal(raw_error: &str) -> Option<StructuredCuaRefusal> {
    let trimmed = raw_error.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let (code, recommended_escalation, guidance): (&str, Option<&str>, &str) =
        if lower.contains("background_uipi_blocked") {
            (
                "background_uipi_blocked",
                None,
                "Target process runs at a higher privilege/integrity level (UIPI blocked). Do not retry with `foreground` unless Fabushi runs elevated; use a non-elevated target or inform the user.",
            )
        } else if lower.contains("background_occluded") {
            (
                "background_occluded",
                Some("foreground"),
                "Target coordinates are occluded by another window during background injection. Prefer an `element_token` semantic action from `computer_window_state`, or escalate ONLY this single action with `delivery=\"foreground\"` (the driver will automatically restore the user's prior foreground window and cursor afterward).",
            )
        } else if lower.contains("background_unavailable") {
            (
                "background_unavailable",
                Some("foreground"),
                "Target window toolkit does not accept this background event directly. Prefer an `element_token` semantic action from `computer_window_state`, or escalate ONLY this single action with `delivery=\"foreground\"` (the driver will automatically restore the user's prior foreground window and cursor afterward).",
            )
        } else if lower.contains("off_space_or_ax_unresolved") {
            (
                "off_space_or_ax_unresolved",
                Some("foreground"),
                "Window is on another Space or its accessibility tree is unresolved. Visual inspection via `computer_window_state` still works; escalate a mutation to `delivery=\"foreground\"` only when needed (prior focus and cursor auto-restore).",
            )
        } else if lower.contains("minimized_or_hidden_window") {
            (
                "minimized_or_hidden_window",
                None,
                "Target window is minimized or hidden; raw pointer/keyboard input is refused. Use semantic `element_token` actions if available, or unminimize the window first.",
            )
        } else if lower.contains("same_pid_keyboard_ambiguity") {
            (
                "same_pid_keyboard_ambiguity",
                Some("foreground"),
                "Target PID owns multiple eligible top-level windows without unambiguous background key routing. Use `set_value` on an `element_token` or escalate ONLY this single action with `delivery=\"foreground\"`.",
            )
        } else if lower.contains("owner_pid_mismatch") {
            (
                "owner_pid_mismatch",
                None,
                "Target window is owned by a different process ID. Re-run `computer_windows` and `computer_window_state` to refresh window handles.",
            )
        } else if lower.contains("window_not_found") {
            (
                "window_not_found",
                None,
                "Target window no longer exists or closed. Re-run `computer_windows` to discover current windows.",
            )
        } else if lower.contains("screen_locked") {
            (
                "screen_locked",
                None,
                "Host screen is locked. Never escalate to `foreground` while locked; wait for the user to unlock the session.",
            )
        } else if lower.contains("app_unresponsive") {
            (
                "app_unresponsive",
                None,
                "Target application main thread is unresponsive past timeout. Wait briefly and re-inspect via `computer_windows` before retrying.",
            )
        } else if lower.contains("unsupported_delivery") {
            (
                "unsupported_delivery",
                Some("foreground"),
                "Requested delivery mode is unsupported for this target scope. For window actions, use `target={\"kind\":\"window\",\"pid\":...,\"window_id\":...}` with `delivery=\"auto\"` or `\"background\"`, or escalate a single action to `delivery=\"foreground\"` (auto-restores focus/cursor).",
            )
        } else {
            return None;
        };

    Some(StructuredCuaRefusal {
        code: code.to_string(),
        reason: trimmed.to_string(),
        recommended_escalation: recommended_escalation.map(ToString::to_string),
        guidance: guidance.to_string(),
    })
}

/// Formats a raw CUA error string with structured refusal guidance when a canonical code matches.
pub fn format_cua_refusal_for_llm(raw_error: &str) -> (String, Option<StructuredCuaRefusal>) {
    if let Some(refusal) = parse_structured_cua_refusal(raw_error) {
        let escalation_note = match refusal.recommended_escalation.as_deref() {
            Some(mode) => format!(" Recommended escalation: delivery=\"{mode}\"."),
            None => String::new(),
        };
        let msg = format!(
            "[{}] {} Guidance: {}{}",
            refusal.code, refusal.reason, refusal.guidance, escalation_note
        );
        (msg, Some(refusal))
    } else {
        (raw_error.to_string(), None)
    }
}

/// Structured Computer-Use 2.0 targeted action payload routed via
/// [`CuaExecutor::execute_targeted_action_via_provider`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetedCuaRequest {
    pub session_id: String,
    pub target: ActionTarget,
    #[serde(default)]
    pub delivery: InputDeliveryMode,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_y: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll_x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll_y: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default)]
    pub modifiers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_frame_id: Option<u64>,
}

/// Extended CUA 2.0 observation options (`since`, `query`, `tree_format`, fast-look, image scale).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WindowStateV2Options {
    pub since: Option<String>,
    pub query: Option<String>,
    pub tree_format: Option<String>,
    pub include_accessibility_tree: Option<bool>,
    pub max_image_dimension: Option<u32>,
}

/// Extended CUA 2.0 targeted-action options (`som_id`, one-use `capture_id`, `coord_space`,
/// post-action screenshot, and typed [`RichCuaAction`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TargetedCuaV2Options {
    pub som_id: Option<u32>,
    pub capture_id: Option<String>,
    pub coord_space: Option<String>,
    pub include_post_screenshot: Option<bool>,
    pub rich_action: Option<RichCuaAction>,
    pub button: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action_type", rename_all = "snake_case")]
pub enum CuaAction {
    Click { x: i32, y: i32, button: String },
    MoveCursor { x: i32, y: i32 },
    KeyPress { key: String },
    TypeString { text: String },
    TakeScreenshot,
    Wait { wait_ms: u32 },
}

/// Structured sandbox lifecycle & guestd stream attachment request routed through
/// [`CuaExecutor::execute_sandbox_tool_via_coordinator`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SandboxToolRequest {
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<SandboxRuntimeKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_cores: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_gb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_gvisor_if_available: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<StreamTargetKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_chat_id: Option<u64>,
}

pub struct CuaExecutor;

impl CuaExecutor {
    /// Selects the default controllable computer node when an explicit `node_id` is omitted.
    ///
    /// Priority order:
    /// 1. Online node explicitly bound to this bot.
    /// 2. Online current desktop device running Fabushi locally (`is_current_device`).
    /// 3. Unique online `local_device` (so server/mobile turns auto-target the user's sole online desktop even when a free `cloud_sandbox` is also online).
    /// 4. Unique online node overall.
    /// 5. Unique explicitly bound node (even if offline, so callers receive an accurate offline diagnostic).
    pub fn select_default_node<'a>(
        nodes: &'a [AgentComputerNodeSummary],
    ) -> Option<&'a AgentComputerNodeSummary> {
        if let Some(bound_online) = nodes.iter().find(|n| n.online && n.bound_to_this_bot) {
            return Some(bound_online);
        }
        if let Some(current_online) = nodes.iter().find(|n| n.online && n.is_current_device) {
            return Some(current_online);
        }
        let online_local: Vec<_> = nodes
            .iter()
            .filter(|n| n.online && n.kind.eq_ignore_ascii_case("local_device"))
            .collect();
        if online_local.len() == 1 {
            return Some(online_local[0]);
        }
        let online: Vec<_> = nodes.iter().filter(|n| n.online).collect();
        if online.len() == 1 {
            return Some(online[0]);
        }
        let bound: Vec<_> = nodes.iter().filter(|n| n.bound_to_this_bot).collect();
        if bound.len() == 1 {
            return Some(bound[0]);
        }
        None
    }

    fn normalize_non_placeholder_node(raw: Option<String>) -> Option<String> {
        raw.map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty() && n != "local" && n != "local_desktop")
    }

    async fn resolve_bound_node_or_unavailable(
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
        lease: Option<&ComputerControlLease>,
    ) -> Result<String> {
        if let Some(explicit) = Self::normalize_non_placeholder_node(node_id) {
            return Ok(explicit);
        }
        if let Some(lease_node) =
            lease.and_then(|l| Self::normalize_non_placeholder_node(Some(l.target_device_id.clone())))
        {
            return Ok(lease_node);
        }
        let nodes = provider.list_computers(user_id, bot_id).await?;
        Self::select_default_node(&nodes)
            .map(|n| n.node_id.clone())
            .ok_or_else(|| TelegramError::Internal(CUA_BACKEND_UNAVAILABLE_ERR.into()))
    }

    /// Validates that a control lease is active and matches the broker's current generation fence.
    pub fn validate_fenced_lease(
        lease: &ComputerControlLease,
        current_broker_gen: u64,
    ) -> Result<()> {
        if lease.generation != current_broker_gen || !lease.is_valid() {
            return Err(TelegramError::AuthFailed(
                "Stale lease generation or preempted by human takeover".into(),
            ));
        }
        Ok(())
    }

    /// Executes a CUA action when no remote computer backend is attached.
    ///
    /// Enforces lease validity first, then honestly returns an unavailable-backend error
    /// instead of fabricating a fake `"Executed ..."` response.
    pub fn execute_action(_action: &CuaAction, lease_valid: bool) -> Result<String> {
        if !lease_valid {
            return Err(TelegramError::AuthFailed(
                "Cannot execute CUA action without active control lease".into(),
            ));
        }
        Err(TelegramError::Internal(
            CUA_BACKEND_UNAVAILABLE_ERR.into(),
        ))
    }

    /// Generation-fenced execution path when no remote computer backend is attached.
    pub fn execute_action_fenced(
        action: &CuaAction,
        lease: &ComputerControlLease,
        current_broker_gen: u64,
    ) -> Result<String> {
        Self::validate_fenced_lease(lease, current_broker_gen)?;
        Self::execute_action(action, true)
    }

    /// Routes a generation-fenced [`CuaAction`] to a real [`ComputerCloudProvider`] backend.
    pub async fn execute_action_via_provider(
        action: &CuaAction,
        lease: &ComputerControlLease,
        current_broker_gen: u64,
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
    ) -> Result<AgentComputerExecOutput> {
        Self::validate_fenced_lease(lease, current_broker_gen)?;

        let effective_node = node_id
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty() && n != "local" && n != "local_desktop")
            .or_else(|| {
                let d = lease.target_device_id.trim();
                (!d.is_empty() && d != "local" && d != "local_desktop").then(|| d.to_string())
            });

        if let CuaAction::Wait { wait_ms } = action {
            let clamped = (*wait_ms).min(30_000);
            tokio::time::sleep(std::time::Duration::from_millis(clamped as u64)).await;
            return Ok(AgentComputerExecOutput {
                node_id: effective_node.unwrap_or_else(|| lease.target_device_id.clone()),
                ok: true,
                exit_code: 0,
                stdout: format!("Waited {clamped}ms"),
                stderr: String::new(),
                entries: Vec::new(),
                frame_data_url: None,
                executed_by: "cua_wait".to_string(),
            });
        }

        let req = match action {
            CuaAction::Click { x, y, button } => {
                let norm_btn = button.trim().to_ascii_lowercase();
                let (click_op, resolved_button) = match norm_btn.as_str() {
                    "right" | "right_click" | "secondary" => ("right_click", "right"),
                    "middle" | "middle_click" => ("middle_click", "middle"),
                    "double" | "double_click" => ("double_click", "double"),
                    "triple" | "triple_click" => ("triple_click", "triple"),
                    "" | "left" | "left_click" => ("click", "left"),
                    other => ("click", other),
                };
                AgentComputerExecInput {
                    node_id: effective_node,
                    caller_bot_id: bot_id,
                    op: click_op.to_string(),
                    x: Some(*x),
                    y: Some(*y),
                    button: Some(resolved_button.to_string()),
                    ..Default::default()
                }
            }
            CuaAction::MoveCursor { x, y } => AgentComputerExecInput {
                node_id: effective_node,
                caller_bot_id: bot_id,
                op: "move".to_string(),
                x: Some(*x),
                y: Some(*y),
                ..Default::default()
            },
            CuaAction::KeyPress { key } => AgentComputerExecInput {
                node_id: effective_node,
                caller_bot_id: bot_id,
                op: "key".to_string(),
                key: Some(key.clone()),
                ..Default::default()
            },
            CuaAction::TypeString { text } => AgentComputerExecInput {
                node_id: effective_node,
                caller_bot_id: bot_id,
                op: "type".to_string(),
                text: Some(text.clone()),
                ..Default::default()
            },
            CuaAction::TakeScreenshot => AgentComputerExecInput {
                node_id: effective_node,
                caller_bot_id: bot_id,
                op: "capture_screen".to_string(),
                ..Default::default()
            },
            CuaAction::Wait { .. } => unreachable!(),
        };

        provider.execute_on_computer(user_id, req).await
    }

    /// Queries self-describing host capabilities (`HostCapabilitiesDto`) on a bound computer.
    pub async fn get_capabilities_via_provider(
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
    ) -> Result<AgentComputerExecOutput> {
        let resolved_node =
            Self::resolve_bound_node_or_unavailable(provider, user_id, bot_id, node_id, None)
                .await?;
        let req = AgentComputerExecInput {
            node_id: Some(resolved_node),
            caller_bot_id: bot_id,
            op: "get_capabilities".to_string(),
            ..Default::default()
        };
        provider.execute_on_computer(user_id, req).await
    }

    /// Lists running GUI applications (`Vec<AppInfoDto>`) on a bound computer.
    pub async fn list_apps_via_provider(
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
    ) -> Result<AgentComputerExecOutput> {
        let resolved_node =
            Self::resolve_bound_node_or_unavailable(provider, user_id, bot_id, node_id, None)
                .await?;
        let req = AgentComputerExecInput {
            node_id: Some(resolved_node),
            caller_bot_id: bot_id,
            op: "list_apps".to_string(),
            ..Default::default()
        };
        provider.execute_on_computer(user_id, req).await
    }

    /// Lists top-level windows (`Vec<WindowInfoDto>`) on a bound computer, optionally filtered by `pid`.
    pub async fn list_windows_via_provider(
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
        pid: Option<u32>,
    ) -> Result<AgentComputerExecOutput> {
        let resolved_node =
            Self::resolve_bound_node_or_unavailable(provider, user_id, bot_id, node_id, None)
                .await?;
        let req = AgentComputerExecInput {
            node_id: Some(resolved_node),
            caller_bot_id: bot_id,
            op: "list_windows".to_string(),
            pid,
            ..Default::default()
        };
        provider.execute_on_computer(user_id, req).await
    }

    /// Captures a session-scoped window snapshot (`WindowStateSnapshotDto`) with anti-stale element tokens.
    #[allow(clippy::too_many_arguments)]
    pub async fn get_window_state_via_provider(
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
        session_id: String,
        pid: u32,
        window_id: Option<u64>,
        max_depth: Option<u32>,
        include_screenshot: Option<bool>,
    ) -> Result<AgentComputerExecOutput> {
        Self::get_window_state_with_mode_via_provider(
            provider,
            user_id,
            bot_id,
            node_id,
            session_id,
            pid,
            window_id,
            max_depth,
            include_screenshot,
            None,
            None,
        )
        .await
    }

    /// Captures a session-scoped window snapshot with explicit `capture_mode` (`som` | `ax` | `vision`)
    /// and optional `crop_bounds` (`[x, y, width, height]`) for zoomed region inspection.
    #[allow(clippy::too_many_arguments)]
    pub async fn get_window_state_with_mode_via_provider(
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
        session_id: String,
        pid: u32,
        window_id: Option<u64>,
        max_depth: Option<u32>,
        include_screenshot: Option<bool>,
        capture_mode: Option<WindowCaptureMode>,
        crop_bounds: Option<[i32; 4]>,
    ) -> Result<AgentComputerExecOutput> {
        Self::get_window_state_v2_via_provider(
            provider,
            user_id,
            bot_id,
            node_id,
            session_id,
            pid,
            window_id,
            max_depth,
            include_screenshot,
            capture_mode,
            crop_bounds,
            WindowStateV2Options::default(),
        )
        .await
    }

    /// Captures a CUA 2.0 window snapshot with incremental AX diffs (`since`), server-side `query`,
    /// `tree_format`, fast-look (`include_accessibility_tree`), and `max_image_dimension`.
    #[allow(clippy::too_many_arguments)]
    pub async fn get_window_state_v2_via_provider(
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
        session_id: String,
        pid: u32,
        window_id: Option<u64>,
        max_depth: Option<u32>,
        include_screenshot: Option<bool>,
        capture_mode: Option<WindowCaptureMode>,
        crop_bounds: Option<[i32; 4]>,
        v2: WindowStateV2Options,
    ) -> Result<AgentComputerExecOutput> {
        if pid == 0 {
            return Err(TelegramError::Validation(
                "pid must be a positive process ID".into(),
            ));
        }
        if let Some([_, _, w, h]) = crop_bounds {
            if w <= 0 || h <= 0 {
                return Err(TelegramError::Validation(
                    "crop_bounds width and height must be positive integers".into(),
                ));
            }
        }
        let resolved_node =
            Self::resolve_bound_node_or_unavailable(provider, user_id, bot_id, node_id, None)
                .await?;
        let effective_include_screenshot = match (include_screenshot, capture_mode, crop_bounds) {
            (Some(explicit), _, _) => Some(explicit),
            (None, Some(WindowCaptureMode::Ax), None) => Some(false),
            (None, Some(WindowCaptureMode::Som | WindowCaptureMode::Vision), _) => Some(true),
            (None, _, Some(_)) => Some(true),
            (None, None, None) => None,
        };
        let req = AgentComputerExecInput {
            node_id: Some(resolved_node),
            caller_bot_id: bot_id,
            op: "get_window_state".to_string(),
            session_id: Some(session_id),
            pid: Some(pid),
            window_id,
            max_depth: max_depth.map(|d| d.clamp(1, 24)),
            include_screenshot: effective_include_screenshot,
            capture_mode: capture_mode.map(|m| m.as_str().to_string()),
            crop_bounds,
            since: v2.since,
            query: v2.query,
            tree_format: v2.tree_format,
            include_accessibility_tree: v2.include_accessibility_tree,
            max_image_dimension: v2.max_image_dimension,
            ..Default::default()
        };
        provider.execute_on_computer(user_id, req).await
    }

    /// Executes a generation-fenced CUA 2.0 targeted action (Window/Desktop, Background/Foreground/Auto,
    /// anti-stale `element_token`, drag/scroll deltas, and optional `expected_frame_id` drift check).
    pub async fn execute_targeted_action_via_provider(
        request: &TargetedCuaRequest,
        lease: &ComputerControlLease,
        current_broker_gen: u64,
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
    ) -> Result<AgentComputerExecOutput> {
        Self::execute_targeted_action_with_options_via_provider(
            request,
            &TargetedCuaV2Options::default(),
            lease,
            current_broker_gen,
            provider,
            user_id,
            bot_id,
            node_id,
        )
        .await
    }

    /// Extended generation-fenced CUA 2.0 targeted action carrying `som_id`, one-use `capture_id`,
    /// `coord_space`, `include_post_screenshot`, and typed [`RichCuaAction`].
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_targeted_action_with_options_via_provider(
        request: &TargetedCuaRequest,
        options: &TargetedCuaV2Options,
        lease: &ComputerControlLease,
        current_broker_gen: u64,
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
    ) -> Result<AgentComputerExecOutput> {
        Self::validate_fenced_lease(lease, current_broker_gen)?;
        let action_trimmed = request.action.trim();
        if action_trimmed.is_empty() {
            return Err(TelegramError::Validation(
                "Targeted CUA action must not be empty".into(),
            ));
        }

        let resolved_node =
            Self::resolve_bound_node_or_unavailable(provider, user_id, bot_id, node_id, Some(lease))
                .await?;

        let (target_kind, pid, window_id, display_id) = match &request.target {
            ActionTarget::Window { pid, window_id } => {
                if *pid == 0 {
                    return Err(TelegramError::Validation(
                        "Window target requires a positive pid".into(),
                    ));
                }
                ("window".to_string(), Some(*pid), Some(*window_id), None)
            }
            ActionTarget::Desktop { display_id } => (
                "desktop".to_string(),
                None,
                None,
                Some(if display_id.trim().is_empty() {
                    "primary".to_string()
                } else {
                    display_id.trim().to_string()
                }),
            ),
        };

        let req = AgentComputerExecInput {
            node_id: Some(resolved_node),
            caller_bot_id: bot_id,
            op: "targeted_action".to_string(),
            session_id: Some(request.session_id.clone()),
            target_kind: Some(target_kind),
            pid,
            window_id,
            display_id,
            delivery_mode: Some(request.delivery.as_str().to_string()),
            action: Some(action_trimmed.to_string()),
            element_token: request.element_token.clone(),
            x: request.x,
            y: request.y,
            end_x: request.end_x,
            end_y: request.end_y,
            scroll_x: request.scroll_x,
            scroll_y: request.scroll_y,
            text: request.text.clone(),
            key: request.key.clone(),
            modifiers: request.modifiers.clone(),
            expected_frame_id: request.expected_frame_id,
            som_id: options.som_id,
            capture_id: options.capture_id.clone(),
            coord_space: options.coord_space.clone(),
            include_post_screenshot: options.include_post_screenshot,
            rich_action: options.rich_action.clone(),
            button: options.button.clone(),
            ..Default::default()
        };

        provider.execute_on_computer(user_id, req).await
    }

    /// Invokes a native application menu bar path (`["File", "Save"]`) on a bound computer.
    #[allow(clippy::too_many_arguments)]
    pub async fn invoke_menu_via_provider(
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
        session_id: String,
        pid: u32,
        window_id: Option<u64>,
        menu_path: Vec<String>,
        delivery: InputDeliveryMode,
    ) -> Result<AgentComputerExecOutput> {
        if pid == 0 {
            return Err(TelegramError::Validation("pid must be positive".into()));
        }
        if menu_path.is_empty() {
            return Err(TelegramError::Validation("menu_path must not be empty".into()));
        }
        let resolved_node =
            Self::resolve_bound_node_or_unavailable(provider, user_id, bot_id, node_id, None)
                .await?;
        let req = AgentComputerExecInput {
            node_id: Some(resolved_node),
            caller_bot_id: bot_id,
            op: "invoke_menu".to_string(),
            session_id: Some(session_id),
            pid: Some(pid),
            window_id,
            menu_path,
            delivery_mode: Some(delivery.as_str().to_string()),
            ..Default::default()
        };
        provider.execute_on_computer(user_id, req).await
    }

    /// Manages window lifecycle/geometry (`activate|minimize|maximize|restore|close|set_frame`).
    #[allow(clippy::too_many_arguments)]
    pub async fn window_manage_via_provider(
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
        session_id: String,
        pid: u32,
        window_id: u64,
        window_op: String,
        x: Option<i32>,
        y: Option<i32>,
        width: Option<u32>,
        height: Option<u32>,
    ) -> Result<AgentComputerExecOutput> {
        if pid == 0 {
            return Err(TelegramError::Validation("pid must be positive".into()));
        }
        let resolved_node =
            Self::resolve_bound_node_or_unavailable(provider, user_id, bot_id, node_id, None)
                .await?;
        let req = AgentComputerExecInput {
            node_id: Some(resolved_node),
            caller_bot_id: bot_id,
            op: "window_manage".to_string(),
            session_id: Some(session_id),
            pid: Some(pid),
            window_id: Some(window_id),
            action: Some(window_op),
            x,
            y,
            width,
            height,
            ..Default::default()
        };
        provider.execute_on_computer(user_id, req).await
    }

    /// Launches a local application by name/bundle ID with optional args and URLs.
    #[allow(clippy::too_many_arguments)]
    pub async fn launch_app_via_provider(
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
        target: String,
        launch_args: Vec<String>,
        launch_urls: Vec<String>,
    ) -> Result<AgentComputerExecOutput> {
        if target.trim().is_empty() {
            return Err(TelegramError::Validation("target app must not be empty".into()));
        }
        let resolved_node =
            Self::resolve_bound_node_or_unavailable(provider, user_id, bot_id, node_id, None)
                .await?;
        let req = AgentComputerExecInput {
            node_id: Some(resolved_node),
            caller_bot_id: bot_id,
            op: "launch_app".to_string(),
            command: Some(target),
            launch_args,
            launch_urls,
            ..Default::default()
        };
        provider.execute_on_computer(user_id, req).await
    }

    /// Terminates an application by PID or bundle ID on a bound computer.
    pub async fn kill_app_via_provider(
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
        pid: Option<u32>,
        bundle_id: Option<String>,
    ) -> Result<AgentComputerExecOutput> {
        if pid.is_none() && bundle_id.as_deref().map(str::trim).is_none_or(str::is_empty) {
            return Err(TelegramError::Validation(
                "kill_app requires pid or bundle_id".into(),
            ));
        }
        let resolved_node =
            Self::resolve_bound_node_or_unavailable(provider, user_id, bot_id, node_id, None)
                .await?;
        let req = AgentComputerExecInput {
            node_id: Some(resolved_node),
            caller_bot_id: bot_id,
            op: "kill_app".to_string(),
            pid,
            bundle_id,
            ..Default::default()
        };
        provider.execute_on_computer(user_id, req).await
    }

    /// Reads clipboard MIME metadata and optional text payload from a bound computer.
    pub async fn clipboard_read_via_provider(
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
        include_text: bool,
    ) -> Result<AgentComputerExecOutput> {
        let resolved_node =
            Self::resolve_bound_node_or_unavailable(provider, user_id, bot_id, node_id, None)
                .await?;
        let req = AgentComputerExecInput {
            node_id: Some(resolved_node),
            caller_bot_id: bot_id,
            op: "clipboard_read".to_string(),
            include_text: Some(include_text),
            ..Default::default()
        };
        provider.execute_on_computer(user_id, req).await
    }

    /// Writes text, image path, or file path into the clipboard of a bound computer.
    #[allow(clippy::too_many_arguments)]
    pub async fn clipboard_write_via_provider(
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
        text: Option<String>,
        image_path: Option<String>,
        file_path: Option<String>,
    ) -> Result<AgentComputerExecOutput> {
        if text.is_none() && image_path.is_none() && file_path.is_none() {
            return Err(TelegramError::Validation(
                "clipboard_write requires at least one of text, image_path, or file_path".into(),
            ));
        }
        let resolved_node =
            Self::resolve_bound_node_or_unavailable(provider, user_id, bot_id, node_id, None)
                .await?;
        let req = AgentComputerExecInput {
            node_id: Some(resolved_node),
            caller_bot_id: bot_id,
            op: "clipboard_write".to_string(),
            text,
            image_path,
            file_path,
            ..Default::default()
        };
        provider.execute_on_computer(user_id, req).await
    }

    /// Evaluates 1..=8 ANDed semantic postcondition predicates with stable polling on a bound computer.
    #[allow(clippy::too_many_arguments)]
    pub async fn verify_state_via_provider(
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
        session_id: String,
        pid: u32,
        window_id: u64,
        predicates: &[StatePredicateDto],
        timeout_ms: Option<u64>,
        stable_samples: Option<u8>,
        include_screenshot: Option<bool>,
    ) -> Result<AgentComputerExecOutput> {
        if pid == 0 {
            return Err(TelegramError::Validation(
                "pid must be a positive process ID".into(),
            ));
        }
        if predicates.is_empty() || predicates.len() > 8 {
            return Err(TelegramError::Validation(format!(
                "verify_state requires between 1 and 8 predicates, got {}",
                predicates.len()
            )));
        }
        let resolved_node =
            Self::resolve_bound_node_or_unavailable(provider, user_id, bot_id, node_id, None)
                .await?;
        let predicates_json = serde_json::to_string(predicates).map_err(|e| {
            TelegramError::Validation(format!("Failed to serialize verify_state predicates: {e}"))
        })?;
        let req = AgentComputerExecInput {
            node_id: Some(resolved_node),
            caller_bot_id: bot_id,
            op: "verify_state".to_string(),
            session_id: Some(session_id),
            pid: Some(pid),
            window_id: Some(window_id),
            predicates_json: Some(predicates_json),
            timeout_ms: timeout_ms.map(|ms| ms.min(30_000)),
            stable_samples: stable_samples.map(|s| s.clamp(1, 5)),
            include_screenshot,
            ..Default::default()
        };
        provider.execute_on_computer(user_id, req).await
    }

    /// Lists active multiplayer human & AI agent cursors (`Vec<AgentCursorPresenceDto>`) on a bound computer.
    pub async fn list_presence_via_provider(
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
    ) -> Result<AgentComputerExecOutput> {
        let resolved_node =
            Self::resolve_bound_node_or_unavailable(provider, user_id, bot_id, node_id, None)
                .await?;
        let req = AgentComputerExecInput {
            node_id: Some(resolved_node),
            caller_bot_id: bot_id,
            op: "list_presence".to_string(),
            ..Default::default()
        };
        provider.execute_on_computer(user_id, req).await
    }

    /// Converts CuaAction to inherited host protocol ComputerAction
    pub fn action_to_protocol(action: &CuaAction) -> ComputerAction {
        match action {
            CuaAction::Click { x, y, button } => {
                let norm = button.trim().to_ascii_lowercase();
                let (mouse_button, click_count) = match norm.as_str() {
                    "right" | "right_click" | "secondary" => {
                        (Some(ComputerMouseButton::Right), Some(1))
                    }
                    "middle" | "middle_click" => (Some(ComputerMouseButton::Middle), Some(1)),
                    "double" | "double_click" => (Some(ComputerMouseButton::Left), Some(2)),
                    "triple" | "triple_click" => (Some(ComputerMouseButton::Left), Some(3)),
                    _ => (Some(ComputerMouseButton::Left), Some(1)),
                };
                ComputerAction {
                    action: ComputerActionKind::Click,
                    x: Some(*x as i32),
                    y: Some(*y as i32),
                    x2: None,
                    y2: None,
                    path: None,
                    button: mouse_button,
                    click_count,
                    text: None,
                    key: None,
                    wait_ms: None,
                    direction: None,
                    amount: None,
                    description: None,
                }
            }
            CuaAction::MoveCursor { x, y } => ComputerAction {
                action: ComputerActionKind::Move,
                x: Some(*x as i32),
                y: Some(*y as i32),
                x2: None,
                y2: None,
                path: None,
                button: None,
                click_count: None,
                text: None,
                key: None,
                wait_ms: None,
                direction: None,
                amount: None,
                description: None,
            },
            CuaAction::KeyPress { key } => ComputerAction {
                action: ComputerActionKind::Key,
                x: None,
                y: None,
                x2: None,
                y2: None,
                path: None,
                button: None,
                click_count: None,
                text: None,
                key: Some(key.clone()),
                wait_ms: None,
                direction: None,
                amount: None,
                description: None,
            },
            CuaAction::TypeString { text } => ComputerAction {
                action: ComputerActionKind::Type,
                x: None,
                y: None,
                x2: None,
                y2: None,
                path: None,
                button: None,
                click_count: None,
                text: Some(text.clone()),
                key: None,
                wait_ms: None,
                direction: None,
                amount: None,
                description: None,
            },
            CuaAction::TakeScreenshot => ComputerAction {
                action: ComputerActionKind::Screenshot,
                x: None,
                y: None,
                x2: None,
                y2: None,
                path: None,
                button: None,
                click_count: None,
                text: None,
                key: None,
                wait_ms: None,
                direction: None,
                amount: None,
                description: None,
            },
            CuaAction::Wait { wait_ms } => ComputerAction {
                action: ComputerActionKind::Wait,
                x: None,
                y: None,
                x2: None,
                y2: None,
                path: None,
                button: None,
                click_count: None,
                text: None,
                key: None,
                wait_ms: Some(*wait_ms as u64),
                direction: None,
                amount: None,
                description: None,
            },
        }
    }

    /// RFB standard PointerEvent (message type 5, 6 bytes):
    /// [0] = 5
    /// [1] = button-mask (bit 0: left, bit 1: middle, bit 2: right)
    /// [2..4] = x-position (u16 BE)
    /// [4..6] = y-position (u16 BE)
    pub fn to_rfb_pointer_event(x: i32, y: i32, button_mask: u8) -> [u8; 6] {
        let x_u16 = (x.max(0) as u16).to_be_bytes();
        let y_u16 = (y.max(0) as u16).to_be_bytes();
        [5, button_mask, x_u16[0], x_u16[1], y_u16[0], y_u16[1]]
    }

    /// RFB standard KeyEvent (message type 4, 8 bytes):
    /// [0] = 4
    /// [1] = down-flag (1 = down, 0 = up)
    /// [2..4] = padding (0)
    /// [4..8] = key (keysym u32 BE)
    pub fn to_rfb_key_event(down_flag: bool, key_code: u32) -> [u8; 8] {
        let key_bytes = key_code.to_be_bytes();
        [
            4,
            if down_flag { 1 } else { 0 },
            0,
            0,
            key_bytes[0],
            key_bytes[1],
            key_bytes[2],
            key_bytes[3],
        ]
    }

    /// Builds fork URL from VNC proxy descriptor
    pub fn build_vnc_fork_url(descriptor: &VncProxyDescriptor, token: Option<&str>) -> String {
        let base = descriptor.fork_base_url.trim_end_matches('/');
        let token_part = token
            .filter(|t| !t.is_empty())
            .map(|t| format!("token={}&", t))
            .unwrap_or_default();
        format!(
            "{}/vnc.html?{}network_token={}",
            base, token_part, descriptor.network_token
        )
    }

    /// Evaluates [`fabushi_harness::computer_use::ComputerUsePolicyGate`] fail-closed for any
    /// CUA 2.0 tool invocation, unconditionally blocking browser/CDP shadow tools and returning
    /// recursively sanitized arguments when allowed.
    pub fn enforce_cua_policy_gate(
        coordinator: &LiveComputerUseCoordinator,
        session_id: &str,
        tool_name: &str,
        raw_args: &Value,
    ) -> Result<Value> {
        let clean_tool = tool_name.trim();
        if classify_computer_tool(clean_tool) == CuaToolActionClass::BlockedBrowserShadow {
            return Err(TelegramError::AuthFailed(format!(
                "[blocked_browser_shadow] Tool `{clean_tool}` is unconditionally blocked: use Fabushi's sole browser stack (`crates/bot-browser`)."
            )));
        }
        match coordinator
            .policy_gate()
            .evaluate_call(session_id, clean_tool, raw_args)
        {
            ComputerPolicyDecision::Allowed { sanitized_args, .. } => Ok(sanitized_args),
            ComputerPolicyDecision::PolicyDenied { code, reason } => {
                Err(TelegramError::AuthFailed(format!("[{code}] {reason}")))
            }
            ComputerPolicyDecision::ApprovalRequired {
                tool_name,
                args_sha256,
                reason,
                ..
            } => Err(TelegramError::AuthFailed(format!(
                "[approval_required] Tool `{tool_name}` requires explicit value-bound approval (args_sha256={args_sha256}): {reason}"
            ))),
        }
    }

    /// Executes `computer_sandbox` lifecycle and loopback `fabushi-guestd` stream attachment
    /// operations gated by [`LiveComputerUseCoordinator`] / [`ComputerUsePolicyGate`].
    ///
    /// Never leaks per-sandbox auth tokens or raw WebSocket bearer ticket tokens into LLM output.
    pub async fn execute_sandbox_tool_via_coordinator(
        coordinator: &LiveComputerUseCoordinator,
        session_id: &str,
        req: &SandboxToolRequest,
        raw_args: &Value,
    ) -> Result<Value> {
        let action = req.action.trim().to_ascii_lowercase();
        if action.is_empty() {
            return Err(TelegramError::Validation(
                "computer_sandbox requires a non-empty 'action' (probe|list|status|create|start|stop|delete|attach_stream)".into(),
            ));
        }
        if classify_computer_tool(&action) == CuaToolActionClass::BlockedBrowserShadow {
            return Err(TelegramError::AuthFailed(format!(
                "[blocked_browser_shadow] Sandbox action `{action}` is unconditionally blocked: use `crates/bot-browser`."
            )));
        }

        let policy_tool = match action.as_str() {
            "probe" | "runtimes" | "status" => "computer_sandbox_status",
            "list" => "computer_sandbox_list",
            _ => "computer_sandbox",
        };
        let _sanitized =
            Self::enforce_cua_policy_gate(coordinator, session_id, policy_tool, raw_args)?;

        match action.as_str() {
            "probe" | "runtimes" => {
                let runtimes = LocalSandboxManager::probe_runtimes();
                let bindings = coordinator.sandbox_manager().list_guest_bindings();
                Ok(json!({
                    "action": "probe",
                    "runtimes": {
                        "lume": runtimes.lume.is_some(),
                        "docker": runtimes.docker.is_some(),
                        "podman": runtimes.podman.is_some(),
                        "gvisor_runsc": runtimes.runsc.is_some(),
                    },
                    "active_guest_bindings": bindings,
                }))
            }
            "status" => {
                if let Some(name) = req.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    let info = coordinator.sandbox_manager().guest_binding_info(name);
                    Ok(json!({
                        "action": "status",
                        "sandbox_id": name,
                        "registered": info.is_some(),
                        "guest_binding": info,
                    }))
                } else {
                    Ok(json!({
                        "action": "status",
                        "active_guest_bindings": coordinator.sandbox_manager().list_guest_bindings(),
                    }))
                }
            }
            "list" => {
                let runtimes_probed = LocalSandboxManager::probe_runtimes();
                let target_runtimes: Vec<SandboxRuntimeKind> = if let Some(rt) = req.runtime {
                    vec![rt]
                } else {
                    let mut list = Vec::new();
                    if cfg!(target_os = "macos") && runtimes_probed.lume.is_some() {
                        list.push(SandboxRuntimeKind::LumeMacOs);
                        list.push(SandboxRuntimeKind::LumeLinux);
                    }
                    if runtimes_probed.docker.is_some() {
                        list.push(SandboxRuntimeKind::DockerContainer);
                    }
                    if runtimes_probed.podman.is_some() {
                        list.push(SandboxRuntimeKind::PodmanContainer);
                    }
                    list
                };
                let mut instances = Vec::new();
                let mut errors = Vec::new();
                for rt in target_runtimes {
                    match coordinator.sandbox_manager().list(rt).await {
                        Ok(rows) => instances.extend(rows),
                        Err(err) => errors.push(json!({
                            "runtime": rt.as_str(),
                            "error": err.to_string(),
                        })),
                    }
                }
                Ok(json!({
                    "action": "list",
                    "instances": instances,
                    "active_guest_bindings": coordinator.sandbox_manager().list_guest_bindings(),
                    "runtime_errors": errors,
                }))
            }
            "create" | "start" => {
                let runtime = req.runtime.ok_or_else(|| {
                    TelegramError::Validation(
                        "computer_sandbox create/start requires 'runtime' (lume_macos|lume_linux|docker_container|podman_container)".into(),
                    )
                })?;
                let name = req
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        TelegramError::Validation(
                            "computer_sandbox create/start requires non-empty 'name'".into(),
                        )
                    })?
                    .to_string();
                let image = req
                    .image
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        TelegramError::Validation(
                            "computer_sandbox create/start requires non-empty 'image'".into(),
                        )
                    })?
                    .to_string();
                let host_port = req.host_port.unwrap_or(13_211);
                let guest_port = req.guest_port.unwrap_or(DEFAULT_GUESTD_PORT);
                let spec = LocalSandboxSpec {
                    name,
                    runtime,
                    image,
                    cpu_cores: req.cpu_cores.unwrap_or(2),
                    memory_mb: req.memory_mb.unwrap_or(4096),
                    disk_gb: req.disk_gb.unwrap_or(20),
                    ports: vec![(host_port, guest_port)],
                    env: BTreeMap::new(),
                    use_gvisor_if_available: req.use_gvisor_if_available.unwrap_or(true),
                    readiness_probes: Vec::new(),
                };
                let mut guest_cfg = SandboxGuestBootstrapConfig::new(host_port);
                guest_cfg.guest_port = guest_port;

                let (instance, guest_info) = coordinator
                    .sandbox_manager()
                    .create_and_start_with_guestd(&spec, &guest_cfg)
                    .await
                    .map_err(|e| TelegramError::Internal(e.to_string()))?;
                Ok(json!({
                    "action": action,
                    "instance": instance,
                    "guest_binding": guest_info,
                }))
            }
            "stop" => {
                let runtime = req.runtime.ok_or_else(|| {
                    TelegramError::Validation("computer_sandbox stop requires 'runtime'".into())
                })?;
                let name = req
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        TelegramError::Validation("computer_sandbox stop requires 'name'".into())
                    })?;
                coordinator
                    .sandbox_manager()
                    .stop(runtime, name)
                    .await
                    .map_err(|e| TelegramError::Internal(e.to_string()))?;
                Ok(json!({
                    "action": "stop",
                    "runtime": runtime.as_str(),
                    "name": name,
                    "stopped": true,
                }))
            }
            "delete" => {
                let runtime = req.runtime.ok_or_else(|| {
                    TelegramError::Validation("computer_sandbox delete requires 'runtime'".into())
                })?;
                let name = req
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        TelegramError::Validation("computer_sandbox delete requires 'name'".into())
                    })?;
                coordinator
                    .sandbox_manager()
                    .delete(runtime, name)
                    .await
                    .map_err(|e| TelegramError::Internal(e.to_string()))?;
                Ok(json!({
                    "action": "delete",
                    "runtime": runtime.as_str(),
                    "name": name,
                    "deleted": true,
                }))
            }
            "attach_stream" => {
                let name = req
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        TelegramError::Validation(
                            "computer_sandbox attach_stream requires 'name' (sandbox_id)".into(),
                        )
                    })?;
                let target = req.target.clone().unwrap_or_default();
                let attachment = coordinator
                    .attach_sandbox_stream(name, target.clone(), req.bound_chat_id, None)
                    .await
                    .map_err(|e| TelegramError::Internal(e.to_string()))?;
                // Deliberately strip raw ticket_token & query-bearing media_ws_url from LLM output;
                // Desktop UI already receives the live ticket over ComputerStreamEventBus.
                let ticket_summary = attachment.media_ticket.as_ref().map(|t| {
                    json!({
                        "session_id": t.session_id,
                        "target": t.target,
                        "ticket_expires_at_ms": t.ticket_expires_at_ms,
                        "codecs": t.codecs,
                        "max_fps": t.max_fps,
                        "max_dimension": t.max_dimension,
                        "interactive": t.interactive,
                    })
                });
                Ok(json!({
                    "action": "attach_stream",
                    "sandbox_id": attachment.sandbox_id,
                    "runtime_kind": attachment.runtime_kind,
                    "guestd_endpoint_loopback": attachment.guestd_endpoint_loopback,
                    "stream_attached": attachment.media_ticket.is_some(),
                    "stream_ticket_summary": ticket_summary,
                    "capabilities": attachment.capabilities,
                }))
            }
            other => Err(TelegramError::Validation(format!(
                "Unknown computer_sandbox action '{other}' (expected probe|list|status|create|start|stop|delete|attach_stream)"
            ))),
        }
    }

    /// Prepares an inspectable Consented Session Teleport manifest via
    /// [`LiveComputerUseCoordinator::prepare_teleport_manifest`].
    ///
    /// Security invariant: NEVER auto-approves, NEVER mints a `TeleportApprovalDto`, NEVER executes
    /// a transfer, and asserts every returned item has `default_selected == false`.
    pub fn prepare_teleport_manifest_via_coordinator(
        coordinator: &LiveComputerUseCoordinator,
        session_id: &str,
        proposal: TeleportManifestProposalRequest,
        raw_args: &Value,
    ) -> Result<TeleportManifestDto> {
        let _sanitized = Self::enforce_cua_policy_gate(
            coordinator,
            session_id,
            "computer_teleport_prepare",
            raw_args,
        )?;
        let manifest = coordinator
            .prepare_teleport_manifest(proposal)
            .map_err(|e| TelegramError::Validation(e.to_string()))?;
        if manifest.items.iter().any(|item| item.default_selected) {
            return Err(TelegramError::Internal(
                "teleport manifest invariant violated: default_selected must be false".into(),
            ));
        }
        Ok(manifest)
    }

    /// Returns a compact, LLM-safe summary of recorded CUA trajectories (with raw base64 frame
    /// blobs stripped) gated through [`ComputerUsePolicyGate`].
    pub fn summarize_trajectories_via_coordinator(
        coordinator: &LiveComputerUseCoordinator,
        session_id: &str,
        chat_id: Option<u64>,
        node_id: Option<&str>,
        trajectory_id: Option<&str>,
        raw_args: &Value,
    ) -> Result<Value> {
        let _sanitized = Self::enforce_cua_policy_gate(
            coordinator,
            session_id,
            "computer_trajectory",
            raw_args,
        )?;
        if let Some(tid) = trajectory_id.map(str::trim).filter(|s| !s.is_empty()) {
            let summary = coordinator
                .trajectory_store()
                .summarize_for_llm(tid)
                .map_err(|e| TelegramError::Validation(e.to_string()))?;
            return Ok(json!({
                "mode": "single",
                "trajectory": summary,
            }));
        }
        let rows = if let Some(cid) = chat_id {
            coordinator.list_chat_trajectories(cid)
        } else if let Some(nid) = node_id.map(str::trim).filter(|s| !s.is_empty()) {
            coordinator.list_node_trajectories(nid)
        } else {
            coordinator.trajectory_store().list_all()
        };
        let summaries: Vec<Value> = rows.iter().map(trajectory_summary_json).collect();
        Ok(json!({
            "mode": "list",
            "count": summaries.len(),
            "ffmpeg_render_available": coordinator.trajectory_store().ffmpeg_available(),
            "trajectories": summaries,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer::cloud_bridge::{
        AgentCloudServerConfigInput, AgentComputerNodeSummary, BoxFuture,
    };
    use crate::computer::lease::ComputerLeaseBroker;
    use gpui_telegram_proto::computer_contracts::StatePredicateKind;
    use std::sync::Mutex;

    struct StubProvider {
        nodes: Vec<AgentComputerNodeSummary>,
        calls: Mutex<Vec<AgentComputerExecInput>>,
    }

    impl StubProvider {
        fn new(nodes: Vec<AgentComputerNodeSummary>) -> Self {
            Self {
                nodes,
                calls: Mutex::new(Vec::new()),
            }
        }
    }

    impl ComputerCloudProvider for StubProvider {
        fn list_computers<'a>(
            &'a self,
            _user_id: u64,
            _bot_id: Option<u64>,
        ) -> BoxFuture<'a, Result<Vec<AgentComputerNodeSummary>>> {
            let nodes = self.nodes.clone();
            Box::pin(async move { Ok(nodes) })
        }

        fn bind_bot_computer<'a>(
            &'a self,
            _user_id: u64,
            _bot_id: u64,
            _node_id: Option<String>,
        ) -> BoxFuture<'a, Result<AgentComputerNodeSummary>> {
            Box::pin(async move { Err(TelegramError::Internal("unused".into())) })
        }

        fn configure_cloud_server<'a>(
            &'a self,
            _user_id: u64,
            _bot_id: Option<u64>,
            _cfg: AgentCloudServerConfigInput,
        ) -> BoxFuture<'a, Result<AgentComputerNodeSummary>> {
            Box::pin(async move { Err(TelegramError::Internal("unused".into())) })
        }

        fn execute_on_computer<'a>(
            &'a self,
            _user_id: u64,
            req: AgentComputerExecInput,
        ) -> BoxFuture<'a, Result<AgentComputerExecOutput>> {
            self.calls.lock().unwrap().push(req.clone());
            Box::pin(async move {
                Ok(AgentComputerExecOutput {
                    node_id: req.node_id.unwrap_or_default(),
                    ok: true,
                    exit_code: 0,
                    stdout: "{}".to_string(),
                    stderr: String::new(),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by: "stub".to_string(),
                })
            })
        }
    }

    fn online_node() -> AgentComputerNodeSummary {
        AgentComputerNodeSummary {
            node_id: "local:mac-1".to_string(),
            kind: "local_device".to_string(),
            display_name: "Mac".to_string(),
            ip_address: "127.0.0.1".to_string(),
            host: None,
            os_name: "macOS".to_string(),
            online: true,
            is_current_device: true,
            bound_to_this_bot: true,
            run_policy: "always_allow_authorized".to_string(),
            tier_badge: "本地".to_string(),
        }
    }

    #[tokio::test]
    async fn cua_v2_methods_return_unavailable_when_unbound() {
        let empty = StubProvider::new(Vec::new());
        let err = CuaExecutor::get_capabilities_via_provider(&empty, 1, None, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains(CUA_BACKEND_UNAVAILABLE_ERR));

        let err2 = CuaExecutor::list_windows_via_provider(&empty, 1, None, None, None)
            .await
            .unwrap_err();
        assert!(err2.to_string().contains(CUA_BACKEND_UNAVAILABLE_ERR));
    }

    #[tokio::test]
    async fn targeted_action_enforces_fenced_lease_and_dispatches_fields() {
        let provider = StubProvider::new(vec![online_node()]);
        let mut broker = ComputerLeaseBroker::new();
        let lease = broker.acquire_lease("sess-1", "local:mac-1").expect("lease");
        let broker_gen = broker.current_generation();

        let req = TargetedCuaRequest {
            session_id: "sess-1".to_string(),
            target: ActionTarget::Window {
                pid: 4242,
                window_id: 99,
            },
            delivery: InputDeliveryMode::Background,
            action: "drag".to_string(),
            element_token: Some("s00000001:3".to_string()),
            x: Some(12),
            y: Some(24),
            end_x: Some(140),
            end_y: Some(220),
            scroll_x: Some(0),
            scroll_y: Some(-60),
            text: None,
            key: None,
            modifiers: Vec::new(),
            expected_frame_id: Some(7),
        };

        let ok = CuaExecutor::execute_targeted_action_via_provider(
            &req,
            &lease,
            broker_gen,
            &provider,
            10,
            Some(99),
            None,
        )
        .await
        .expect("targeted action ok");
        assert!(ok.ok);
        let recorded = provider.calls.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].op, "targeted_action");
        assert_eq!(recorded[0].delivery_mode.as_deref(), Some("background"));
        assert_eq!(recorded[0].element_token.as_deref(), Some("s00000001:3"));
        assert_eq!(recorded[0].end_x, Some(140));
        assert_eq!(recorded[0].end_y, Some(220));
        assert_eq!(recorded[0].scroll_x, Some(0));
        assert_eq!(recorded[0].scroll_y, Some(-60));
        assert_eq!(recorded[0].expected_frame_id, Some(7));
        drop(recorded);

        // Preemption invalidates the lease immediately before touching provider.
        let new_gen = broker.emergency_takeover();
        let blocked = CuaExecutor::execute_targeted_action_via_provider(
            &req,
            &lease,
            new_gen,
            &provider,
            10,
            Some(99),
            None,
        )
        .await
        .unwrap_err();
        assert!(blocked.to_string().contains("Stale lease generation"));
        assert_eq!(provider.calls.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn get_window_state_with_mode_forwards_capture_mode_and_crop_bounds() {
        let provider = StubProvider::new(vec![online_node()]);
        let res = CuaExecutor::get_window_state_with_mode_via_provider(
            &provider,
            1,
            None,
            None,
            "sess-zoom".into(),
            4242,
            Some(99),
            Some(6),
            None,
            Some(WindowCaptureMode::Vision),
            Some([10, 20, 320, 240]),
        )
        .await
        .expect("window state with mode ok");
        assert!(res.ok);
        let calls = provider.calls.lock().unwrap();
        assert_eq!(calls[0].capture_mode.as_deref(), Some("vision"));
        assert_eq!(calls[0].crop_bounds, Some([10, 20, 320, 240]));
        assert_eq!(calls[0].include_screenshot, Some(true));
        drop(calls);

        // Invalid crop bounds (zero width/height) fail validation immediately.
        let bad = CuaExecutor::get_window_state_with_mode_via_provider(
            &provider,
            1,
            None,
            None,
            "sess-zoom".into(),
            4242,
            Some(99),
            None,
            None,
            Some(WindowCaptureMode::Som),
            Some([0, 0, 0, 100]),
        )
        .await
        .unwrap_err();
        assert!(bad.to_string().contains("crop_bounds"));
    }

    #[test]
    fn structured_cua_refusal_parses_canonical_codes_and_escalation_safety() {
        let unavail =
            parse_structured_cua_refusal("[background_unavailable] toolkit drops PostMessage")
                .expect("background_unavailable");
        assert_eq!(unavail.code, "background_unavailable");
        assert_eq!(unavail.recommended_escalation.as_deref(), Some("foreground"));

        let occluded = parse_structured_cua_refusal("background_occluded: target covered")
            .expect("background_occluded");
        assert_eq!(occluded.code, "background_occluded");
        assert_eq!(occluded.recommended_escalation.as_deref(), Some("foreground"));

        // UIPI & screen_locked MUST NOT recommend foreground escalation.
        let uipi = parse_structured_cua_refusal("[background_uipi_blocked] elevated target")
            .expect("background_uipi_blocked");
        assert_eq!(uipi.code, "background_uipi_blocked");
        assert_eq!(uipi.recommended_escalation, None);

        let locked = parse_structured_cua_refusal("screen_locked: session locked")
            .expect("screen_locked");
        assert_eq!(locked.code, "screen_locked");
        assert_eq!(locked.recommended_escalation, None);

        let (formatted, parsed) =
            format_cua_refusal_for_llm("[background_occluded] covered by another window");
        assert!(parsed.is_some());
        assert!(formatted.contains("[background_occluded]"));
        assert!(formatted.contains("delivery=\"foreground\""));
    }

    #[tokio::test]
    async fn verify_state_enforces_predicate_bounds() {
        let provider = StubProvider::new(vec![online_node()]);
        assert!(
            CuaExecutor::verify_state_via_provider(
                &provider,
                1,
                None,
                None,
                "sess-1".into(),
                100,
                1,
                &[],
                None,
                None,
                None,
            )
            .await
            .is_err()
        );

        let too_many: Vec<StatePredicateDto> = (0..9)
            .map(|_| StatePredicateDto {
                kind: StatePredicateKind::WindowExists,
                ..Default::default()
            })
            .collect();
        assert!(
            CuaExecutor::verify_state_via_provider(
                &provider,
                1,
                None,
                None,
                "sess-1".into(),
                100,
                1,
                &too_many,
                None,
                None,
                None,
            )
            .await
            .is_err()
        );

        let valid = vec![StatePredicateDto {
            kind: StatePredicateKind::ElementExists,
            element_token: Some("s00000001:0".into()),
            ..Default::default()
        }];
        let res = CuaExecutor::verify_state_via_provider(
            &provider,
            1,
            None,
            None,
            "sess-1".into(),
            100,
            1,
            &valid,
            Some(90_000),
            Some(12),
            Some(false),
        )
        .await
        .expect("verify ok");
        assert!(res.ok);
        let calls = provider.calls.lock().unwrap();
        assert_eq!(calls[0].timeout_ms, Some(30_000));
        assert_eq!(calls[0].stable_samples, Some(5));
    }

    #[test]
    fn select_default_node_prioritizes_bound_then_current_device_then_unique_local_device() {
        let mk = |id: &str, kind: &str, online: bool, current: bool, bound: bool| {
            AgentComputerNodeSummary {
                node_id: id.into(),
                kind: kind.into(),
                display_name: id.into(),
                online,
                is_current_device: current,
                bound_to_this_bot: bound,
                ..Default::default()
            }
        };

        // 1. Desktop user with local Mac + online free CloudSandbox (unbound): MUST select current Mac!
        let nodes = vec![
            mk("sandbox:free", "cloud_sandbox", true, false, false),
            mk("local:mac-1", "local_device", true, true, false),
        ];
        assert_eq!(
            CuaExecutor::select_default_node(&nodes).map(|n| n.node_id.as_str()),
            Some("local:mac-1")
        );

        // 2. Explicit online bot binding overrides current device.
        let nodes = vec![
            mk("local:mac-1", "local_device", true, true, false),
            mk("cloud:prod", "cloud_server", true, false, true),
        ];
        assert_eq!(
            CuaExecutor::select_default_node(&nodes).map(|n| n.node_id.as_str()),
            Some("cloud:prod")
        );

        // 3. Server/mobile turn (is_current_device=false on all): unique online local_device beats CloudSandbox.
        let nodes = vec![
            mk("sandbox:free", "cloud_sandbox", true, false, false),
            mk("local:mac-home", "local_device", true, false, false),
        ];
        assert_eq!(
            CuaExecutor::select_default_node(&nodes).map(|n| n.node_id.as_str()),
            Some("local:mac-home")
        );

        // 4. Two online local devices with neither current nor bound: stays ambiguous (None).
        let nodes = vec![
            mk("local:mac-a", "local_device", true, false, false),
            mk("local:mac-b", "local_device", true, false, false),
        ];
        assert!(CuaExecutor::select_default_node(&nodes).is_none());

        // 5. Only free CloudSandbox online -> picks CloudSandbox.
        let nodes = vec![mk("sandbox:free", "cloud_sandbox", true, false, false)];
        assert_eq!(
            CuaExecutor::select_default_node(&nodes).map(|n| n.node_id.as_str()),
            Some("sandbox:free")
        );

        // 6. All offline, single bound node -> returns bound node for accurate offline diagnostic.
        let nodes = vec![
            mk("local:mac-1", "local_device", false, false, true),
            mk("sandbox:free", "cloud_sandbox", false, false, false),
        ];
        assert_eq!(
            CuaExecutor::select_default_node(&nodes).map(|n| n.node_id.as_str()),
            Some("local:mac-1")
        );
    }

    #[tokio::test]
    async fn coordinator_wrappers_gate_sandbox_teleport_prepare_trajectory_and_block_browser_shadows() {
        use fabushi_harness::computer_use::{
            ComputerUsePermissionMode, ComputerUsePolicyGate, CuaDriverSidecarConfig,
            SidecarAvailability, TeleportCandidateInput,
        };
        use fabushi_harness::security::approval::ApprovalLedger;
        use gpui_telegram_proto::computer_contracts::{TeleportItemKind, TrajectoryStepDto};
        use std::sync::Arc;

        let ledger = Arc::new(ApprovalLedger::new());
        let gate = Arc::new(
            ComputerUsePolicyGate::new(ComputerUsePermissionMode::Standard, Arc::clone(&ledger))
                .expect("gate"),
        );
        let caps = LiveComputerUseCoordinator::build_host_capabilities(
            true,
            true,
            true,
            true,
            SidecarAvailability::Unavailable {
                reason: "test".into(),
                install_hint: "none".into(),
            },
        );
        let coord = LiveComputerUseCoordinator::new(gate, caps, CuaDriverSidecarConfig::default());

        // Browser shadow tool is unconditionally blocked.
        let blocked = CuaExecutor::enforce_cua_policy_gate(
            &coord,
            "sess-1",
            "browser_click",
            &json!({ "x": 10 }),
        )
        .expect_err("browser shadow must be blocked");
        assert!(blocked.to_string().contains("blocked_browser_shadow"));

        // Read-only sandbox probe succeeds under Standard mode.
        let probe = CuaExecutor::execute_sandbox_tool_via_coordinator(
            &coord,
            "sess-1",
            &SandboxToolRequest {
                action: "probe".to_string(),
                ..SandboxToolRequest::default()
            },
            &json!({ "action": "probe" }),
        )
        .await
        .expect("sandbox probe ok");
        assert_eq!(probe["action"], "probe");
        assert!(probe.get("runtimes").is_some());

        // Mutating sandbox create fails closed without value-bound approval under Standard mode.
        let denied_create = CuaExecutor::execute_sandbox_tool_via_coordinator(
            &coord,
            "sess-1",
            &SandboxToolRequest {
                action: "create".to_string(),
                runtime: Some(SandboxRuntimeKind::DockerContainer),
                name: Some("dev-box".to_string()),
                image: Some("alpine:latest".to_string()),
                ..SandboxToolRequest::default()
            },
            &json!({ "action": "create", "name": "dev-box", "approved": true }),
        )
        .await
        .expect_err("mutating sandbox create must require approval");
        assert!(denied_create.to_string().contains("approval_required"));

        // Teleport prepare ALWAYS returns default_selected=false and flags sensitive items.
        let manifest = CuaExecutor::prepare_teleport_manifest_via_coordinator(
            &coord,
            "sess-1",
            TeleportManifestProposalRequest {
                source_app: "Chrome".to_string(),
                target_sandbox_id: "dev-box".to_string(),
                candidates: vec![
                    TeleportCandidateInput {
                        kind: TeleportItemKind::File,
                        label: "README".to_string(),
                        path_hint: "README.md".to_string(),
                        size_bytes: Some(12),
                        sensitive_hint: false,
                    },
                    TeleportCandidateInput {
                        kind: TeleportItemKind::CredentialSecret,
                        label: "API Key".to_string(),
                        path_hint: ".env".to_string(),
                        size_bytes: Some(32),
                        sensitive_hint: false,
                    },
                ],
            },
            &json!({ "approved": true, "defaultSelected": true }),
        )
        .expect("teleport prepare ok");
        assert_eq!(manifest.items.len(), 2);
        assert!(manifest.items.iter().all(|i| !i.default_selected));
        assert!(manifest.items[1].sensitive);

        // Trajectory summary strips base64 frame blobs.
        let traj = coord.start_trajectory(Some(77), "local:mac-1", "Demo");
        let _ = coord
            .record_trajectory_step(
                &traj.trajectory_id,
                TrajectoryStepDto {
                    action_name: "click".to_string(),
                    target_summary: "Send".to_string(),
                    after_frame_b64: Some("U0VDUkVUX0ZSQU1F".to_string()),
                    ..TrajectoryStepDto::default()
                },
            )
            .expect("record step");
        let summary = CuaExecutor::summarize_trajectories_via_coordinator(
            &coord,
            "sess-1",
            Some(77),
            None,
            None,
            &json!({ "chat_id": 77 }),
        )
        .expect("trajectory summary ok");
        assert_eq!(summary["count"], 1);
        assert!(!summary.to_string().contains("U0VDUkVUX0ZSQU1F"));
    }

    #[tokio::test]
    async fn click_button_forwarding_and_v2_rich_ops_dispatch() {
        let provider = StubProvider::new(vec![online_node()]);
        let mut broker = ComputerLeaseBroker::new();
        let lease = broker.acquire_lease("sess-btn", "local:mac-1").expect("lease");
        let broker_gen = broker.current_generation();

        for (btn, expected_op, expected_btn) in [
            ("right", "right_click", "right"),
            ("middle", "middle_click", "middle"),
            ("double", "double_click", "double"),
            ("triple", "triple_click", "triple"),
            ("left", "click", "left"),
        ] {
            let act = CuaAction::Click {
                x: 120,
                y: 240,
                button: btn.to_string(),
            };
            let _ = CuaExecutor::execute_action_via_provider(
                &act,
                &lease,
                broker_gen,
                &provider,
                7,
                Some(1),
                None,
            )
            .await
            .expect("click ok");
            let calls = provider.calls.lock().unwrap();
            let last = calls.last().expect("recorded call");
            assert_eq!(last.op, expected_op);
            assert_eq!(last.button.as_deref(), Some(expected_btn));
        }

        let _ = CuaExecutor::invoke_menu_via_provider(
            &provider,
            7,
            Some(1),
            None,
            "sess-btn".into(),
            500,
            Some(10),
            vec!["File".into(), "Save".into()],
            InputDeliveryMode::Auto,
        )
        .await
        .expect("invoke_menu ok");
        let _ = CuaExecutor::clipboard_write_via_provider(
            &provider,
            7,
            Some(1),
            None,
            Some("你好".into()),
            None,
            None,
        )
        .await
        .expect("clipboard_write ok");
        let calls = provider.calls.lock().unwrap();
        assert_eq!(calls[calls.len() - 2].op, "invoke_menu");
        assert_eq!(calls[calls.len() - 2].menu_path, vec!["File", "Save"]);
        assert_eq!(calls[calls.len() - 1].op, "clipboard_write");
        assert_eq!(calls[calls.len() - 1].text.as_deref(), Some("你好"));
    }
}
