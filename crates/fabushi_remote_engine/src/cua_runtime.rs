//! Unified Computer-Use 2.0 (CUA 2.0) native execution runtime.
//!
//! Coordinates control-lease Kill-Switch enforcement (`USER_OVERRIDE_EPOCH`), session-scoped
//! accessibility snapshots/element tokens, per-PID mutation serialization, focus restoration,
//! honest delivery-mode refusal, tri-state postcondition verification, and cursor presence.

use crate::accessibility::AccessibilityEngine;
use crate::capabilities::{current_display_server, probe_host_capabilities};
use crate::capture::{CaptureFormat, ScreenCaptureEngine};
use crate::control_lease::RemoteControlHub;
use crate::error::{EngineResult, RemoteEngineError};
use crate::focus_guard::{FocusGuard, PerPidMutationLock};
use crate::input::{KeyboardActionParams, MouseActionParams, NativeInputEngine};
use crate::presence::CursorPresenceHub;
use crate::snapshot_store::SnapshotStore;
use crate::verify_state::{VerifyStateEngine, VerifyStateRequest};
use gpui_telegram_proto::{
    ActionTarget, AgentCursorPresenceDto, AppInfoDto, HostCapabilitiesDto, InputDeliveryMode,
    VerifyStateResultDto, WindowInfoDto, WindowStateSnapshotDto,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Request payload for [`FabushiCuaRuntime::get_window_state`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowStateRequest {
    pub session_id: String,
    pub pid: u32,
    #[serde(default)]
    pub window_id: Option<u64>,
    #[serde(default)]
    pub max_depth: Option<u32>,
    #[serde(default)]
    pub include_screenshot: bool,
}

/// Request payload for [`FabushiCuaRuntime::execute_targeted_action`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetedActionRequest {
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub expected_override_epoch: Option<u64>,
    #[serde(default)]
    pub target: ActionTarget,
    #[serde(default)]
    pub delivery: InputDeliveryMode,
    pub action: String,
    #[serde(default)]
    pub element_token: Option<String>,
    #[serde(default)]
    pub x: Option<i32>,
    #[serde(default)]
    pub y: Option<i32>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub modifiers: Vec<String>,
    #[serde(default)]
    pub expected_frame_id: Option<u64>,
}

/// Structured result returned by [`FabushiCuaRuntime::execute_targeted_action`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetedActionResult {
    pub delivered_mode: InputDeliveryMode,
    pub action: String,
    pub override_epoch: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub focus_restored: bool,
    pub detail: String,
}

/// Unified native Computer-Use 2.0 execution runtime shared by the local daemon and desktop host.
pub struct FabushiCuaRuntime {
    control_hub: Arc<RemoteControlHub>,
    snapshot_store: Arc<SnapshotStore>,
    pid_lock: Arc<PerPidMutationLock>,
    focus_guard: Arc<FocusGuard>,
    accessibility: Arc<AccessibilityEngine>,
    capture: Arc<ScreenCaptureEngine>,
    input: Arc<NativeInputEngine>,
    presence: Arc<CursorPresenceHub>,
    verify_engine: VerifyStateEngine,
    daemon_version: String,
}

impl FabushiCuaRuntime {
    /// Constructs a runtime sharing existing daemon/host control, capture, input, and AX instances
    /// so `USER_OVERRIDE_EPOCH` Kill-Switch enforcement is unified across all control paths.
    pub fn new(
        control_hub: Arc<RemoteControlHub>,
        accessibility: Arc<AccessibilityEngine>,
        capture: Arc<ScreenCaptureEngine>,
        input: Arc<NativeInputEngine>,
    ) -> Self {
        Self::with_daemon_version(
            control_hub,
            accessibility,
            capture,
            input,
            env!("CARGO_PKG_VERSION"),
        )
    }

    pub fn with_daemon_version(
        control_hub: Arc<RemoteControlHub>,
        accessibility: Arc<AccessibilityEngine>,
        capture: Arc<ScreenCaptureEngine>,
        input: Arc<NativeInputEngine>,
        daemon_version: impl Into<String>,
    ) -> Self {
        Self::with_components(
            control_hub,
            Arc::new(SnapshotStore::new()),
            Arc::new(PerPidMutationLock::new()),
            Arc::new(FocusGuard::new()),
            accessibility,
            capture,
            input,
            Arc::new(CursorPresenceHub::new()),
            daemon_version,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_components(
        control_hub: Arc<RemoteControlHub>,
        snapshot_store: Arc<SnapshotStore>,
        pid_lock: Arc<PerPidMutationLock>,
        focus_guard: Arc<FocusGuard>,
        accessibility: Arc<AccessibilityEngine>,
        capture: Arc<ScreenCaptureEngine>,
        input: Arc<NativeInputEngine>,
        presence: Arc<CursorPresenceHub>,
        daemon_version: impl Into<String>,
    ) -> Self {
        let verify_engine = VerifyStateEngine::new(Arc::clone(&accessibility));
        Self {
            control_hub,
            snapshot_store,
            pid_lock,
            focus_guard,
            accessibility,
            capture,
            input,
            presence,
            verify_engine,
            daemon_version: daemon_version.into(),
        }
    }

    /// Convenience headless constructor for isolated tests.
    pub fn headless() -> Self {
        Self::new(
            Arc::new(RemoteControlHub::new()),
            Arc::new(AccessibilityEngine),
            Arc::new(ScreenCaptureEngine::headless()),
            Arc::new(NativeInputEngine::headless()),
        )
    }

    pub fn control_hub(&self) -> &Arc<RemoteControlHub> {
        &self.control_hub
    }

    pub fn snapshot_store(&self) -> &Arc<SnapshotStore> {
        &self.snapshot_store
    }

    pub fn pid_lock(&self) -> &Arc<PerPidMutationLock> {
        &self.pid_lock
    }

    pub fn focus_guard(&self) -> &Arc<FocusGuard> {
        &self.focus_guard
    }

    pub fn accessibility(&self) -> &Arc<AccessibilityEngine> {
        &self.accessibility
    }

    pub fn capture(&self) -> &Arc<ScreenCaptureEngine> {
        &self.capture
    }

    pub fn input(&self) -> &Arc<NativeInputEngine> {
        &self.input
    }

    pub fn presence(&self) -> &Arc<CursorPresenceHub> {
        &self.presence
    }

    /// Probes host capabilities honestly without faking unsupported backends.
    pub fn get_capabilities(&self) -> HostCapabilitiesDto {
        probe_host_capabilities(&self.daemon_version)
    }

    /// Lists running GUI applications on the host.
    pub fn list_apps(&self) -> EngineResult<Vec<AppInfoDto>> {
        self.accessibility.list_apps()
    }

    /// Lists top-level GUI windows, optionally filtered by PID.
    pub fn list_windows(&self, pid: Option<u32>) -> EngineResult<Vec<WindowInfoDto>> {
        self.accessibility.list_windows(pid)
    }

    /// Captures a session-scoped window state snapshot with minted `s<hex8>:<idx>` tokens
    /// and an optional JPEG screenshot data URL.
    pub fn get_window_state(
        &self,
        req: &WindowStateRequest,
    ) -> EngineResult<WindowStateSnapshotDto> {
        let mut snapshot = self.accessibility.capture_window_state(
            &req.session_id,
            req.pid,
            req.window_id,
            req.max_depth,
            &self.snapshot_store,
        )?;
        if req.include_screenshot {
            let display_id = self
                .accessibility
                .list_windows(Some(req.pid))
                .ok()
                .and_then(|wins| {
                    wins.into_iter()
                        .find(|w| w.window_id == snapshot.window_id)
                        .and_then(|w| w.display_id)
                })
                .unwrap_or(0);
            let frame = if snapshot.bounds[2] > 0 && snapshot.bounds[3] > 0 {
                self.capture
                    .capture_window_region(
                        display_id,
                        snapshot.bounds,
                        Some(1280),
                        CaptureFormat::Jpeg { quality: 82 },
                    )
                    .or_else(|_| {
                        self.capture.capture_screen_scaled(
                            display_id,
                            CaptureFormat::Jpeg { quality: 82 },
                            Some(1600),
                            Some(1000),
                        )
                    })?
            } else {
                self.capture.capture_screen_scaled(
                    display_id,
                    CaptureFormat::Jpeg { quality: 82 },
                    Some(1600),
                    Some(1000),
                )?
            };
            snapshot.frame_data_url = Some(frame.to_data_url());
        }
        Ok(snapshot)
    }

    /// Evaluates 1..=8 ANDed semantic postconditions with bounded stability polling.
    pub async fn verify_state(
        &self,
        req: &VerifyStateRequest,
    ) -> EngineResult<VerifyStateResultDto> {
        self.verify_engine
            .verify(
                req,
                &self.snapshot_store,
                if req.include_screenshot {
                    Some(self.capture.as_ref())
                } else {
                    None
                },
            )
            .await
    }

    /// Returns all currently active human & AI agent cursors.
    pub fn list_presence(&self) -> Vec<AgentCursorPresenceDto> {
        self.presence.snapshot_active()
    }

    /// Updates or registers a human or AI agent cursor in the presence hub.
    pub fn update_presence(
        &self,
        cursor: AgentCursorPresenceDto,
    ) -> EngineResult<AgentCursorPresenceDto> {
        self.presence.update(cursor)
    }

    /// Removes a session from cursor presence and clears its session-scoped snapshots.
    pub fn leave_session(&self, session_id: &str) {
        self.presence.leave(session_id);
        self.snapshot_store.clear_session(session_id);
    }

    /// Clears all active cursor presence entries and cached snapshots (e.g. on global disconnect).
    pub fn clear_all_sessions(&self) {
        self.presence.clear();
        let _ = self.snapshot_store.clear_all();
    }

    /// Executes a targeted semantic or pixel/HID action while enforcing:
    /// 1. `RemoteControlHub::verify_control_lease` (respecting `USER_OVERRIDE_EPOCH` Kill-Switch).
    /// 2. `expected_frame_id` drift protection (`FrameMismatch`).
    /// 3. Strict delivery-mode honesty (`UnsupportedDelivery` instead of silent focus theft).
    /// 4. Per-PID async mutation serialization + `FocusGuard` for background AX actions.
    pub async fn execute_targeted_action(
        &self,
        req: &TargetedActionRequest,
    ) -> EngineResult<TargetedActionResult> {
        // 1. Always enforce active control lease and Kill-Switch override epoch BEFORE any mutation.
        let override_epoch = self.control_hub.verify_control_lease(
            req.session_id.as_deref(),
            req.expected_override_epoch,
        )?;
        let preemption = self.control_hub.preemption_token();

        let action = req.action.trim();
        if action.is_empty() {
            return Err(RemoteEngineError::InvalidArgument(
                "targeted action name must not be empty".to_string(),
            ));
        }
        let action_low = action.to_ascii_lowercase();

        // Explicit window activation / focus request (bringing an app like WeChat to the foreground).
        if matches!(action_low.as_str(), "activate" | "focus_window" | "raise")
            && req.element_token.as_deref().is_none_or(|t| t.trim().is_empty())
        {
            if req.delivery == InputDeliveryMode::Background {
                return Err(RemoteEngineError::UnsupportedDelivery(
                    "window activation brings the target app to foreground; refusing delivery='background' (use delivery='foreground' or 'auto')"
                        .to_string(),
                ));
            }
            if let ActionTarget::Window { pid, window_id } = &req.target {
                let target_pid = *pid;
                let target_wid = *window_id;
                self.pid_lock
                    .run_serialized(target_pid, || async {
                        preemption.check()?;
                        self.focus_guard.activate_pid(target_pid)?;
                        if !crate::is_headless_test_env() {
                            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                        }
                        Ok::<(), RemoteEngineError>(())
                    })
                    .await?;
                return Ok(TargetedActionResult {
                    delivered_mode: InputDeliveryMode::Foreground,
                    action: action.to_string(),
                    override_epoch,
                    element_token: None,
                    window_id: Some(target_wid),
                    pid: Some(target_pid),
                    focus_restored: false,
                    detail: format!(
                        "activated target application window (pid={target_pid}, window_id={target_wid})"
                    ),
                });
            }
            return Err(RemoteEngineError::InvalidArgument(
                "activate/focus_window requires a Window target with pid and window_id".to_string(),
            ));
        }

        // 2. Semantic element-token path.
        if let Some(token) = req
            .element_token
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            let sid = req
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    RemoteEngineError::InvalidArgument(
                        "session_id is required when targeting an element_token".to_string(),
                    )
                })?;

            let record = self.snapshot_store.resolve_token(sid, token)?;
            if let ActionTarget::Window { pid, window_id } = &req.target {
                if record.pid != *pid || record.window_id != *window_id {
                    return Err(RemoteEngineError::InvalidArgument(format!(
                        "element_token '{token}' belongs to (pid={}, window_id={}) which does not match target (pid={pid}, window_id={window_id})",
                        record.pid, record.window_id
                    )));
                }
            }
            if let Some(expected_frame) = req.expected_frame_id {
                self.snapshot_store
                    .validate_frame(sid, record.window_id, expected_frame)?;
            }

            preemption.check()?;

            if req.delivery == InputDeliveryMode::Foreground {
                return self
                    .execute_foreground_element_click(
                        sid,
                        override_epoch,
                        &record.token,
                        record.pid,
                        record.window_id,
                        record.bounds,
                        action,
                        req.text.as_deref(),
                    )
                    .await;
            }

            match self
                .accessibility
                .perform_token_action(
                    sid,
                    token,
                    action,
                    req.text.as_deref(),
                    &self.snapshot_store,
                    &self.pid_lock,
                    &self.focus_guard,
                )
                .await
            {
                Ok(outcome) => {
                    if let Some(bounds) = outcome.record.bounds {
                        let cx = bounds[0] + bounds[2] / 2;
                        let cy = bounds[1] + bounds[3] / 2;
                        self.record_agent_cursor(sid, cx, cy, action);
                    }
                    return Ok(TargetedActionResult {
                        delivered_mode: InputDeliveryMode::Background,
                        action: action.to_string(),
                        override_epoch,
                        element_token: Some(outcome.record.token),
                        window_id: Some(outcome.record.window_id),
                        pid: Some(outcome.record.pid),
                        focus_restored: outcome.focus_outcome.restored_focus,
                        detail: format!(
                            "executed semantic action '{action}' on element '{}' (pid={}, window_id={})",
                            token, outcome.record.pid, outcome.record.window_id
                        ),
                    });
                }
                Err(RemoteEngineError::Unavailable(reason)) => {
                    if req.delivery == InputDeliveryMode::Background {
                        return Err(RemoteEngineError::UnsupportedDelivery(format!(
                            "background semantic delivery is unavailable on this host ({}); refusing to steal foreground focus: {reason}",
                            current_display_server().as_str()
                        )));
                    }
                    // `InputDeliveryMode::Auto`: only fall back to foreground click when bounds & HID are available.
                    if is_clickable_semantic_action(action) && self.input.is_available() {
                        return self
                            .execute_foreground_element_click(
                                sid,
                                override_epoch,
                                &record.token,
                                record.pid,
                                record.window_id,
                                record.bounds,
                                action,
                                req.text.as_deref(),
                            )
                            .await;
                    }
                    return Err(RemoteEngineError::Unavailable(reason));
                }
                Err(RemoteEngineError::Other(reason)) | Err(RemoteEngineError::NotFound(reason))
                    if req.delivery == InputDeliveryMode::Auto
                        && is_clickable_semantic_action(action)
                        && record.bounds.is_some()
                        && self.input.is_available() =>
                {
                    tracing::debug!(
                        token,
                        action,
                        reason = %reason,
                        "AX semantic action rejected or unresolvable under Auto delivery; falling back to foreground bounds click"
                    );
                    return self
                        .execute_foreground_element_click(
                            sid,
                            override_epoch,
                            &record.token,
                            record.pid,
                            record.window_id,
                            record.bounds,
                            action,
                            req.text.as_deref(),
                        )
                        .await;
                }
                Err(other) => return Err(other),
            }
        }

        // 3. Raw coordinate / keyboard / HID input path (no element_token).
        // Enforce expected_frame_id if supplied before any delivery or HID call.
        if let Some(expected_frame) = req.expected_frame_id {
            let sid = req
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    RemoteEngineError::InvalidArgument(
                        "session_id is required when expected_frame_id is specified".to_string(),
                    )
                })?;
            match &req.target {
                ActionTarget::Window { window_id, .. } => {
                    self.snapshot_store
                        .validate_frame(sid, *window_id, expected_frame)?;
                }
                ActionTarget::Desktop { .. } => {
                    return Err(RemoteEngineError::InvalidArgument(
                        "expected_frame_id requires a Window target or element_token".to_string(),
                    ));
                }
            }
        }

        // CRITICAL HONESTY INVARIANT: Raw pixel/keyboard HID actions cannot run invisibly in background
        // on macOS CGEvent / Wayland / X11 enigo / Windows SendInput without stealing foreground focus.
        if req.delivery == InputDeliveryMode::Background {
            let display_server = current_display_server();
            return Err(RemoteEngineError::UnsupportedDelivery(format!(
                "action '{action}' without an element_token requires foreground HID input on '{}' ({}); refusing delivery='background' to avoid silently stealing focus (use an element_token semantic action or delivery='foreground'/'auto')",
                std::env::consts::OS,
                display_server.as_str()
            )));
        }

        let (target_pid, target_window_id, origin_offset) =
            self.resolve_target_origin(req.session_id.as_deref(), &req.target);

        let (cursor_pos, detail) = if let Some(pid) = target_pid {
            self.pid_lock
                .run_serialized(pid, || async {
                    preemption.check()?;
                    // Bring target application (e.g. WeChat) to foreground so HID events land
                    // inside the intended window rather than staying on Fabushi.
                    if self.focus_guard.supports_focus_restore() {
                        let _ = self.focus_guard.activate_pid(pid);
                        if !crate::is_headless_test_env() {
                            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                        }
                    }
                    preemption.check()?;
                    self.dispatch_raw_hid_action(req, origin_offset)
                })
                .await?
        } else {
            preemption.check()?;
            self.dispatch_raw_hid_action(req, origin_offset)?
        };

        if let (Some(sid), Some((cx, cy))) = (req.session_id.as_deref(), cursor_pos) {
            self.record_agent_cursor(sid, cx, cy, action);
        }

        Ok(TargetedActionResult {
            delivered_mode: InputDeliveryMode::Foreground,
            action: action.to_string(),
            override_epoch,
            element_token: None,
            window_id: target_window_id,
            pid: target_pid,
            focus_restored: false,
            detail,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_foreground_element_click(
        &self,
        session_id: &str,
        override_epoch: u64,
        token: &str,
        pid: u32,
        window_id: u64,
        bounds: Option<[i32; 4]>,
        action: &str,
        text: Option<&str>,
    ) -> EngineResult<TargetedActionResult> {
        let Some([bx, by, bw, bh]) = bounds else {
            return Err(RemoteEngineError::Unavailable(format!(
                "element '{token}' has no screen bounds for foreground delivery"
            )));
        };
        let cx = bx + bw / 2;
        let cy = by + bh / 2;
        let preemption = self.control_hub.preemption_token();
        let action_low = action.trim().to_ascii_lowercase();
        let text_owned = text.map(ToString::to_string);

        self.pid_lock
            .run_serialized(pid, || async {
                preemption.check()?;
                if self.focus_guard.supports_focus_restore() {
                    let _ = self.focus_guard.activate_pid(pid);
                    if !crate::is_headless_test_env() {
                        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                    }
                }
                preemption.check()?;
                self.input.execute_mouse_action(&MouseActionParams {
                    action: "click".to_string(),
                    x: Some(cx),
                    y: Some(cy),
                    dx: None,
                    dy: None,
                    button: Some(if action_low == "right_click" {
                        "right".to_string()
                    } else {
                        "left".to_string()
                    }),
                    clicks: Some(if action_low == "double_click" { 2 } else { 1 }),
                    scroll_x: None,
                    scroll_y: None,
                    relative: false,
                })?;
                if matches!(action_low.as_str(), "set_value" | "type" | "type_string") {
                    if let Some(ref txt) = text_owned {
                        if !crate::is_headless_test_env() {
                            tokio::time::sleep(std::time::Duration::from_millis(45)).await;
                        }
                        preemption.check()?;
                        self.input.execute_keyboard_action(&KeyboardActionParams {
                            action: "type".to_string(),
                            text: Some(txt.clone()),
                            key: None,
                            modifiers: Vec::new(),
                        })?;
                    }
                }
                Ok::<(), RemoteEngineError>(())
            })
            .await?;

        self.record_agent_cursor(session_id, cx, cy, action);
        Ok(TargetedActionResult {
            delivered_mode: InputDeliveryMode::Foreground,
            action: action.to_string(),
            override_epoch,
            element_token: Some(token.to_string()),
            window_id: Some(window_id),
            pid: Some(pid),
            focus_restored: false,
            detail: format!(
                "executed foreground element action '{action}' at ({cx}, {cy}) for '{token}'"
            ),
        })
    }

    fn resolve_target_origin(
        &self,
        session_id: Option<&str>,
        target: &ActionTarget,
    ) -> (Option<u32>, Option<u64>, (i32, i32)) {
        match target {
            ActionTarget::Window { pid, window_id } => {
                let bounds = session_id
                    .and_then(|sid| {
                        self.snapshot_store
                            .latest_snapshot_for_window(sid, *pid, *window_id)
                            .map(|s| s.bounds)
                    })
                    .or_else(|| {
                        self.accessibility
                            .list_windows(Some(*pid))
                            .ok()
                            .and_then(|wins| {
                                wins.into_iter()
                                    .find(|w| w.window_id == *window_id)
                                    .map(|w| w.bounds)
                            })
                    })
                    .unwrap_or([0, 0, 0, 0]);
                (Some(*pid), Some(*window_id), (bounds[0], bounds[1]))
            }
            ActionTarget::Desktop { display_id } => {
                let offset = self
                    .capture
                    .list_displays()
                    .ok()
                    .and_then(|displays| {
                        if display_id.eq_ignore_ascii_case("primary") {
                            displays
                                .iter()
                                .find(|d| d.is_primary)
                                .or_else(|| displays.first())
                                .map(|d| (d.origin_x, d.origin_y))
                        } else if let Ok(idx) = display_id.parse::<u32>() {
                            displays
                                .iter()
                                .find(|d| d.display_id == idx)
                                .map(|d| (d.origin_x, d.origin_y))
                        } else {
                            None
                        }
                    })
                    .unwrap_or((0, 0));
                (None, None, offset)
            }
        }
    }

    fn dispatch_raw_hid_action(
        &self,
        req: &TargetedActionRequest,
        origin: (i32, i32),
    ) -> EngineResult<(Option<(i32, i32)>, String)> {
        let act = req.action.trim().to_ascii_lowercase();
        let abs_x = req.x.map(|x| origin.0.saturating_add(x));
        let abs_y = req.y.map(|y| origin.1.saturating_add(y));

        match act.as_str() {
            "click" | "left_click" | "right_click" | "middle_click" | "double_click" | "move"
            | "move_cursor" | "mouse_move" | "down" | "mouse_down" | "up" | "mouse_up" | "drag"
            | "scroll" | "scroll_wheel" => {
                let is_scroll = act == "scroll" || act == "scroll_wheel";
                let button = match act.as_str() {
                    "right_click" => Some("right".to_string()),
                    "middle_click" => Some("middle".to_string()),
                    _ => Some("left".to_string()),
                };
                let mouse_act = match act.as_str() {
                    "move_cursor" => "move",
                    "left_click" => "click",
                    other => other,
                };
                let (scroll_x, scroll_y, move_x, move_y) = if is_scroll {
                    let parsed_text_delta = req
                        .text
                        .as_deref()
                        .and_then(|s| s.trim().parse::<i32>().ok());
                    if let Some(delta_y) = parsed_text_delta {
                        (None, Some(delta_y), abs_x, abs_y)
                    } else if req.x.is_some() && req.y.is_some() {
                        if req.y.unwrap_or(0) < 0 {
                            (None, req.y, None, None)
                        } else {
                            (None, Some(-3), abs_x, abs_y)
                        }
                    } else {
                        (None, req.y.or(Some(-3)), None, None)
                    }
                } else {
                    (None, None, abs_x, abs_y)
                };
                self.input.execute_mouse_action(&MouseActionParams {
                    action: mouse_act.to_string(),
                    x: move_x,
                    y: move_y,
                    dx: None,
                    dy: None,
                    button,
                    clicks: Some(if act == "double_click" { 2 } else { 1 }),
                    scroll_x,
                    scroll_y,
                    relative: false,
                })?;
                let pos = move_x.zip(move_y);
                Ok((
                    pos,
                    format!("executed foreground mouse action '{act}' at {:?}", pos),
                ))
            }
            "type" | "type_string" | "text" | "press" | "key" | "key_press" | "hotkey"
            | "key_down" | "key_up" | "release_all" => {
                let kb_action = match act.as_str() {
                    "type_string" | "text" => "type",
                    "key" | "key_press" => {
                        if req.modifiers.is_empty() {
                            "press"
                        } else {
                            "hotkey"
                        }
                    }
                    "key_down" => "down",
                    "key_up" => "up",
                    other => other,
                };
                self.input.execute_keyboard_action(&KeyboardActionParams {
                    action: kb_action.to_string(),
                    text: req.text.clone(),
                    key: req.key.clone(),
                    modifiers: req.modifiers.clone(),
                })?;
                Ok((
                    None,
                    format!("executed foreground keyboard action '{kb_action}'"),
                ))
            }
            other => Err(RemoteEngineError::InvalidArgument(format!(
                "unsupported targeted action '{other}'"
            ))),
        }
    }

    fn record_agent_cursor(&self, session_id: &str, x: i32, y: i32, action: &str) {
        let (lw, lh) = self
            .capture
            .list_displays()
            .ok()
            .and_then(|list| list.into_iter().find(|d| d.is_primary))
            .map(|d| (d.logical_width.max(d.width).max(1), d.logical_height.max(d.height).max(1)))
            .unwrap_or((1920, 1080));
        let nx = (x as f32 / lw as f32).clamp(0.0, 1.0);
        let ny = (y as f32 / lh as f32).clamp(0.0, 1.0);

        let label = self
            .control_hub
            .get_session(session_id)
            .map(|s| s.controller_name)
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| "AI Agent".to_string());

        let _ = self.presence.update(AgentCursorPresenceDto {
            session_id: session_id.to_string(),
            label,
            x,
            y,
            nx,
            ny,
            shape: "pointer".to_string(),
            badge: Some("AI".to_string()),
            active_action: Some(action.to_string()),
            is_human: false,
            updated_at_ms: chrono::Utc::now().timestamp_millis(),
        });
    }
}

fn is_clickable_semantic_action(action: &str) -> bool {
    matches!(
        action.trim().to_ascii_lowercase().as_str(),
        "press" | "click" | "double_click" | "focus" | "set_value" | "type"
    )
}
