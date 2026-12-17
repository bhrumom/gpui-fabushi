//! Unified Computer-Use 2.0 (CUA 2.0) native execution runtime.
//!
//! Coordinates control-lease Kill-Switch enforcement (`USER_OVERRIDE_EPOCH`), session-scoped
//! accessibility snapshots/element tokens, single-window offscreen capture (`som`/`ax`/`vision` +
//! `zoom` crops), per-PID mutation serialization, true background-first `Window` delivery with
//! PX->AX promotion, honest structured refusals, guaranteed foreground focus/cursor auto-restore,
//! tri-state postcondition verification, and cursor presence.

use crate::accessibility::AccessibilityEngine;
use crate::capabilities::{current_display_server, probe_host_capabilities};
use crate::capture::window_stream::WindowStreamHub;
use crate::capture::{CaptureFormat, ScreenCaptureEngine};
use crate::clipboard::ClipboardSyncEngine;
use crate::codec::compute_frame_hash;
use crate::control_lease::{LOCAL_HUMAN_TAKEOVER_CONTROLLER_PREFIX, RemoteControlHub};
use crate::cua_rich_actions;
use crate::cursor_motion::format_key_combo_chip;
use crate::cursor_overlay::NativeCursorOverlayManager;
use crate::desktop_capture_scale::{
    CaptureGeometryRecord, CaptureTargetKey, CoordinateSpace, RegisterCaptureRequest,
    SessionCaptureScaleRegistry,
};
use crate::draw_overlay_bridge::{
    NativeDrawOverlayManager, NativeDrawOverlayState, NativeDrawPrimitive,
};
use crate::error::{EngineResult, RemoteEngineError};
use crate::focus_guard::{FocusGuard, PerPidMutationLock};
use crate::grounding::{GroundedWindowView, GroundingOptions, VisualGrounder};
use crate::input::{
    BackgroundRefusal, KeyboardActionParams, MouseActionParams, NativeInputEngine,
    WindowBackgroundRequest, WindowHumanFastInputRequest, effective_logical_dimensions,
};
use crate::input_arbiter::{
    ArbiterDecision, ArbiterMode, HeldInputTracker, HumanInputArbiter, HumanInputEvent,
    PointerTolerance,
};
use crate::input_pacing::{DamageSample, InputPacingConfig, wait_for_damage_settle};
use crate::presence::CursorPresenceHub;
use crate::snapshot_store::{
    DEFAULT_MARKDOWN_MAX_ELEMENTS, SnapshotStore, compute_ax_diff_markdown,
    project_ax_tree_markdown,
};
use crate::trajectory::{RecordStepInput, TrajectoryRecorder};
use crate::verify_state::{VerifyStateEngine, VerifyStateRequest};
use gpui_telegram_proto::{
    ActionTarget, AgentCursorPresenceDto, AppInfoDto, CuaTrajectoryDto, CursorShape,
    HostCapabilitiesDto, InputDeliveryMode, NativeCursorOverlayConfigDto, RemoteControllerKind,
    RichCuaAction, VerifyStateResultDto, WindowCaptureMode, WindowInfoDto, WindowStateSnapshotDto,
};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

pub use crate::input::HumanTakeoverInputKind;

/// Zero-sleep human takeover input request routed directly to a target window or desktop
/// without AI focus-settle delays, damage polling, trajectory recording, or fake agent cursors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HumanTakeoverInputRequest {
    pub session_id: String,
    pub target: ActionTarget,
    pub kind: HumanTakeoverInputKind,
    #[serde(default)]
    pub window_bounds: Option<[i32; 4]>,
}

/// Low-latency delivery result returned by [`FabushiCuaRuntime::execute_human_takeover_input`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HumanTakeoverInputResult {
    pub delivered: bool,
    pub route: String,
    pub elapsed_us: u64,
}

/// Request payload for [`FabushiCuaRuntime::get_window_state`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct WindowStateRequest {
    pub session_id: String,
    pub pid: u32,
    #[serde(default)]
    pub window_id: Option<u64>,
    #[serde(default)]
    pub max_depth: Option<u32>,
    #[serde(default)]
    pub include_screenshot: bool,
    #[serde(default)]
    pub capture_mode: Option<WindowCaptureMode>,
    #[serde(default)]
    pub crop_bounds: Option<[i32; 4]>,
    #[serde(default)]
    pub since: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub tree_format: Option<String>,
    #[serde(default)]
    pub include_accessibility_tree: Option<bool>,
    #[serde(default)]
    pub max_image_dimension: Option<u32>,
}

/// Request payload for [`FabushiCuaRuntime::execute_targeted_action`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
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
    pub end_x: Option<i32>,
    #[serde(default)]
    pub end_y: Option<i32>,
    #[serde(default)]
    pub scroll_x: Option<i32>,
    #[serde(default)]
    pub scroll_y: Option<i32>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub modifiers: Vec<String>,
    #[serde(default)]
    pub expected_frame_id: Option<u64>,
    #[serde(default)]
    pub som_id: Option<u32>,
    #[serde(default)]
    pub capture_id: Option<String>,
    #[serde(default)]
    pub coord_space: Option<String>,
    #[serde(default)]
    pub include_post_screenshot: Option<bool>,
    #[serde(default)]
    pub rich_action: Option<RichCuaAction>,
}

fn default_effect_confirmed() -> String {
    "confirmed".to_string()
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_route: Option<String>,
    pub detail: String,
    #[serde(default = "default_effect_confirmed")]
    pub effect: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub committed: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_call: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_frame_data_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_capture_id: Option<String>,
}

impl Default for TargetedActionResult {
    fn default() -> Self {
        Self {
            delivered_mode: InputDeliveryMode::Auto,
            action: String::new(),
            override_epoch: 0,
            element_token: None,
            window_id: None,
            pid: None,
            focus_restored: false,
            delivery_route: None,
            detail: String::new(),
            effect: default_effect_confirmed(),
            committed: None,
            hint: None,
            next_call: None,
            post_frame_data_url: None,
            post_capture_id: None,
        }
    }
}

/// Unified native Computer-Use 2.0 execution runtime shared by the local daemon and desktop host.
pub struct FabushiCuaRuntime {
    control_hub: Arc<RemoteControlHub>,
    snapshot_store: Arc<SnapshotStore>,
    capture_scales: Arc<SessionCaptureScaleRegistry>,
    pacing: Arc<RwLock<InputPacingConfig>>,
    clipboard: Arc<ClipboardSyncEngine>,
    pid_lock: Arc<PerPidMutationLock>,
    focus_guard: Arc<FocusGuard>,
    accessibility: Arc<AccessibilityEngine>,
    capture: Arc<ScreenCaptureEngine>,
    input: Arc<NativeInputEngine>,
    input_arbiter: Arc<HumanInputArbiter>,
    held_inputs: Arc<HeldInputTracker>,
    presence: Arc<CursorPresenceHub>,
    window_streams: Arc<WindowStreamHub>,
    cursor_overlay: Arc<NativeCursorOverlayManager>,
    draw_overlay: Arc<NativeDrawOverlayManager>,
    grounder: Arc<VisualGrounder>,
    trajectory: Arc<TrajectoryRecorder>,
    trajectory_revision: AtomicU64,
    desktop_frame_seq: AtomicU64,
    desktop_frames: RwLock<HashMap<(String, String), u64>>,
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
        let cursor_overlay = presence
            .overlay()
            .unwrap_or_else(|| {
                let mgr = Arc::new(NativeCursorOverlayManager::new());
                presence.attach_overlay(Arc::clone(&mgr));
                mgr
            });
        let draw_overlay = Arc::new(NativeDrawOverlayManager::new());
        let window_streams = Arc::new(WindowStreamHub::new(
            Arc::clone(&capture),
            Arc::clone(&presence),
        ));
        let grounder = Arc::new(VisualGrounder::new());
        let trajectory = Arc::new(TrajectoryRecorder::new());
        let verify_engine = VerifyStateEngine::new(Arc::clone(&accessibility));
        let capture_scales = Arc::new(SessionCaptureScaleRegistry::new());
        let pacing = Arc::new(RwLock::new(InputPacingConfig::from_env()));
        let clipboard = Arc::new(if crate::is_headless_test_env() {
            ClipboardSyncEngine::headless("fabushi-cua")
        } else {
            ClipboardSyncEngine::new("fabushi-cua")
        });
        let input_arbiter = Arc::new(HumanInputArbiter::new(
            ArbiterMode::Background,
            PointerTolerance::Standard,
        ));
        let held_inputs = Arc::new(HeldInputTracker::new());
        Self {
            control_hub,
            snapshot_store,
            capture_scales,
            pacing,
            clipboard,
            pid_lock,
            focus_guard,
            accessibility,
            capture,
            input,
            input_arbiter,
            held_inputs,
            presence,
            window_streams,
            cursor_overlay,
            draw_overlay,
            grounder,
            trajectory,
            trajectory_revision: AtomicU64::new(0),
            desktop_frame_seq: AtomicU64::new(1),
            desktop_frames: RwLock::new(HashMap::new()),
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

    pub fn capture_scales(&self) -> &Arc<SessionCaptureScaleRegistry> {
        &self.capture_scales
    }

    pub fn pacing_config(&self) -> InputPacingConfig {
        *self.pacing.read()
    }

    pub fn set_pacing_config(&self, cfg: InputPacingConfig) {
        *self.pacing.write() = cfg.clamped();
    }

    pub fn clipboard(&self) -> &Arc<ClipboardSyncEngine> {
        &self.clipboard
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

    pub fn input_arbiter(&self) -> &Arc<HumanInputArbiter> {
        &self.input_arbiter
    }

    pub fn held_inputs(&self) -> &Arc<HeldInputTracker> {
        &self.held_inputs
    }

    pub fn presence(&self) -> &Arc<CursorPresenceHub> {
        &self.presence
    }

    pub fn window_streams(&self) -> &Arc<WindowStreamHub> {
        &self.window_streams
    }

    pub fn cursor_overlay(&self) -> &Arc<NativeCursorOverlayManager> {
        &self.cursor_overlay
    }

    pub fn draw_overlay(&self) -> &Arc<NativeDrawOverlayManager> {
        &self.draw_overlay
    }

    /// Synchronizes Guide / Draw overlay annotations with the OS native overlay panel.
    pub fn apply_draw_primitives(
        &self,
        primitives: Vec<NativeDrawPrimitive>,
    ) -> EngineResult<NativeDrawOverlayState> {
        self.draw_overlay.sync_primitives(primitives)
    }

    /// Clears all active Guide / Draw overlay annotations immediately.
    pub fn clear_draw_overlay(&self) -> EngineResult<()> {
        self.draw_overlay.clear()
    }

    /// Records the latest observed desktop frame sequence ID for `(session_id, display_id)`
    /// so `expected_frame_id` drift checks work seamlessly on `ActionTarget::Desktop`.
    pub fn record_desktop_frame_id(&self, session_id: &str, display_id: &str) -> u64 {
        let sid = {
            let t = session_id.trim();
            if t.is_empty() { "default" } else { t }.to_string()
        };
        let disp = display_id.trim().to_ascii_lowercase();
        let next = self.desktop_frame_seq.fetch_add(1, Ordering::SeqCst);
        let mut map = self.desktop_frames.write();
        if map.len() >= 256 && !map.contains_key(&(sid.clone(), disp.clone())) {
            if let Some(oldest_k) = map.iter().min_by_key(|(_, v)| **v).map(|(k, _)| k.clone()) {
                map.remove(&oldest_k);
            }
        }
        map.insert((sid, disp), next);
        next
    }

    /// Validates `expected_frame_id` against the latest recorded desktop frame for `(session_id, display_id)`.
    pub fn validate_desktop_frame_id(
        &self,
        session_id: &str,
        display_id: &str,
        expected_frame_id: u64,
    ) -> EngineResult<()> {
        let sid = {
            let t = session_id.trim();
            if t.is_empty() { "default" } else { t }
        };
        let disp = display_id.trim().to_ascii_lowercase();
        let actual = self
            .desktop_frames
            .read()
            .get(&(sid.to_string(), disp.clone()))
            .copied();
        if actual == Some(expected_frame_id) {
            return Ok(());
        }
        Err(RemoteEngineError::FrameMismatch {
            expected: expected_frame_id,
            actual,
            message: format!(
                "desktop display '{disp}' frame drifted since capture (expected={expected_frame_id}, actual={actual:?}); re-capture before acting"
            ),
        })
    }

    /// Processes a passive OS human-input event through [`HumanInputArbiter`] and applies
    /// immediate overlay clearing, LIFO held-input release, and `RemoteControlHub` preemption.
    pub fn handle_human_input_event(
        &self,
        event: HumanInputEvent,
        event_tag: Option<i64>,
    ) -> ArbiterDecision {
        let decision = self.input_arbiter.evaluate_event(event, event_tag);
        self.apply_arbiter_decision(&decision);
        decision
    }

    /// Deterministic timestamped variant of [`Self::handle_human_input_event`] for testing.
    pub fn handle_human_input_event_at(
        &self,
        event: HumanInputEvent,
        event_tag: Option<i64>,
        now_ms: u64,
    ) -> ArbiterDecision {
        let decision = self.input_arbiter.evaluate_event_at(event, event_tag, now_ms);
        self.apply_arbiter_decision(&decision);
        decision
    }

    fn apply_arbiter_decision(&self, decision: &ArbiterDecision) {
        match decision {
            ArbiterDecision::ClearOverlayAndSpeech => {
                let _ = self.draw_overlay.clear();
                self.cursor_overlay.hide();
            }
            ArbiterDecision::YieldToHuman { reason, .. } => {
                self.release_dangling_held_inputs();
                self.cursor_overlay.hide();
                let _ = self.control_hub.preempt_by_human_input(reason);
            }
            ArbiterDecision::KillAll { .. } => {
                self.release_dangling_held_inputs();
                let _ = self.draw_overlay.clear();
                self.cursor_overlay.hide();
                let _ = self.control_hub.disconnect_all();
            }
            ArbiterDecision::IgnoredSelfEvent | ArbiterDecision::PassThrough => {}
        }
    }

    /// Releases any currently held keys/mouse buttons in strict LIFO order.
    pub fn release_dangling_held_inputs(&self) -> usize {
        let held = self.held_inputs.drain_release_lifo();
        let count = held.len();
        if count > 0 {
            let _ = self.input.execute_keyboard_action(&KeyboardActionParams {
                action: "release_all".to_string(),
                text: None,
                key: None,
                modifiers: Vec::new(),
            });
        }
        count
    }

    pub fn grounder(&self) -> &Arc<VisualGrounder> {
        &self.grounder
    }

    pub fn trajectory(&self) -> &Arc<TrajectoryRecorder> {
        &self.trajectory
    }

    /// Monotonic revision counter bumped whenever an AI trajectory step (or verify outcome) is recorded.
    pub fn trajectory_revision(&self) -> u64 {
        self.trajectory_revision.load(Ordering::Acquire)
    }

    /// Explicitly activates and brings `(pid, window_id)` to the foreground for direct user control,
    /// hiding any active Agent cursor overlay first.
    pub fn focus_target_window(&self, pid: u32, window_id: u64) -> EngineResult<()> {
        if pid == 0 && window_id == 0 {
            return Err(RemoteEngineError::InvalidArgument(
                "focus_target_window requires a non-zero pid or window_id".to_string(),
            ));
        }
        self.cursor_overlay.hide();
        self.focus_guard
            .activate_window(pid, (window_id != 0).then_some(window_id))
    }

    /// Hides the local native Agent cursor overlay and optionally removes `session_id`
    /// from active cursor presence so stale cursors never linger after a turn finishes or fails.
    pub fn hide_cursor_overlay_for_session(&self, session_id: Option<&str>) {
        if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
            self.presence.leave(sid);
        }
        self.cursor_overlay.hide();
    }

    /// Executes a zero-sleep human takeover pointer, scroll, or keyboard input event directly
    /// against a target window or desktop without AI focus-settle delays, damage sampling,
    /// AX hit-testing, foreground escalation hijacks, trajectory recording, or agent cursor updates.
    pub async fn execute_human_takeover_input(
        &self,
        req: &HumanTakeoverInputRequest,
    ) -> EngineResult<HumanTakeoverInputResult> {
        let started = Instant::now();
        self.control_hub
            .verify_control_lease(Some(&req.session_id), None)?;
        if self.cursor_overlay.state_snapshot().visible {
            self.cursor_overlay.hide();
        }

        match &req.target {
            ActionTarget::Window { pid, window_id } => {
                #[cfg(target_os = "macos")]
                let window_bounds = req.window_bounds.filter(|b| b[2] > 0 && b[3] > 0);
                #[cfg(not(target_os = "macos"))]
                let window_bounds = req
                    .window_bounds
                    .filter(|b| b[2] > 0 && b[3] > 0)
                    .or_else(|| self.resolve_window_bounds(Some(&req.session_id), *pid, *window_id));

                let fast_req = WindowHumanFastInputRequest {
                    pid: *pid,
                    window_id: *window_id,
                    kind: req.kind.clone(),
                    window_bounds,
                };
                let outcome = self
                    .input
                    .execute_window_background_human_fast(&fast_req)
                    .map_err(BackgroundRefusal::into_engine_error)?;
                Ok(HumanTakeoverInputResult {
                    delivered: true,
                    route: outcome.route,
                    elapsed_us: started.elapsed().as_micros().min(u64::MAX as u128) as u64,
                })
            }
            ActionTarget::Desktop { .. } => {
                let (_, _, origin) =
                    self.resolve_target_origin(Some(&req.session_id), &req.target);
                let route = match &req.kind {
                    HumanTakeoverInputKind::MouseMove {
                        x,
                        y,
                        pressed_button,
                        ..
                    } => {
                        let abs_x = origin.0.saturating_add(*x);
                        let abs_y = origin.1.saturating_add(*y);
                        let (action, button, clicks, route) = if let Some(btn) = pressed_button
                            .as_deref()
                            .filter(|b| !b.trim().is_empty())
                        {
                            (
                                "drag".to_string(),
                                Some(btn.to_string()),
                                Some(1u8),
                                "desktop_hid_human_fast_drag",
                            )
                        } else {
                            (
                                "move".to_string(),
                                Some("left".to_string()),
                                None,
                                "desktop_hid_human_fast_move",
                            )
                        };
                        self.input.execute_mouse_action(&MouseActionParams {
                            action,
                            x: Some(abs_x),
                            y: Some(abs_y),
                            dx: None,
                            dy: None,
                            button,
                            clicks,
                            scroll_x: None,
                            scroll_y: None,
                            relative: false,
                        })?;
                        route
                    }
                    HumanTakeoverInputKind::MouseDown {
                        x,
                        y,
                        button,
                        click_count,
                        ..
                    } => {
                        self.input.execute_mouse_action(&MouseActionParams {
                            action: "down".to_string(),
                            x: Some(origin.0.saturating_add(*x)),
                            y: Some(origin.1.saturating_add(*y)),
                            dx: None,
                            dy: None,
                            button: Some(button.clone()),
                            clicks: Some((*click_count).max(1)),
                            scroll_x: None,
                            scroll_y: None,
                            relative: false,
                        })?;
                        "desktop_hid_human_fast_mouse_down"
                    }
                    HumanTakeoverInputKind::MouseUp {
                        x,
                        y,
                        button,
                        click_count,
                        ..
                    } => {
                        self.input.execute_mouse_action(&MouseActionParams {
                            action: "up".to_string(),
                            x: Some(origin.0.saturating_add(*x)),
                            y: Some(origin.1.saturating_add(*y)),
                            dx: None,
                            dy: None,
                            button: Some(button.clone()),
                            clicks: Some((*click_count).max(1)),
                            scroll_x: None,
                            scroll_y: None,
                            relative: false,
                        })?;
                        "desktop_hid_human_fast_mouse_up"
                    }
                    HumanTakeoverInputKind::Scroll { x, y, dx, dy, .. } => {
                        self.input.execute_mouse_action(&MouseActionParams {
                            action: "scroll".to_string(),
                            x: Some(origin.0.saturating_add(*x)),
                            y: Some(origin.1.saturating_add(*y)),
                            dx: None,
                            dy: None,
                            button: Some("left".to_string()),
                            clicks: None,
                            scroll_x: Some(*dx),
                            scroll_y: Some(*dy),
                            relative: false,
                        })?;
                        "desktop_hid_human_fast_scroll"
                    }
                    HumanTakeoverInputKind::Key {
                        action,
                        key,
                        text,
                        modifiers,
                    } => {
                        let act = action.trim().to_ascii_lowercase();
                        let kb_action = match act.as_str() {
                            "type" | "type_string" | "text" => "type",
                            "key_down" | "down" => "down",
                            "key_up" | "up" => "up",
                            "release_all" => "release_all",
                            "key" | "key_press" | "press" | "hotkey" => {
                                if modifiers.is_empty() {
                                    "press"
                                } else {
                                    "hotkey"
                                }
                            }
                            "" => {
                                if key.is_some() {
                                    if modifiers.is_empty() {
                                        "press"
                                    } else {
                                        "hotkey"
                                    }
                                } else if text.is_some() {
                                    "type"
                                } else {
                                    return Err(RemoteEngineError::InvalidArgument(
                                        "human takeover key input requires action, key, or text"
                                            .to_string(),
                                    ));
                                }
                            }
                            other => {
                                return Err(RemoteEngineError::InvalidArgument(format!(
                                    "unsupported human takeover keyboard action '{other}'"
                                )));
                            }
                        };
                        self.input.execute_keyboard_action(&KeyboardActionParams {
                            action: kb_action.to_string(),
                            text: text.clone(),
                            key: key.clone(),
                            modifiers: modifiers.clone(),
                        })?;
                        "desktop_hid_human_fast_key"
                    }
                };
                Ok(HumanTakeoverInputResult {
                    delivered: true,
                    route: route.to_string(),
                    elapsed_us: started.elapsed().as_micros().min(u64::MAX as u128) as u64,
                })
            }
        }
    }

    /// Updates local click-through Agent cursor overlay configuration.
    pub fn set_cursor_overlay_config(
        &self,
        config: NativeCursorOverlayConfigDto,
    ) -> EngineResult<NativeCursorOverlayConfigDto> {
        self.cursor_overlay.set_config(config)
    }

    /// Lists all recorded CUA trajectories held in bounded ring memory.
    pub fn list_trajectories(&self) -> Vec<CuaTrajectoryDto> {
        self.trajectory.list_trajectories()
    }

    /// Exports a recorded CUA trajectory as structured JSON timeline data.
    pub fn export_trajectory_json(&self, trajectory_id: &str) -> EngineResult<String> {
        self.trajectory.export_timeline_json(trajectory_id)
    }

    /// Captures a window state snapshot and fuses AX tokens + Set-of-Marks + optional OS OCR
    /// and precision `crop_bounds` / `zoom` inspection via [`VisualGrounder`].
    pub fn ground_window_state(
        &self,
        req: &WindowStateRequest,
        options: &GroundingOptions,
    ) -> EngineResult<GroundedWindowView> {
        let snap = self.get_window_state(req)?;
        let rgba = if options.annotate_som_image || options.include_ocr || options.crop_bounds.is_some() {
            let display_id = self
                .accessibility
                .find_window_record(snap.pid, Some(snap.window_id))
                .ok()
                .and_then(|w| w.display_id)
                .unwrap_or(0);
            let fallback_bounds = (snap.bounds[2] > 0 && snap.bounds[3] > 0).then_some(snap.bounds);
            let frame = self.capture.capture_window_by_id(
                snap.window_id,
                display_id,
                fallback_bounds,
                options.max_image_dimension,
                CaptureFormat::Png,
            )?;
            Some(
                image::load_from_memory(&frame.data)
                    .map(|img| img.to_rgba8())
                    .map_err(|e| {
                        RemoteEngineError::Other(format!("grounding frame decode error: {e}"))
                    })?,
            )
        } else {
            None
        };
        self.grounder.ground_window(&snap, rgba.as_ref(), options)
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

    /// Captures a session-scoped window state snapshot honoring `capture_mode`
    /// (`som` [default] = AX tree + annotated Set-of-Marks/OCR single-window screenshot,
    /// `ax` = AX tree only with zero screen capture, `vision` = single-window screenshot only),
    /// plus `include_accessibility_tree: Some(false)` fast-look mode (preserving prior AX tokens),
    /// `since: "latest" | "<snapshot_id>"` incremental AX diffs, `query: "a|b"` ancestor-preserving
    /// filter, compact `tree_format: "markdown"`, separate `observations`, and transparent
    /// `capture_id` HiDPI geometry registration.
    pub fn get_window_state(
        &self,
        req: &WindowStateRequest,
    ) -> EngineResult<WindowStateSnapshotDto> {
        let fast_look_no_ax = req.include_accessibility_tree == Some(false)
            && !matches!(req.capture_mode, Some(WindowCaptureMode::Ax));
        let mode = match req.capture_mode {
            Some(m) => m,
            None => {
                if fast_look_no_ax {
                    WindowCaptureMode::Vision
                } else {
                    WindowCaptureMode::Som
                }
            }
        };

        // Resolve target window record ahead of insertion so we can look up the previous
        // snapshot for `since: "latest"` before `insert_snapshot` retires it.
        let win_record = self
            .accessibility
            .find_window_record(req.pid, req.window_id)
            .ok();
        let resolved_wid = req
            .window_id
            .or_else(|| win_record.as_ref().map(|w| w.window_id));

        let prev_snapshot = req
            .since
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|since_arg| {
                if since_arg.eq_ignore_ascii_case("latest") {
                    resolved_wid.and_then(|wid| {
                        self.snapshot_store
                            .latest_snapshot_for_window(&req.session_id, req.pid, wid)
                    })
                } else {
                    self.snapshot_store.snapshot_by_id(&req.session_id, since_arg)
                }
            });

        let mut snapshot = if fast_look_no_ax {
            // Fast-look mode: skip AX traversal AND preserve the session's existing live
            // AX element tokens instead of retiring them in SnapshotStore.
            let win = win_record.clone().ok_or_else(|| {
                RemoteEngineError::NotFound(format!(
                    "window not found for pid={} window_id={:?}",
                    req.pid, req.window_id
                ))
            })?;
            let existing = self.snapshot_store.latest_snapshot_for_window(
                &req.session_id,
                win.pid,
                win.window_id,
            );
            WindowStateSnapshotDto {
                snapshot_id: existing
                    .as_ref()
                    .map(|s| s.snapshot_id.clone())
                    .unwrap_or_else(|| "fast_look".to_string()),
                frame_id: existing.as_ref().map(|s| s.frame_id).unwrap_or(0),
                session_id: req.session_id.clone(),
                pid: win.pid,
                window_id: win.window_id,
                title: win.title,
                bounds: win.bounds,
                scale_factor_x100: win.scale_factor_x100,
                logical_width: win.bounds[2].max(0) as u32,
                logical_height: win.bounds[3].max(0) as u32,
                focused: win.is_focused,
                minimized: win.is_minimized,
                tree: None,
                frame_data_url: None,
                captured_at_ms: chrono::Utc::now().timestamp_millis(),
                scale_factor: Some(f32::from(win.scale_factor_x100.max(100) as u16) / 100.0),
                ..WindowStateSnapshotDto::default()
            }
        } else {
            match mode {
                WindowCaptureMode::Vision => self.accessibility.capture_window_metadata_snapshot(
                    &req.session_id,
                    req.pid,
                    req.window_id,
                    &self.snapshot_store,
                )?,
                WindowCaptureMode::Ax => self.accessibility.capture_window_state(
                    &req.session_id,
                    req.pid,
                    req.window_id,
                    req.max_depth,
                    &self.snapshot_store,
                )?,
                WindowCaptureMode::Som => match self.accessibility.capture_window_state(
                    &req.session_id,
                    req.pid,
                    req.window_id,
                    req.max_depth,
                    &self.snapshot_store,
                ) {
                    Ok(snap) => snap,
                    Err(RemoteEngineError::Unavailable(reason)) => {
                        tracing::debug!(
                            pid = req.pid,
                            window_id = ?req.window_id,
                            reason = %reason,
                            "AX tree unavailable during SoM window state capture; returning window metadata + single-window screenshot"
                        );
                        self.accessibility.capture_window_metadata_snapshot(
                            &req.session_id,
                            req.pid,
                            req.window_id,
                            &self.snapshot_store,
                        )?
                    }
                    Err(err) => return Err(err),
                },
            }
        };

        let logical_w = snapshot
            .logical_width
            .max(snapshot.bounds[2].max(0) as u32)
            .max(1);
        let logical_h = snapshot
            .logical_height
            .max(snapshot.bounds[3].max(0) as u32)
            .max(1);
        snapshot.logical_width = logical_w;
        snapshot.logical_height = logical_h;
        let scale_f = f32::from(snapshot.scale_factor_x100.max(100) as u16) / 100.0;
        snapshot.scale_factor = Some(scale_f);

        let want_screenshot =
            fast_look_no_ax || matches!(mode, WindowCaptureMode::Som | WindowCaptureMode::Vision);
        if want_screenshot {
            let display_id = win_record
                .as_ref()
                .and_then(|w| w.display_id)
                .unwrap_or(0);
            let fallback_bounds = (snapshot.bounds[2] > 0 && snapshot.bounds[3] > 0)
                .then_some(snapshot.bounds);
            let max_dim = req.max_image_dimension.unwrap_or(1280).clamp(256, 2560);

            if mode == WindowCaptureMode::Som && !fast_look_no_ax {
                let raw_frame = if let Some(crop) = req.crop_bounds {
                    self.capture.capture_window_crop(
                        snapshot.window_id,
                        display_id,
                        fallback_bounds,
                        crop,
                        Some(max_dim),
                        CaptureFormat::Png,
                    )?
                } else {
                    self.capture.capture_window_by_id(
                        snapshot.window_id,
                        display_id,
                        fallback_bounds,
                        Some(max_dim),
                        CaptureFormat::Png,
                    )?
                };
                let decoded_rgba = image::load_from_memory(&raw_frame.data)
                    .ok()
                    .map(|img| img.to_rgba8());
                let grounding_opts = GroundingOptions {
                    max_marks: 128,
                    include_ocr: true,
                    only_interactive_ax: false,
                    crop_bounds: if req.crop_bounds.is_some() {
                        None
                    } else {
                        req.crop_bounds
                    },
                    zoom_factor: 1.0,
                    annotate_som_image: true,
                    max_image_dimension: Some(max_dim),
                };
                if let Ok(grounded) =
                    self.grounder
                        .ground_window(&snapshot, decoded_rgba.as_ref(), &grounding_opts)
                {
                    let marks_count = grounded.marks.len() as u32;
                    if !grounded.marks.is_empty() {
                        self.snapshot_store.store_som_marks(
                            &req.session_id,
                            &snapshot.snapshot_id,
                            grounded.marks.clone(),
                        );
                        snapshot.som_legend = Some(grounded.format_legend());
                    }
                    snapshot.som_marks_count = marks_count;
                    if let Some(annotated_url) = grounded.annotated_frame_data_url {
                        snapshot.frame_data_url = Some(annotated_url);
                        snapshot.image_width = Some(grounded.annotated_width.max(1));
                        snapshot.image_height = Some(grounded.annotated_height.max(1));
                    } else {
                        let jpeg_frame = self.capture.capture_window_by_id(
                            snapshot.window_id,
                            display_id,
                            fallback_bounds,
                            Some(max_dim),
                            CaptureFormat::Jpeg { quality: 82 },
                        )?;
                        snapshot.image_width = Some(jpeg_frame.width.max(1));
                        snapshot.image_height = Some(jpeg_frame.height.max(1));
                        snapshot.frame_data_url = Some(jpeg_frame.to_data_url());
                    }
                } else {
                    let jpeg_frame = if let Some(crop) = req.crop_bounds {
                        self.capture.capture_window_crop(
                            snapshot.window_id,
                            display_id,
                            fallback_bounds,
                            crop,
                            Some(max_dim),
                            CaptureFormat::Jpeg { quality: 82 },
                        )?
                    } else {
                        self.capture.capture_window_by_id(
                            snapshot.window_id,
                            display_id,
                            fallback_bounds,
                            Some(max_dim),
                            CaptureFormat::Jpeg { quality: 82 },
                        )?
                    };
                    snapshot.image_width = Some(jpeg_frame.width.max(1));
                    snapshot.image_height = Some(jpeg_frame.height.max(1));
                    snapshot.frame_data_url = Some(jpeg_frame.to_data_url());
                }
            } else {
                let frame = if let Some(crop) = req.crop_bounds {
                    self.capture.capture_window_crop(
                        snapshot.window_id,
                        display_id,
                        fallback_bounds,
                        crop,
                        Some(max_dim),
                        CaptureFormat::Jpeg { quality: 82 },
                    )?
                } else {
                    self.capture.capture_window_by_id(
                        snapshot.window_id,
                        display_id,
                        fallback_bounds,
                        Some(max_dim),
                        CaptureFormat::Jpeg { quality: 82 },
                    )?
                };
                snapshot.image_width = Some(frame.width.max(1));
                snapshot.image_height = Some(frame.height.max(1));
                snapshot.frame_data_url = Some(frame.to_data_url());
            }

            let cap = self.capture_scales.register_capture(RegisterCaptureRequest {
                session_id: req.session_id.clone(),
                target: CaptureTargetKey::Window {
                    pid: snapshot.pid,
                    window_id: snapshot.window_id,
                },
                logical_width: logical_w,
                logical_height: logical_h,
                image_width: snapshot.image_width.unwrap_or(logical_w),
                image_height: snapshot.image_height.unwrap_or(logical_h),
                scale_factor: scale_f,
                window_bounds: Some(snapshot.bounds),
                crop_bounds: req.crop_bounds,
            });
            snapshot.capture_id = Some(cap.capture_id);
        }

        // Compact markdown projection, query filtering, observations split, and `since` diff.
        if let Some(ref tree) = snapshot.tree {
            let projected = project_ax_tree_markdown(
                tree,
                req.query.as_deref(),
                DEFAULT_MARKDOWN_MAX_ELEMENTS,
            );
            snapshot.observations = projected.observations;
            snapshot.tree_markdown = Some(projected.tree_markdown);
        }
        if let Some(prev) = prev_snapshot {
            if let Some(curr) = self.snapshot_store.latest_snapshot_for_window(
                &req.session_id,
                snapshot.pid,
                snapshot.window_id,
            ) {
                snapshot.ax_diff_markdown = Some(compute_ax_diff_markdown(&prev, &curr));
            }
        }
        if req
            .tree_format
            .as_deref()
            .is_some_and(|fmt| fmt.trim().eq_ignore_ascii_case("markdown"))
        {
            snapshot.tree = None;
        }

        Ok(snapshot)
    }

    /// Evaluates 1..=8 ANDed semantic postconditions with bounded stability polling.
    pub async fn verify_state(
        &self,
        req: &VerifyStateRequest,
    ) -> EngineResult<VerifyStateResultDto> {
        let result = self
            .verify_engine
            .verify(
                req,
                &self.snapshot_store,
                if req.include_screenshot {
                    Some(self.capture.as_ref())
                } else {
                    None
                },
            )
            .await?;
        if let Some(sid) = req
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if self.trajectory.attach_verify_result(sid, None, &result) {
                self.trajectory_revision.fetch_add(1, Ordering::Release);
            }
        }
        Ok(result)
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

    /// Removes a session from cursor presence and clears its session-scoped snapshots & captures.
    pub fn leave_session(&self, session_id: &str) {
        self.presence.leave(session_id);
        self.snapshot_store.clear_session(session_id);
        self.capture_scales.clear_session(session_id);
    }

    /// Clears all active cursor presence entries and cached snapshots (e.g. on global disconnect).
    pub fn clear_all_sessions(&self) {
        self.cursor_overlay.set_active_target_window(None);
        self.presence.clear();
        let _ = self.snapshot_store.clear_all();
        self.capture_scales.clear_all();
    }

    /// Executes a targeted semantic or pixel/HID action while enforcing:
    /// 1. `RemoteControlHub::verify_control_lease` (respecting `USER_OVERRIDE_EPOCH` Kill-Switch).
    /// 2. `expected_frame_id` drift protection (`FrameMismatch`).
    /// 3. True background-first delivery ladder for `ActionTarget::Window { pid, window_id }`
    ///    (AX/UIA/AT-SPI -> PX->AX promotion -> OS-native background window input -> honest
    ///    structured refusal without silent focus theft).
    /// 4. Strict `ActionTarget::Desktop + InputDeliveryMode::Background` refusal.
    /// 5. Guaranteed prior-focus and prior-cursor restoration on `Foreground` delivery.
    pub async fn execute_targeted_action(
        &self,
        req: &TargetedActionRequest,
    ) -> EngineResult<TargetedActionResult> {
        let capture_thumbs = self.trajectory.capture_thumbnails_enabled();
        let before_frame = if capture_thumbs {
            self.window_streams
                .find_fresh_frame_for_target(&req.target, 350)
                .or_else(|| self.capture_trajectory_thumbnail_frame(&req.target))
        } else {
            None
        };
        let started = Instant::now();
        let result = match self.execute_targeted_action_inner(req).await {
            Ok(res) => res,
            Err(err) => {
                self.cursor_overlay.hide();
                return Err(err);
            }
        };
        let duration_ms = started.elapsed().as_millis() as u64;
        let (after_frame, after_frame_b64) = if capture_thumbs {
            if let Some(ref post_url) = result.post_frame_data_url {
                (None, Some(post_url.clone()))
            } else {
                (self.capture_trajectory_thumbnail_frame(&req.target), None)
            }
        } else {
            (None, result.post_frame_data_url.clone())
        };

        let traj_id = req
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("default");
        let (cursor_x, cursor_y, cursor_nx, cursor_ny) = self.resolve_recorded_cursor_coords(req);
        let target_summary = format_action_target_summary(req, &result);
        if self
            .trajectory
            .record_step(
                traj_id,
                RecordStepInput {
                    timestamp_ms: Some(chrono::Utc::now().timestamp_millis()),
                    action_name: result.action.clone(),
                    target_summary,
                    cursor_x,
                    cursor_y,
                    cursor_nx,
                    cursor_ny,
                    delivery_mode: result.delivered_mode,
                    before_frame,
                    after_frame,
                    before_frame_b64: None,
                    after_frame_b64,
                    verify_passed: None,
                    verify_summary: None,
                    duration_ms,
                },
            )
            .is_ok()
        {
            self.trajectory_revision.fetch_add(1, Ordering::Release);
        }
        Ok(result)
    }

    fn capture_trajectory_thumbnail_frame(
        &self,
        target: &ActionTarget,
    ) -> Option<crate::capture::CapturedFrame> {
        match target {
            ActionTarget::Window { window_id, .. } => {
                if *window_id == 0 {
                    return None;
                }
                self.capture
                    .capture_window_by_id(
                        *window_id,
                        0,
                        None,
                        Some(480),
                        CaptureFormat::Jpeg { quality: 68 },
                    )
                    .ok()
            }
            ActionTarget::Desktop { display_id } => {
                let idx = display_id.parse::<u32>().unwrap_or(0);
                self.capture
                    .capture_screen_scaled(
                        idx,
                        CaptureFormat::Jpeg { quality: 68 },
                        Some(480),
                        Some(480),
                    )
                    .ok()
            }
        }
    }

    fn resolve_recorded_cursor_coords(
        &self,
        req: &TargetedActionRequest,
    ) -> (Option<i32>, Option<i32>, Option<f32>, Option<f32>) {
        if let Some(sid) = req
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(entry) = self
                .presence
                .snapshot_active()
                .into_iter()
                .find(|c| c.session_id == sid)
            {
                let (nx, ny) = if entry.nx > 0.0 || entry.ny > 0.0 {
                    (Some(entry.nx.clamp(0.0, 1.0)), Some(entry.ny.clamp(0.0, 1.0)))
                } else if let Some([bx, by, bw, bh]) = entry.target_window_bounds {
                    if bw > 0 && bh > 0 {
                        let rel_x = if entry.x > bw && entry.x >= bx {
                            entry.x - bx
                        } else {
                            entry.x
                        };
                        let rel_y = if entry.y > bh && entry.y >= by {
                            entry.y - by
                        } else {
                            entry.y
                        };
                        (
                            Some((rel_x as f32 / bw as f32).clamp(0.0, 1.0)),
                            Some((rel_y as f32 / bh as f32).clamp(0.0, 1.0)),
                        )
                    } else {
                        (None, None)
                    }
                } else {
                    (None, None)
                };
                return (Some(entry.x), Some(entry.y), nx, ny);
            }
        }
        (req.x, req.y, None, None)
    }

    async fn execute_targeted_action_inner(
        &self,
        req: &TargetedActionRequest,
    ) -> EngineResult<TargetedActionResult> {
        let mut res = self.execute_targeted_action_core(req).await?;

        // Attach optional post-action screenshot + capture_id after settling.
        if req.include_post_screenshot == Some(true) {
            let sid = req
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("default");
            if let Some((frame_url, cap_id)) = self.capture_post_action_frame(sid, &req.target) {
                res.post_frame_data_url = Some(frame_url);
                res.post_capture_id = Some(cap_id);
            }
        }
        Ok(res)
    }

    fn capture_post_action_frame(
        &self,
        session_id: &str,
        target: &ActionTarget,
    ) -> Option<(String, String)> {
        match target {
            ActionTarget::Window { pid, window_id } => {
                let win_bounds = self.resolve_window_bounds(Some(session_id), *pid, *window_id);
                let frame = self
                    .capture
                    .capture_window_by_id(
                        *window_id,
                        0,
                        win_bounds,
                        Some(1280),
                        CaptureFormat::Jpeg { quality: 82 },
                    )
                    .ok()?;
                let (lw, lh) = win_bounds
                    .map(|b| (b[2].max(1) as u32, b[3].max(1) as u32))
                    .unwrap_or((frame.width.max(1), frame.height.max(1)));
                let cap = self.capture_scales.register_capture(RegisterCaptureRequest {
                    session_id: session_id.to_string(),
                    target: CaptureTargetKey::Window {
                        pid: *pid,
                        window_id: *window_id,
                    },
                    logical_width: lw,
                    logical_height: lh,
                    image_width: frame.width.max(1),
                    image_height: frame.height.max(1),
                    scale_factor: 1.0,
                    window_bounds: win_bounds,
                    crop_bounds: None,
                });
                Some((frame.to_data_url(), cap.capture_id))
            }
            ActionTarget::Desktop { display_id } => {
                let idx = display_id.parse::<u32>().unwrap_or(0);
                let frame = self
                    .capture
                    .capture_screen_scaled(
                        idx,
                        CaptureFormat::Jpeg { quality: 82 },
                        Some(1280),
                        Some(1280),
                    )
                    .ok()?;
                let (lw, lh) = self
                    .capture
                    .list_displays()
                    .ok()
                    .and_then(|list| {
                        list.into_iter()
                            .find(|d| d.display_id == idx || (idx == 0 && d.is_primary))
                    })
                    .map(|d| effective_logical_dimensions(&d))
                    .unwrap_or((frame.width.max(1), frame.height.max(1)));
                let cap = self.capture_scales.register_capture(RegisterCaptureRequest {
                    session_id: session_id.to_string(),
                    target: CaptureTargetKey::Desktop {
                        display_id: display_id.trim().to_ascii_lowercase(),
                    },
                    logical_width: lw,
                    logical_height: lh,
                    image_width: frame.width.max(1),
                    image_height: frame.height.max(1),
                    scale_factor: 1.0,
                    window_bounds: None,
                    crop_bounds: None,
                });
                let _ = self.record_desktop_frame_id(session_id, display_id);
                Some((frame.to_data_url(), cap.capture_id))
            }
        }
    }

    fn sample_window_damage(&self, pid: u32, window_id: u64, session_id: Option<&str>) -> Option<DamageSample> {
        let win_bounds = self.resolve_window_bounds(session_id, pid, window_id);
        let frame = self
            .capture
            .capture_window_by_id(
                window_id,
                0,
                win_bounds,
                Some(480),
                CaptureFormat::Jpeg { quality: 60 },
            )
            .ok()?;
        let hash = compute_frame_hash(&frame.data);
        Some(DamageSample {
            frame_hash: hash,
            frame: Some(frame),
        })
    }

    fn resolve_target_geometry_for_scaling(
        &self,
        session_id: &str,
        target: &ActionTarget,
    ) -> Option<CaptureGeometryRecord> {
        if let Some(geom) = self.capture_scales.latest_geometry(session_id, target) {
            return Some(geom);
        }
        match target {
            ActionTarget::Window { pid, window_id } => {
                let bounds = self.resolve_window_bounds(Some(session_id), *pid, *window_id)?;
                Some(CaptureGeometryRecord {
                    capture_id: String::new(),
                    session_id: session_id.to_string(),
                    target: CaptureTargetKey::Window {
                        pid: *pid,
                        window_id: *window_id,
                    },
                    logical_width: bounds[2].max(1) as u32,
                    logical_height: bounds[3].max(1) as u32,
                    image_width: bounds[2].max(1) as u32,
                    image_height: bounds[3].max(1) as u32,
                    scale_factor: 1.0,
                    window_bounds: Some(bounds),
                    crop_bounds: None,
                    captured_at_ms: 0,
                    consumed: false,
                })
            }
            ActionTarget::Desktop { display_id } => {
                let idx = display_id.parse::<u32>().unwrap_or(0);
                let (lw, lh) = self
                    .capture
                    .list_displays()
                    .ok()
                    .and_then(|list| {
                        list.into_iter()
                            .find(|d| d.display_id == idx || (idx == 0 && d.is_primary))
                    })
                    .map(|d| effective_logical_dimensions(&d))
                    .unwrap_or((1920, 1080));
                Some(CaptureGeometryRecord {
                    capture_id: String::new(),
                    session_id: session_id.to_string(),
                    target: CaptureTargetKey::Desktop {
                        display_id: display_id.trim().to_ascii_lowercase(),
                    },
                    logical_width: lw,
                    logical_height: lh,
                    image_width: lw,
                    image_height: lh,
                    scale_factor: 1.0,
                    window_bounds: None,
                    crop_bounds: None,
                    captured_at_ms: 0,
                    consumed: false,
                })
            }
        }
    }

    async fn execute_targeted_action_core(
        &self,
        raw_req: &TargetedActionRequest,
    ) -> EngineResult<TargetedActionResult> {
        // 1. Always enforce active control lease and Kill-Switch override epoch BEFORE any mutation.
        let override_epoch = self.control_hub.verify_control_lease(
            raw_req.session_id.as_deref(),
            raw_req.expected_override_epoch,
        )?;
        let preemption = self.control_hub.preemption_token();

        let mut req = raw_req.clone();
        let sid_owned = req
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("default")
            .to_string();

        // 1a. Rich typed action dispatch (InvokeMenu, WindowManage, LaunchApp, KillApp,
        //     ClipboardRead, ClipboardWrite, MouseDown, MouseUp, ParallelMouseDrag, FocusAndType).
        if let Some(rich) = req.rich_action.clone() {
            return self
                .execute_rich_cua_action(&req, rich, &sid_owned, override_epoch)
                .await;
        }

        let action = req.action.trim().to_string();
        if action.is_empty() {
            return Err(RemoteEngineError::InvalidArgument(
                "targeted action name must not be empty".to_string(),
            ));
        }
        let action_low = action.to_ascii_lowercase();

        // Support string-based invocation of rich actions when callers omit `rich_action`.
        match action_low.as_str() {
            "clipboard_read" | "clipboard_get" => {
                let out = cua_rich_actions::execute_clipboard_read(&self.clipboard, true)?;
                return Ok(TargetedActionResult {
                    delivered_mode: InputDeliveryMode::Background,
                    action,
                    override_epoch,
                    delivery_route: Some(out.route),
                    detail: out.detail,
                    committed: out.committed,
                    hint: out.hint,
                    next_call: out.next_call,
                    ..TargetedActionResult::default()
                });
            }
            "clipboard_write" | "clipboard_set" => {
                let out = cua_rich_actions::execute_clipboard_write(
                    &self.clipboard,
                    req.text.as_deref(),
                    None,
                    None,
                )?;
                return Ok(TargetedActionResult {
                    delivered_mode: InputDeliveryMode::Background,
                    action,
                    override_epoch,
                    delivery_route: Some(out.route),
                    detail: out.detail,
                    committed: out.committed,
                    hint: out.hint,
                    next_call: out.next_call,
                    ..TargetedActionResult::default()
                });
            }
            "launch_app" | "open_app" => {
                let target = req.text.as_deref().unwrap_or("");
                let out = cua_rich_actions::execute_launch_app(target, &[], &[])?;
                return Ok(TargetedActionResult {
                    delivered_mode: InputDeliveryMode::Foreground,
                    action,
                    override_epoch,
                    delivery_route: Some(out.route),
                    detail: out.detail,
                    committed: out.committed,
                    ..TargetedActionResult::default()
                });
            }
            "kill_app" => {
                let pid = match &req.target {
                    ActionTarget::Window { pid, .. } => Some(*pid),
                    _ => None,
                };
                let out = cua_rich_actions::execute_kill_app(pid, req.text.as_deref())?;
                return Ok(TargetedActionResult {
                    delivered_mode: InputDeliveryMode::Background,
                    action,
                    override_epoch,
                    pid,
                    delivery_route: Some(out.route),
                    detail: out.detail,
                    committed: out.committed,
                    ..TargetedActionResult::default()
                });
            }
            "invoke_menu" => {
                let (pid, wid) = match &req.target {
                    ActionTarget::Window { pid, window_id } => (*pid, Some(*window_id)),
                    _ => {
                        return Err(RemoteEngineError::InvalidArgument(
                            "invoke_menu requires a Window target with pid".to_string(),
                        ));
                    }
                };
                let path: Vec<String> = req
                    .text
                    .as_deref()
                    .unwrap_or("")
                    .split(['>', '/'])
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                let out = cua_rich_actions::execute_invoke_menu(pid, wid, &path)?;
                return Ok(TargetedActionResult {
                    delivered_mode: InputDeliveryMode::Background,
                    action,
                    override_epoch,
                    pid: Some(pid),
                    window_id: wid,
                    delivery_route: Some(out.route),
                    detail: out.detail,
                    committed: out.committed,
                    ..TargetedActionResult::default()
                });
            }
            "focus_and_type" => {
                let (Some(x), Some(y)) = (req.x, req.y) else {
                    return Err(RemoteEngineError::InvalidArgument(
                        "focus_and_type requires x and y coordinates".to_string(),
                    ));
                };
                let rich = RichCuaAction::FocusAndType {
                    x,
                    y,
                    text: req.text.clone().unwrap_or_default(),
                    replace: false,
                    submit_enter: false,
                };
                return self
                    .execute_rich_cua_action(&req, rich, &sid_owned, override_epoch)
                    .await;
            }
            _ => {}
        }

        // 1b. Resolve Set-of-Marks (`som_id`) directly to window-local center coordinates & optional AX token.
        let mut target_chip_override: Option<&'static str> = None;
        if let Some(som_id) = req.som_id {
            let ActionTarget::Window { pid, window_id } = &req.target else {
                return Err(RemoteEngineError::InvalidArgument(
                    "som_id targeting requires an ActionTarget::Window { pid, window_id }".to_string(),
                ));
            };
            let (_snap, mark) =
                self.snapshot_store
                    .resolve_som_mark(&sid_owned, *pid, *window_id, som_id)?;
            req.x = Some(mark.center[0]);
            req.y = Some(mark.center[1]);
            if req.element_token.is_none()
                && mark.element_token.is_some()
                && is_clickable_semantic_action(&action_low)
            {
                req.element_token = mark.element_token.clone();
            }
            target_chip_override = Some("som");
        }

        // 1c. Validate atomic one-use `capture_id` & apply transparent HiDPI / downscale /
        //     `normalized_1000` coordinate inversion when coordinates are supplied.
        let requested_space = CoordinateSpace::parse_opt(req.coord_space.as_deref())?;
        let consumed_geom = if let Some(cid) = req
            .capture_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(
                self.capture_scales
                    .consume_capture_id(&sid_owned, cid, &req.target)?,
            )
        } else {
            None
        };
        if req.som_id.is_none() && (req.x.is_some() || req.end_x.is_some()) {
            let effective_space = match (requested_space, consumed_geom.as_ref()) {
                (Some(s), _) => Some(s),
                (None, Some(geom))
                    if geom.image_width != geom.logical_width
                        || geom.image_height != geom.logical_height
                        || geom.crop_bounds.is_some() =>
                {
                    Some(CoordinateSpace::Image)
                }
                _ => None,
            };
            if let Some(space) = effective_space {
                if space != CoordinateSpace::Logical {
                    if let Some(geom) = consumed_geom
                        .clone()
                        .or_else(|| self.resolve_target_geometry_for_scaling(&sid_owned, &req.target))
                    {
                        if let (Some(x), Some(y)) = (req.x, req.y) {
                            let (lx, ly) = geom.map_to_logical(space, x, y);
                            req.x = Some(lx);
                            req.y = Some(ly);
                        }
                        if let (Some(ex), Some(ey)) = (req.end_x, req.end_y) {
                            let (lex, ley) = geom.map_to_logical(space, ex, ey);
                            req.end_x = Some(lex);
                            req.end_y = Some(ley);
                        }
                    }
                }
            }
        }

        // Explicit window activation / focus request (intentionally leaves target in foreground).
        if matches!(action_low.as_str(), "activate" | "focus_window" | "raise")
            && req
                .element_token
                .as_deref()
                .is_none_or(|t| t.trim().is_empty())
        {
            if req.delivery == InputDeliveryMode::Background {
                return Err(RemoteEngineError::background_refusal(
                    "background_unavailable",
                    "window activation brings the target app to foreground; refusing delivery='background'",
                    Some("foreground"),
                ));
            }
            if let ActionTarget::Window { pid, window_id } = &req.target {
                let target_pid = *pid;
                let target_wid = *window_id;
                self.pid_lock
                    .run_serialized(target_pid, || async {
                        preemption.check()?;
                        self.focus_guard
                            .activate_window(target_pid, Some(target_wid))?;
                        if !crate::is_headless_test_env() {
                            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                        }
                        Ok::<(), RemoteEngineError>(())
                    })
                    .await?;
                return Ok(TargetedActionResult {
                    delivered_mode: InputDeliveryMode::Foreground,
                    action: action.clone(),
                    override_epoch,
                    element_token: None,
                    window_id: Some(target_wid),
                    pid: Some(target_pid),
                    focus_restored: false,
                    delivery_route: Some("foreground_activate".to_string()),
                    detail: format!(
                        "activated target application window (pid={target_pid}, window_id={target_wid})"
                    ),
                    committed: Some("committed".to_string()),
                    ..TargetedActionResult::default()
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
                        &action,
                        req.text.as_deref(),
                    )
                    .await;
            }

            match self
                .accessibility
                .perform_token_action(
                    sid,
                    token,
                    &action,
                    req.text.as_deref(),
                    &self.snapshot_store,
                    &self.pid_lock,
                    &self.focus_guard,
                )
                .await
            {
                Ok(outcome) => {
                    let target_bounds = self.resolve_window_bounds(
                        Some(sid),
                        outcome.record.pid,
                        outcome.record.window_id,
                    );
                    if let Some(bounds) = outcome.record.bounds {
                        let cx = bounds[0] + bounds[2] / 2;
                        let cy = bounds[1] + bounds[3] / 2;
                        self.record_agent_cursor_rich(
                            sid,
                            cx,
                            cy,
                            &action,
                            None,
                            "bg",
                            target_chip_override.unwrap_or("ax"),
                            Some(outcome.record.window_id),
                            target_bounds,
                        );
                    }
                    let committed = if matches!(action_low.as_str(), "set_value") {
                        Some(self.verify_set_value_readback(
                            sid,
                            outcome.record.pid,
                            outcome.record.window_id,
                            &outcome.record.ax_path,
                            req.text.as_deref().unwrap_or(""),
                        ))
                    } else {
                        Some("committed".to_string())
                    };
                    return Ok(TargetedActionResult {
                        delivered_mode: InputDeliveryMode::Background,
                        action: action.clone(),
                        override_epoch,
                        element_token: Some(outcome.record.token),
                        window_id: Some(outcome.record.window_id),
                        pid: Some(outcome.record.pid),
                        focus_restored: outcome.focus_outcome.restored_focus,
                        delivery_route: Some("ax_semantic_background".to_string()),
                        detail: format!(
                            "executed semantic action '{action}' on element '{}' (pid={}, window_id={})",
                            token, outcome.record.pid, outcome.record.window_id
                        ),
                        committed,
                        ..TargetedActionResult::default()
                    });
                }
                Err(
                    ax_err @ (RemoteEngineError::Unavailable(_)
                    | RemoteEngineError::Other(_)
                    | RemoteEngineError::NotFound(_)),
                ) => {
                    // Before giving up or escalating, try OS-native per-window background input
                    // at the element's center if the action is clickable/input and bounds exist.
                    if is_clickable_semantic_action(&action) && record.bounds.is_some() {
                        match self
                            .execute_background_element_fallback(
                                sid,
                                override_epoch,
                                &record.token,
                                record.pid,
                                record.window_id,
                                record.bounds,
                                &action,
                                req.text.as_deref(),
                            )
                            .await?
                        {
                            Ok(res) => return Ok(res),
                            Err(refusal) => {
                                if req.delivery == InputDeliveryMode::Auto
                                    && refusal.recommended_escalation.as_deref()
                                        == Some("foreground")
                                    && self.input.is_available()
                                {
                                    tracing::debug!(
                                        token,
                                        action,
                                        code = %refusal.code,
                                        reason = %refusal.reason,
                                        "AX and window-background fallback declined under Auto delivery; escalating to foreground with focus/cursor restore"
                                    );
                                    return self
                                        .execute_foreground_element_click(
                                            sid,
                                            override_epoch,
                                            &record.token,
                                            record.pid,
                                            record.window_id,
                                            record.bounds,
                                            &action,
                                            req.text.as_deref(),
                                        )
                                        .await;
                                }
                                return Err(refusal.into_engine_error());
                            }
                        }
                    }

                    if req.delivery == InputDeliveryMode::Background {
                        let reason = ax_err.to_string();
                        return Err(RemoteEngineError::background_refusal(
                            "background_unavailable",
                            format!(
                                "background semantic delivery is unavailable on this host ({}): {reason}",
                                current_display_server().as_str()
                            ),
                            Some("foreground"),
                        ));
                    }
                    return Err(ax_err);
                }
                Err(other) => return Err(other),
            }
        }

        // 3. Raw coordinate / keyboard / drag / scroll / hotkey path (no element_token).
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
                ActionTarget::Desktop { display_id } => {
                    self.validate_desktop_frame_id(sid, display_id, expected_frame)?;
                }
            }
        }

        let key_chip = req
            .key
            .as_deref()
            .filter(|k| !k.trim().is_empty())
            .map(|k| format_key_combo_chip(k, &req.modifiers));

        // Preserve Desktop-scope honesty invariant: raw actions targeting the whole Desktop
        // cannot be routed to a single background window and MUST refuse `Background`.
        if matches!(&req.target, ActionTarget::Desktop { .. }) {
            if req.delivery == InputDeliveryMode::Background {
                let display_server = current_display_server();
                return Err(RemoteEngineError::background_refusal(
                    "background_unavailable",
                    format!(
                        "desktop-scoped action '{action}' without a Window target or element_token requires foreground HID input on '{}' ({}); refusing delivery='background' to avoid silently stealing focus (target a specific Window {{ pid, window_id }}, use an element_token, or pass delivery='foreground'/'auto')",
                        std::env::consts::OS,
                        display_server.as_str()
                    ),
                    Some("foreground"),
                ));
            }
            let (_, _, origin_offset) =
                self.resolve_target_origin(req.session_id.as_deref(), &req.target);
            preemption.check()?;
            let (cursor_pos, detail) = self.dispatch_raw_hid_action(&req, origin_offset)?;
            if let Some(sid) = req.session_id.as_deref() {
                let (cx, cy) = cursor_pos.unwrap_or((origin_offset.0 + 40, origin_offset.1 + 40));
                self.record_agent_cursor_rich(
                    sid,
                    cx,
                    cy,
                    &action,
                    key_chip.clone(),
                    "fg",
                    "desktop",
                    None,
                    None,
                );
            }
            return Ok(TargetedActionResult {
                delivered_mode: InputDeliveryMode::Foreground,
                action: action.clone(),
                override_epoch,
                element_token: None,
                window_id: None,
                pid: None,
                focus_restored: false,
                delivery_route: Some("foreground_desktop_hid".to_string()),
                detail,
                ..TargetedActionResult::default()
            });
        }

        // ActionTarget::Window { pid, window_id }
        let ActionTarget::Window { pid, window_id } = &req.target else {
            unreachable!("Desktop variant handled above");
        };
        let target_pid = *pid;
        let target_wid = *window_id;
        let window_bounds = self.resolve_window_bounds(req.session_id.as_deref(), target_pid, target_wid);
        let origin_offset = window_bounds.map(|b| (b[0], b[1])).unwrap_or((0, 0));
        let window_center = window_bounds
            .map(|b| (b[0] + b[2] / 2, b[1] + b[3] / 2))
            .unwrap_or(origin_offset);

        // 3a. Background & Auto try true non-intrusive background delivery FIRST!
        if matches!(
            req.delivery,
            InputDeliveryMode::Background | InputDeliveryMode::Auto
        ) {
            // Step 1: PX->AX background promotion for click actions when coordinates are supplied.
            if is_px_to_ax_promotable_action(&action_low) {
                if let (Some(lx), Some(ly)) = (req.x, req.y) {
                    let screen_x = origin_offset.0.saturating_add(lx);
                    let screen_y = origin_offset.1.saturating_add(ly);
                    preemption.check()?;
                    if let Ok((true, focus_outcome)) = self
                        .accessibility
                        .hit_test_and_perform_background(
                            target_pid,
                            target_wid,
                            screen_x,
                            screen_y,
                            &action,
                            req.text.as_deref(),
                            &self.pid_lock,
                            &self.focus_guard,
                        )
                        .await
                    {
                        if let Some(sid) = req.session_id.as_deref() {
                            self.record_agent_cursor_rich(
                                sid,
                                screen_x,
                                screen_y,
                                &action,
                                None,
                                "bg",
                                target_chip_override.unwrap_or("ax"),
                                Some(target_wid),
                                window_bounds,
                            );
                        }
                        return Ok(TargetedActionResult {
                            delivered_mode: InputDeliveryMode::Background,
                            action: action.clone(),
                            override_epoch,
                            element_token: None,
                            window_id: Some(target_wid),
                            pid: Some(target_pid),
                            focus_restored: focus_outcome.restored_focus,
                            delivery_route: Some("ax_hit_test_background".to_string()),
                            detail: format!(
                                "promoted raw '{action}' at ({screen_x}, {screen_y}) to background semantic AX/UIA/AT-SPI execution (pid={target_pid}, window_id={target_wid})"
                            ),
                            ..TargetedActionResult::default()
                        });
                    }
                }
            }

            // Capture lightweight baseline frame hash before background mutation on live hosts
            // so silent background drops (e.g. Qt/WeChat/Electron/Canvas) can be detected cleanly.
            let is_mutating_bg = !matches!(
                action_low.as_str(),
                "move" | "hover" | "move_cursor" | "mouse_move"
            );
            let pre_hash = if !crate::is_headless_test_env() && is_mutating_bg {
                self.sample_window_damage(target_pid, target_wid, req.session_id.as_deref())
                    .map(|s| s.frame_hash)
            } else {
                None
            };

            // Step 2: OS-native single-window background input (SkyLight / PostMessageW+Pen / XSendEvent).
            let bg_req = WindowBackgroundRequest {
                pid: target_pid,
                window_id: target_wid,
                action: action.clone(),
                x: req.x,
                y: req.y,
                end_x: req.end_x,
                end_y: req.end_y,
                scroll_x: req.scroll_x,
                scroll_y: req.scroll_y,
                text: req.text.clone(),
                key: req.key.clone(),
                modifiers: req.modifiers.clone(),
                window_bounds,
            };

            let (bg_res, focus_outcome) = self
                .pid_lock
                .run_serialized(target_pid, || async {
                    self.focus_guard
                        .guard_async(target_pid, || async {
                            preemption.check()?;
                            Ok::<_, RemoteEngineError>(self.input.execute_window_background(&bg_req))
                        })
                        .await
                })
                .await;

            match bg_res? {
                Ok(outcome) => {
                    let mut effect = "confirmed".to_string();
                    let mut hint: Option<String> = None;
                    let mut next_call: Option<serde_json::Value> = None;

                    // Event-driven post-action damage settle on live hosts (prevents silent drops!).
                    if !crate::is_headless_test_env() && is_mutating_bg && pre_hash.is_some() {
                        let pacing = self.pacing_config();
                        let settle = wait_for_damage_settle(pre_hash, pacing, || {
                            self.sample_window_damage(
                                target_pid,
                                target_wid,
                                req.session_id.as_deref(),
                            )
                        })
                        .await;
                        if !settle.changed {
                            if req.delivery == InputDeliveryMode::Auto && self.input.is_available() {
                                tracing::debug!(
                                    pid = target_pid,
                                    window_id = target_wid,
                                    action = %action,
                                    "background window action produced zero visual delta under Auto delivery; escalating once to FocusGuard foreground with restore"
                                );
                                // Fall through to 3b FocusGuard-restored foreground delivery!
                                return self
                                    .execute_foreground_window_fallback(
                                        &req,
                                        target_pid,
                                        target_wid,
                                        origin_offset,
                                        window_bounds,
                                        window_center,
                                        key_chip,
                                        target_chip_override,
                                        override_epoch,
                                        "foreground_auto_escalated_after_noop",
                                        Some(
                                            "Background event produced no visual change; auto-escalated via FocusGuard foreground with focus+cursor restore."
                                                .to_string(),
                                        ),
                                    )
                                    .await;
                            } else {
                                effect = "suspected_noop".to_string();
                                hint = Some(format!(
                                    "Background '{action}' produced no visual change in window {target_wid}. Re-observe state or retry with delivery='foreground' (focus auto-restores)."
                                ));
                                next_call = Some(serde_json::json!({
                                    "tool": "computer_window_state",
                                    "arguments": {
                                        "pid": target_pid,
                                        "window_id": target_wid,
                                        "capture_mode": "som",
                                        "since": "latest"
                                    }
                                }));
                            }
                        }
                    }

                    if let Some(sid) = req.session_id.as_deref() {
                        let (cx, cy) = outcome.cursor_pos.unwrap_or(window_center);
                        self.record_agent_cursor_rich(
                            sid,
                            cx,
                            cy,
                            &action,
                            key_chip.clone(),
                            "bg",
                            target_chip_override.unwrap_or("px"),
                            Some(target_wid),
                            window_bounds,
                        );
                    }
                    return Ok(TargetedActionResult {
                        delivered_mode: InputDeliveryMode::Background,
                        action: action.clone(),
                        override_epoch,
                        element_token: None,
                        window_id: Some(target_wid),
                        pid: Some(target_pid),
                        focus_restored: focus_outcome.restored_focus || outcome.focus_restored,
                        delivery_route: Some(outcome.route),
                        detail: outcome.detail,
                        effect,
                        hint,
                        next_call,
                        ..TargetedActionResult::default()
                    });
                }
                Err(refusal) => {
                    let can_auto_escalate = req.delivery == InputDeliveryMode::Auto
                        && refusal.recommended_escalation.as_deref() == Some("foreground")
                        && self.input.is_available();
                    if !can_auto_escalate {
                        return Err(refusal.into_engine_error());
                    }
                    tracing::debug!(
                        pid = target_pid,
                        window_id = target_wid,
                        action,
                        code = %refusal.code,
                        reason = %refusal.reason,
                        "window background input declined with foreground recommendation under Auto delivery; escalating with guaranteed focus+cursor restore"
                    );
                }
            }
        }

        // 3b. Explicit Foreground (or Auto escalation after structured foreground recommendation):
        // ALWAYS restore prior foreground app/window AND prior cursor position immediately afterward!
        self.execute_foreground_window_fallback(
            &req,
            target_pid,
            target_wid,
            origin_offset,
            window_bounds,
            window_center,
            key_chip,
            target_chip_override,
            override_epoch,
            "foreground_hid_restored",
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_foreground_window_fallback(
        &self,
        req: &TargetedActionRequest,
        target_pid: u32,
        target_wid: u64,
        origin_offset: (i32, i32),
        window_bounds: Option<[i32; 4]>,
        window_center: (i32, i32),
        key_chip: Option<String>,
        target_chip_override: Option<&'static str>,
        override_epoch: u64,
        route: &'static str,
        hint: Option<String>,
    ) -> EngineResult<TargetedActionResult> {
        let preemption = self.control_hub.preemption_token();
        let (fg_res, focus_outcome) = self
            .pid_lock
            .run_serialized(target_pid, || async {
                self.focus_guard
                    .run_with_foreground_restore(target_pid, Some(target_wid), || async {
                        preemption.check()?;
                        self.dispatch_raw_hid_action(req, origin_offset)
                    })
                    .await
            })
            .await;

        let (cursor_pos, detail) = fg_res?;
        if let Some(sid) = req.session_id.as_deref() {
            let (cx, cy) = cursor_pos.unwrap_or(window_center);
            self.record_agent_cursor_rich(
                sid,
                cx,
                cy,
                req.action.trim(),
                key_chip,
                "fg",
                target_chip_override.unwrap_or("px"),
                Some(target_wid),
                window_bounds,
            );
        }

        Ok(TargetedActionResult {
            delivered_mode: InputDeliveryMode::Foreground,
            action: req.action.trim().to_string(),
            override_epoch,
            element_token: None,
            window_id: Some(target_wid),
            pid: Some(target_pid),
            focus_restored: focus_outcome.restored_focus,
            delivery_route: Some(route.to_string()),
            detail,
            hint,
            ..TargetedActionResult::default()
        })
    }

    fn verify_set_value_readback(
        &self,
        session_id: &str,
        pid: u32,
        window_id: u64,
        ax_path: &str,
        expected: &str,
    ) -> String {
        let Ok(fresh) = self.accessibility.capture_window_state(
            &format!("{session_id}__readback"),
            pid,
            Some(window_id),
            Some(8),
            &self.snapshot_store,
        ) else {
            return "unproven".to_string();
        };
        let found = self
            .snapshot_store
            .latest_snapshot_for_window(&format!("{session_id}__readback"), pid, window_id)
            .and_then(|snap| {
                snap.elements
                    .into_iter()
                    .find(|e| e.ax_path == ax_path)
                    .and_then(|e| e.value)
            });
        self.snapshot_store
            .clear_session(&format!("{session_id}__readback"));
        let _ = fresh;
        match found {
            Some(actual) if actual == expected => "committed".to_string(),
            Some(_) => "not_committed".to_string(),
            None => "unproven".to_string(),
        }
    }

    async fn execute_rich_cua_action(
        &self,
        req: &TargetedActionRequest,
        rich: RichCuaAction,
        sid: &str,
        override_epoch: u64,
    ) -> EngineResult<TargetedActionResult> {
        let (target_pid, target_wid) = match &req.target {
            ActionTarget::Window { pid, window_id } => (Some(*pid), Some(*window_id)),
            ActionTarget::Desktop { .. } => (None, None),
        };
        match rich {
            RichCuaAction::InvokeMenu { path } => {
                let pid = target_pid.ok_or_else(|| {
                    RemoteEngineError::InvalidArgument(
                        "InvokeMenu requires a Window target with pid".to_string(),
                    )
                })?;
                let out = cua_rich_actions::execute_invoke_menu(pid, target_wid, &path)?;
                Ok(TargetedActionResult {
                    delivered_mode: InputDeliveryMode::Background,
                    action: "invoke_menu".to_string(),
                    override_epoch,
                    pid: Some(pid),
                    window_id: target_wid,
                    delivery_route: Some(out.route),
                    detail: out.detail,
                    committed: out.committed,
                    hint: out.hint,
                    next_call: out.next_call,
                    ..TargetedActionResult::default()
                })
            }
            RichCuaAction::WindowManage {
                op,
                x,
                y,
                width,
                height,
            } => {
                let (Some(pid), Some(wid)) = (target_pid, target_wid) else {
                    return Err(RemoteEngineError::InvalidArgument(
                        "WindowManage requires a Window target with pid and window_id".to_string(),
                    ));
                };
                let out =
                    cua_rich_actions::execute_window_manage(pid, wid, &op, x, y, width, height)?;
                Ok(TargetedActionResult {
                    delivered_mode: InputDeliveryMode::Background,
                    action: format!("window_manage:{op}"),
                    override_epoch,
                    pid: Some(pid),
                    window_id: Some(wid),
                    delivery_route: Some(out.route),
                    detail: out.detail,
                    committed: out.committed,
                    hint: out.hint,
                    next_call: out.next_call,
                    ..TargetedActionResult::default()
                })
            }
            RichCuaAction::LaunchApp { target, args, urls } => {
                let out = cua_rich_actions::execute_launch_app(&target, &args, &urls)?;
                Ok(TargetedActionResult {
                    delivered_mode: InputDeliveryMode::Foreground,
                    action: "launch_app".to_string(),
                    override_epoch,
                    delivery_route: Some(out.route),
                    detail: out.detail,
                    committed: out.committed,
                    ..TargetedActionResult::default()
                })
            }
            RichCuaAction::KillApp { pid, bundle_id } => {
                let eff_pid = pid.or(target_pid);
                let out = cua_rich_actions::execute_kill_app(eff_pid, bundle_id.as_deref())?;
                Ok(TargetedActionResult {
                    delivered_mode: InputDeliveryMode::Background,
                    action: "kill_app".to_string(),
                    override_epoch,
                    pid: eff_pid,
                    delivery_route: Some(out.route),
                    detail: out.detail,
                    committed: out.committed,
                    ..TargetedActionResult::default()
                })
            }
            RichCuaAction::ClipboardRead { include_text } => {
                let out = cua_rich_actions::execute_clipboard_read(&self.clipboard, include_text)?;
                Ok(TargetedActionResult {
                    delivered_mode: InputDeliveryMode::Background,
                    action: "clipboard_read".to_string(),
                    override_epoch,
                    delivery_route: Some(out.route),
                    detail: out.detail,
                    committed: out.committed,
                    ..TargetedActionResult::default()
                })
            }
            RichCuaAction::ClipboardWrite {
                text,
                image_path,
                file_path,
            } => {
                let out = cua_rich_actions::execute_clipboard_write(
                    &self.clipboard,
                    text.as_deref(),
                    image_path.as_deref(),
                    file_path.as_deref(),
                )?;
                Ok(TargetedActionResult {
                    delivered_mode: InputDeliveryMode::Background,
                    action: "clipboard_write".to_string(),
                    override_epoch,
                    delivery_route: Some(out.route),
                    detail: out.detail,
                    committed: out.committed,
                    ..TargetedActionResult::default()
                })
            }
            RichCuaAction::MouseDown { x, y, button } => {
                let mut sub = req.clone();
                sub.rich_action = None;
                sub.action = match button.as_deref().map(str::trim) {
                    Some(b) if b.eq_ignore_ascii_case("right") => "right_click".to_string(),
                    _ => "mouse_down".to_string(),
                };
                sub.x = x.or(sub.x);
                sub.y = y.or(sub.y);
                Box::pin(self.execute_targeted_action_core(&sub)).await
            }
            RichCuaAction::MouseUp { x, y, button: _ } => {
                let mut sub = req.clone();
                sub.rich_action = None;
                sub.action = "mouse_up".to_string();
                sub.x = x.or(sub.x);
                sub.y = y.or(sub.y);
                Box::pin(self.execute_targeted_action_core(&sub)).await
            }
            RichCuaAction::ParallelMouseDrag { strokes } => {
                if strokes.is_empty() || strokes.len() > 8 {
                    return Err(RemoteEngineError::InvalidArgument(
                        "ParallelMouseDrag requires 1..=8 drag strokes".to_string(),
                    ));
                }
                let mut last_res = TargetedActionResult::default();
                for stroke in &strokes {
                    let mut sub = req.clone();
                    sub.rich_action = None;
                    sub.action = "drag".to_string();
                    sub.x = Some(stroke.from_x);
                    sub.y = Some(stroke.from_y);
                    sub.end_x = Some(stroke.to_x);
                    sub.end_y = Some(stroke.to_y);
                    sub.capture_id = None;
                    last_res = Box::pin(self.execute_targeted_action_core(&sub)).await?;
                }
                last_res.action = "parallel_mouse_drag".to_string();
                last_res.detail = format!("executed {} drag stroke(s)", strokes.len());
                Ok(last_res)
            }
            RichCuaAction::FocusAndType {
                x,
                y,
                text,
                replace,
                submit_enter,
            } => {
                // Apply one-use capture_id & coord_space scaling once up front to (x, y).
                let requested_space = CoordinateSpace::parse_opt(req.coord_space.as_deref())?;
                let consumed_geom = if let Some(cid) = req
                    .capture_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(
                        self.capture_scales
                            .consume_capture_id(sid, cid, &req.target)?,
                    )
                } else {
                    None
                };
                let mut mapped_x = x;
                let mut mapped_y = y;
                let effective_space = match (requested_space, consumed_geom.as_ref()) {
                    (Some(s), _) => Some(s),
                    (None, Some(geom))
                        if geom.image_width != geom.logical_width
                            || geom.image_height != geom.logical_height
                            || geom.crop_bounds.is_some() =>
                    {
                        Some(CoordinateSpace::Image)
                    }
                    _ => None,
                };
                if let Some(space) = effective_space {
                    if space != CoordinateSpace::Logical {
                        if let Some(geom) = consumed_geom
                            .clone()
                            .or_else(|| self.resolve_target_geometry_for_scaling(sid, &req.target))
                        {
                            let (lx, ly) = geom.map_to_logical(space, x, y);
                            mapped_x = lx;
                            mapped_y = ly;
                        }
                    }
                }
                if let Some(expected_frame) = req.expected_frame_id {
                    match &req.target {
                        ActionTarget::Window { window_id, .. } => {
                            self.snapshot_store
                                .validate_frame(sid, *window_id, expected_frame)?;
                        }
                        ActionTarget::Desktop { display_id } => {
                            self.validate_desktop_frame_id(sid, display_id, expected_frame)?;
                        }
                    }
                }

                let preemption = self.control_hub.preemption_token();
                let select_all_mod = if cfg!(target_os = "macos") {
                    "cmd"
                } else {
                    "ctrl"
                };

                match &req.target {
                    ActionTarget::Desktop { .. } => {
                        if req.delivery == InputDeliveryMode::Background {
                            return Err(RemoteEngineError::background_refusal(
                                "background_unavailable",
                                "desktop-scoped focus_and_type requires foreground HID delivery; target a specific Window or pass delivery='foreground'/'auto'",
                                Some("foreground"),
                            ));
                        }
                        let (_, _, origin) =
                            self.resolve_target_origin(Some(sid), &req.target);
                        let abs_x = origin.0.saturating_add(mapped_x);
                        let abs_y = origin.1.saturating_add(mapped_y);
                        preemption.check()?;
                        self.input.execute_mouse_action(&MouseActionParams {
                            action: "click".to_string(),
                            x: Some(abs_x),
                            y: Some(abs_y),
                            dx: None,
                            dy: None,
                            button: Some("left".to_string()),
                            clicks: Some(1),
                            scroll_x: None,
                            scroll_y: None,
                            relative: false,
                        })?;
                        if !crate::is_headless_test_env() {
                            tokio::time::sleep(std::time::Duration::from_millis(75)).await;
                        }
                        if replace {
                            preemption.check()?;
                            self.input.execute_keyboard_action(&KeyboardActionParams {
                                action: "hotkey".to_string(),
                                text: None,
                                key: Some("a".to_string()),
                                modifiers: vec![select_all_mod.to_string()],
                            })?;
                            if !crate::is_headless_test_env() {
                                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                            }
                        }
                        preemption.check()?;
                        self.input.execute_keyboard_action(&KeyboardActionParams {
                            action: "type".to_string(),
                            text: Some(text.clone()),
                            key: None,
                            modifiers: Vec::new(),
                        })?;
                        if !crate::is_headless_test_env() {
                            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                        }
                        if submit_enter {
                            preemption.check()?;
                            self.input.execute_keyboard_action(&KeyboardActionParams {
                                action: "press".to_string(),
                                text: None,
                                key: Some("return".to_string()),
                                modifiers: Vec::new(),
                            })?;
                            if !crate::is_headless_test_env() {
                                tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                            }
                        }
                        self.record_agent_cursor_rich(
                            sid,
                            abs_x,
                            abs_y,
                            "focus_and_type",
                            submit_enter.then(|| "↩".to_string()),
                            "fg",
                            "desktop",
                            None,
                            None,
                        );
                        Ok(TargetedActionResult {
                            delivered_mode: InputDeliveryMode::Foreground,
                            action: "focus_and_type".to_string(),
                            override_epoch,
                            delivery_route: Some("foreground_desktop_focus_and_type".to_string()),
                            detail: format!(
                                "clicked ({abs_x}, {abs_y}) and typed {} chars (replace={replace}, submit_enter={submit_enter})",
                                text.chars().count()
                            ),
                            ..TargetedActionResult::default()
                        })
                    }
                    ActionTarget::Window { pid, window_id } => {
                        let win_pid = *pid;
                        let win_id = *window_id;
                        let window_bounds =
                            self.resolve_window_bounds(Some(sid), win_pid, win_id);
                        let origin = window_bounds.map(|b| (b[0], b[1])).unwrap_or((0, 0));
                        let abs_x = origin.0.saturating_add(mapped_x);
                        let abs_y = origin.1.saturating_add(mapped_y);

                        #[cfg(target_os = "macos")]
                        let macos_requires_fg_kb = !crate::is_headless_test_env()
                            && crate::input::macos_bg::is_foreground_keyboard_required_pid(win_pid);
                        #[cfg(not(target_os = "macos"))]
                        let macos_requires_fg_kb = false;

                        let try_background = matches!(
                            req.delivery,
                            InputDeliveryMode::Background | InputDeliveryMode::Auto
                        ) && !(req.delivery == InputDeliveryMode::Auto
                            && (crate::input_pacing::needs_clipboard_paste(&text)
                                || macos_requires_fg_kb));

                        if try_background {
                            let pre_hash = if !crate::is_headless_test_env() {
                                self.sample_window_damage(win_pid, win_id, Some(sid))
                                    .map(|s| s.frame_hash)
                            } else {
                                None
                            };
                            let text_bg = text.clone();
                            let (bg_res, focus_outcome) = self
                                .pid_lock
                                .run_serialized(win_pid, || async {
                                    self.focus_guard
                                        .guard_async(win_pid, || async {
                                            preemption.check()?;
                                            let click_out = match self.input.execute_window_background(
                                                &WindowBackgroundRequest {
                                                    pid: win_pid,
                                                    window_id: win_id,
                                                    action: "click".to_string(),
                                                    x: Some(mapped_x),
                                                    y: Some(mapped_y),
                                                    window_bounds,
                                                    ..Default::default()
                                                },
                                            ) {
                                                Ok(o) => o,
                                                Err(refusal) => return Ok(Err(refusal)),
                                            };
                                            let mut restored = click_out.focus_restored;
                                            if !crate::is_headless_test_env() {
                                                tokio::time::sleep(
                                                    std::time::Duration::from_millis(55),
                                                )
                                                .await;
                                            }
                                            if replace {
                                                preemption.check()?;
                                                match self.input.execute_window_background(
                                                    &WindowBackgroundRequest {
                                                        pid: win_pid,
                                                        window_id: win_id,
                                                        action: "hotkey".to_string(),
                                                        key: Some("a".to_string()),
                                                        modifiers: vec![select_all_mod.to_string()],
                                                        window_bounds,
                                                        ..Default::default()
                                                    },
                                                ) {
                                                    Ok(o) => restored |= o.focus_restored,
                                                    Err(refusal) => return Ok(Err(refusal)),
                                                }
                                                if !crate::is_headless_test_env() {
                                                    tokio::time::sleep(
                                                        std::time::Duration::from_millis(25),
                                                    )
                                                    .await;
                                                }
                                            }
                                            preemption.check()?;
                                            let type_out = match self.input.execute_window_background(
                                                &WindowBackgroundRequest {
                                                    pid: win_pid,
                                                    window_id: win_id,
                                                    action: "type".to_string(),
                                                    text: Some(text_bg.clone()),
                                                    window_bounds,
                                                    ..Default::default()
                                                },
                                            ) {
                                                Ok(o) => o,
                                                Err(refusal) => return Ok(Err(refusal)),
                                            };
                                            restored |= type_out.focus_restored;
                                            if submit_enter {
                                                if !crate::is_headless_test_env() {
                                                    tokio::time::sleep(
                                                        std::time::Duration::from_millis(35),
                                                    )
                                                    .await;
                                                }
                                                preemption.check()?;
                                                match self.input.execute_window_background(
                                                    &WindowBackgroundRequest {
                                                        pid: win_pid,
                                                        window_id: win_id,
                                                        action: "key".to_string(),
                                                        key: Some("return".to_string()),
                                                        window_bounds,
                                                        ..Default::default()
                                                    },
                                                ) {
                                                    Ok(o) => restored |= o.focus_restored,
                                                    Err(refusal) => return Ok(Err(refusal)),
                                                }
                                            }
                                            Ok::<_, RemoteEngineError>(Ok((type_out.route, restored)))
                                        })
                                        .await
                                })
                                .await;

                            match bg_res? {
                                Ok((route, bg_restored)) => {
                                    let mut escalate_fg = false;
                                    let mut effect = "confirmed".to_string();
                                    let mut hint = None;
                                    if !crate::is_headless_test_env() && pre_hash.is_some() {
                                        let settle = wait_for_damage_settle(
                                            pre_hash,
                                            self.pacing_config(),
                                            || self.sample_window_damage(win_pid, win_id, Some(sid)),
                                        )
                                        .await;
                                        if !settle.changed {
                                            if req.delivery == InputDeliveryMode::Auto
                                                && self.input.is_available()
                                            {
                                                escalate_fg = true;
                                            } else {
                                                effect = "suspected_noop".to_string();
                                                hint = Some(format!(
                                                    "Background focus_and_type produced no visual change in window {win_id}; retry with delivery='foreground'."
                                                ));
                                            }
                                        }
                                    }
                                    if !escalate_fg {
                                        self.record_agent_cursor_rich(
                                            sid,
                                            abs_x,
                                            abs_y,
                                            "focus_and_type",
                                            submit_enter.then(|| "↩".to_string()),
                                            "bg",
                                            "px",
                                            Some(win_id),
                                            window_bounds,
                                        );
                                        return Ok(TargetedActionResult {
                                            delivered_mode: InputDeliveryMode::Background,
                                            action: "focus_and_type".to_string(),
                                            override_epoch,
                                            window_id: Some(win_id),
                                            pid: Some(win_pid),
                                            focus_restored: focus_outcome.restored_focus
                                                || bg_restored,
                                            delivery_route: Some(route),
                                            detail: format!(
                                                "clicked ({mapped_x}, {mapped_y}) and typed {} chars in background (replace={replace}, submit_enter={submit_enter})",
                                                text.chars().count()
                                            ),
                                            effect,
                                            hint,
                                            ..TargetedActionResult::default()
                                        });
                                    }
                                }
                                Err(refusal) => {
                                    let can_auto_escalate = req.delivery == InputDeliveryMode::Auto
                                        && refusal.recommended_escalation.as_deref()
                                            == Some("foreground")
                                        && self.input.is_available();
                                    if !can_auto_escalate {
                                        return Err(refusal.into_engine_error());
                                    }
                                    tracing::debug!(
                                        pid = win_pid,
                                        window_id = win_id,
                                        code = %refusal.code,
                                        reason = %refusal.reason,
                                        "background focus_and_type declined under Auto delivery; escalating atomically to foreground with single focus+cursor restore"
                                    );
                                }
                            }
                        }

                        // Atomic Foreground pass: keep target frontmost across click -> [Cmd+A] ->
                        // type -> [Return] and restore prior app/cursor ONCE at the end.
                        let text_fg = text.clone();
                        let (fg_res, focus_outcome) = self
                            .pid_lock
                            .run_serialized(win_pid, || async {
                                self.focus_guard
                                    .run_with_foreground_restore(win_pid, Some(win_id), || async {
                                        preemption.check()?;
                                        self.input.execute_mouse_action(&MouseActionParams {
                                            action: "click".to_string(),
                                            x: Some(abs_x),
                                            y: Some(abs_y),
                                            dx: None,
                                            dy: None,
                                            button: Some("left".to_string()),
                                            clicks: Some(1),
                                            scroll_x: None,
                                            scroll_y: None,
                                            relative: false,
                                        })?;
                                        if !crate::is_headless_test_env() {
                                            tokio::time::sleep(std::time::Duration::from_millis(75))
                                                .await;
                                        }
                                        if replace {
                                            preemption.check()?;
                                            self.input.execute_keyboard_action(
                                                &KeyboardActionParams {
                                                    action: "hotkey".to_string(),
                                                    text: None,
                                                    key: Some("a".to_string()),
                                                    modifiers: vec![select_all_mod.to_string()],
                                                },
                                            )?;
                                            if !crate::is_headless_test_env() {
                                                tokio::time::sleep(
                                                    std::time::Duration::from_millis(25),
                                                )
                                                .await;
                                            }
                                        }
                                        preemption.check()?;
                                        self.input.execute_keyboard_action(
                                            &KeyboardActionParams {
                                                action: "type".to_string(),
                                                text: Some(text_fg.clone()),
                                                key: None,
                                                modifiers: Vec::new(),
                                            },
                                        )?;
                                        if !crate::is_headless_test_env() {
                                            tokio::time::sleep(std::time::Duration::from_millis(40))
                                                .await;
                                        }
                                        if submit_enter {
                                            preemption.check()?;
                                            self.input.execute_keyboard_action(
                                                &KeyboardActionParams {
                                                    action: "press".to_string(),
                                                    text: None,
                                                    key: Some("return".to_string()),
                                                    modifiers: Vec::new(),
                                                },
                                            )?;
                                            if !crate::is_headless_test_env() {
                                                tokio::time::sleep(
                                                    std::time::Duration::from_millis(40),
                                                )
                                                .await;
                                            }
                                        }
                                        Ok::<(), RemoteEngineError>(())
                                    })
                                    .await
                            })
                            .await;
                        fg_res?;

                        self.record_agent_cursor_rich(
                            sid,
                            abs_x,
                            abs_y,
                            "focus_and_type",
                            submit_enter.then(|| "↩".to_string()),
                            "fg",
                            "px",
                            Some(win_id),
                            window_bounds,
                        );

                        Ok(TargetedActionResult {
                            delivered_mode: InputDeliveryMode::Foreground,
                            action: "focus_and_type".to_string(),
                            override_epoch,
                            window_id: Some(win_id),
                            pid: Some(win_pid),
                            focus_restored: focus_outcome.restored_focus,
                            delivery_route: Some("foreground_focus_and_type_atomic".to_string()),
                            detail: format!(
                                "clicked ({mapped_x}, {mapped_y}) and typed {} chars atomically in foreground (replace={replace}, submit_enter={submit_enter})",
                                text.chars().count()
                            ),
                            ..TargetedActionResult::default()
                        })
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_background_element_fallback(
        &self,
        session_id: &str,
        override_epoch: u64,
        token: &str,
        pid: u32,
        window_id: u64,
        bounds: Option<[i32; 4]>,
        action: &str,
        text: Option<&str>,
    ) -> EngineResult<Result<TargetedActionResult, BackgroundRefusal>> {
        let Some([bx, by, bw, bh]) = bounds else {
            return Ok(Err(BackgroundRefusal::new(
                "background_unavailable",
                format!("element '{token}' has no screen bounds for background window fallback"),
                Some("foreground"),
            )));
        };
        let abs_cx = bx + bw / 2;
        let abs_cy = by + bh / 2;
        let window_bounds = self.resolve_window_bounds(Some(session_id), pid, window_id);
        let origin = window_bounds.map(|b| (b[0], b[1])).unwrap_or((0, 0));
        let local_x = abs_cx.saturating_sub(origin.0);
        let local_y = abs_cy.saturating_sub(origin.1);
        let action_low = action.trim().to_ascii_lowercase();
        let text_owned = text.map(ToString::to_string);
        let preemption = self.control_hub.preemption_token();

        let click_action = match action_low.as_str() {
            "right_click" => "right_click",
            "double_click" => "double_click",
            _ => "click",
        };
        let click_req = WindowBackgroundRequest {
            pid,
            window_id,
            action: click_action.to_string(),
            x: Some(local_x),
            y: Some(local_y),
            window_bounds,
            ..Default::default()
        };

        let (exec_res, focus_outcome) = self
            .pid_lock
            .run_serialized(pid, || async {
                self.focus_guard
                    .guard_async(pid, || async {
                        preemption.check()?;
                        let mut outcome = match self.input.execute_window_background(&click_req) {
                            Ok(o) => o,
                            Err(refusal) => return Ok(Err(refusal)),
                        };
                        if matches!(action_low.as_str(), "set_value" | "type" | "type_string") {
                            if let Some(ref txt) = text_owned {
                                preemption.check()?;
                                let type_req = WindowBackgroundRequest {
                                    pid,
                                    window_id,
                                    action: "type".to_string(),
                                    text: Some(txt.clone()),
                                    window_bounds,
                                    ..Default::default()
                                };
                                match self.input.execute_window_background(&type_req) {
                                    Ok(type_out) => {
                                        outcome.focus_restored |= type_out.focus_restored;
                                        outcome.detail = format!(
                                            "{}; {}",
                                            outcome.detail, type_out.detail
                                        );
                                    }
                                    Err(refusal) => return Ok(Err(refusal)),
                                }
                            }
                        }
                        Ok::<_, RemoteEngineError>(Ok(outcome))
                    })
                    .await
            })
            .await;

        let outcome = match exec_res? {
            Ok(o) => o,
            Err(refusal) => return Ok(Err(refusal)),
        };

        self.record_agent_cursor_rich(
            session_id,
            abs_cx,
            abs_cy,
            action,
            None,
            "bg",
            "ax",
            Some(window_id),
            window_bounds,
        );
        Ok(Ok(TargetedActionResult {
            delivered_mode: InputDeliveryMode::Background,
            action: action.to_string(),
            override_epoch,
            element_token: Some(token.to_string()),
            window_id: Some(window_id),
            pid: Some(pid),
            focus_restored: focus_outcome.restored_focus || outcome.focus_restored,
            delivery_route: Some(outcome.route),
            detail: format!(
                "executed background element fallback '{action}' at ({abs_cx}, {abs_cy}) for '{token}': {}",
                outcome.detail
            ),
            ..TargetedActionResult::default()
        }))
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
        let window_bounds = self.resolve_window_bounds(Some(session_id), pid, window_id);
        let preemption = self.control_hub.preemption_token();
        let action_low = action.trim().to_ascii_lowercase();
        let text_owned = text.map(ToString::to_string);

        let (res, focus_outcome) = self
            .pid_lock
            .run_serialized(pid, || async {
                self.focus_guard
                    .run_with_foreground_restore(pid, Some(window_id), || async {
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
                    .await
            })
            .await;

        res?;
        self.record_agent_cursor_rich(
            session_id,
            cx,
            cy,
            action,
            None,
            "fg",
            "ax",
            Some(window_id),
            window_bounds,
        );
        Ok(TargetedActionResult {
            delivered_mode: InputDeliveryMode::Foreground,
            action: action.to_string(),
            override_epoch,
            element_token: Some(token.to_string()),
            window_id: Some(window_id),
            pid: Some(pid),
            focus_restored: focus_outcome.restored_focus,
            delivery_route: Some("foreground_element_hid_restored".to_string()),
            detail: format!(
                "executed foreground element action '{action}' at ({cx}, {cy}) for '{token}'"
            ),
            ..TargetedActionResult::default()
        })
    }

    fn resolve_window_bounds(
        &self,
        session_id: Option<&str>,
        pid: u32,
        window_id: u64,
    ) -> Option<[i32; 4]> {
        session_id
            .and_then(|sid| {
                self.snapshot_store
                    .latest_snapshot_for_window(sid, pid, window_id)
                    .map(|s| s.bounds)
            })
            .or_else(|| {
                self.accessibility
                    .list_windows(Some(pid))
                    .ok()
                    .and_then(|wins| {
                        wins.into_iter()
                            .find(|w| w.window_id == window_id)
                            .map(|w| w.bounds)
                    })
            })
    }

    fn resolve_target_origin(
        &self,
        session_id: Option<&str>,
        target: &ActionTarget,
    ) -> (Option<u32>, Option<u64>, (i32, i32)) {
        match target {
            ActionTarget::Window { pid, window_id } => {
                let bounds = self
                    .resolve_window_bounds(session_id, *pid, *window_id)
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
        let abs_end_x = req.end_x.map(|x| origin.0.saturating_add(x));
        let abs_end_y = req.end_y.map(|y| origin.1.saturating_add(y));

        match act.as_str() {
            "drag" if abs_x.is_some() && abs_y.is_some() && abs_end_x.is_some() && abs_end_y.is_some() => {
                let (sx, sy) = (abs_x.unwrap(), abs_y.unwrap());
                let (ex, ey) = (abs_end_x.unwrap(), abs_end_y.unwrap());
                self.input.execute_mouse_action(&MouseActionParams {
                    action: "down".to_string(),
                    x: Some(sx),
                    y: Some(sy),
                    dx: None,
                    dy: None,
                    button: Some("left".to_string()),
                    clicks: Some(1),
                    scroll_x: None,
                    scroll_y: None,
                    relative: false,
                })?;
                self.input.execute_mouse_action(&MouseActionParams {
                    action: "drag".to_string(),
                    x: Some(ex),
                    y: Some(ey),
                    dx: Some(ex.saturating_sub(sx)),
                    dy: Some(ey.saturating_sub(sy)),
                    button: Some("left".to_string()),
                    clicks: Some(1),
                    scroll_x: None,
                    scroll_y: None,
                    relative: false,
                })?;
                self.input.execute_mouse_action(&MouseActionParams {
                    action: "up".to_string(),
                    x: Some(ex),
                    y: Some(ey),
                    dx: None,
                    dy: None,
                    button: Some("left".to_string()),
                    clicks: Some(1),
                    scroll_x: None,
                    scroll_y: None,
                    relative: false,
                })?;
                Ok((
                    Some((ex, ey)),
                    format!("executed foreground drag from ({sx}, {sy}) to ({ex}, {ey})"),
                ))
            }
            "click" | "left_click" | "right_click" | "middle_click" | "double_click" | "move"
            | "hover" | "move_cursor" | "mouse_move" | "down" | "mouse_down" | "up" | "mouse_up"
            | "drag" | "scroll" | "scroll_wheel" => {
                let is_scroll = act == "scroll" || act == "scroll_wheel";
                let button = match act.as_str() {
                    "right_click" => Some("right".to_string()),
                    "middle_click" => Some("middle".to_string()),
                    _ => Some("left".to_string()),
                };
                let mouse_act = match act.as_str() {
                    "move_cursor" | "hover" => "move",
                    "left_click" => "click",
                    other => other,
                };
                let (scroll_x, scroll_y, move_x, move_y) = if is_scroll {
                    if req.scroll_x.is_some() || req.scroll_y.is_some() {
                        (req.scroll_x, req.scroll_y, abs_x, abs_y)
                    } else {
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

    #[allow(clippy::too_many_arguments)]
    fn record_agent_cursor_rich(
        &self,
        session_id: &str,
        x: i32,
        y: i32,
        action: &str,
        key_combo_chip: Option<String>,
        delivery_chip: &str,
        target_chip: &str,
        target_window_id: Option<u64>,
        target_window_bounds: Option<[i32; 4]>,
    ) {
        // Fix single-window PiP + Retina cursor pin bug: when operating on a bounded window,
        // normalize (nx, ny) into that window's logical coordinate space so single-window PiP
        // overlays plot the pointer at the exact UI target; for Desktop targets, normalize
        // against the primary display's logical dimensions (NOT 2x physical pixels).
        let (nx, ny) = if let Some([bx, by, bw, bh]) = target_window_bounds
            .filter(|b| b[2] > 0 && b[3] > 0)
        {
            (
                ((x - bx) as f32 / bw as f32).clamp(0.0, 1.0),
                ((y - by) as f32 / bh as f32).clamp(0.0, 1.0),
            )
        } else {
            let (lw, lh) = self
                .capture
                .list_displays()
                .ok()
                .and_then(|list| {
                    list.iter()
                        .find(|d| d.is_primary)
                        .or_else(|| list.first())
                        .map(effective_logical_dimensions)
                })
                .map(|(w, h)| (w.max(1), h.max(1)))
                .unwrap_or((1920, 1080));
            (
                (x as f32 / lw as f32).clamp(0.0, 1.0),
                (y as f32 / lh as f32).clamp(0.0, 1.0),
            )
        };

        let session_opt = self.control_hub.get_session(session_id);
        let is_human = session_id.starts_with("cua-float-human-")
            || session_opt.as_ref().is_some_and(|s| {
                matches!(
                    s.controller_kind,
                    RemoteControllerKind::OwnDevice | RemoteControllerKind::AssistGuest
                ) || s
                    .controller_id
                    .starts_with(LOCAL_HUMAN_TAKEOVER_CONTROLLER_PREFIX)
                    || s.controller_id.starts_with("desktop-chat-")
                    || s.session_id.starts_with("cua-float-human-")
            });

        let label = session_opt
            .map(|s| s.controller_name)
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| {
                if is_human {
                    "Human".to_string()
                } else {
                    "AI Agent".to_string()
                }
            });

        let cursor_shape = infer_cursor_shape_for_action(action);
        let motion_style = self.cursor_overlay.config().style.to_motion_style();

        if !is_human {
            self.cursor_overlay
                .set_active_target_window(target_window_id);
        }

        let _ = self.presence.update(AgentCursorPresenceDto {
            session_id: session_id.to_string(),
            label,
            x,
            y,
            nx,
            ny,
            shape: cursor_shape.as_str().to_string(),
            badge: Some(if is_human { "Human" } else { "AI" }.to_string()),
            active_action: Some(action.to_string()),
            is_human,
            updated_at_ms: chrono::Utc::now().timestamp_millis(),
            cursor_shape: Some(cursor_shape),
            motion_style: Some(motion_style),
            key_combo_chip,
            delivery_chip: Some(delivery_chip.to_string()),
            target_chip: Some(target_chip.to_string()),
            target_window_bounds,
        });
    }
}

fn infer_cursor_shape_for_action(action: &str) -> CursorShape {
    match action.trim().to_ascii_lowercase().as_str() {
        "click" | "left_click" | "right_click" | "middle_click" | "double_click" | "press"
        | "invoke_menu" => CursorShape::Pointer,
        "type" | "type_string" | "text" | "set_value" | "focus_and_type" => CursorShape::IBeam,
        "drag" | "parallel_mouse_drag" | "down" | "mouse_down" => CursorShape::Grabbing,
        "up" | "mouse_up" => CursorShape::Grab,
        "scroll" | "scroll_wheel" => CursorShape::Move,
        act if act.starts_with("window_manage") => CursorShape::ResizeNwse,
        _ => CursorShape::Arrow,
    }
}

fn is_clickable_semantic_action(action: &str) -> bool {
    matches!(
        action.trim().to_ascii_lowercase().as_str(),
        "press"
            | "click"
            | "left_click"
            | "right_click"
            | "double_click"
            | "select"
            | "pick"
            | "focus"
            | "set_value"
            | "type"
    )
}

fn is_px_to_ax_promotable_action(action_low: &str) -> bool {
    matches!(action_low, "click" | "left_click" | "right_click")
}

fn format_action_target_summary(
    req: &TargetedActionRequest,
    res: &TargetedActionResult,
) -> String {
    if let Some(ref token) = res.element_token {
        return match (res.pid, res.window_id) {
            (Some(pid), Some(wid)) => format!("element:{token} (pid={pid}, window={wid})"),
            _ => format!("element:{token}"),
        };
    }
    match &req.target {
        ActionTarget::Window { pid, window_id } => format!("window(pid={pid}, id={window_id})"),
        ActionTarget::Desktop { display_id } => format!("desktop({display_id})"),
    }
}

#[cfg(test)]
mod parity_tests {
    use super::*;
    use crate::accessibility::reset_headless_fixture_state;
    use gpui_telegram_proto::remote_control_contracts::{
        RemoteControlMode, RemoteControllerKind, RemoteSessionDto,
    };

    fn acquire_test_lease(runtime: &FabushiCuaRuntime, sid: &str) {
        runtime
            .control_hub()
            .acquire_exclusive_lease(
                RemoteSessionDto {
                    session_id: sid.to_string(),
                    controller_kind: RemoteControllerKind::AiMcp,
                    controller_name: "Test Agent".to_string(),
                    controller_platform: "test".to_string(),
                    controller_id: format!("bot:{sid}"),
                    target_node_id: "local".to_string(),
                    target_device_id: "dev-1".to_string(),
                    mode: RemoteControlMode::AiControl,
                    ..Default::default()
                },
                false,
            )
            .expect("acquire lease");
    }

    #[tokio::test]
    async fn default_window_state_uses_som_populates_capture_id_markdown_and_since_diff() {
        reset_headless_fixture_state();
        let runtime = FabushiCuaRuntime::headless();
        let win = runtime.list_windows(None).expect("list windows")[0].clone();

        // capture_mode: None defaults to SoM (screenshot + AX + capture_id + markdown).
        let snap1 = runtime
            .get_window_state(&WindowStateRequest {
                session_id: "parity-s1".to_string(),
                pid: win.pid,
                window_id: Some(win.window_id),
                ..Default::default()
            })
            .expect("default SoM snapshot");
        assert!(snap1.frame_data_url.is_some());
        assert!(snap1.capture_id.as_deref().is_some_and(|c| c.starts_with("cap_")));
        assert!(snap1.image_width.is_some());
        assert!(snap1.image_height.is_some());
        assert!(snap1.tree_markdown.is_some());
        assert!(snap1.som_marks_count > 0);
        assert!(snap1.som_legend.is_some());

        // Incremental `since: "latest"` + `tree_format: "markdown"` omits heavy JSON tree & emits diff.
        let snap2 = runtime
            .get_window_state(&WindowStateRequest {
                session_id: "parity-s1".to_string(),
                pid: win.pid,
                window_id: Some(win.window_id),
                since: Some("latest".to_string()),
                tree_format: Some("markdown".to_string()),
                ..Default::default()
            })
            .expect("incremental diff snapshot");
        assert!(snap2.tree.is_none());
        assert!(snap2.tree_markdown.is_some());
        assert!(snap2.ax_diff_markdown.as_deref().is_some_and(|d| d.contains("no change since")));

        // `som_id: Some(1)` resolves and executes directly!
        acquire_test_lease(&runtime, "parity-s1");
        let som_res = runtime
            .execute_targeted_action(&TargetedActionRequest {
                session_id: Some("parity-s1".to_string()),
                target: ActionTarget::Window {
                    pid: win.pid,
                    window_id: win.window_id,
                },
                delivery: InputDeliveryMode::Auto,
                action: "click".to_string(),
                som_id: Some(1),
                include_post_screenshot: Some(true),
                ..Default::default()
            })
            .await
            .expect("som_id click succeeds");
        assert!(som_res.post_frame_data_url.is_some());
        assert!(som_res.post_capture_id.is_some());

        // One-use capture_id succeeds once and rejects reuse.
        let cap_id = snap2.capture_id.clone().expect("capture_id present");
        let first = runtime
            .execute_targeted_action(&TargetedActionRequest {
                session_id: Some("parity-s1".to_string()),
                target: ActionTarget::Window {
                    pid: win.pid,
                    window_id: win.window_id,
                },
                delivery: InputDeliveryMode::Foreground,
                action: "click".to_string(),
                x: Some(500),
                y: Some(500),
                capture_id: Some(cap_id.clone()),
                coord_space: Some("normalized_1000".to_string()),
                ..Default::default()
            })
            .await;
        assert!(first.is_ok());

        let reuse = runtime
            .execute_targeted_action(&TargetedActionRequest {
                session_id: Some("parity-s1".to_string()),
                target: ActionTarget::Window {
                    pid: win.pid,
                    window_id: win.window_id,
                },
                delivery: InputDeliveryMode::Foreground,
                action: "click".to_string(),
                x: Some(500),
                y: Some(500),
                capture_id: Some(cap_id),
                ..Default::default()
            })
            .await;
        assert_eq!(reuse.unwrap_err().refusal_code(), Some("capture_expired"));
    }

    #[tokio::test]
    async fn rich_actions_focus_and_type_clipboard_and_menu_work_end_to_end() {
        reset_headless_fixture_state();
        let runtime = FabushiCuaRuntime::headless();
        let win = runtime.list_windows(None).expect("list windows")[0].clone();
        acquire_test_lease(&runtime, "rich-s1");

        let clip_w = runtime
            .execute_targeted_action(&TargetedActionRequest {
                session_id: Some("rich-s1".to_string()),
                target: ActionTarget::Window {
                    pid: win.pid,
                    window_id: win.window_id,
                },
                action: "clipboard_write".to_string(),
                rich_action: Some(RichCuaAction::ClipboardWrite {
                    text: Some("你好 Fabushi".to_string()),
                    image_path: None,
                    file_path: None,
                }),
                ..Default::default()
            })
            .await
            .expect("clipboard_write");
        assert_eq!(clip_w.committed.as_deref(), Some("committed"));

        let clip_r = runtime
            .execute_targeted_action(&TargetedActionRequest {
                session_id: Some("rich-s1".to_string()),
                target: ActionTarget::Window {
                    pid: win.pid,
                    window_id: win.window_id,
                },
                action: "clipboard_read".to_string(),
                rich_action: Some(RichCuaAction::ClipboardRead { include_text: true }),
                ..Default::default()
            })
            .await
            .expect("clipboard_read");
        assert!(clip_r.detail.contains("你好 Fabushi"));

        let menu_res = runtime
            .execute_targeted_action(&TargetedActionRequest {
                session_id: Some("rich-s1".to_string()),
                target: ActionTarget::Window {
                    pid: win.pid,
                    window_id: win.window_id,
                },
                action: "invoke_menu".to_string(),
                rich_action: Some(RichCuaAction::InvokeMenu {
                    path: vec!["File".to_string(), "Save".to_string()],
                }),
                ..Default::default()
            })
            .await
            .expect("invoke_menu");
        assert_eq!(menu_res.committed.as_deref(), Some("committed"));

        let ft_res = runtime
            .execute_targeted_action(&TargetedActionRequest {
                session_id: Some("rich-s1".to_string()),
                target: ActionTarget::Window {
                    pid: win.pid,
                    window_id: win.window_id,
                },
                delivery: InputDeliveryMode::Foreground,
                action: "focus_and_type".to_string(),
                rich_action: Some(RichCuaAction::FocusAndType {
                    x: 120,
                    y: 80,
                    text: "给 Muse 打个招呼".to_string(),
                    replace: true,
                    submit_enter: true,
                }),
                ..Default::default()
            })
            .await
            .expect("focus_and_type");
        assert_eq!(ft_res.action, "focus_and_type");

        let presence = runtime.list_presence();
        let entry = presence
            .iter()
            .find(|p| p.session_id == "rich-s1")
            .expect("agent cursor presence recorded");
        assert_eq!(entry.cursor_shape, Some(CursorShape::IBeam));
        assert_eq!(entry.key_combo_chip.as_deref(), Some("↩"));
    }

    #[tokio::test]
    async fn cua_runtime_desktop_frame_drift_human_arbiter_and_draw_overlay() {
        reset_headless_fixture_state();
        let runtime = FabushiCuaRuntime::headless();
        acquire_test_lease(&runtime, "hardening-s1");

        // 1. Desktop expected_frame_id succeeds on match and fails with FrameMismatch on drift.
        let frame_1 = runtime.record_desktop_frame_id("hardening-s1", "primary");
        let ok_res = runtime
            .execute_targeted_action(&TargetedActionRequest {
                session_id: Some("hardening-s1".to_string()),
                target: ActionTarget::Desktop {
                    display_id: "primary".to_string(),
                },
                delivery: InputDeliveryMode::Foreground,
                action: "click".to_string(),
                x: Some(200),
                y: Some(150),
                expected_frame_id: Some(frame_1),
                ..Default::default()
            })
            .await
            .expect("matching desktop expected_frame_id succeeds");
        assert_eq!(ok_res.action, "click");

        let _frame_2 = runtime.record_desktop_frame_id("hardening-s1", "primary");
        let drift_err = runtime
            .execute_targeted_action(&TargetedActionRequest {
                session_id: Some("hardening-s1".to_string()),
                target: ActionTarget::Desktop {
                    display_id: "primary".to_string(),
                },
                delivery: InputDeliveryMode::Foreground,
                action: "click".to_string(),
                x: Some(200),
                y: Some(150),
                expected_frame_id: Some(frame_1),
                ..Default::default()
            })
            .await
            .expect_err("drifted desktop expected_frame_id must fail");
        assert!(matches!(drift_err, RemoteEngineError::FrameMismatch { .. }));

        // 2. Native draw overlay sync & single-Escape clear.
        let prim = NativeDrawPrimitive::new(
            "guide-1",
            crate::draw_overlay_bridge::NativeDrawKind::Box,
            [50, 60, 140, 44],
        );
        let snap = runtime.apply_draw_primitives(vec![prim]).unwrap();
        assert_eq!(snap.primitives.len(), 1);
        assert_eq!(
            runtime.handle_human_input_event_at(HumanInputEvent::Escape, None, 1_000),
            ArbiterDecision::ClearOverlayAndSpeech
        );
        assert!(runtime.draw_overlay().snapshot().primitives.is_empty());

        // 3. Human click in Drive mode yields immediately, releases held inputs, and bumps epoch.
        runtime.input_arbiter().set_mode(ArbiterMode::Drive);
        runtime.input_arbiter().set_agent_busy(true);
        runtime
            .held_inputs()
            .push_down(crate::input_arbiter::HeldInputItem::Key {
                code: "shift".to_string(),
            });
        let epoch_before = runtime.control_hub().override_epoch();
        let yield_dec = runtime.handle_human_input_event_at(HumanInputEvent::Click, None, 2_500);
        assert!(matches!(yield_dec, ArbiterDecision::YieldToHuman { .. }));
        assert!(runtime.held_inputs().is_empty());
        assert!(runtime.control_hub().override_epoch() > epoch_before);
        assert!(runtime.control_hub().active_count() == 0);

        // 4. Double Escape triggers KillAll across modes.
        assert_eq!(
            runtime.handle_human_input_event_at(HumanInputEvent::Escape, None, 5_000),
            ArbiterDecision::ClearOverlayAndSpeech
        );
        assert!(matches!(
            runtime.handle_human_input_event_at(HumanInputEvent::Escape, None, 5_400),
            ArbiterDecision::KillAll { .. }
        ));
    }

    #[test]
    fn clickable_semantic_action_covers_file_dialog_selection_verbs() {
        for act in ["click", "left_click", "press", "select", "pick", "double_click", "right_click"] {
            assert!(
                is_clickable_semantic_action(act),
                "expected `{act}` to be classified as clickable semantic action"
            );
        }
        assert!(!is_clickable_semantic_action("scroll"));
        assert!(!is_clickable_semantic_action("hotkey"));
    }
}
