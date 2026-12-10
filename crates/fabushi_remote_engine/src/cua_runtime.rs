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
use crate::control_lease::RemoteControlHub;
use crate::cursor_overlay::NativeCursorOverlayManager;
use crate::error::{EngineResult, RemoteEngineError};
use crate::focus_guard::{FocusGuard, PerPidMutationLock};
use crate::grounding::{GroundedWindowView, GroundingOptions, VisualGrounder};
use crate::input::{
    BackgroundRefusal, KeyboardActionParams, MouseActionParams, NativeInputEngine,
    WindowBackgroundRequest,
};
use crate::presence::CursorPresenceHub;
use crate::snapshot_store::SnapshotStore;
use crate::trajectory::{RecordStepInput, TrajectoryRecorder};
use crate::verify_state::{VerifyStateEngine, VerifyStateRequest};
use gpui_telegram_proto::{
    ActionTarget, AgentCursorPresenceDto, AppInfoDto, CuaTrajectoryDto, HostCapabilitiesDto,
    InputDeliveryMode, NativeCursorOverlayConfigDto, VerifyStateResultDto, WindowCaptureMode,
    WindowInfoDto, WindowStateSnapshotDto,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Instant;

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
    window_streams: Arc<WindowStreamHub>,
    cursor_overlay: Arc<NativeCursorOverlayManager>,
    grounder: Arc<VisualGrounder>,
    trajectory: Arc<TrajectoryRecorder>,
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
        let window_streams = Arc::new(WindowStreamHub::new(
            Arc::clone(&capture),
            Arc::clone(&presence),
        ));
        let grounder = Arc::new(VisualGrounder::new());
        let trajectory = Arc::new(TrajectoryRecorder::new());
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
            window_streams,
            cursor_overlay,
            grounder,
            trajectory,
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

    pub fn window_streams(&self) -> &Arc<WindowStreamHub> {
        &self.window_streams
    }

    pub fn cursor_overlay(&self) -> &Arc<NativeCursorOverlayManager> {
        &self.cursor_overlay
    }

    pub fn grounder(&self) -> &Arc<VisualGrounder> {
        &self.grounder
    }

    pub fn trajectory(&self) -> &Arc<TrajectoryRecorder> {
        &self.trajectory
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
    /// (`som` = AX tree + single-window screenshot, `ax` = AX tree only with zero screen capture,
    /// `vision` = single-window screenshot only with zero AX traversal) and optional `crop_bounds`
    /// for high-detail `zoom` inspection.
    pub fn get_window_state(
        &self,
        req: &WindowStateRequest,
    ) -> EngineResult<WindowStateSnapshotDto> {
        let mode = match req.capture_mode {
            Some(m) => m,
            None => {
                if req.include_screenshot || req.crop_bounds.is_some() {
                    WindowCaptureMode::Som
                } else {
                    WindowCaptureMode::Ax
                }
            }
        };

        let mut snapshot = match mode {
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
        };

        let want_screenshot = matches!(mode, WindowCaptureMode::Som | WindowCaptureMode::Vision);
        if want_screenshot {
            let display_id = self
                .accessibility
                .find_window_record(snapshot.pid, Some(snapshot.window_id))
                .ok()
                .and_then(|w| w.display_id)
                .unwrap_or(0);
            let fallback_bounds = (snapshot.bounds[2] > 0 && snapshot.bounds[3] > 0)
                .then_some(snapshot.bounds);
            let frame = if let Some(crop) = req.crop_bounds {
                self.capture.capture_window_crop(
                    snapshot.window_id,
                    display_id,
                    fallback_bounds,
                    crop,
                    Some(1280),
                    CaptureFormat::Jpeg { quality: 82 },
                )?
            } else {
                self.capture.capture_window_by_id(
                    snapshot.window_id,
                    display_id,
                    fallback_bounds,
                    Some(1280),
                    CaptureFormat::Jpeg { quality: 82 },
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
            self.trajectory.attach_verify_result(sid, None, &result);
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
            self.capture_trajectory_thumbnail_frame(&req.target)
        } else {
            None
        };
        let started = Instant::now();
        let result = self.execute_targeted_action_inner(req).await?;
        let duration_ms = started.elapsed().as_millis() as u64;
        let after_frame = if capture_thumbs {
            self.capture_trajectory_thumbnail_frame(&req.target)
        } else {
            None
        };

        let traj_id = req
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("default");
        let (cursor_x, cursor_y) = self.resolve_recorded_cursor_coords(req);
        let target_summary = format_action_target_summary(req, &result);
        let _ = self.trajectory.record_step(
            traj_id,
            RecordStepInput {
                timestamp_ms: Some(chrono::Utc::now().timestamp_millis()),
                action_name: result.action.clone(),
                target_summary,
                cursor_x,
                cursor_y,
                delivery_mode: result.delivered_mode,
                before_frame,
                after_frame,
                before_frame_b64: None,
                after_frame_b64: None,
                verify_passed: None,
                verify_summary: None,
                duration_ms,
            },
        );
        Ok(result)
    }

    fn capture_trajectory_thumbnail_frame(
        &self,
        target: &ActionTarget,
    ) -> Option<crate::capture::CapturedFrame> {
        match target {
            ActionTarget::Window { window_id, .. } => self
                .capture
                .capture_window_by_id(
                    *window_id,
                    0,
                    None,
                    Some(480),
                    CaptureFormat::Jpeg { quality: 68 },
                )
                .ok(),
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
    ) -> (Option<i32>, Option<i32>) {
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
                return (Some(entry.x), Some(entry.y));
            }
        }
        (req.x, req.y)
    }

    async fn execute_targeted_action_inner(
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
                    action: action.to_string(),
                    override_epoch,
                    element_token: None,
                    window_id: Some(target_wid),
                    pid: Some(target_pid),
                    focus_restored: false,
                    delivery_route: Some("foreground_activate".to_string()),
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
                        delivery_route: Some("ax_semantic_background".to_string()),
                        detail: format!(
                            "executed semantic action '{action}' on element '{}' (pid={}, window_id={})",
                            token, outcome.record.pid, outcome.record.window_id
                        ),
                    });
                }
                Err(
                    ax_err @ (RemoteEngineError::Unavailable(_)
                    | RemoteEngineError::Other(_)
                    | RemoteEngineError::NotFound(_)),
                ) => {
                    // Before giving up or escalating, try OS-native per-window background input
                    // at the element's center if the action is clickable/input and bounds exist.
                    if is_clickable_semantic_action(action) && record.bounds.is_some() {
                        match self
                            .execute_background_element_fallback(
                                sid,
                                override_epoch,
                                &record.token,
                                record.pid,
                                record.window_id,
                                record.bounds,
                                action,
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
                                            action,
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
                ActionTarget::Desktop { .. } => {
                    return Err(RemoteEngineError::InvalidArgument(
                        "expected_frame_id requires a Window target or element_token".to_string(),
                    ));
                }
            }
        }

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
            let (cursor_pos, detail) = self.dispatch_raw_hid_action(req, origin_offset)?;
            if let (Some(sid), Some((cx, cy))) = (req.session_id.as_deref(), cursor_pos) {
                self.record_agent_cursor(sid, cx, cy, action);
            }
            return Ok(TargetedActionResult {
                delivered_mode: InputDeliveryMode::Foreground,
                action: action.to_string(),
                override_epoch,
                element_token: None,
                window_id: None,
                pid: None,
                focus_restored: false,
                delivery_route: Some("foreground_desktop_hid".to_string()),
                detail,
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
                            action,
                            req.text.as_deref(),
                            &self.pid_lock,
                            &self.focus_guard,
                        )
                        .await
                    {
                        if let Some(sid) = req.session_id.as_deref() {
                            self.record_agent_cursor(sid, screen_x, screen_y, action);
                        }
                        return Ok(TargetedActionResult {
                            delivered_mode: InputDeliveryMode::Background,
                            action: action.to_string(),
                            override_epoch,
                            element_token: None,
                            window_id: Some(target_wid),
                            pid: Some(target_pid),
                            focus_restored: focus_outcome.restored_focus,
                            delivery_route: Some("ax_hit_test_background".to_string()),
                            detail: format!(
                                "promoted raw '{action}' at ({screen_x}, {screen_y}) to background semantic AX/UIA/AT-SPI execution (pid={target_pid}, window_id={target_wid})"
                            ),
                        });
                    }
                }
            }

            // Step 2: OS-native single-window background input (SkyLight / PostMessageW+Pen / XSendEvent).
            let bg_req = WindowBackgroundRequest {
                pid: target_pid,
                window_id: target_wid,
                action: action.to_string(),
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
                    if let (Some(sid), Some((cx, cy))) =
                        (req.session_id.as_deref(), outcome.cursor_pos)
                    {
                        self.record_agent_cursor(sid, cx, cy, action);
                    }
                    return Ok(TargetedActionResult {
                        delivered_mode: InputDeliveryMode::Background,
                        action: action.to_string(),
                        override_epoch,
                        element_token: None,
                        window_id: Some(target_wid),
                        pid: Some(target_pid),
                        focus_restored: focus_outcome.restored_focus || outcome.focus_restored,
                        delivery_route: Some(outcome.route),
                        detail: outcome.detail,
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
        if let (Some(sid), Some((cx, cy))) = (req.session_id.as_deref(), cursor_pos) {
            self.record_agent_cursor(sid, cx, cy, action);
        }

        Ok(TargetedActionResult {
            delivered_mode: InputDeliveryMode::Foreground,
            action: action.to_string(),
            override_epoch,
            element_token: None,
            window_id: Some(target_wid),
            pid: Some(target_pid),
            focus_restored: focus_outcome.restored_focus,
            delivery_route: Some("foreground_hid_restored".to_string()),
            detail,
        })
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

        self.record_agent_cursor(session_id, abs_cx, abs_cy, action);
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
        self.record_agent_cursor(session_id, cx, cy, action);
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
        "press" | "click" | "right_click" | "double_click" | "focus" | "set_value" | "type"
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
