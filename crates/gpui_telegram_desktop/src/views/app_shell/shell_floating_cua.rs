//! Chat-bound CUA 2.0 Live Software Floating Window state, auto-popup routing, Watch/Interactive
//! takeover lease coordination, Consented Teleport state machine, Trajectory Replay scrubbing,
//! System PiP sync, and Sandbox/Local Window quick-launch orchestration.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use fabushi_harness::computer_use::{
    CapturePrivacyScope, CuaInteractionMode, CuaSixClocks, DrawVerb, strip_links,
};
use fabushi_remote_engine::capture::window_stream::WindowStreamSession;
use fabushi_remote_engine::control_lease::LOCAL_HUMAN_TAKEOVER_CONTROLLER_PREFIX;
use fabushi_remote_engine::cua_runtime::{HumanTakeoverInputKind, HumanTakeoverInputRequest};
use fabushi_remote_engine::input_arbiter::{PointerTolerance, probe_process_identity};
use gpui::*;
use gpui_telegram_client::net::api_computers::{
    GuestdMediaClientCmd, GuestdMediaEvent, build_posix_ustar_teleport_archive,
    clear_desktop_local_agent_cursor, execute_desktop_local_human_takeover_input,
    focus_desktop_local_target_window, guestd_import_teleport, guestd_open_window_stream,
    hide_desktop_local_cursor_overlay, local_cua_trajectory_revision, shared_remote_engine,
    spawn_guestd_media_ws_stream,
};
use gpui_telegram_proto::computer_contracts::{
    ActionTarget, AgentCursorPresenceDto, ComputerWindowStreamEventDto,
    ComputerWindowStreamEventKind, CuaTrajectoryDto, SandboxStreamAttachmentDto,
    TakeoverController, TeleportApprovalDto, TeleportItemKind, TeleportManifestDto,
    TeleportManifestItemDto, TeleportTransferResultDto, TeleportTransferStatus, TrajectoryStepDto,
    WindowInfoDto,
};
use gpui_telegram_proto::remote_control_contracts::{
    OpenWindowStreamRequest, RemoteControlMode, RemoteControllerKind, RemoteSessionDto,
    StreamTargetKind, WindowStreamFrameDto, WindowStreamMode, WindowStreamTicketDto,
};
use parking_lot::{Mutex, RwLock};
use sha2::{Digest, Sha256};

use crate::i18n::tr_str;
use crate::theme::palette::TdesktopThemePalette;
use crate::views::app_shell::desktop_computer_provider::{
    activate_drive_human_input_tap, deactivate_drive_human_input_tap, execute_safe_answer_insert,
    interaction_mode_to_arbiter_mode, is_local_device_target, sync_session_draw_overlay,
};
use crate::views::app_shell::shell_floating_tabs::{
    FLOATING_WINDOW_CASCADE_PX, FLOATING_WINDOW_MIN_H, FLOATING_WINDOW_MIN_W,
    FloatingTabContent, ShellFloatingTabsState,
};
use crate::views::computer_workbench::remote_viewer::cursors::{
    decode_encoded_bytes_to_render_image, decode_frame_payload_to_render_image,
    is_local_human_takeover_cursor, raw_bgra8_owned_to_render_image, replace_render_image_slot,
};
use crate::views::computer_workbench::remote_viewer::geometry::{
    DisplayMappingSpec, NormalizedPointerCoords, ViewportFitMode, map_viewport_point_to_remote,
};
use crate::views::cua_pip_window::{
    CUA_PIP_DEFAULT_W, CuaPipAction, CuaPipConfirmPrompt, CuaPipDisplayMode,
    CuaPipPresentationMode, CuaPipSharedState, CuaPipStatus, CuaPipWindowView, open_cua_pip_window,
};
use crate::views::shell::AppShell;

/// Default compact Watch width/height of a newly auto-popped chat-bound CUA floating window.
pub const FLOATING_CUA_DEFAULT_W: f32 = 328.0;
pub const FLOATING_CUA_DEFAULT_H: f32 = 220.0;
/// Auto-expanded comfortable interactive takeover width/height when entering Take Over mode.
pub const FLOATING_CUA_INTERACTIVE_W: f32 = 440.0;
pub const FLOATING_CUA_INTERACTIVE_H: f32 = 308.0;
/// Auto-expanded comfortable replay width/height when opening the Trajectory Replay drawer so
/// the main replay viewport and timeline controls are both cleanly visible without clipping.
pub const FLOATING_CUA_REPLAY_W: f32 = 420.0;
pub const FLOATING_CUA_REPLAY_H: f32 = 340.0;
/// Extra vertical reserve at the bottom of the chat column so the floating window sits cleanly
/// above the chat composer without covering the send button.
const FLOATING_CUA_COMPOSER_CLEARANCE_PX: f32 = 96.0;
const MAX_CACHED_TRAJECTORIES_PER_CHAT: usize = 16;
const MAX_DISCRETE_INPUT_QUEUE: usize = 64;
const INTERACTIVE_INPUT_BURST_MS: u64 = 1_200;

fn non_empty_frame(opt: &Option<String>) -> bool {
    opt.as_deref().is_some_and(|s| !s.trim().is_empty())
}

pub(crate) fn is_native_file_dialog_title(title: &str) -> bool {
    matches!(
        title.trim(),
        "Open"
            | "Save"
            | "Save As"
            | "Choose"
            | "Choose File"
            | "Select"
            | "Export"
            | "打开"
            | "存储"
            | "另存为"
            | "选择"
            | "选择文件"
            | "导出"
    )
}

/// Returns `true` when `(pid, window_id, window_title)` identifies an auxiliary OS modal dialog
/// (such as macOS `NSOpenPanel` / `NSSavePanel` / attached modal sheet) owned by this Fabushi
/// process that does NOT render Fabushi's CUA floating preview and is safe to capture.
pub(crate) fn is_auxiliary_self_modal_dialog(
    pid: u32,
    window_id: u64,
    window_title: &str,
) -> bool {
    if pid != std::process::id() || window_id == 0 {
        return false;
    }
    if fabushi_remote_engine::capture::is_self_auxiliary_modal_window(window_id) {
        return true;
    }
    is_native_file_dialog_title(window_title)
}

/// Blocks capturing Fabushi's own UI / CUA PiP windows to prevent infinite mirror recursion,
/// while allowing auxiliary OS modal sheets (`NSOpenPanel` / `NSSavePanel`) owned by this PID.
pub(crate) fn is_blocked_self_mirror_window(
    pid: u32,
    window_id: u64,
    window_title: &str,
) -> bool {
    pid == std::process::id() && !is_auxiliary_self_modal_dialog(pid, window_id, window_title)
}

fn step_has_any_frame(step: &TrajectoryStepDto) -> bool {
    non_empty_frame(&step.after_frame_b64)
        || non_empty_frame(&step.click_marker_frame_b64)
        || non_empty_frame(&step.before_frame_b64)
}

fn normalize_action_match_key(action: &str) -> String {
    let low = action.trim().to_ascii_lowercase();
    match low.as_str() {
        "left_click" | "click_at" | "tap" => "click".to_string(),
        "type_string" | "type_text" | "set_value" => "type".to_string(),
        "key_press" | "press_key" => "key".to_string(),
        other => other.to_string(),
    }
}

/// Merges two CUA trajectory snapshots (for example a chat-bound coordinator trajectory carrying
/// authoritative `chat_id`/`verify_passed`/`duration_ms` and a local engine trajectory carrying
/// OS-captured `before_frame_b64`/`click_marker_frame_b64`/`after_frame_b64` thumbnails).
pub fn merge_cua_trajectories(
    primary: Option<CuaTrajectoryDto>,
    supplemental: Option<CuaTrajectoryDto>,
) -> Option<CuaTrajectoryDto> {
    match (primary, supplemental) {
        (None, None) => None,
        (Some(p), None) => Some(p),
        (None, Some(s)) => Some(s),
        (Some(mut p), Some(s)) => {
            if p.steps.is_empty() && !s.steps.is_empty() {
                return Some(s);
            }
            p.ffmpeg_render_available = p.ffmpeg_render_available || s.ffmpeg_render_available;
            if p.ended_at_ms.is_none() {
                p.ended_at_ms = s.ended_at_ms;
            }
            if s.steps.is_empty() {
                return Some(p);
            }
            let mut used = vec![false; s.steps.len()];
            for (p_idx, ps) in p.steps.iter_mut().enumerate() {
                let p_act = normalize_action_match_key(&ps.action_name);
                // Prefer a supplemental step with matching action and closest timestamp within 20s;
                // fall back to same index when both trajectories share the same trajectory_id.
                let mut best_match: Option<(usize, i64)> = None;
                for (s_idx, ss) in s.steps.iter().enumerate() {
                    if used[s_idx] {
                        continue;
                    }
                    let dt = ps.timestamp_ms.saturating_sub(ss.timestamp_ms).abs();
                    if dt > 20_000 && p.trajectory_id != s.trajectory_id {
                        continue;
                    }
                    let s_act = normalize_action_match_key(&ss.action_name);
                    let action_penalty = if p_act == s_act {
                        0
                    } else if step_has_any_frame(ss) {
                        4_000
                    } else {
                        10_000
                    };
                    let idx_penalty = (p_idx as i64 - s_idx as i64).abs() * 250;
                    let frame_bonus = if step_has_any_frame(ss) { 0 } else { 2_000 };
                    let score = dt + action_penalty + idx_penalty + frame_bonus;
                    if best_match.is_none_or(|(_, best_score)| score < best_score) {
                        best_match = Some((s_idx, score));
                    }
                }
                if let Some((s_idx, _)) = best_match {
                    used[s_idx] = true;
                    let ss = &s.steps[s_idx];
                    if !non_empty_frame(&ps.before_frame_b64) && non_empty_frame(&ss.before_frame_b64)
                    {
                        ps.before_frame_b64 = ss.before_frame_b64.clone();
                    }
                    if !non_empty_frame(&ps.after_frame_b64) && non_empty_frame(&ss.after_frame_b64)
                    {
                        ps.after_frame_b64 = ss.after_frame_b64.clone();
                    }
                    if !non_empty_frame(&ps.click_marker_frame_b64)
                        && non_empty_frame(&ss.click_marker_frame_b64)
                    {
                        ps.click_marker_frame_b64 = ss.click_marker_frame_b64.clone();
                    }
                    if ps.cursor_x.is_none() && ps.cursor_y.is_none() {
                        ps.cursor_x = ss.cursor_x;
                        ps.cursor_y = ss.cursor_y;
                    }
                    if ps.verify_passed.is_none() {
                        ps.verify_passed = ss.verify_passed;
                    }
                    if ps
                        .verify_summary
                        .as_deref()
                        .is_none_or(|v| v.trim().is_empty())
                        && ss
                            .verify_summary
                            .as_deref()
                            .is_some_and(|v| !v.trim().is_empty())
                    {
                        ps.verify_summary = ss.verify_summary.clone();
                    }
                }
            }
            Some(p)
        }
    }
}

/// Single Active Surface invariant: returns `true` iff the in-app chat floating card should render.
/// When the stream is popped out into the OS System PiP window (`state.pip_open == true`), the
/// in-app floating card MUST be suppressed completely so two overlapping windows never appear.
pub fn should_render_in_app_cua_card(state: &FloatingComputerStreamState) -> bool {
    !state.pip_open
}

/// Canonical `RemoteSessionDto::controller_id` for local Desktop human takeover leases so
/// `is_local_in_process_session` keeps the remote-control red banner and tray `被控` badge silent.
pub fn local_human_takeover_controller_id(chat_id: u64) -> String {
    format!("{LOCAL_HUMAN_TAKEOVER_CONTROLLER_PREFIX}chat-{chat_id}")
}

/// Computes adaptive `(max_fps, max_dimension)` for a local `WindowStreamSession`:
/// - Compact Watch card (~328px): 15fps @ 720px (crisp Retina 2x, ~68% fewer pixels).
/// - Interactive Takeover: 30fps (or 45fps during active pointer/scroll bursts) @ 960..1280px.
pub fn compute_adaptive_cua_stream_tuning(
    is_interactive: bool,
    is_active_input_burst: bool,
    display_width_px: f32,
) -> (u32, u32) {
    let fps = if is_interactive {
        if is_active_input_burst { 45 } else { 30 }
    } else {
        15
    };
    let safe_w = if display_width_px.is_finite() {
        display_width_px.max(240.0)
    } else {
        FLOATING_CUA_DEFAULT_W
    };
    let max_dim = if is_interactive {
        ((safe_w * 2.2).round() as u32).clamp(960, 1280)
    } else if safe_w <= 380.0 {
        720
    } else {
        ((safe_w * 2.0).round() as u32).clamp(720, 1080)
    };
    (fps, max_dim)
}

/// Latest coalesced pointer motion sample (always queue depth <= 1).
#[derive(Debug, Clone, PartialEq)]
pub struct CoalescedPointerMove {
    pub seq: u64,
    pub nx: f32,
    pub ny: f32,
    pub pressed_button: Option<String>,
    pub modifiers: Vec<String>,
}

/// Accumulated wheel/trackpad scroll deltas at the latest pointer position.
#[derive(Debug, Clone, PartialEq)]
pub struct CoalescedScroll {
    pub nx: f32,
    pub ny: f32,
    pub dx: f32,
    pub dy: f32,
    pub modifiers: Vec<String>,
}

/// Discrete ordered pointer/keyboard event delivered in strict FIFO order.
#[derive(Debug, Clone, PartialEq)]
pub enum DiscreteHumanInput {
    MouseDown {
        nx: f32,
        ny: f32,
        button: String,
        click_count: u8,
        modifiers: Vec<String>,
    },
    MouseUp {
        nx: f32,
        ny: f32,
        button: String,
        click_count: u8,
        modifiers: Vec<String>,
    },
    Key {
        action: String,
        key: Option<String>,
        text: Option<String>,
        modifiers: Vec<String>,
    },
}

/// Next input unit popped from [`CoalescedInputQueue`] by the single persistent worker task.
#[derive(Debug, Clone, PartialEq)]
pub enum DrainedHumanInput {
    Move(CoalescedPointerMove),
    Scroll(CoalescedScroll),
    Discrete(DiscreteHumanInput),
}

/// Bounded coalescing queue for zero-lag human takeover input:
/// - Latest pointer move overwrites any undelivered prior move (move queue depth ALWAYS <= 1).
/// - Rapid scroll wheel deltas accumulate `(dx, dy)` cleanly at the latest `(nx, ny)`.
/// - Discrete `MouseDown` / `MouseUp` / `Key` events stay strictly FIFO, flushing any older
///   `pending_move` right before `MouseDown`/`MouseUp` so clicks and drags land at exact pixels.
#[derive(Debug)]
pub struct CoalescedInputQueue {
    session_id: String,
    target: StreamTargetKind,
    logical_bounds: Option<[i32; 4]>,
    frame_width: u32,
    frame_height: u32,
    next_seq: u64,
    pending_move: Option<CoalescedPointerMove>,
    pending_scroll: Option<CoalescedScroll>,
    discrete_events: VecDeque<(u64, DiscreteHumanInput)>,
    closed: bool,
}

impl CoalescedInputQueue {
    pub fn new(
        session_id: String,
        target: StreamTargetKind,
        logical_bounds: Option<[i32; 4]>,
        frame_width: u32,
        frame_height: u32,
    ) -> Self {
        Self {
            session_id,
            target,
            logical_bounds,
            frame_width: frame_width.max(1),
            frame_height: frame_height.max(1),
            next_seq: 0,
            pending_move: None,
            pending_scroll: None,
            discrete_events: VecDeque::with_capacity(16),
            closed: false,
        }
    }

    fn alloc_seq(&mut self) -> u64 {
        self.next_seq = self.next_seq.wrapping_add(1).max(1);
        self.next_seq
    }

    fn clamp_norm(v: f32) -> f32 {
        if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 }
    }

    pub fn update_geometry(
        &mut self,
        target: StreamTargetKind,
        logical_bounds: Option<[i32; 4]>,
        frame_width: u32,
        frame_height: u32,
    ) {
        self.target = target;
        if logical_bounds.is_some() {
            self.logical_bounds = logical_bounds;
        }
        if frame_width > 0 {
            self.frame_width = frame_width;
        }
        if frame_height > 0 {
            self.frame_height = frame_height;
        }
    }

    pub fn push_move(
        &mut self,
        nx: f32,
        ny: f32,
        pressed_button: Option<String>,
        modifiers: Vec<String>,
    ) {
        let seq = self.alloc_seq();
        self.pending_move = Some(CoalescedPointerMove {
            seq,
            nx: Self::clamp_norm(nx),
            ny: Self::clamp_norm(ny),
            pressed_button,
            modifiers,
        });
    }

    pub fn push_scroll(
        &mut self,
        nx: f32,
        ny: f32,
        dx: f32,
        dy: f32,
        modifiers: Vec<String>,
    ) {
        let cnx = Self::clamp_norm(nx);
        let cny = Self::clamp_norm(ny);
        let sdx = if dx.is_finite() { dx } else { 0.0 };
        let sdy = if dy.is_finite() { dy } else { 0.0 };
        if let Some(ref mut prev) = self.pending_scroll {
            prev.nx = cnx;
            prev.ny = cny;
            prev.dx += sdx;
            prev.dy += sdy;
            prev.modifiers = modifiers;
        } else {
            self.pending_scroll = Some(CoalescedScroll {
                nx: cnx,
                ny: cny,
                dx: sdx,
                dy: sdy,
                modifiers,
            });
        }
    }

    pub fn push_discrete(&mut self, mut event: DiscreteHumanInput) {
        match &mut event {
            DiscreteHumanInput::MouseDown {
                nx,
                ny,
                click_count,
                ..
            }
            | DiscreteHumanInput::MouseUp {
                nx,
                ny,
                click_count,
                ..
            } => {
                *nx = Self::clamp_norm(*nx);
                *ny = Self::clamp_norm(*ny);
                *click_count = (*click_count).max(1);
            }
            DiscreteHumanInput::Key { .. } => {}
        }
        let seq = self.alloc_seq();
        if self.discrete_events.len() >= MAX_DISCRETE_INPUT_QUEUE {
            let _ = self.discrete_events.pop_front();
        }
        self.discrete_events.push_back((seq, event));
    }

    /// Pops the next input event preserving exact causality between pointer moves and down/up
    /// transitions while keeping moves coalesced to <= 1 and scrolls summed cleanly.
    pub fn pop_next(&mut self) -> Option<DrainedHumanInput> {
        if let Some((front_seq, front_ev)) = self.discrete_events.front() {
            let is_pointer_transition = matches!(
                front_ev,
                DiscreteHumanInput::MouseDown { .. } | DiscreteHumanInput::MouseUp { .. }
            );
            if is_pointer_transition
                && self
                    .pending_move
                    .as_ref()
                    .is_some_and(|mv| mv.seq < *front_seq)
            {
                return self.pending_move.take().map(DrainedHumanInput::Move);
            }
            return self
                .discrete_events
                .pop_front()
                .map(|(_, ev)| DrainedHumanInput::Discrete(ev));
        }
        if let Some(mv) = self.pending_move.take() {
            return Some(DrainedHumanInput::Move(mv));
        }
        if let Some(sc) = self.pending_scroll.take() {
            return Some(DrainedHumanInput::Scroll(sc));
        }
        None
    }

    pub fn has_pending_move(&self) -> bool {
        self.pending_move.is_some()
    }

    pub fn has_pending_scroll(&self) -> bool {
        self.pending_scroll.is_some()
    }

    pub fn discrete_len(&self) -> usize {
        self.discrete_events.len()
    }
}

/// Persistent single-worker per-window human takeover input dispatcher backed by
/// `Arc<(parking_lot::Mutex<CoalescedInputQueue>, tokio::sync::Notify)>`.
/// Eliminates per-event `cx.spawn` storms and routes directly through
/// [`execute_desktop_local_human_takeover_input`].
pub struct HumanTakeoverInputDispatcher {
    session_id: String,
    shared: Arc<(Mutex<CoalescedInputQueue>, tokio::sync::Notify)>,
    task_handle: Option<tokio::task::JoinHandle<()>>,
}

impl HumanTakeoverInputDispatcher {
    pub fn spawn(
        runtime: &tokio::runtime::Handle,
        session_id: String,
        target: StreamTargetKind,
        logical_bounds: Option<[i32; 4]>,
        frame_width: u32,
        frame_height: u32,
    ) -> Self {
        let queue = CoalescedInputQueue::new(
            session_id.clone(),
            target,
            logical_bounds,
            frame_width,
            frame_height,
        );
        let shared = Arc::new((Mutex::new(queue), tokio::sync::Notify::new()));
        let worker_shared = Arc::clone(&shared);
        let task_handle = runtime.spawn(async move {
            loop {
                let next_work = {
                    let mut q = worker_shared.0.lock();
                    if q.closed {
                        break;
                    }
                    q.pop_next().map(|item| {
                        (
                            item,
                            q.session_id.clone(),
                            q.target.clone(),
                            q.logical_bounds,
                            q.frame_width.max(1),
                            q.frame_height.max(1),
                        )
                    })
                };
                let Some((item, sid, tgt, bounds_opt, fw_w, fw_h)) = next_work else {
                    worker_shared.1.notified().await;
                    continue;
                };
                let resolved_bounds = bounds_opt.or_else(|| {
                    let b = resolve_live_target_logical_bounds(&tgt);
                    if let Some(found) = b {
                        worker_shared.0.lock().logical_bounds = Some(found);
                    }
                    b
                });
                let is_win = !tgt.is_desktop();
                let kind = match item {
                    DrainedHumanInput::Move(mv) => {
                        let (x, y) = map_normalized_point_to_target_logical(
                            mv.nx,
                            mv.ny,
                            resolved_bounds,
                            fw_w,
                            fw_h,
                            is_win,
                        );
                        HumanTakeoverInputKind::MouseMove {
                            x,
                            y,
                            pressed_button: mv.pressed_button,
                            modifiers: mv.modifiers,
                        }
                    }
                    DrainedHumanInput::Scroll(sc) => {
                        let (x, y) = map_normalized_point_to_target_logical(
                            sc.nx,
                            sc.ny,
                            resolved_bounds,
                            fw_w,
                            fw_h,
                            is_win,
                        );
                        HumanTakeoverInputKind::Scroll {
                            x,
                            y,
                            dx: sc.dx.round() as i32,
                            dy: sc.dy.round() as i32,
                            modifiers: sc.modifiers,
                        }
                    }
                    DrainedHumanInput::Discrete(DiscreteHumanInput::MouseDown {
                        nx,
                        ny,
                        button,
                        click_count,
                        modifiers,
                    }) => {
                        let (x, y) = map_normalized_point_to_target_logical(
                            nx,
                            ny,
                            resolved_bounds,
                            fw_w,
                            fw_h,
                            is_win,
                        );
                        HumanTakeoverInputKind::MouseDown {
                            x,
                            y,
                            button,
                            click_count: click_count.max(1),
                            modifiers,
                        }
                    }
                    DrainedHumanInput::Discrete(DiscreteHumanInput::MouseUp {
                        nx,
                        ny,
                        button,
                        click_count,
                        modifiers,
                    }) => {
                        let (x, y) = map_normalized_point_to_target_logical(
                            nx,
                            ny,
                            resolved_bounds,
                            fw_w,
                            fw_h,
                            is_win,
                        );
                        HumanTakeoverInputKind::MouseUp {
                            x,
                            y,
                            button,
                            click_count: click_count.max(1),
                            modifiers,
                        }
                    }
                    DrainedHumanInput::Discrete(DiscreteHumanInput::Key {
                        action,
                        key,
                        text,
                        modifiers,
                    }) => HumanTakeoverInputKind::Key {
                        action,
                        key,
                        text,
                        modifiers,
                    },
                };
                let req = HumanTakeoverInputRequest {
                    session_id: sid,
                    target: tgt.to_action_target(),
                    kind,
                    window_bounds: resolved_bounds,
                };
                let _ = execute_desktop_local_human_takeover_input(&req).await;
            }
        });
        Self {
            session_id,
            shared,
            task_handle: Some(task_handle),
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn update_geometry(
        &self,
        target: StreamTargetKind,
        logical_bounds: Option<[i32; 4]>,
        frame_width: u32,
        frame_height: u32,
    ) {
        self.shared
            .0
            .lock()
            .update_geometry(target, logical_bounds, frame_width, frame_height);
    }

    pub fn enqueue_move(
        &self,
        nx: f32,
        ny: f32,
        pressed_button: Option<String>,
        modifiers: Vec<String>,
    ) {
        self.shared
            .0
            .lock()
            .push_move(nx, ny, pressed_button, modifiers);
        self.shared.1.notify_one();
    }

    pub fn enqueue_scroll(
        &self,
        nx: f32,
        ny: f32,
        dx: f32,
        dy: f32,
        modifiers: Vec<String>,
    ) {
        self.shared
            .0
            .lock()
            .push_scroll(nx, ny, dx, dy, modifiers);
        self.shared.1.notify_one();
    }

    pub fn enqueue_discrete(&self, event: DiscreteHumanInput) {
        self.shared.0.lock().push_discrete(event);
        self.shared.1.notify_one();
    }

    pub fn shutdown(&mut self) {
        self.shared.0.lock().closed = true;
        self.shared.1.notify_one();
        if let Some(handle) = self.task_handle.take() {
            handle.abort();
        }
    }
}

impl Drop for HumanTakeoverInputDispatcher {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Computes lowercase hex SHA-256 over `bytes`.
pub fn compute_sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Maps normalized `(nx, ny)` pointer coordinates in `[0.0, 1.0]` into OS logical coordinates for
/// interactive takeover without Retina/downscale overshoot:
/// - For `Window` targets with known OS logical `target_logical_bounds = [x, y, logical_w, logical_h]`,
///   maps cleanly into window-local logical coordinates `(0..logical_w, 0..logical_h)` instead of
///   the downscaled stream frame pixel dimensions (`fallback_frame_w x fallback_frame_h`).
/// - For `Desktop` targets with known OS logical `target_logical_bounds = [ox, oy, logical_w, logical_h]`,
///   maps into global display logical coordinates `(ox + nx * logical_w, oy + ny * logical_h)`.
pub fn map_normalized_point_to_target_logical(
    nx: f32,
    ny: f32,
    target_logical_bounds: Option<[i32; 4]>,
    fallback_frame_w: u32,
    fallback_frame_h: u32,
    is_window_target: bool,
) -> (i32, i32) {
    let cx = if nx.is_finite() { nx.clamp(0.0, 1.0) } else { 0.0 };
    let cy = if ny.is_finite() { ny.clamp(0.0, 1.0) } else { 0.0 };
    if let Some([ox, oy, lw, lh]) = target_logical_bounds {
        if lw > 0 && lh > 0 {
            let max_x = f64::from((lw - 1).max(0));
            let max_y = f64::from((lh - 1).max(0));
            let local_x = (f64::from(cx) * max_x).round() as i32;
            let local_y = (f64::from(cy) * max_y).round() as i32;
            return if is_window_target {
                (local_x, local_y)
            } else {
                (ox.saturating_add(local_x), oy.saturating_add(local_y))
            };
        }
    }
    let fw = fallback_frame_w.max(1) as f64;
    let fh = fallback_frame_h.max(1) as f64;
    (
        (f64::from(cx) * (fw - 1.0).max(0.0)).round() as i32,
        (f64::from(cy) * (fh - 1.0).max(0.0)).round() as i32,
    )
}

fn is_local_stream_node(
    node_id: &str,
    local_device_id: Option<&str>,
    current_host_node_id: Option<&str>,
) -> bool {
    let trimmed = node_id.trim();
    if trimmed.is_empty() {
        return true;
    }
    let low = trimmed.to_ascii_lowercase();
    if low == "local"
        || low == "this_device"
        || low == "current"
        || low == "local_desktop"
        || low == "local:desktop"
        || low.starts_with("local:")
    {
        return true;
    }
    if let Some(host_nid) = current_host_node_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if trimmed.eq_ignore_ascii_case(host_nid) {
            return true;
        }
    }
    if let Some(dev_id) = local_device_id.map(str::trim).filter(|s| !s.is_empty()) {
        if is_local_device_target(trimmed, dev_id, None) {
            return true;
        }
    }
    false
}

/// Source environment backing a chat-bound live software floating window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FloatingCuaSourceKind {
    LocalWindow {
        pid: u32,
        window_id: u64,
        app_name: String,
        window_title: String,
    },
    LocalDesktop {
        display_id: Option<u32>,
        display_label: String,
    },
    LumeVm {
        sandbox_id: String,
        vm_name: String,
    },
    DockerSandbox {
        sandbox_id: String,
        container_name: String,
    },
    RemoteNode {
        node_id: String,
        display_name: String,
    },
}

impl FloatingCuaSourceKind {
    /// Classifies source kind from an incoming [`ComputerWindowStreamEventDto`] target and runtime hint.
    pub fn from_event(
        node_id: &str,
        target: &StreamTargetKind,
        runtime_kind: Option<&str>,
    ) -> Self {
        Self::from_event_with_local_device(node_id, target, runtime_kind, None, None)
    }

    /// Classifies source kind while recognizing this local desktop's device ID and host node ID
    /// (including `local:{uid}:{device_id}`, `local_desktop`, `this_device`, and local display
    /// targets) so local desktop/window streams NEVER misclassify as `RemoteNode`.
    pub fn from_event_with_local_device(
        node_id: &str,
        target: &StreamTargetKind,
        runtime_kind: Option<&str>,
        local_device_id: Option<&str>,
        current_host_node_id: Option<&str>,
    ) -> Self {
        let rt_low = runtime_kind.unwrap_or("").trim().to_ascii_lowercase();
        let node_low = node_id.trim().to_ascii_lowercase();
        if rt_low.contains("lume") || node_low.starts_with("lume:") || node_low.starts_with("sandbox:lume") {
            let name = target.display_label();
            let vm_name = if name.trim().is_empty() || name == "Primary Display" {
                node_id.to_string()
            } else {
                name
            };
            return Self::LumeVm {
                sandbox_id: node_id.to_string(),
                vm_name,
            };
        }
        if rt_low.contains("docker")
            || rt_low.contains("podman")
            || rt_low.contains("gvisor")
            || node_low.starts_with("docker:")
            || node_low.starts_with("sandbox:")
        {
            let name = target.display_label();
            let container_name = if name.trim().is_empty() || name == "Primary Display" {
                node_id.to_string()
            } else {
                name
            };
            return Self::DockerSandbox {
                sandbox_id: node_id.to_string(),
                container_name,
            };
        }
        let is_local = is_local_stream_node(node_id, local_device_id, current_host_node_id);
        match target {
            StreamTargetKind::Window {
                pid,
                window_id,
                app_name,
                title,
            } => {
                if is_local {
                    Self::LocalWindow {
                        pid: *pid,
                        window_id: *window_id,
                        app_name: app_name.clone(),
                        window_title: title.clone(),
                    }
                } else {
                    Self::RemoteNode {
                        node_id: node_id.to_string(),
                        display_name: if app_name.trim().is_empty() {
                            node_id.to_string()
                        } else {
                            format!("{app_name} · {node_id}")
                        },
                    }
                }
            }
            StreamTargetKind::Desktop { display_id } => {
                if is_local {
                    let display_label = runtime_kind
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("local"))
                        .map(ToString::to_string)
                        .unwrap_or_else(|| target.display_label());
                    Self::LocalDesktop {
                        display_id: *display_id,
                        display_label,
                    }
                } else {
                    Self::RemoteNode {
                        node_id: node_id.to_string(),
                        display_name: if node_id.trim().is_empty() {
                            "Remote Desktop".to_string()
                        } else {
                            node_id.to_string()
                        },
                    }
                }
            }
        }
    }

    pub fn is_local_host(&self) -> bool {
        matches!(self, Self::LocalWindow { .. } | Self::LocalDesktop { .. })
    }

    pub fn badge_label(&self, is_zh: bool) -> &'static str {
        let lang = if is_zh { "zh" } else { "en" };
        match self {
            Self::LocalWindow { .. } => tr_str(lang, "本地窗口", "Local Window"),
            Self::LocalDesktop { .. } => tr_str(lang, "本机桌面", "Local Desktop"),
            Self::LumeVm { .. } => tr_str(lang, "Lume 虚拟机", "Lume VM"),
            Self::DockerSandbox { .. } => tr_str(lang, "Docker 沙盒", "Docker Sandbox"),
            Self::RemoteNode { .. } => tr_str(lang, "远程设备", "Remote"),
        }
    }

    pub fn badge_color_hex(&self) -> u32 {
        match self {
            Self::LocalWindow { .. } => 0x10B981,
            Self::LocalDesktop { .. } => 0x0EA5E9,
            Self::LumeVm { .. } => 0x8B5CF6,
            Self::DockerSandbox { .. } => 0x06B6D4,
            Self::RemoteNode { .. } => 0x3B82F6,
        }
    }

    pub fn is_sandbox(&self) -> bool {
        matches!(self, Self::LumeVm { .. } | Self::DockerSandbox { .. })
    }

    pub fn sandbox_id(&self) -> Option<&str> {
        match self {
            Self::LumeVm { sandbox_id, .. } | Self::DockerSandbox { sandbox_id, .. } => {
                Some(sandbox_id.as_str())
            }
            _ => None,
        }
    }

    pub fn display_title(&self, is_zh: bool) -> String {
        match self {
            Self::LocalWindow {
                app_name,
                window_title,
                window_id,
                ..
            } => {
                let app = app_name.trim();
                let title = window_title.trim();
                if !app.is_empty() && !title.is_empty() {
                    format!("{app} — {title}")
                } else if !app.is_empty() {
                    app.to_string()
                } else if !title.is_empty() {
                    title.to_string()
                } else if is_zh {
                    format!("本地应用窗口 #{window_id}")
                } else {
                    format!("Local Window #{window_id}")
                }
            }
            Self::LocalDesktop {
                display_id,
                display_label,
            } => {
                let lbl = display_label.trim();
                if !lbl.is_empty() && lbl != "Primary Display" {
                    lbl.to_string()
                } else if let Some(d) = display_id {
                    if is_zh {
                        format!("本机显示器 #{}", d + 1)
                    } else {
                        format!("Local Display #{}", d + 1)
                    }
                } else if is_zh {
                    "本机主屏幕".to_string()
                } else {
                    "Local Primary Display".to_string()
                }
            }
            Self::LumeVm { vm_name, .. } => vm_name.clone(),
            Self::DockerSandbox { container_name, .. } => container_name.clone(),
            Self::RemoteNode { display_name, .. } => display_name.clone(),
        }
    }

    pub fn subtitle(&self) -> String {
        match self {
            Self::LocalWindow { pid, window_id, .. } => format!("PID {pid} · #{window_id}"),
            Self::LocalDesktop { display_id, .. } => match display_id {
                Some(d) => format!("local://display/{d}"),
                None => "local://primary".to_string(),
            },
            Self::LumeVm { sandbox_id, .. } => format!("lume://{sandbox_id}"),
            Self::DockerSandbox { sandbox_id, .. } => format!("sandbox://{sandbox_id}"),
            Self::RemoteNode { node_id, .. } => node_id.clone(),
        }
    }
}

/// Honest connection / permission / checkpoint status for a live CUA floating window.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum FloatingCuaConnectionStatus {
    #[default]
    Connecting,
    Live,
    PermissionRequired(String),
    Unavailable(String),
    HumanCheckpoint {
        reason: String,
        message: String,
    },
    Closed(String),
}

impl FloatingCuaConnectionStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Live => "live",
            Self::PermissionRequired(_) => "permission_required",
            Self::Unavailable(_) => "unavailable",
            Self::HumanCheckpoint { .. } => "human_checkpoint",
            Self::Closed(_) => "closed",
        }
    }
}

/// Live per-window state for [`FloatingTabContent::ComputerWindowStream`].
/// Hover-to-pause inline confirmation state for risky CUA actions (60s fail-closed countdown).
#[derive(Debug, Clone, PartialEq)]
pub struct PendingInlineCuaConfirm {
    pub confirm_id: String,
    pub target_description: String,
    pub risk_reason: String,
    pub risk_score: f32,
    pub total_timeout_ms: u64,
    pub remaining_ms: u64,
    pub hovered: bool,
    pub resolved: Option<bool>,
}

impl PendingInlineCuaConfirm {
    pub const DEFAULT_TIMEOUT_MS: u64 = 60_000;

    pub fn new(
        confirm_id: impl Into<String>,
        target_description: impl Into<String>,
        risk_reason: impl Into<String>,
        risk_score: f32,
    ) -> Self {
        Self {
            confirm_id: confirm_id.into(),
            target_description: target_description.into(),
            risk_reason: risk_reason.into(),
            risk_score: risk_score.clamp(0.0, 1.0),
            total_timeout_ms: Self::DEFAULT_TIMEOUT_MS,
            remaining_ms: Self::DEFAULT_TIMEOUT_MS,
            hovered: false,
            resolved: None,
        }
    }

    pub fn set_hovered(&mut self, hovered: bool) {
        self.hovered = hovered;
    }

    /// Advances the fail-closed countdown unless the user is currently hovering the confirm pill.
    /// Returns `Some(false)` when timeout expires (strictly fail-closed).
    pub fn tick(&mut self, elapsed_ms: u64) -> Option<bool> {
        if self.resolved.is_some() {
            return self.resolved;
        }
        if self.hovered {
            return None;
        }
        self.remaining_ms = self.remaining_ms.saturating_sub(elapsed_ms);
        if self.remaining_ms == 0 {
            self.resolved = Some(false);
            return Some(false);
        }
        None
    }

    pub fn resolve(&mut self, approved: bool) -> bool {
        if let Some(prev) = self.resolved {
            return prev;
        }
        self.resolved = Some(approved);
        approved
    }

    /// Fail-closed auto-deny when leaving the active CUA state or switching modes.
    pub fn auto_deny_on_state_exit(&mut self) -> bool {
        self.resolve(false)
    }

    pub fn progress_fraction(&self) -> f32 {
        if self.total_timeout_ms == 0 {
            return 0.0;
        }
        (self.remaining_ms as f32 / self.total_timeout_ms as f32).clamp(0.0, 1.0)
    }

    pub fn remaining_secs(&self) -> u64 {
        self.remaining_ms.div_ceil(1_000)
    }

    pub fn to_pip_prompt(&self) -> CuaPipConfirmPrompt {
        CuaPipConfirmPrompt {
            confirm_id: self.confirm_id.clone(),
            target_description: self.target_description.clone(),
            risk_reason: self.risk_reason.clone(),
            remaining_secs: self.remaining_secs(),
            progress: self.progress_fraction(),
            hovered: self.hovered,
        }
    }
}

/// Active Guide / Answer Card surfaced in the Floating CUA window with mandatory `"Fabushi"`
/// attribution and all Markdown/autolinks stripped (anti-clickjacking).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveCuaAnswerCard {
    pub card_id: String,
    pub brand_header: String,
    pub title: String,
    pub sanitized_body: String,
    pub created_at_ms: u64,
}

impl ActiveCuaAnswerCard {
    pub fn new(
        card_id: impl Into<String>,
        title: impl Into<String>,
        raw_markdown: &str,
        created_at_ms: u64,
    ) -> Self {
        let stripped_md = strip_links(raw_markdown);
        let sanitized_body = stripped_md
            .split_whitespace()
            .map(|tok| {
                let lower = tok.to_ascii_lowercase();
                if lower.starts_with("http://") || lower.starts_with("https://") {
                    "[link removed]"
                } else {
                    tok
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        Self {
            card_id: card_id.into(),
            brand_header: "Fabushi".to_string(),
            title: title.into(),
            sanitized_body,
            created_at_ms,
        }
    }
}

/// Unified CUA 3.0 Desktop UX state embedded per floating CUA stream window.
#[derive(Debug, Clone)]
pub struct FloatingCuaFusionUiState {
    pub interaction_mode: CuaInteractionMode,
    pub drive_consent: bool,
    pub private_app_scope: bool,
    pub private_app_label: Option<String>,
    pub draw_visible: bool,
    pub pointer_tolerance: PointerTolerance,
    pub active_vendor: String,
    pub vendor_consented: bool,
    pub human_yielded_banner: Option<String>,
    pub active_draw_count: usize,
    pub kept_draw_count: usize,
    pub active_answer_card: Option<ActiveCuaAnswerCard>,
    pub pending_confirm: Option<PendingInlineCuaConfirm>,
    pub recent_clocks: Vec<CuaSixClocks>,
    pub dry_run_replay_active: bool,
    pub last_answer_status: Option<String>,
}

impl Default for FloatingCuaFusionUiState {
    fn default() -> Self {
        Self {
            interaction_mode: CuaInteractionMode::Background,
            drive_consent: false,
            private_app_scope: false,
            private_app_label: None,
            draw_visible: false,
            pointer_tolerance: PointerTolerance::Standard,
            active_vendor: "Fabushi AI".to_string(),
            vendor_consented: true,
            human_yielded_banner: None,
            active_draw_count: 0,
            kept_draw_count: 0,
            active_answer_card: None,
            pending_confirm: None,
            recent_clocks: Vec::new(),
            dry_run_replay_active: false,
            last_answer_status: None,
        }
    }
}

impl FloatingCuaFusionUiState {
    pub fn mode_badge_label_and_color(&self, is_zh: bool) -> (&'static str, u32) {
        match self.interaction_mode {
            CuaInteractionMode::DryRun => (if is_zh { "演练" } else { "Dry-Run" }, 0x64748B),
            CuaInteractionMode::Background => (if is_zh { "后台" } else { "Background" }, 0x3B82F6),
            CuaInteractionMode::Drive => (if is_zh { "直控" } else { "Drive" }, 0xF59E0B),
            CuaInteractionMode::Guide => (if is_zh { "引导" } else { "Guide" }, 0x8B5CF6),
        }
    }

    pub fn vendor_disclosure_status(&self, streaming_active: bool, is_zh: bool) -> String {
        let vendor = if self.active_vendor.trim().is_empty() {
            "Fabushi AI"
        } else {
            self.active_vendor.trim()
        };
        if streaming_active {
            if is_zh {
                format!("画面 → {vendor}")
            } else {
                format!("Screen → {vendor}")
            }
        } else if is_zh {
            format!("仅在提问时共享给 {vendor}")
        } else {
            format!("Shared with {vendor} when you ask")
        }
    }

    pub fn next_pointer_tolerance(current: PointerTolerance) -> PointerTolerance {
        match current {
            PointerTolerance::Sensitive => PointerTolerance::Standard,
            PointerTolerance::Standard => PointerTolerance::Assistive,
            PointerTolerance::Assistive => PointerTolerance::Sensitive,
        }
    }
}

#[derive(Clone)]
pub struct FloatingComputerStreamState {
    pub stream_id: String,
    pub node_id: String,
    pub source: FloatingCuaSourceKind,
    pub target: StreamTargetKind,
    pub mode: WindowStreamMode,
    pub controller: TakeoverController,
    pub status: FloatingCuaConnectionStatus,
    pub media_ticket: Option<WindowStreamTicketDto>,
    pub guestd_endpoint_loopback: Option<String>,
    pub latest_frame: Option<Arc<gpui::RenderImage>>,
    pub frame_width: u32,
    pub frame_height: u32,
    pub target_logical_bounds: Option<[i32; 4]>,
    pub frame_seq: u64,
    pub fps_estimate: f32,
    pub last_frame_ms: i64,
    pub last_frame_age_ms: u64,
    pub target_idle: bool,
    pub paused: bool,
    pub active_step_label: Option<String>,
    pub agent_cursors: Vec<AgentCursorPresenceDto>,
    pub checkpoint_banner: Option<(String, String)>,
    pub viewport_bounds: Arc<std::sync::Mutex<Option<Bounds<Pixels>>>>,
    pub human_lease_session_id: Option<String>,
    pub timeline_open: bool,
    pub timeline_selected_step: Option<usize>,
    pub timeline_show_after: bool,
    /// 0 = After frame, 1 = Click-Marker frame (`click_marker_frame_b64`), 2 = Before frame.
    pub timeline_frame_view: u8,
    pub timeline_playing: bool,
    pub is_replay_only: bool,
    pub replay_cached_frame: Option<Arc<gpui::RenderImage>>,
    pub replay_cached_dims: (u32, u32),
    pub replay_cached_key: Option<(String, usize, u8, usize)>,
    pub trajectory: Option<CuaTrajectoryDto>,
    pub ffmpeg_export_status: Option<String>,
    pub quick_launcher_open: bool,
    pub pip_open: bool,
    pub pip_presentation: CuaPipPresentationMode,
    pub pre_takeover_window_size: Option<(f32, f32, f32, f32)>,
    pub pre_timeline_window_size: Option<(f32, f32, f32, f32)>,
    pub active_mouse_button: Option<MouseButton>,
    pub last_mouse_move_at: Option<Instant>,
    pub last_error: Option<String>,
    pub fusion_ui: FloatingCuaFusionUiState,
}

impl FloatingComputerStreamState {
    /// Constructs a local single-window stream state (never whole-desktop mirror).
    pub fn new_local_window(
        pid: u32,
        window_id: u64,
        app_name: impl Into<String>,
        window_title: impl Into<String>,
    ) -> Self {
        let app_s = app_name.into();
        let title_s = window_title.into();
        Self {
            stream_id: format!("local-win-{pid}-{window_id}"),
            node_id: "local:desktop".to_string(),
            source: FloatingCuaSourceKind::LocalWindow {
                pid,
                window_id,
                app_name: app_s.clone(),
                window_title: title_s.clone(),
            },
            target: StreamTargetKind::Window {
                pid,
                window_id,
                app_name: app_s,
                title: title_s,
            },
            mode: WindowStreamMode::Watch,
            controller: TakeoverController::Agent,
            status: FloatingCuaConnectionStatus::Connecting,
            media_ticket: None,
            guestd_endpoint_loopback: None,
            latest_frame: None,
            frame_width: 0,
            frame_height: 0,
            target_logical_bounds: None,
            frame_seq: 0,
            fps_estimate: 0.0,
            last_frame_ms: 0,
            last_frame_age_ms: 0,
            target_idle: false,
            paused: false,
            active_step_label: None,
            agent_cursors: Vec::new(),
            checkpoint_banner: None,
            viewport_bounds: Arc::new(std::sync::Mutex::new(None)),
            human_lease_session_id: None,
            timeline_open: false,
            timeline_selected_step: None,
            timeline_show_after: true,
            timeline_frame_view: 0,
            timeline_playing: false,
            is_replay_only: false,
            replay_cached_frame: None,
            replay_cached_dims: (0, 0),
            replay_cached_key: None,
            trajectory: None,
            ffmpeg_export_status: None,
            quick_launcher_open: false,
            pip_open: false,
            pip_presentation: CuaPipPresentationMode::ExpandedPip,
            pre_takeover_window_size: None,
            pre_timeline_window_size: None,
            active_mouse_button: None,
            last_mouse_move_at: None,
            last_error: None,
            fusion_ui: FloatingCuaFusionUiState::default(),
        }
    }

    /// Constructs a dedicated Trajectory Replay window (never stuck in `Connecting` live stream
    /// state) pre-loaded with `trajectory` and its decoded replay frame cache.
    pub fn new_trajectory_replay(trajectory: CuaTrajectoryDto) -> Self {
        let title_clean = if trajectory.title.trim().is_empty() {
            "Fabushi Trajectory Replay".to_string()
        } else {
            trajectory.title.clone()
        };
        let stream_id = format!("trajectory-replay-{}", trajectory.trajectory_id);
        let node_id = if trajectory.node_id.trim().is_empty() {
            "local:desktop".to_string()
        } else {
            trajectory.node_id.clone()
        };
        let mut st = Self {
            stream_id,
            node_id,
            source: FloatingCuaSourceKind::LocalWindow {
                pid: 0,
                window_id: 0,
                app_name: title_clean.clone(),
                window_title: String::new(),
            },
            target: StreamTargetKind::Window {
                pid: 0,
                window_id: 0,
                app_name: title_clean,
                title: String::new(),
            },
            mode: WindowStreamMode::Watch,
            controller: TakeoverController::Agent,
            status: FloatingCuaConnectionStatus::Closed("trajectory_replay".to_string()),
            media_ticket: None,
            guestd_endpoint_loopback: None,
            latest_frame: None,
            frame_width: 0,
            frame_height: 0,
            target_logical_bounds: None,
            frame_seq: 0,
            fps_estimate: 0.0,
            last_frame_ms: 0,
            last_frame_age_ms: 0,
            target_idle: false,
            paused: false,
            active_step_label: None,
            agent_cursors: Vec::new(),
            checkpoint_banner: None,
            viewport_bounds: Arc::new(std::sync::Mutex::new(None)),
            human_lease_session_id: None,
            timeline_open: true,
            timeline_selected_step: None,
            timeline_show_after: true,
            timeline_frame_view: 0,
            timeline_playing: false,
            is_replay_only: true,
            replay_cached_frame: None,
            replay_cached_dims: (0, 0),
            replay_cached_key: None,
            trajectory: None,
            ffmpeg_export_status: None,
            quick_launcher_open: false,
            pip_open: false,
            pip_presentation: CuaPipPresentationMode::ExpandedPip,
            pre_takeover_window_size: None,
            pre_timeline_window_size: None,
            active_mouse_button: None,
            last_mouse_move_at: None,
            last_error: None,
            fusion_ui: FloatingCuaFusionUiState::default(),
        };
        st.set_trajectory(trajectory);
        st
    }

    /// Constructs a local desktop live stream state backed directly by `WindowStreamHub`.
    pub fn new_local_desktop(display_id: Option<u32>, display_label: impl Into<String>) -> Self {
        let lbl = display_label.into();
        let sid = match display_id {
            Some(d) => format!("local-desktop-{d}"),
            None => "local-desktop-primary".to_string(),
        };
        Self {
            stream_id: sid,
            node_id: "local:desktop".to_string(),
            source: FloatingCuaSourceKind::LocalDesktop {
                display_id,
                display_label: lbl,
            },
            target: StreamTargetKind::Desktop { display_id },
            mode: WindowStreamMode::Watch,
            controller: TakeoverController::Agent,
            status: FloatingCuaConnectionStatus::Connecting,
            media_ticket: None,
            guestd_endpoint_loopback: None,
            latest_frame: None,
            frame_width: 0,
            frame_height: 0,
            target_logical_bounds: None,
            frame_seq: 0,
            fps_estimate: 0.0,
            last_frame_ms: 0,
            last_frame_age_ms: 0,
            target_idle: false,
            paused: false,
            active_step_label: None,
            agent_cursors: Vec::new(),
            checkpoint_banner: None,
            viewport_bounds: Arc::new(std::sync::Mutex::new(None)),
            human_lease_session_id: None,
            timeline_open: false,
            timeline_selected_step: None,
            timeline_show_after: true,
            timeline_frame_view: 0,
            timeline_playing: false,
            is_replay_only: false,
            replay_cached_frame: None,
            replay_cached_dims: (0, 0),
            replay_cached_key: None,
            trajectory: None,
            ffmpeg_export_status: None,
            quick_launcher_open: false,
            pip_open: false,
            pip_presentation: CuaPipPresentationMode::ExpandedPip,
            pre_takeover_window_size: None,
            pre_timeline_window_size: None,
            active_mouse_button: None,
            last_mouse_move_at: None,
            last_error: None,
            fusion_ui: FloatingCuaFusionUiState::default(),
        }
    }

    /// Constructs a sandbox (Lume VM or Docker Sandbox) live floating stream state from an attachment DTO.
    pub fn new_sandbox(
        attachment: SandboxStreamAttachmentDto,
        display_name: impl Into<String>,
    ) -> Self {
        let name = display_name.into();
        let rt_low = attachment.runtime_kind.trim().to_ascii_lowercase();
        let source = if rt_low.contains("lume") {
            FloatingCuaSourceKind::LumeVm {
                sandbox_id: attachment.sandbox_id.clone(),
                vm_name: name,
            }
        } else {
            FloatingCuaSourceKind::DockerSandbox {
                sandbox_id: attachment.sandbox_id.clone(),
                container_name: name,
            }
        };
        let target = attachment
            .media_ticket
            .as_ref()
            .map(|t| t.target.clone())
            .unwrap_or_default();
        let stream_id = attachment
            .media_ticket
            .as_ref()
            .map(|t| t.session_id.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("sandbox-{}", attachment.sandbox_id));
        Self {
            stream_id,
            node_id: attachment.sandbox_id.clone(),
            source,
            target,
            mode: WindowStreamMode::Watch,
            controller: TakeoverController::Agent,
            status: if attachment.is_loopback_endpoint() {
                FloatingCuaConnectionStatus::Connecting
            } else {
                FloatingCuaConnectionStatus::Unavailable(
                    "Refused non-loopback guestd endpoint".to_string(),
                )
            },
            media_ticket: attachment.media_ticket,
            guestd_endpoint_loopback: Some(attachment.guestd_endpoint_loopback),
            latest_frame: None,
            frame_width: 0,
            frame_height: 0,
            target_logical_bounds: None,
            frame_seq: 0,
            fps_estimate: 0.0,
            last_frame_ms: 0,
            last_frame_age_ms: 0,
            target_idle: false,
            paused: false,
            active_step_label: None,
            agent_cursors: Vec::new(),
            checkpoint_banner: None,
            viewport_bounds: Arc::new(std::sync::Mutex::new(None)),
            human_lease_session_id: None,
            timeline_open: false,
            timeline_selected_step: None,
            timeline_show_after: true,
            timeline_frame_view: 0,
            timeline_playing: false,
            is_replay_only: false,
            replay_cached_frame: None,
            replay_cached_dims: (0, 0),
            replay_cached_key: None,
            trajectory: None,
            ffmpeg_export_status: None,
            quick_launcher_open: false,
            pip_open: false,
            pip_presentation: CuaPipPresentationMode::ExpandedPip,
            pre_takeover_window_size: None,
            pre_timeline_window_size: None,
            active_mouse_button: None,
            last_mouse_move_at: None,
            last_error: None,
            fusion_ui: FloatingCuaFusionUiState::default(),
        }
    }

    /// Constructs a floating stream state from a `ComputerWindowStreamEventDto`.
    pub fn from_stream_event(ev: &ComputerWindowStreamEventDto) -> Self {
        Self::from_stream_event_with_local_device(ev, None, None)
    }

    /// Constructs a floating stream state while matching this machine's local device/host ID.
    pub fn from_stream_event_with_local_device(
        ev: &ComputerWindowStreamEventDto,
        local_device_id: Option<&str>,
        current_host_node_id: Option<&str>,
    ) -> Self {
        let (ticket, mode, runtime_kind) = match &ev.kind {
            ComputerWindowStreamEventKind::StreamOpened {
                ticket,
                mode,
                runtime_kind,
            } => (ticket.clone(), *mode, runtime_kind.as_deref()),
            _ => (None, WindowStreamMode::Watch, None),
        };
        let source = FloatingCuaSourceKind::from_event_with_local_device(
            &ev.node_id,
            &ev.target,
            runtime_kind,
            local_device_id,
            current_host_node_id,
        );
        let stream_id = if !ev.session_id.trim().is_empty() {
            ev.session_id.clone()
        } else {
            format!("cua-stream-{}", ev.node_id)
        };
        let mut state = Self {
            stream_id,
            node_id: ev.node_id.clone(),
            source,
            target: ev.target.clone(),
            mode,
            controller: TakeoverController::Agent,
            status: FloatingCuaConnectionStatus::Connecting,
            media_ticket: ticket,
            guestd_endpoint_loopback: None,
            latest_frame: None,
            frame_width: 0,
            frame_height: 0,
            target_logical_bounds: None,
            frame_seq: 0,
            fps_estimate: 0.0,
            last_frame_ms: ev.timestamp_ms,
            last_frame_age_ms: 0,
            target_idle: false,
            paused: false,
            active_step_label: None,
            agent_cursors: Vec::new(),
            checkpoint_banner: None,
            viewport_bounds: Arc::new(std::sync::Mutex::new(None)),
            human_lease_session_id: None,
            timeline_open: false,
            timeline_selected_step: None,
            timeline_show_after: true,
            timeline_frame_view: 0,
            timeline_playing: false,
            is_replay_only: false,
            replay_cached_frame: None,
            replay_cached_dims: (0, 0),
            replay_cached_key: None,
            trajectory: None,
            ffmpeg_export_status: None,
            quick_launcher_open: false,
            pip_open: false,
            pip_presentation: CuaPipPresentationMode::ExpandedPip,
            pre_takeover_window_size: None,
            pre_timeline_window_size: None,
            active_mouse_button: None,
            last_mouse_move_at: None,
            last_error: None,
            fusion_ui: FloatingCuaFusionUiState::default(),
        };
        state.apply_event_in_place_with_local_device(ev, local_device_id, current_host_node_id);
        state
    }

    /// Applies an incoming `WindowStreamFrameDto`, decoding real image bytes into `RenderImage`
    /// and evicting the previous GPU atlas handle cleanly.
    pub fn apply_stream_frame(&mut self, frame: &WindowStreamFrameDto) -> bool {
        let mut decoded_ok = false;
        if !frame.payload_b64.trim().is_empty() {
            if let Some((img, w, h)) = decode_frame_payload_to_render_image(
                &frame.codec,
                &frame.payload_b64,
                frame.width,
                frame.height,
            ) {
                replace_render_image_slot(&mut self.latest_frame, Some(img));
                self.frame_width = w;
                self.frame_height = h;
                decoded_ok = true;
            }
        }
        if frame.seq > 0 {
            self.frame_seq = frame.seq;
        }
        if frame.timestamp_ms > 0 {
            if self.last_frame_ms > 0 && frame.timestamp_ms > self.last_frame_ms {
                let dt_ms = (frame.timestamp_ms - self.last_frame_ms).max(1) as f32;
                let instant_fps = (1000.0 / dt_ms).clamp(0.1, 120.0);
                self.fps_estimate = if self.fps_estimate <= 0.01 {
                    instant_fps
                } else {
                    self.fps_estimate * 0.75 + instant_fps * 0.25
                };
            }
            self.last_frame_ms = frame.timestamp_ms;
            self.last_frame_age_ms = 0;
            self.target_idle = false;
        }
        if !frame.cursor_overlay.is_empty() {
            for c in &frame.cursor_overlay {
                if let Some(bounds) = c.target_window_bounds {
                    if bounds[2] > 0 && bounds[3] > 0 {
                        self.target_logical_bounds = Some(bounds);
                    }
                }
            }
            self.agent_cursors = frame.cursor_overlay.clone();
        }
        if decoded_ok {
            if !matches!(self.status, FloatingCuaConnectionStatus::HumanCheckpoint { .. }) {
                self.status = FloatingCuaConnectionStatus::Live;
            }
            self.last_error = None;
        }
        decoded_ok
    }

    /// Upserts an individual Agent/Human cursor into `agent_cursors` and refreshes live HUD metadata.
    pub fn apply_cursor_update(&mut self, cursor: AgentCursorPresenceDto) {
        if let Some(bounds) = cursor.target_window_bounds {
            if bounds[2] > 0 && bounds[3] > 0 {
                self.target_logical_bounds = Some(bounds);
            }
        }
        if !cursor.is_human {
            let act = cursor
                .active_action
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let target_part = cursor
                .target_chip
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match (act, target_part) {
                (Some(a), Some(t)) => self.active_step_label = Some(format!("{a} · {t}")),
                (Some(a), None) => self.active_step_label = Some(a.to_string()),
                _ => {}
            }
        }
        if let Some(existing) = self
            .agent_cursors
            .iter_mut()
            .find(|c| c.session_id == cursor.session_id)
        {
            *existing = cursor;
        } else {
            if self.agent_cursors.len() >= 16 {
                self.agent_cursors.remove(0);
            }
            self.agent_cursors.push(cursor);
        }
    }

    /// Applies an event payload in-place to an existing floating CUA window state.
    pub fn apply_event_in_place(&mut self, ev: &ComputerWindowStreamEventDto) {
        self.apply_event_in_place_with_local_device(ev, None, None);
    }

    /// Applies an event payload in-place while recognizing this machine's local device/host ID.
    pub fn apply_event_in_place_with_local_device(
        &mut self,
        ev: &ComputerWindowStreamEventDto,
        local_device_id: Option<&str>,
        current_host_node_id: Option<&str>,
    ) {
        if !ev.node_id.trim().is_empty() {
            self.node_id = ev.node_id.clone();
        }
        if matches!(ev.target, StreamTargetKind::Window { .. }) || self.target.is_desktop() {
            self.target = ev.target.clone();
        }
        match &ev.kind {
            ComputerWindowStreamEventKind::StreamOpened {
                ticket,
                mode,
                runtime_kind,
            } => {
                if let Some(t) = ticket {
                    self.media_ticket = Some(t.clone());
                }
                if self.mode != WindowStreamMode::SystemPip
                    && self.controller != TakeoverController::User
                    && self.human_lease_session_id.is_none()
                {
                    self.mode = *mode;
                }
                self.source = FloatingCuaSourceKind::from_event_with_local_device(
                    &ev.node_id,
                    &ev.target,
                    runtime_kind.as_deref(),
                    local_device_id,
                    current_host_node_id,
                );
                if !matches!(self.status, FloatingCuaConnectionStatus::Live) {
                    self.status = FloatingCuaConnectionStatus::Connecting;
                }
                self.last_error = None;
            }
            ComputerWindowStreamEventKind::FrameUpdated { frame } => {
                self.apply_stream_frame(frame);
            }
            ComputerWindowStreamEventKind::AgentCursorMoved { cursor } => {
                self.apply_cursor_update(cursor.clone());
            }
            ComputerWindowStreamEventKind::HumanCheckpointTriggered { reason, message } => {
                self.checkpoint_banner = Some((reason.clone(), message.clone()));
                self.status = FloatingCuaConnectionStatus::HumanCheckpoint {
                    reason: reason.clone(),
                    message: message.clone(),
                };
            }
            ComputerWindowStreamEventKind::TakeoverStateChanged { controller } => match controller {
                TakeoverController::User => {
                    self.controller = TakeoverController::User;
                    if self.mode != WindowStreamMode::SystemPip {
                        self.mode = WindowStreamMode::Interactive;
                    }
                }
                TakeoverController::Agent => {
                    // Never allow an external Agent lease event to silently flip UI to Watch while
                    // this floating window still holds an active human takeover lease in RemoteControlHub.
                    if let Some(ref sid) = self.human_lease_session_id {
                        if shared_remote_engine().hub.get_session(sid).is_some() {
                            return;
                        }
                        self.human_lease_session_id = None;
                    }
                    self.controller = TakeoverController::Agent;
                    self.paused = false;
                    if self.mode == WindowStreamMode::Interactive {
                        self.mode = WindowStreamMode::Watch;
                    }
                    self.checkpoint_banner = None;
                    if self.latest_frame.is_some() {
                        self.status = FloatingCuaConnectionStatus::Live;
                    }
                }
            },
            ComputerWindowStreamEventKind::StreamClosed { reason } => {
                if let Some(sid) = self.human_lease_session_id.take() {
                    let engine = shared_remote_engine();
                    engine.hub.disconnect_session(&sid);
                    engine.poll_kill_switch_events();
                }
                self.controller = TakeoverController::Agent;
                if self.mode == WindowStreamMode::Interactive {
                    self.mode = WindowStreamMode::Watch;
                }
                self.active_mouse_button = None;
                self.status = FloatingCuaConnectionStatus::Closed(reason.clone());
                self.agent_cursors.clear();
                self.checkpoint_banner = None;
                self.paused = false;
            }
        }
    }

    pub fn is_interactive(&self) -> bool {
        self.mode == WindowStreamMode::Interactive || self.controller == TakeoverController::User
    }

    pub fn display_title(&self, is_zh: bool) -> String {
        self.source.display_title(is_zh)
    }

    pub fn display_mapping(&self) -> DisplayMappingSpec {
        let w = self.frame_width.max(640);
        let h = self.frame_height.max(360);
        let (lw, lh, ox, oy) = match self.target_logical_bounds {
            Some([bx, by, bw, bh]) if bw > 0 && bh > 0 => (bw as u32, bh as u32, bx, by),
            _ => (w, h, 0, 0),
        };
        DisplayMappingSpec::from_explicit(0, ox, oy, w, h, lw, lh, 100)
    }

    pub fn map_pointer_coords(&self, pos: Point<Pixels>) -> NormalizedPointerCoords {
        let display = self.display_mapping();
        if let Ok(guard) = self.viewport_bounds.lock() {
            if let Some(b) = *guard {
                return map_viewport_point_to_remote(
                    f32::from(pos.x),
                    f32::from(pos.y),
                    f32::from(b.origin.x),
                    f32::from(b.origin.y),
                    f32::from(b.size.width),
                    f32::from(b.size.height),
                    &display,
                    ViewportFitMode::Fit,
                );
            }
        }
        NormalizedPointerCoords {
            nx: 0.5,
            ny: 0.5,
            logical_x: (display.logical_width * 0.5).round() as i32,
            logical_y: (display.logical_height * 0.5).round() as i32,
            display_id: 0,
            inside_frame: true,
        }
    }

    /// Resolves `(base64_payload, actual_frame_view)` for `step` given requested `frame_view`
    /// (`0 = After`, `1 = ClickMarker`, `2 = Before`), falling back cleanly to any available frame.
    pub fn resolve_step_frame_payload(
        step: &TrajectoryStepDto,
        frame_view: u8,
    ) -> Option<(&str, u8)> {
        fn non_empty(opt: &Option<String>) -> Option<&str> {
            opt.as_deref().map(str::trim).filter(|s| !s.is_empty())
        }
        let candidates: [(Option<&str>, u8); 3] = match frame_view {
            1 => [
                (non_empty(&step.click_marker_frame_b64), 1),
                (non_empty(&step.before_frame_b64), 2),
                (non_empty(&step.after_frame_b64), 0),
            ],
            2 => [
                (non_empty(&step.before_frame_b64), 2),
                (non_empty(&step.click_marker_frame_b64), 1),
                (non_empty(&step.after_frame_b64), 0),
            ],
            _ => [
                (non_empty(&step.after_frame_b64), 0),
                (non_empty(&step.click_marker_frame_b64), 1),
                (non_empty(&step.before_frame_b64), 2),
            ],
        };
        candidates
            .into_iter()
            .find_map(|(opt, actual)| opt.map(|b64| (b64, actual)))
    }

    /// Returns the effective frame view (`0 = After`, `1 = ClickMarker`, `2 = Before`) currently
    /// displayed for the selected trajectory step.
    pub fn resolved_replay_frame_view(&self) -> Option<u8> {
        let step = self.selected_trajectory_step()?;
        Self::resolve_step_frame_payload(step, self.timeline_frame_view).map(|(_, v)| v)
    }

    /// Refreshes `replay_cached_frame` for the currently selected trajectory step and frame view
    /// without re-decoding unchanged frames or leaking GPU texture atlas handles.
    pub fn sync_replay_frame_cache(&mut self) -> bool {
        let resolved = self.trajectory.as_ref().and_then(|traj| {
            if traj.steps.is_empty() {
                return None;
            }
            let sel_idx = self
                .timeline_selected_step
                .unwrap_or(traj.steps.len().saturating_sub(1))
                .min(traj.steps.len().saturating_sub(1));
            let step = traj.steps.get(sel_idx)?;
            let payload_opt = Self::resolve_step_frame_payload(step, self.timeline_frame_view);
            let payload_len = payload_opt.map(|(b64, _)| b64.len()).unwrap_or(0);
            let key = (
                traj.trajectory_id.clone(),
                sel_idx,
                self.timeline_frame_view,
                payload_len,
            );
            Some((key, payload_opt.map(|(b64, _)| b64.to_string())))
        });

        let Some((key, payload_opt)) = resolved else {
            self.replay_cached_key = None;
            self.replay_cached_dims = (0, 0);
            replace_render_image_slot(&mut self.replay_cached_frame, None);
            return false;
        };

        if self.replay_cached_key.as_ref() == Some(&key)
            && (self.replay_cached_frame.is_some() || payload_opt.is_none())
        {
            return self.replay_cached_frame.is_some();
        }

        let decoded = payload_opt
            .as_deref()
            .and_then(|b64| decode_frame_payload_to_render_image("auto", b64, 0, 0));
        match decoded {
            Some((img, w, h)) => {
                replace_render_image_slot(&mut self.replay_cached_frame, Some(img));
                self.replay_cached_dims = (w, h);
                self.replay_cached_key = Some(key);
                true
            }
            None => {
                replace_render_image_slot(&mut self.replay_cached_frame, None);
                self.replay_cached_dims = (0, 0);
                self.replay_cached_key = Some(key);
                false
            }
        }
    }

    pub fn set_trajectory(&mut self, trajectory: CuaTrajectoryDto) {
        let prev = self.trajectory.take();
        let merged = merge_cua_trajectories(Some(trajectory), prev)
            .expect("primary trajectory is Some");
        let last_idx = merged.steps.len().checked_sub(1);
        if let Some(last_step) = merged.steps.last() {
            let step_num = last_step.step_index + 1;
            self.active_step_label = Some(format!(
                "#{step_num} · {}",
                last_step.action_name.trim()
            ));
        }
        self.trajectory = Some(merged);
        if self.timeline_selected_step.is_none() {
            self.timeline_selected_step = last_idx;
        } else if let (Some(sel), Some(max_i)) = (self.timeline_selected_step, last_idx) {
            if sel > max_i {
                self.timeline_selected_step = Some(max_i);
            }
        }
        self.sync_replay_frame_cache();
    }

    pub fn selected_trajectory_step(&self) -> Option<&TrajectoryStepDto> {
        let traj = self.trajectory.as_ref()?;
        if traj.steps.is_empty() {
            return None;
        }
        let idx = self
            .timeline_selected_step
            .unwrap_or(traj.steps.len().saturating_sub(1))
            .min(traj.steps.len().saturating_sub(1));
        traj.steps.get(idx)
    }

    pub fn scrub_step(&mut self, idx: usize) {
        if let Some(traj) = self.trajectory.as_ref() {
            if !traj.steps.is_empty() {
                self.timeline_selected_step = Some(idx.min(traj.steps.len() - 1));
            }
        }
        self.sync_replay_frame_cache();
    }

    pub fn step_prev(&mut self) {
        if let Some(cur) = self.timeline_selected_step {
            self.timeline_selected_step = Some(cur.saturating_sub(1));
        } else if let Some(traj) = self.trajectory.as_ref() {
            if !traj.steps.is_empty() {
                self.timeline_selected_step = Some(traj.steps.len() - 1);
            }
        }
        self.sync_replay_frame_cache();
    }

    pub fn step_next(&mut self) {
        if let Some(traj) = self.trajectory.as_ref() {
            if traj.steps.is_empty() {
                return;
            }
            let max_i = traj.steps.len() - 1;
            let cur = self.timeline_selected_step.unwrap_or(0);
            self.timeline_selected_step = Some((cur + 1).min(max_i));
        }
        self.sync_replay_frame_cache();
    }

    pub fn set_timeline_frame_view(&mut self, view: u8) {
        self.timeline_frame_view = view % 3;
        self.timeline_show_after = self.timeline_frame_view != 2;
        self.sync_replay_frame_cache();
    }

    pub fn cycle_timeline_frame_view(&mut self) {
        self.set_timeline_frame_view((self.timeline_frame_view + 1) % 3);
    }

    /// Prepares the trajectory selection for starting auto-playback:
    /// - Multi-step trajectories at the final step rewind cleanly to step 0.
    /// - Single-step trajectories rewind to the earliest available frame (`Before -> ClickMarker -> After`)
    ///   so even a 1-step trajectory visibly replays the action transition.
    pub fn prepare_replay_playback_start(&mut self) -> bool {
        let Some(traj) = self.trajectory.as_ref() else {
            self.timeline_playing = false;
            return false;
        };
        if traj.steps.is_empty() {
            self.timeline_playing = false;
            return false;
        }
        if traj.steps.len() == 1 {
            self.timeline_selected_step = Some(0);
            let step = &traj.steps[0];
            let views = Self::available_chronological_views(step);
            if let Some(&first_view) = views.first() {
                self.timeline_frame_view = first_view;
                self.timeline_show_after = first_view != 2;
            }
        } else {
            let max_i = traj.steps.len() - 1;
            let cur = self.timeline_selected_step.unwrap_or(max_i);
            if cur >= max_i {
                self.timeline_selected_step = Some(0);
            }
        }
        self.timeline_playing = true;
        self.sync_replay_frame_cache();
        true
    }

    /// Advances trajectory playback by one tick. Returns `true` while playback should keep
    /// running, or `false` once the final step/frame has finished playing.
    pub fn advance_replay_playback_tick(&mut self) -> bool {
        if !self.timeline_playing || !self.timeline_open {
            self.timeline_playing = false;
            return false;
        }
        let Some(traj) = self.trajectory.as_ref() else {
            self.timeline_playing = false;
            return false;
        };
        if traj.steps.is_empty() {
            self.timeline_playing = false;
            return false;
        }
        if traj.steps.len() == 1 {
            let views = Self::available_chronological_views(&traj.steps[0]);
            if let Some(pos) = views.iter().position(|&v| v == self.timeline_frame_view) {
                if pos + 1 < views.len() {
                    let next_view = views[pos + 1];
                    self.set_timeline_frame_view(next_view);
                    return true;
                }
            }
            self.timeline_playing = false;
            return false;
        }
        let max_i = traj.steps.len() - 1;
        let cur = self.timeline_selected_step.unwrap_or(0);
        if cur < max_i {
            self.scrub_step(cur + 1);
            true
        } else {
            self.timeline_playing = false;
            false
        }
    }

    fn available_chronological_views(step: &TrajectoryStepDto) -> Vec<u8> {
        let mut views = Vec::with_capacity(3);
        if non_empty_frame(&step.before_frame_b64) {
            views.push(2);
        }
        if non_empty_frame(&step.click_marker_frame_b64) {
            views.push(1);
        }
        if non_empty_frame(&step.after_frame_b64) {
            views.push(0);
        }
        views
    }

    /// Produces a safe observational summary for `<fabushi_chat_floating_tabs nonce="...">`
    /// bot context awareness. NEVER includes bearer tokens, media ticket secrets, or credentials.
    pub fn build_bot_context_summary(&self) -> String {
        let mut lines = vec![
            format!("Source: {}", self.source.badge_label(false)),
            format!("Title: {}", self.source.display_title(false)),
            format!("Target: {}", self.target.display_label()),
            format!("Node: {}", self.node_id),
            format!("Mode: {}", self.mode.as_str()),
            format!("Controller: {}", self.controller.as_str()),
            format!("Status: {}", self.status.as_str()),
        ];
        if self.frame_width > 0 && self.frame_height > 0 {
            lines.push(format!(
                "LiveFrame: {}x{} (seq={})",
                self.frame_width, self.frame_height, self.frame_seq
            ));
        }
        if let Some((ref reason, ref msg)) = self.checkpoint_banner {
            lines.push(format!("HumanCheckpoint: {reason} — {msg}"));
        }
        if let Some(ref traj) = self.trajectory {
            lines.push(format!("TrajectorySteps: {}", traj.steps.len()));
        }
        lines.join("\n")
    }

    /// Builds a snapshot suitable for syncing into a detached always-on-top [`CuaPipWindowView`].
    pub fn to_pip_shared_state(
        &self,
        window_id: &str,
        bound_chat_id: u64,
        is_zh: bool,
        palette: TdesktopThemePalette,
    ) -> CuaPipSharedState {
        let status = match &self.status {
            FloatingCuaConnectionStatus::Connecting => CuaPipStatus::Connecting,
            FloatingCuaConnectionStatus::Live => CuaPipStatus::Live,
            FloatingCuaConnectionStatus::PermissionRequired(m) => {
                CuaPipStatus::PermissionRequired(m.clone())
            }
            FloatingCuaConnectionStatus::Unavailable(m) => CuaPipStatus::Unavailable(m.clone()),
            FloatingCuaConnectionStatus::HumanCheckpoint { reason, message } => {
                CuaPipStatus::HumanCheckpoint {
                    reason: reason.clone(),
                    message: message.clone(),
                }
            }
            FloatingCuaConnectionStatus::Closed(m) => CuaPipStatus::Closed(m.clone()),
        };
        let latest_agent_cursor = self
            .agent_cursors
            .iter()
            .rev()
            .find(|c| !is_local_human_takeover_cursor(c));
        let key_combo_chip = latest_agent_cursor
            .and_then(|c| c.key_combo_chip.clone())
            .filter(|s| !s.trim().is_empty());
        let delivery_chip = latest_agent_cursor
            .and_then(|c| c.delivery_chip.clone())
            .filter(|s| !s.trim().is_empty());
        let target_chip = latest_agent_cursor
            .and_then(|c| c.target_chip.clone())
            .filter(|s| !s.trim().is_empty());
        let (mode_label, mode_color) = self.fusion_ui.mode_badge_label_and_color(is_zh);
        CuaPipSharedState {
            window_id: window_id.to_string(),
            bound_chat_id,
            title: self.display_title(is_zh),
            source_badge: self.source.badge_label(is_zh).to_string(),
            source_color_hex: self.source.badge_color_hex(),
            mode: if self.is_interactive() {
                CuaPipDisplayMode::Interactive
            } else {
                CuaPipDisplayMode::Watch
            },
            presentation: self.pip_presentation,
            interaction_mode_label: mode_label.to_string(),
            interaction_mode_color_hex: mode_color,
            human_yielded_banner: self.fusion_ui.human_yielded_banner.clone(),
            active_draw_count: self.fusion_ui.active_draw_count,
            pending_confirm: self
                .fusion_ui
                .pending_confirm
                .as_ref()
                .filter(|c| c.resolved.is_none())
                .map(PendingInlineCuaConfirm::to_pip_prompt),
            paused: self.paused,
            controller: self.controller.as_str().to_string(),
            status,
            latest_frame: self.latest_frame.clone(),
            frame_width: self.frame_width,
            frame_height: self.frame_height,
            logical_bounds: self.target_logical_bounds,
            agent_cursors: self.agent_cursors.clone(),
            active_step_label: self.active_step_label.clone(),
            key_combo_chip,
            delivery_chip,
            target_chip,
            last_frame_age_ms: self.last_frame_age_ms,
            target_idle: self.target_idle,
            trajectory_steps_count: self
                .trajectory
                .as_ref()
                .map(|t| t.steps.len())
                .unwrap_or(0),
            fps_estimate: self.fps_estimate,
            can_focus_target_app: matches!(self.source, FloatingCuaSourceKind::LocalWindow { .. }),
            is_zh,
            palette,
        }
    }
}

/// Outcome returned by [`ShellFloatingTabsState::apply_cua_stream_event`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CuaStreamEventOutcome {
    /// Ignored because the event carried no `bound_chat_id`.
    IgnoredNoChat,
    /// Suppressed because the user explicitly closed/dismissed this stream in this chat.
    SuppressedByUserDismiss { chat_id: u64, stream_id: String },
    /// Auto-opened a new bottom-right floating CUA software window in `chat_id`.
    Opened {
        chat_id: u64,
        window_id: String,
        stream_id: String,
    },
    /// Updated an existing floating CUA software window in `chat_id`.
    Updated {
        chat_id: u64,
        window_id: String,
        stream_id: String,
        surfaced_checkpoint: bool,
    },
}

impl ShellFloatingTabsState {
    /// Marks `(chat_id, stream_id)` as explicitly dismissed by the user so routine stream updates
    /// will not re-open it (a `HumanCheckpointTriggered` event still overrides dismissal).
    pub fn mark_cua_stream_dismissed(&mut self, chat_id: u64, stream_id: &str) {
        if stream_id.trim().is_empty() {
            return;
        }
        self.dismissed_cua_streams_by_chat
            .entry(chat_id)
            .or_default()
            .insert(stream_id.to_string());
    }

    pub fn is_cua_stream_dismissed(&self, chat_id: u64, stream_id: &str) -> bool {
        self.dismissed_cua_streams_by_chat
            .get(&chat_id)
            .is_some_and(|set| set.contains(stream_id))
    }

    pub fn clear_cua_stream_dismissed(&mut self, chat_id: u64, stream_id: &str) {
        if let Some(set) = self.dismissed_cua_streams_by_chat.get_mut(&chat_id) {
            set.remove(stream_id);
        }
    }

    /// Adds a chat-bound CUA floating window cleanly positioned in the bottom-right corner of
    /// `bound_chat_id` (above the composer, clamped strictly inside the chat column).
    pub fn add_cua_window_bottom_right(
        &mut self,
        bound_chat_id: u64,
        state: FloatingComputerStreamState,
    ) -> String {
        let existing_cua_count = self
            .windows
            .iter()
            .filter(|w| {
                w.bound_chat_id == bound_chat_id
                    && matches!(w.content, FloatingTabContent::ComputerWindowStream(_))
            })
            .count();
        let (chat_w, chat_h) = self
            .last_chat_column_size
            .filter(|(cw, ch)| cw.is_finite() && ch.is_finite() && *cw >= 160.0 && *ch >= 160.0)
            .unwrap_or((760.0, 660.0));
        let max_w = (chat_w - 24.0).max(200.0);
        let min_w = FLOATING_WINDOW_MIN_W.min(max_w);
        let max_h = (chat_h - 32.0).max(180.0);
        let min_h = FLOATING_WINDOW_MIN_H.min(max_h);
        let width = FLOATING_CUA_DEFAULT_W.clamp(min_w, max_w);
        let height = FLOATING_CUA_DEFAULT_H.clamp(min_h, max_h);

        let cascade = (existing_cua_count % 4) as f32 * FLOATING_WINDOW_CASCADE_PX;
        let raw_x = (chat_w - width - 16.0 - cascade).max(12.0);
        let raw_y =
            (chat_h - height - FLOATING_CUA_COMPOSER_CLEARANCE_PX - cascade).max(12.0);
        let max_x = (chat_w - width - 12.0).max(12.0);
        let max_y = (chat_h - height - 16.0).max(12.0);
        let pos_x = raw_x.clamp(12.0, max_x);
        let pos_y = raw_y.clamp(12.0, max_y);

        let id = self.alloc_window_id();
        let z_order = self.alloc_z();
        self.windows.push(crate::views::app_shell::shell_floating_tabs::ChatFloatingWindow {
            id: id.clone(),
            bound_chat_id,
            content: FloatingTabContent::ComputerWindowStream(state),
            pos_x,
            pos_y,
            width,
            height,
            z_order,
            collapsed: false,
        });
        id
    }

    /// Finds an existing floating CUA window bound to `chat_id` matching `stream_id` or `node_id`.
    pub fn find_cua_window_id(
        &self,
        chat_id: u64,
        stream_id: &str,
        node_id: &str,
    ) -> Option<String> {
        self.windows
            .iter()
            .find(|w| {
                w.bound_chat_id == chat_id
                    && matches!(
                        &w.content,
                        FloatingTabContent::ComputerWindowStream(s)
                            if (!stream_id.is_empty() && s.stream_id == stream_id)
                                || (!node_id.is_empty() && s.node_id == node_id && stream_id.is_empty())
                    )
            })
            .map(|w| w.id.clone())
    }

    /// Applies an incoming [`ComputerWindowStreamEventDto`] to the chat-bound floating windows:
    /// - Strictly scoped to `ev.bound_chat_id`.
    /// - Auto-pops a bottom-right floating window when the Agent starts operating software.
    /// - Respects user explicit close/dismiss for routine events (`StreamOpened`, `FrameUpdated`,
    ///   `AgentCursorMoved`, `TakeoverStateChanged`).
    /// - ALWAYS overrides dismissal, uncollapses, and brings to front on `HumanCheckpointTriggered`!
    pub fn apply_cua_stream_event(
        &mut self,
        ev: &ComputerWindowStreamEventDto,
    ) -> CuaStreamEventOutcome {
        self.apply_cua_stream_event_with_local_device(ev, None, None)
    }

    /// Local-device-aware variant of [`Self::apply_cua_stream_event`] recognizing this desktop's
    /// device ID and server host node ID so local Desktop & Window streams classify cleanly.
    pub fn apply_cua_stream_event_with_local_device(
        &mut self,
        ev: &ComputerWindowStreamEventDto,
        local_device_id: Option<&str>,
        current_host_node_id: Option<&str>,
    ) -> CuaStreamEventOutcome {
        let Some(chat_id) = ev.bound_chat_id else {
            return CuaStreamEventOutcome::IgnoredNoChat;
        };
        let stream_key = if !ev.session_id.trim().is_empty() {
            ev.session_id.clone()
        } else {
            format!("cua-stream-{}", ev.node_id)
        };
        let is_checkpoint = matches!(
            ev.kind,
            ComputerWindowStreamEventKind::HumanCheckpointTriggered { .. }
        );
        let is_closed = matches!(ev.kind, ComputerWindowStreamEventKind::StreamClosed { .. });

        if is_checkpoint {
            self.clear_cua_stream_dismissed(chat_id, &stream_key);
        } else if self.is_cua_stream_dismissed(chat_id, &stream_key) {
            return CuaStreamEventOutcome::SuppressedByUserDismiss {
                chat_id,
                stream_id: stream_key,
            };
        }

        if let Some(win_id) = self.find_cua_window_id(chat_id, &stream_key, &ev.node_id) {
            let next_z = if is_checkpoint
                || matches!(ev.kind, ComputerWindowStreamEventKind::StreamOpened { .. })
            {
                Some(self.alloc_z())
            } else {
                None
            };
            if let Some(fw) = self.windows.iter_mut().find(|w| w.id == win_id) {
                if let FloatingTabContent::ComputerWindowStream(ref mut state) = fw.content {
                    state.apply_event_in_place_with_local_device(
                        ev,
                        local_device_id,
                        current_host_node_id,
                    );
                }
                if is_checkpoint {
                    fw.collapsed = false;
                }
                if let Some(z) = next_z {
                    fw.z_order = z;
                }
            }
            return CuaStreamEventOutcome::Updated {
                chat_id,
                window_id: win_id,
                stream_id: stream_key,
                surfaced_checkpoint: is_checkpoint,
            };
        }

        if is_closed {
            return CuaStreamEventOutcome::SuppressedByUserDismiss {
                chat_id,
                stream_id: stream_key,
            };
        }

        let state = FloatingComputerStreamState::from_stream_event_with_local_device(
            ev,
            local_device_id,
            current_host_node_id,
        );
        let window_id = self.add_cua_window_bottom_right(chat_id, state);
        CuaStreamEventOutcome::Opened {
            chat_id,
            window_id,
            stream_id: stream_key,
        }
    }

    /// Returns a reference to the [`FloatingComputerStreamState`] inside `window_id`, if any.
    pub fn cua_stream_state(&self, window_id: &str) -> Option<&FloatingComputerStreamState> {
        self.windows.iter().find_map(|w| {
            if w.id == window_id {
                if let FloatingTabContent::ComputerWindowStream(ref s) = w.content {
                    return Some(s);
                }
            }
            None
        })
    }

    /// Returns a mutable reference to the [`FloatingComputerStreamState`] inside `window_id`, if any.
    pub fn cua_stream_state_mut(
        &mut self,
        window_id: &str,
    ) -> Option<&mut FloatingComputerStreamState> {
        self.windows.iter_mut().find_map(|w| {
            if w.id == window_id {
                if let FloatingTabContent::ComputerWindowStream(ref mut s) = w.content {
                    return Some(s);
                }
            }
            None
        })
    }
}

/// Explicit Consented Session Teleport checklist modal state.
///
/// Security invariants:
/// - EVERY [`TeleportManifestItemDto`] starts **unchecked** (`selected_item_ids` is empty and
///   `default_selected` is enforced `false`).
/// - Any sensitive item (`item.is_sensitive() == true`) CANNOT be confirmed unless BOTH checked
///   in `selected_item_ids` AND explicitly acknowledged in `acknowledged_sensitive_ids`.
/// - Confirming builds a SHA-256 verified [`TeleportApprovalDto`] validated via
///   [`TeleportManifestDto::validate_approval`].
#[derive(Debug, Clone)]
pub struct PendingCuaTeleportModal {
    pub bound_chat_id: u64,
    pub floating_window_id: String,
    pub manifest: TeleportManifestDto,
    pub selected_item_ids: HashSet<String>,
    pub acknowledged_sensitive_ids: HashSet<String>,
    pub dropped_paths: Vec<PathBuf>,
    pub in_flight: bool,
    pub transfer_result: Option<TeleportTransferResultDto>,
    pub error: Option<String>,
}

impl PendingCuaTeleportModal {
    /// Creates a new Consented Teleport modal where EVERY item starts strictly unchecked.
    pub fn from_manifest(
        bound_chat_id: u64,
        floating_window_id: impl Into<String>,
        mut manifest: TeleportManifestDto,
        dropped_paths: Vec<PathBuf>,
    ) -> Self {
        for item in &mut manifest.items {
            item.default_selected = false;
            if item.kind.is_inherently_sensitive() {
                item.sensitive = true;
            }
        }
        Self {
            bound_chat_id,
            floating_window_id: floating_window_id.into(),
            manifest,
            selected_item_ids: HashSet::new(),
            acknowledged_sensitive_ids: HashSet::new(),
            dropped_paths,
            in_flight: false,
            transfer_result: None,
            error: None,
        }
    }

    /// Inspects locally dropped file/folder paths and constructs a fail-closed
    /// [`TeleportManifestDto`] flagging sensitive items (credentials, browser profiles, SSH keys)
    /// while keeping EVERY item `default_selected = false`.
    pub fn build_manifest_from_local_paths(
        source_app: impl Into<String>,
        target_sandbox_id: impl Into<String>,
        paths: &[PathBuf],
    ) -> TeleportManifestDto {
        let mut items = Vec::with_capacity(paths.len());
        for (idx, p) in paths.iter().take(64).enumerate() {
            let path_str = p.to_string_lossy().to_string();
            let label = p
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| path_str.clone());
            let lower = path_str.to_ascii_lowercase();
            let (kind, explicit_sensitive) = classify_teleport_local_path(&lower);
            let size_bytes = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
            items.push(TeleportManifestItemDto::new(
                format!("tp-item-{}", idx + 1),
                kind,
                label,
                path_str,
                size_bytes,
                explicit_sensitive,
            ));
        }
        TeleportManifestDto {
            manifest_id: format!("tp-{}", uuid::Uuid::new_v4().simple()),
            source_app: source_app.into(),
            target_sandbox_id: target_sandbox_id.into(),
            items,
            created_at_ms: now_unix_ms(),
        }
    }

    pub fn toggle_item(&mut self, item_id: &str) {
        if self.in_flight {
            return;
        }
        if !self.manifest.items.iter().any(|it| it.item_id == item_id) {
            return;
        }
        if self.selected_item_ids.contains(item_id) {
            self.selected_item_ids.remove(item_id);
            self.acknowledged_sensitive_ids.remove(item_id);
        } else {
            self.selected_item_ids.insert(item_id.to_string());
        }
        self.error = None;
    }

    pub fn toggle_sensitive_ack(&mut self, item_id: &str) {
        if self.in_flight {
            return;
        }
        let is_sensitive = self
            .manifest
            .items
            .iter()
            .any(|it| it.item_id == item_id && it.is_sensitive());
        if !is_sensitive {
            return;
        }
        if self.acknowledged_sensitive_ids.contains(item_id) {
            self.acknowledged_sensitive_ids.remove(item_id);
        } else {
            self.selected_item_ids.insert(item_id.to_string());
            self.acknowledged_sensitive_ids.insert(item_id.to_string());
        }
        self.error = None;
    }

    /// Returns `true` iff at least one item is explicitly checked AND every checked sensitive
    /// item has been explicitly acknowledged by the user.
    pub fn can_confirm(&self) -> bool {
        if self.in_flight || self.selected_item_ids.is_empty() {
            return false;
        }
        self.manifest
            .items
            .iter()
            .filter(|it| self.selected_item_ids.contains(&it.item_id))
            .all(|it| !it.is_sensitive() || self.acknowledged_sensitive_ids.contains(&it.item_id))
    }

    /// Builds and validates a SHA-256 bound [`TeleportApprovalDto`] over `payload_bytes`.
    pub fn build_approval_dto(&self, payload_bytes: &[u8]) -> Result<TeleportApprovalDto, String> {
        if !self.can_confirm() {
            return Err(
                "Select at least one item and explicitly acknowledge every selected sensitive item"
                    .to_string(),
            );
        }
        let mut approved_item_ids: Vec<String> = self
            .manifest
            .items
            .iter()
            .filter(|it| self.selected_item_ids.contains(&it.item_id))
            .map(|it| it.item_id.clone())
            .collect();
        approved_item_ids.sort();
        let mut acknowledged_sensitive_ids: Vec<String> = self
            .manifest
            .items
            .iter()
            .filter(|it| {
                self.selected_item_ids.contains(&it.item_id)
                    && it.is_sensitive()
                    && self.acknowledged_sensitive_ids.contains(&it.item_id)
            })
            .map(|it| it.item_id.clone())
            .collect();
        acknowledged_sensitive_ids.sort();

        let approval = TeleportApprovalDto {
            manifest_id: self.manifest.manifest_id.clone(),
            approved_item_ids,
            acknowledged_sensitive_ids,
            sha256_digest: compute_sha256_hex(payload_bytes),
            approved_at_ms: now_unix_ms(),
        };
        self.manifest.validate_approval(&approval)?;
        Ok(approval)
    }

    /// Packages the explicitly selected local paths into a strictly confined POSIX ustar tar
    /// archive (bounded to 16 MiB) compatible with `fabushi-guestd`'s SHA-256 verified extractor.
    pub fn build_selected_payload_bytes(&self) -> Result<Vec<u8>, String> {
        let mut owned_entries: Vec<(String, Vec<u8>)> = Vec::new();
        for item in &self.manifest.items {
            if !self.selected_item_ids.contains(&item.item_id) {
                continue;
            }
            let p = Path::new(&item.path_hint);
            let safe_rel: String = item
                .label
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                        c
                    } else {
                        '_'
                    }
                })
                .take(80)
                .collect();
            let entry_name = if safe_rel.is_empty() || safe_rel == "." || safe_rel == ".." {
                format!("{}.bin", item.item_id)
            } else {
                format!("{}_{}", item.item_id, safe_rel)
            };
            if p.is_file() {
                let bytes = std::fs::read(p)
                    .map_err(|e| format!("Failed to read '{}': {e}", item.path_hint))?;
                owned_entries.push((entry_name, bytes));
            } else {
                let meta_json = serde_json::to_vec(&serde_json::json!({
                    "item_id": item.item_id,
                    "label": item.label,
                    "kind": item.kind.as_str(),
                    "path_hint": item.path_hint,
                    "size_bytes": item.size_bytes,
                }))
                .map_err(|e| format!("Failed to serialize Teleport metadata entry: {e}"))?;
                owned_entries.push((format!("{entry_name}.json"), meta_json));
            }
        }
        if owned_entries.is_empty() {
            return Err("No items selected for Teleport archive".to_string());
        }
        let borrowed: Vec<(&str, &[u8])> = owned_entries
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
            .collect();
        build_posix_ustar_teleport_archive(&borrowed)
    }
}

fn classify_teleport_local_path(lower_path: &str) -> (TeleportItemKind, bool) {
    if lower_path.contains(".ssh")
        || lower_path.contains("keychain")
        || lower_path.contains("credentials")
        || lower_path.ends_with(".env")
        || lower_path.contains("/.env.")
        || lower_path.ends_with(".pem")
        || lower_path.ends_with(".key")
        || lower_path.ends_with(".p12")
        || lower_path.contains("id_rsa")
        || lower_path.contains("id_ed25519")
        || lower_path.contains("token")
        || lower_path.contains("secret")
    {
        return (TeleportItemKind::CredentialSecret, true);
    }
    if lower_path.contains("cookies")
        || lower_path.contains("login data")
        || lower_path.contains("chrome/default")
        || lower_path.contains("chromium")
        || lower_path.contains("firefox/profiles")
        || lower_path.contains("safari")
        || lower_path.contains("browser_profile")
    {
        return (TeleportItemKind::BrowserProfile, true);
    }
    if lower_path.ends_with(".code-workspace")
        || lower_path.contains("/.vscode")
        || lower_path.contains("/workspace")
    {
        return (TeleportItemKind::AppWorkspace, false);
    }
    (TeleportItemKind::File, false)
}

/// Active always-on-top System PiP handle tracked by `AppShell`.
pub struct ActiveCuaPipHandle {
    pub window_handle: WindowHandle<CuaPipWindowView>,
    pub shared: Arc<RwLock<CuaPipSharedState>>,
}

/// Shell-owned runtime state for CUA 2.0 floating windows, System PiP pop-outs, Consented Teleport,
/// trajectory caches, and local window/sandbox discovery.
#[derive(Default)]
pub struct ShellCuaRuntimeState {
    pub pip_windows: HashMap<String, ActiveCuaPipHandle>,
    pub guestd_ws_senders: HashMap<String, tokio::sync::mpsc::UnboundedSender<GuestdMediaClientCmd>>,
    pub human_input_dispatchers: HashMap<String, HumanTakeoverInputDispatcher>,
    pub local_stream_sessions: HashMap<String, Arc<WindowStreamSession>>,
    pub interactive_boost_until: HashMap<String, Instant>,
    pub active_human_lease_sessions: HashMap<String, String>,
    pub pending_teleport_modal: Option<PendingCuaTeleportModal>,
    pub cached_local_windows: Vec<WindowInfoDto>,
    pub cached_sandbox_summary: Option<String>,
    pub trajectories_by_chat: HashMap<u64, Vec<CuaTrajectoryDto>>,
    pub stream_loop_generations: HashMap<String, u64>,
    pub timeline_playback_generations: HashMap<String, u64>,
    /// Stream IDs whose detached System PiP window was explicitly closed by the user; routine
    /// updates won't spam-reopen the PiP mid-session, while a new session or HumanCheckpoint will.
    pub auto_pip_dismissed_streams: HashSet<String>,
    pub coordinator_subscription_started: bool,
}

impl ShellCuaRuntimeState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mark_auto_pip_dismissed(&mut self, stream_id: &str) {
        if !stream_id.trim().is_empty() {
            self.auto_pip_dismissed_streams.insert(stream_id.to_string());
        }
    }

    pub fn clear_auto_pip_dismissed(&mut self, stream_id: &str) {
        self.auto_pip_dismissed_streams.remove(stream_id);
    }

    /// Returns `true` when the always-on-top System PiP / Dynamic-Notch HUD should automatically
    /// open for `stream_id` when the user is NOT actively viewing the bound chat in Fabushi.
    /// Always returns `true` on `HumanCheckpointTriggered` (overriding prior dismiss), otherwise
    /// respects explicit user dismissal of the same `stream_id`.
    pub fn should_auto_pop_system_pip(&self, stream_id: &str, is_checkpoint: bool) -> bool {
        if stream_id.trim().is_empty() {
            return false;
        }
        if is_checkpoint {
            return true;
        }
        !self.auto_pip_dismissed_streams.contains(stream_id)
    }

    /// Context-aware Single Active Surface auto-PiP policy:
    /// - When the user is already inside Fabushi looking at the bound chat
    ///   (`app_in_foreground_on_bound_chat == true`), NEVER open a second OS System PiP window —
    ///   keep the single compact in-app floating card cleanly visible.
    /// - When Fabushi is backgrounded or on a different chat/panel, seamlessly promote to System
    ///   PiP (which automatically hides the in-app duplicate via `should_render_in_app_cua_card`).
    pub fn should_auto_pop_system_pip_for_context(
        &self,
        stream_id: &str,
        is_checkpoint: bool,
        app_in_foreground_on_bound_chat: bool,
    ) -> bool {
        if app_in_foreground_on_bound_chat {
            return false;
        }
        self.should_auto_pop_system_pip(stream_id, is_checkpoint)
    }

    pub fn record_trajectory(&mut self, chat_id: u64, trajectory: CuaTrajectoryDto) {
        let list = self.trajectories_by_chat.entry(chat_id).or_default();
        if let Some(existing) = list
            .iter_mut()
            .find(|t| t.trajectory_id == trajectory.trajectory_id)
        {
            if let Some(merged) = merge_cua_trajectories(Some(trajectory), Some(existing.clone())) {
                *existing = merged;
            }
        } else {
            list.push(trajectory);
            if list.len() > MAX_CACHED_TRAJECTORIES_PER_CHAT {
                let excess = list.len() - MAX_CACHED_TRAJECTORIES_PER_CHAT;
                list.drain(0..excess);
            }
        }
    }

    pub fn latest_trajectory_for_chat(&self, chat_id: u64) -> Option<&CuaTrajectoryDto> {
        self.trajectories_by_chat.get(&chat_id)?.last()
    }

    pub fn bump_stream_generation(&mut self, window_id: &str) -> u64 {
        let entry = self
            .stream_loop_generations
            .entry(window_id.to_string())
            .or_insert(0);
        *entry = entry.wrapping_add(1).max(1);
        *entry
    }

    pub fn current_stream_generation(&self, window_id: &str) -> u64 {
        self.stream_loop_generations
            .get(window_id)
            .copied()
            .unwrap_or(0)
    }

    pub fn bump_timeline_playback_generation(&mut self, window_id: &str) -> u64 {
        let entry = self
            .timeline_playback_generations
            .entry(window_id.to_string())
            .or_insert(0);
        *entry = entry.wrapping_add(1).max(1);
        *entry
    }

    pub fn current_timeline_playback_generation(&self, window_id: &str) -> u64 {
        self.timeline_playback_generations
            .get(window_id)
            .copied()
            .unwrap_or(0)
    }

    pub fn reset(&mut self) {
        for tx in self.guestd_ws_senders.values() {
            let _ = tx.send(GuestdMediaClientCmd::Close);
        }
        self.guestd_ws_senders.clear();
        for mut dispatcher in self.human_input_dispatchers.drain().map(|(_, d)| d) {
            dispatcher.shutdown();
        }
        let engine = shared_remote_engine();
        let mut released_any = false;
        for (_, sid) in self.active_human_lease_sessions.drain() {
            engine.hub.disconnect_session(&sid);
            released_any = true;
        }
        if released_any {
            engine.poll_kill_switch_events();
        }
        hide_desktop_local_cursor_overlay();
        self.local_stream_sessions.clear();
        self.interactive_boost_until.clear();
        self.pip_windows.clear();
        self.pending_teleport_modal = None;
        self.cached_local_windows.clear();
        self.trajectories_by_chat.clear();
        self.stream_loop_generations.clear();
        self.timeline_playback_generations.clear();
        self.auto_pip_dismissed_streams.clear();
        self.coordinator_subscription_started = false;
    }
}

impl AppShell {
    /// Subscribes `AppShell` reactively to Layer-1 `LiveComputerUseCoordinator::subscribe_stream_events()`
    /// so every live `StreamOpened`, `FrameUpdated`, `AgentCursorMoved`, `HumanCheckpointTriggered`,
    /// `TakeoverStateChanged`, and `StreamClosed` event automatically updates chat-bound floating
    /// software windows and System PiP pop-outs.
    pub fn ensure_cua_stream_event_subscription(&mut self, cx: &mut Context<Self>) {
        if self.cua_runtime.coordinator_subscription_started {
            return;
        }
        self.cua_runtime.coordinator_subscription_started = true;
        if cfg!(test) || std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
            return;
        }
        let coordinator = self.ensure_fabushi_harness().computer_use_coordinator();
        let mut rx = coordinator.subscribe_stream_events();
        let runtime = self.client.runtime().clone();
        let (tx_ui, mut rx_ui) =
            tokio::sync::mpsc::unbounded_channel::<ComputerWindowStreamEventDto>();
        runtime.spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        if tx_ui.send(ev).is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            while let Some(ev) = rx_ui.recv().await {
                let alive = weak
                    .update(app, |shell, cx| {
                        let chat_opt = ev.bound_chat_id.or_else(|| shell.stage.read(cx).active_chat_id);
                        shell.handle_incoming_cua_stream_event(ev, cx);
                        if let Some(cid) = chat_opt {
                            if let Some(traj) = shell.resolve_best_trajectory_for_chat(Some(cid), None)
                            {
                                shell.cua_runtime.record_trajectory(cid, traj.clone());
                                let mut updated_any = false;
                                for fw in &mut shell.floating_tabs.windows {
                                    if fw.bound_chat_id == cid {
                                        if let FloatingTabContent::ComputerWindowStream(ref mut st) =
                                            fw.content
                                        {
                                            if !st.is_replay_only {
                                                st.set_trajectory(traj.clone());
                                                updated_any = true;
                                            }
                                        }
                                    }
                                }
                                if updated_any {
                                    cx.notify();
                                }
                            }
                        }
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    /// Probes local app windows (excluding Fabushi's own UI/PiP windows to prevent mirror
    /// recursion, while allowing auxiliary OS modal file dialogs like `NSOpenPanel`) and local
    /// sandbox runtimes (`lume`, `docker`, `podman`).
    pub fn refresh_cua_local_windows_and_sandboxes(&mut self, cx: &mut Context<Self>) {
        let windows = shared_remote_engine()
            .cua_runtime
            .list_windows(None)
            .unwrap_or_default()
            .into_iter()
            .filter(|w| !is_blocked_self_mirror_window(w.pid, w.window_id, &w.title))
            .collect::<Vec<_>>();
        self.cua_runtime.cached_local_windows = windows.clone();

        let runtimes = fabushi_harness::computer_use::LocalSandboxManager::probe_runtimes();
        let is_zh = self.active_lang_id().starts_with("zh");
        let summary = format!(
            "Lume: {} · Docker: {} · Podman: {}",
            if runtimes.lume.is_some() {
                tr_str(if is_zh { "zh" } else { "en" }, "可用", "Ready")
            } else {
                tr_str(if is_zh { "zh" } else { "en" }, "未安装", "Not installed")
            },
            if runtimes.docker.is_some() {
                tr_str(if is_zh { "zh" } else { "en" }, "可用", "Ready")
            } else {
                tr_str(if is_zh { "zh" } else { "en" }, "未安装", "Not installed")
            },
            if runtimes.podman.is_some() {
                tr_str(if is_zh { "zh" } else { "en" }, "可用", "Ready")
            } else {
                tr_str(if is_zh { "zh" } else { "en" }, "未安装", "Not installed")
            },
        );
        self.cua_runtime.cached_sandbox_summary = Some(summary.clone());

        if let Some(ref ov) = self.overlays.computer_overlay {
            ov.update(cx, |wb, wcx| {
                wb.available_local_windows = windows;
                wb.sandbox_runtimes_summary = Some(summary);
                wcx.notify();
            });
        }
        cx.notify();
    }

    /// Opens or focuses a chat-bound local single-window CUA floating stream (blocking Fabushi's
    /// main/PiP windows against infinite-mirror recursion while permitting auxiliary OS modal
    /// sheets such as `NSOpenPanel` / `NSSavePanel`).
    pub fn open_floating_local_window_stream_in_chat(
        &mut self,
        chat_id: u64,
        pid: u32,
        window_id: u64,
        app_name: String,
        window_title: String,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let lang = self.active_lang_id().to_string();
        if is_blocked_self_mirror_window(pid, window_id, &window_title) {
            self.show_chat_toast(
                chat_id,
                tr_str(
                    &lang,
                    "已阻止捕获 Fabushi 自身窗口（防止无限镜面递归）",
                    "Blocked capturing Fabushi's own window to prevent mirror recursion",
                )
                .to_string(),
                2400,
                cx,
            );
            return None;
        }
        let stream_id = format!("local-win-{pid}-{window_id}");
        self.floating_tabs
            .clear_cua_stream_dismissed(chat_id, &stream_id);
        if let Some(existing_id) =
            self.floating_tabs
                .find_cua_window_id(chat_id, &stream_id, "local:desktop")
        {
            if let Some(fw) = self
                .floating_tabs
                .windows
                .iter_mut()
                .find(|w| w.id == existing_id)
            {
                fw.collapsed = false;
            }
            self.floating_tabs.bring_to_front(&existing_id);
            self.spawn_floating_cua_frame_loop(existing_id.clone(), cx);
            cx.notify();
            return Some(existing_id);
        }
        let state =
            FloatingComputerStreamState::new_local_window(pid, window_id, app_name, window_title);
        let win_id = self
            .floating_tabs
            .add_cua_window_bottom_right(chat_id, state);
        self.sync_floating_counts_to_sidebar(cx);
        self.spawn_floating_cua_frame_loop(win_id.clone(), cx);
        cx.notify();
        Some(win_id)
    }

    /// Releases any active human takeover lease and shuts down the coalesced input worker for
    /// `window_id` so Watch/Close/Stop transitions NEVER leave an orphaned lease blocking AI.
    fn release_floating_cua_human_lease(&mut self, window_id: &str) {
        if let Some(mut dispatcher) = self.cua_runtime.human_input_dispatchers.remove(window_id) {
            dispatcher.shutdown();
        }
        self.cua_runtime.interactive_boost_until.remove(window_id);
        let state_sid = self
            .floating_tabs
            .cua_stream_state_mut(window_id)
            .and_then(|s| s.human_lease_session_id.take());
        let tracked_sid = self.cua_runtime.active_human_lease_sessions.remove(window_id);
        let engine = shared_remote_engine();
        let mut released = false;
        if let Some(ref sid) = state_sid {
            engine.hub.disconnect_session(sid);
            released = true;
        }
        if let Some(ref sid) = tracked_sid {
            if state_sid.as_deref() != Some(sid.as_str()) {
                engine.hub.disconnect_session(sid);
                released = true;
            }
        }
        if released {
            engine.poll_kill_switch_events();
        }
    }

    /// Dynamically updates FPS & max-dimension on the active local `WindowStreamSession` for
    /// `window_id` based on Watch vs Interactive mode, active input bursts, and visible width.
    pub fn apply_adaptive_cua_stream_tuning(&mut self, window_id: &str) {
        let Some(session) = self.cua_runtime.local_stream_sessions.get(window_id).cloned() else {
            return;
        };
        let Some((is_interactive, display_w)) = self.floating_tabs.windows.iter().find_map(|fw| {
            if fw.id == window_id {
                if let FloatingTabContent::ComputerWindowStream(ref s) = fw.content {
                    let w = if s.pip_open {
                        CUA_PIP_DEFAULT_W
                    } else {
                        fw.width
                    };
                    return Some((s.is_interactive(), w));
                }
            }
            None
        }) else {
            return;
        };
        let is_burst = self
            .cua_runtime
            .interactive_boost_until
            .get(window_id)
            .is_some_and(|until| Instant::now() < *until);
        let (target_fps, target_dim) =
            compute_adaptive_cua_stream_tuning(is_interactive, is_burst, display_w);
        let cur = session.config();
        if cur.max_fps != target_fps || cur.max_dimension != target_dim {
            let _ = session.update_tuning(Some(target_fps), Some(target_dim), None);
        }
    }

    fn note_interactive_input_burst(&mut self, window_id: &str) {
        self.cua_runtime.interactive_boost_until.insert(
            window_id.to_string(),
            Instant::now() + Duration::from_millis(INTERACTIVE_INPUT_BURST_MS),
        );
        self.apply_adaptive_cua_stream_tuning(window_id);
    }

    fn auto_expand_cua_window_for_takeover(&mut self, window_id: &str) {
        let (chat_w, chat_h) = self
            .floating_tabs
            .last_chat_column_size
            .filter(|(cw, ch)| cw.is_finite() && ch.is_finite() && *cw >= 160.0 && *ch >= 160.0)
            .unwrap_or((760.0, 660.0));
        let max_w = (chat_w - 24.0).max(200.0);
        let max_h = (chat_h - 32.0).max(180.0);
        let Some(fw) = self
            .floating_tabs
            .windows
            .iter_mut()
            .find(|w| w.id == window_id)
        else {
            return;
        };
        let FloatingTabContent::ComputerWindowStream(ref mut s) = fw.content else {
            return;
        };
        if s.pip_open {
            return;
        }
        if fw.width < FLOATING_CUA_INTERACTIVE_W || fw.height < FLOATING_CUA_INTERACTIVE_H {
            let old_w = fw.width;
            let old_h = fw.height;
            let new_w = fw
                .width
                .max(FLOATING_CUA_INTERACTIVE_W)
                .clamp(FLOATING_WINDOW_MIN_W.min(max_w), max_w);
            let new_h = fw
                .height
                .max(FLOATING_CUA_INTERACTIVE_H)
                .clamp(FLOATING_WINDOW_MIN_H.min(max_h), max_h);
            let dw = new_w - old_w;
            let dh = new_h - old_h;
            fw.width = new_w;
            fw.height = new_h;
            let max_x = (chat_w - new_w - 12.0).max(12.0);
            let max_y = (chat_h - new_h - 16.0).max(12.0);
            fw.pos_x = (fw.pos_x - dw).clamp(12.0, max_x);
            fw.pos_y = (fw.pos_y - dh).clamp(12.0, max_y);
            if s.pre_takeover_window_size.is_none() {
                s.pre_takeover_window_size = Some((old_w, old_h, new_w, new_h));
            }
        }
    }

    fn maybe_restore_cua_window_after_takeover(&mut self, window_id: &str) {
        let (chat_w, chat_h) = self
            .floating_tabs
            .last_chat_column_size
            .filter(|(cw, ch)| cw.is_finite() && ch.is_finite() && *cw >= 160.0 && *ch >= 160.0)
            .unwrap_or((760.0, 660.0));
        let Some(fw) = self
            .floating_tabs
            .windows
            .iter_mut()
            .find(|w| w.id == window_id)
        else {
            return;
        };
        let FloatingTabContent::ComputerWindowStream(ref mut s) = fw.content else {
            return;
        };
        let Some((old_w, old_h, exp_w, exp_h)) = s.pre_takeover_window_size.take() else {
            return;
        };
        if (fw.width - exp_w).abs() < 2.0 && (fw.height - exp_h).abs() < 2.0 {
            let dw = fw.width - old_w;
            let dh = fw.height - old_h;
            fw.width = old_w;
            fw.height = old_h;
            let max_x = (chat_w - old_w - 12.0).max(12.0);
            let max_y = (chat_h - old_h - 16.0).max(12.0);
            fw.pos_x = (fw.pos_x + dw).clamp(12.0, max_x);
            fw.pos_y = (fw.pos_y + dh).clamp(12.0, max_y);
        }
    }

    /// Resolves the freshest merged CUA trajectory for `chat_id` by combining:
    /// 1. Layer-1 `LiveComputerUseCoordinator` chat-bound trajectory (authoritative `chat_id`,
    ///    action names, durations, verify outcomes),
    /// 2. `ShellCuaRuntimeState` cached trajectory for that chat,
    /// 3. In-process `FabushiCuaRuntime::trajectory()` (OS-captured before/after/click-marker frames),
    /// and any `existing` trajectory already attached to the floating window.
    pub fn resolve_best_trajectory_for_chat(
        &mut self,
        chat_id: Option<u64>,
        existing: Option<&CuaTrajectoryDto>,
    ) -> Option<CuaTrajectoryDto> {
        let coord_traj = chat_id.and_then(|cid| {
            self.ensure_fabushi_harness()
                .computer_use_coordinator()
                .list_chat_trajectories(cid)
                .into_iter()
                .next()
        });
        let cached_traj =
            chat_id.and_then(|cid| self.cua_runtime.latest_trajectory_for_chat(cid).cloned());
        let engine_traj = shared_remote_engine()
            .cua_runtime
            .list_trajectories()
            .into_iter()
            .last();

        let primary = merge_cua_trajectories(coord_traj, cached_traj);
        let with_existing = merge_cua_trajectories(primary, existing.cloned());
        merge_cua_trajectories(with_existing, engine_traj)
    }

    fn auto_expand_cua_window_for_timeline(&mut self, window_id: &str) {
        let (chat_w, chat_h) = self
            .floating_tabs
            .last_chat_column_size
            .filter(|(cw, ch)| cw.is_finite() && ch.is_finite() && *cw >= 160.0 && *ch >= 160.0)
            .unwrap_or((760.0, 660.0));
        let max_w = (chat_w - 24.0).max(200.0);
        let max_h = (chat_h - 32.0).max(180.0);
        let Some(fw) = self
            .floating_tabs
            .windows
            .iter_mut()
            .find(|w| w.id == window_id)
        else {
            return;
        };
        let FloatingTabContent::ComputerWindowStream(ref mut s) = fw.content else {
            return;
        };
        if s.pip_open {
            return;
        }
        if fw.width < FLOATING_CUA_REPLAY_W || fw.height < FLOATING_CUA_REPLAY_H {
            let old_w = fw.width;
            let old_h = fw.height;
            let new_w = fw
                .width
                .max(FLOATING_CUA_REPLAY_W)
                .clamp(FLOATING_WINDOW_MIN_W.min(max_w), max_w);
            let new_h = fw
                .height
                .max(FLOATING_CUA_REPLAY_H)
                .clamp(FLOATING_WINDOW_MIN_H.min(max_h), max_h);
            let dw = new_w - old_w;
            let dh = new_h - old_h;
            fw.width = new_w;
            fw.height = new_h;
            let max_x = (chat_w - new_w - 12.0).max(12.0);
            let max_y = (chat_h - new_h - 16.0).max(12.0);
            fw.pos_x = (fw.pos_x - dw).clamp(12.0, max_x);
            fw.pos_y = (fw.pos_y - dh).clamp(12.0, max_y);
            if s.pre_timeline_window_size.is_none() {
                s.pre_timeline_window_size = Some((old_w, old_h, new_w, new_h));
            }
        }
    }

    fn maybe_restore_cua_window_after_timeline(&mut self, window_id: &str) {
        let (chat_w, chat_h) = self
            .floating_tabs
            .last_chat_column_size
            .filter(|(cw, ch)| cw.is_finite() && ch.is_finite() && *cw >= 160.0 && *ch >= 160.0)
            .unwrap_or((760.0, 660.0));
        let Some(fw) = self
            .floating_tabs
            .windows
            .iter_mut()
            .find(|w| w.id == window_id)
        else {
            return;
        };
        let FloatingTabContent::ComputerWindowStream(ref mut s) = fw.content else {
            return;
        };
        if s.is_interactive() {
            s.pre_timeline_window_size = None;
            return;
        }
        let Some((old_w, old_h, exp_w, exp_h)) = s.pre_timeline_window_size.take() else {
            return;
        };
        if (fw.width - exp_w).abs() < 2.0 && (fw.height - exp_h).abs() < 2.0 {
            let dw = fw.width - old_w;
            let dh = fw.height - old_h;
            fw.width = old_w;
            fw.height = old_h;
            let max_x = (chat_w - old_w - 12.0).max(12.0);
            let max_y = (chat_h - old_h - 16.0).max(12.0);
            fw.pos_x = (fw.pos_x + dw).clamp(12.0, max_x);
            fw.pos_y = (fw.pos_y + dh).clamp(12.0, max_y);
        }
    }

    /// Stops any active auto-playback timer for `window_id`'s Trajectory Replay drawer.
    pub fn stop_floating_cua_timeline_playback(&mut self, window_id: &str) {
        self.cua_runtime.bump_timeline_playback_generation(window_id);
        if let Some(s) = self.floating_tabs.cua_stream_state_mut(window_id) {
            s.timeline_playing = false;
        }
    }

    /// Opens or closes the Trajectory Replay drawer for `window_id`, hydrating the latest merged
    /// trajectory + decoded replay frame cache and expanding/restoring the floating window cleanly.
    pub fn set_floating_cua_timeline_open(
        &mut self,
        window_id: &str,
        open: bool,
        cx: &mut Context<Self>,
    ) {
        let win_info = self.floating_tabs.windows.iter().find_map(|fw| {
            if fw.id == window_id {
                if let FloatingTabContent::ComputerWindowStream(ref s) = fw.content {
                    return Some((fw.bound_chat_id, s.trajectory.clone(), s.is_replay_only));
                }
            }
            None
        });
        let Some((bound_chat_id, existing_traj, is_replay_only)) = win_info else {
            return;
        };
        let chat_opt = if bound_chat_id > 0 {
            Some(bound_chat_id)
        } else {
            self.stage.read(cx).active_chat_id
        };
        let effective_open = if is_replay_only { true } else { open };
        if !effective_open {
            self.stop_floating_cua_timeline_playback(window_id);
            if let Some(s) = self.floating_tabs.cua_stream_state_mut(window_id) {
                s.timeline_open = false;
            }
            self.maybe_restore_cua_window_after_timeline(window_id);
            cx.notify();
            return;
        }

        let merged = self.resolve_best_trajectory_for_chat(chat_opt, existing_traj.as_ref());
        if let (Some(cid), Some(t)) = (chat_opt, merged.as_ref()) {
            self.cua_runtime.record_trajectory(cid, t.clone());
        }
        if let Some(fw) = self
            .floating_tabs
            .windows
            .iter_mut()
            .find(|w| w.id == window_id)
        {
            fw.collapsed = false;
            if let FloatingTabContent::ComputerWindowStream(ref mut s) = fw.content {
                s.timeline_open = true;
                if let Some(t) = merged {
                    s.set_trajectory(t);
                } else {
                    s.sync_replay_frame_cache();
                }
            }
        }
        self.auto_expand_cua_window_for_timeline(window_id);
        self.floating_tabs.bring_to_front(window_id);
        cx.notify();
    }

    /// Starts or pauses automatic step-by-step Trajectory Replay playback inside `window_id`.
    pub fn toggle_floating_cua_timeline_playback(
        &mut self,
        window_id: &str,
        cx: &mut Context<Self>,
    ) {
        let currently_playing = self
            .floating_tabs
            .cua_stream_state(window_id)
            .is_some_and(|s| s.timeline_playing);
        if currently_playing {
            self.stop_floating_cua_timeline_playback(window_id);
            cx.notify();
            return;
        }

        let started = self
            .floating_tabs
            .cua_stream_state_mut(window_id)
            .is_some_and(|s| {
                s.timeline_open = true;
                s.prepare_replay_playback_start()
            });
        if !started {
            cx.notify();
            return;
        }
        self.auto_expand_cua_window_for_timeline(window_id);
        let my_gen = self.cua_runtime.bump_timeline_playback_generation(window_id);
        let wid = window_id.to_string();
        let runtime = self.client.runtime().clone();
        cx.notify();

        if cfg!(test) || std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
            return;
        }
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            loop {
                let tick_delay_ms = weak
                    .update(app, |shell, _| {
                        if shell.cua_runtime.current_timeline_playback_generation(&wid) != my_gen {
                            return None;
                        }
                        let st = shell.floating_tabs.cua_stream_state(&wid)?;
                        if !st.timeline_playing || !st.timeline_open {
                            return None;
                        }
                        let step_dur = st
                            .selected_trajectory_step()
                            .map(|s| s.duration_ms)
                            .unwrap_or(850);
                        Some(step_dur.clamp(650, 1_400))
                    })
                    .unwrap_or(None);
                let Some(delay_ms) = tick_delay_ms else {
                    break;
                };
                let _ = runtime
                    .spawn(async move {
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    })
                    .await;
                let keep_playing = weak
                    .update(app, |shell, cx| {
                        if shell.cua_runtime.current_timeline_playback_generation(&wid) != my_gen {
                            return false;
                        }
                        let Some(st) = shell.floating_tabs.cua_stream_state_mut(&wid) else {
                            return false;
                        };
                        let more = st.advance_replay_playback_tick();
                        cx.notify();
                        more
                    })
                    .unwrap_or(false);
                if !keep_playing {
                    break;
                }
            }
        })
        .detach();
    }

    /// Opens or focuses a dedicated Trajectory Replay card for `chat_id` when no live CUA stream
    /// window is currently open (e.g. from the chat action pill's "轨迹回放" button).
    pub fn open_chat_trajectory_replay_window(
        &mut self,
        chat_id: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(traj) = self.resolve_best_trajectory_for_chat(Some(chat_id), None) else {
            return;
        };
        self.cua_runtime.record_trajectory(chat_id, traj.clone());
        let st = FloatingComputerStreamState::new_trajectory_replay(traj);
        let wid = self.floating_tabs.add_cua_window_bottom_right(chat_id, st);
        self.auto_expand_cua_window_for_timeline(&wid);
        self.sync_floating_counts_to_sidebar(cx);
        cx.notify();
    }

    /// Ensures a single persistent coalesced input worker exists for `window_id`'s active human
    /// takeover lease and refreshes its target geometry metadata.
    fn ensure_human_input_dispatcher(
        &mut self,
        window_id: &str,
    ) -> Option<&HumanTakeoverInputDispatcher> {
        let (lease_sid, target, logical_bounds, fw_w, fw_h) =
            self.floating_tabs.cua_stream_state(window_id).and_then(|s| {
                let lease_sid = s.human_lease_session_id.clone()?;
                Some((
                    lease_sid,
                    s.target.clone(),
                    s.target_logical_bounds,
                    s.frame_width.max(1),
                    s.frame_height.max(1),
                ))
            })?;
        let needs_spawn = self
            .cua_runtime
            .human_input_dispatchers
            .get(window_id)
            .is_none_or(|d| d.session_id() != lease_sid);
        if needs_spawn {
            let dispatcher = HumanTakeoverInputDispatcher::spawn(
                self.client.runtime().handle(),
                lease_sid,
                target,
                logical_bounds,
                fw_w,
                fw_h,
            );
            self.cua_runtime
                .human_input_dispatchers
                .insert(window_id.to_string(), dispatcher);
        } else if let Some(d) = self.cua_runtime.human_input_dispatchers.get(window_id) {
            d.update_geometry(target, logical_bounds, fw_w, fw_h);
        }
        self.cua_runtime.human_input_dispatchers.get(window_id)
    }

    /// Applies a [`ComputerWindowStreamEventDto`] in `AppShell`, preserving the Single Active
    /// Surface invariant (staying cleanly in-app when the user is already inside Fabushi on the
    /// bound chat, promoting to System PiP only when backgrounded/off-chat or on checkpoint).
    pub fn handle_incoming_cua_stream_event(
        &mut self,
        mut ev: ComputerWindowStreamEventDto,
        cx: &mut Context<Self>,
    ) {
        if ev.bound_chat_id.is_none() {
            ev.bound_chat_id = self.stage.read(cx).active_chat_id.or(Some(0));
        }
        let is_opened_ev = matches!(ev.kind, ComputerWindowStreamEventKind::StreamOpened { .. });
        let is_closed_ev = matches!(ev.kind, ComputerWindowStreamEventKind::StreamClosed { .. });
        let is_checkpoint_ev = matches!(
            ev.kind,
            ComputerWindowStreamEventKind::HumanCheckpointTriggered { .. }
        );
        let prev_target_for_match = ev.bound_chat_id.and_then(|cid| {
            let stream_key = if !ev.session_id.trim().is_empty() {
                ev.session_id.clone()
            } else {
                format!("cua-stream-{}", ev.node_id)
            };
            let existing_wid = self
                .floating_tabs
                .find_cua_window_id(cid, &stream_key, &ev.node_id)?;
            self.floating_tabs
                .cua_stream_state(&existing_wid)
                .map(|s| s.target.clone())
        });
        let local_dev = self.client.device_id();
        let host_nid = self.computers.current_host_node_id.clone();
        let outcome = self.floating_tabs.apply_cua_stream_event_with_local_device(
            &ev,
            Some(local_dev.as_str()),
            host_nid.as_deref(),
        );
        match outcome {
            CuaStreamEventOutcome::Opened {
                chat_id,
                window_id,
                stream_id,
            } => {
                self.sync_floating_counts_to_sidebar(cx);
                self.spawn_floating_cua_frame_loop(window_id.clone(), cx);
                let app_in_foreground_on_bound_chat = self.active_panel
                    == crate::views::shell::ActiveWorkspacePanel::Chats
                    && self.stage.read(cx).active_chat_id == Some(chat_id)
                    && cx.active_window().is_some();
                if !is_closed_ev
                    && self.cua_runtime.should_auto_pop_system_pip_for_context(
                        &stream_id,
                        is_checkpoint_ev,
                        app_in_foreground_on_bound_chat,
                    )
                {
                    self.ensure_cua_system_pip_open_for_window(&window_id, cx);
                }
                self.sync_cua_pip_window_state(&window_id, cx);
                if self.stage.read(cx).active_chat_id == Some(chat_id) {
                    cx.notify();
                }
            }
            CuaStreamEventOutcome::Updated {
                window_id,
                stream_id,
                surfaced_checkpoint,
                chat_id,
            } => {
                if is_opened_ev {
                    let target_changed = prev_target_for_match
                        .as_ref()
                        .is_some_and(|prev| prev != &ev.target);
                    let no_active_loop = !self
                        .cua_runtime
                        .local_stream_sessions
                        .get(&window_id)
                        .is_some_and(|sess| !sess.is_closed())
                        && !self.cua_runtime.guestd_ws_senders.contains_key(&window_id);
                    let replay_only = self
                        .floating_tabs
                        .cua_stream_state(&window_id)
                        .is_some_and(|s| s.is_replay_only);
                    if !replay_only && (target_changed || no_active_loop) {
                        self.spawn_floating_cua_frame_loop(window_id.clone(), cx);
                    }
                }
                if is_closed_ev {
                    self.release_floating_cua_human_lease(&window_id);
                    clear_desktop_local_agent_cursor(Some(&ev.session_id));
                    self.apply_adaptive_cua_stream_tuning(&window_id);
                }
                let app_in_foreground_on_bound_chat = self.active_panel
                    == crate::views::shell::ActiveWorkspacePanel::Chats
                    && self.stage.read(cx).active_chat_id == Some(chat_id)
                    && cx.active_window().is_some();
                if surfaced_checkpoint
                    && self.cua_runtime.should_auto_pop_system_pip_for_context(
                        &stream_id,
                        true,
                        app_in_foreground_on_bound_chat,
                    )
                {
                    self.cua_runtime.clear_auto_pip_dismissed(&stream_id);
                    self.ensure_cua_system_pip_open_for_window(&window_id, cx);
                }
                self.sync_cua_pip_window_state(&window_id, cx);
                if surfaced_checkpoint {
                    let lang = self.active_lang_id().to_string();
                    self.show_chat_toast(
                        chat_id,
                        tr_str(
                            &lang,
                            "助手遇到人工检查点，已自动唤起实时软件窗口等待接管",
                            "Agent hit a human checkpoint — live software window surfaced for takeover",
                        )
                        .to_string(),
                        3200,
                        cx,
                    );
                }
                if self.stage.read(cx).active_chat_id == Some(chat_id) || surfaced_checkpoint {
                    cx.notify();
                }
            }
            CuaStreamEventOutcome::IgnoredNoChat
            | CuaStreamEventOutcome::SuppressedByUserDismiss { .. } => {}
        }
    }

    /// Preempts every in-process `ComputerLeaseBroker` via `emergency_takeover()` and cancels
    /// in-flight local AI HID actions immediately so human takeover/pause/stop takes real effect.
    pub fn preempt_agent_computer_lease(&self) {
        if let Some(ref host) = self.bot_browser.local_fabushi {
            for (_, eng) in host.all_engines() {
                if let Ok(mut broker) = eng.computer_broker().lock() {
                    let _ = broker.emergency_takeover();
                }
            }
        }
        shared_remote_engine().stop_local_ai_actions();
    }

    /// Pauses or resumes Agent computer actions for `window_id` with real lease preemption.
    pub fn set_floating_cua_paused(
        &mut self,
        window_id: &str,
        paused: bool,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id().to_string();
        let chat_id = self
            .floating_tabs
            .windows
            .iter()
            .find(|w| w.id == window_id)
            .map(|w| w.bound_chat_id)
            .unwrap_or(0);
        if paused {
            self.preempt_agent_computer_lease();
            shared_remote_engine().set_local_ai_control_enabled(false);
            hide_desktop_local_cursor_overlay();
        } else {
            shared_remote_engine().set_local_ai_control_enabled(true);
        }
        if let Some(s) = self.floating_tabs.cua_stream_state_mut(window_id) {
            s.paused = paused;
            s.active_step_label = Some(if paused {
                tr_str(&lang, "已暂停助手操作", "Agent paused").to_string()
            } else {
                tr_str(&lang, "已恢复助手操作", "Agent resumed").to_string()
            });
        }
        if chat_id > 0 {
            self.show_chat_toast(
                chat_id,
                if paused {
                    tr_str(
                        &lang,
                        "已暂停助手电脑控制（已抢占控制租约）",
                        "Paused Agent computer control (lease preempted)",
                    )
                    .to_string()
                } else {
                    tr_str(&lang, "已恢复助手电脑控制", "Resumed Agent computer control")
                        .to_string()
                },
                1800,
                cx,
            );
        }
        self.sync_cua_pip_window_state(window_id, cx);
        cx.notify();
    }

    /// Immediately stops the active AI turn for `chat_id` and preempts all active CUA leases.
    pub fn stop_floating_cua_agent_turn(
        &mut self,
        chat_id: u64,
        window_id: &str,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id().to_string();
        self.preempt_agent_computer_lease();
        hide_desktop_local_cursor_overlay();
        self.release_floating_cua_human_lease(window_id);
        if chat_id > 0 {
            self.stop_all_local_turns_for_chat(chat_id);
            let _ = self.stop_active_group_turns(chat_id, cx);
        }
        if let Some(s) = self.floating_tabs.cua_stream_state_mut(window_id) {
            s.paused = true;
            s.controller = TakeoverController::Agent;
            if s.mode == WindowStreamMode::Interactive {
                s.mode = WindowStreamMode::Watch;
            }
            s.active_step_label =
                Some(tr_str(&lang, "已停止助手任务", "AI turn stopped").to_string());
        }
        self.apply_adaptive_cua_stream_tuning(window_id);
        if chat_id > 0 {
            self.show_chat_toast(
                chat_id,
                tr_str(
                    &lang,
                    "已紧急停止 AI 任务并释放电脑控制权",
                    "Stopped AI turn and preempted computer control",
                )
                .to_string(),
                2400,
                cx,
            );
        }
        self.sync_cua_pip_window_state(window_id, cx);
        cx.notify();
    }

    /// Switches a floating CUA window between `Watch` (default safe observation) and `Interactive`
    /// (preempts Agent lease via `ComputerLeaseBroker::emergency_takeover()` + `control_lease`
    /// and forwards pointer/keyboard directly through the coalesced single-worker pipeline).
    pub fn set_floating_cua_interactive_mode(
        &mut self,
        window_id: &str,
        interactive: bool,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id().to_string();
        let (chat_id, stream_id, node_id, target, prev_lease) = {
            let Some(fw) = self
                .floating_tabs
                .windows
                .iter()
                .find(|w| w.id == window_id)
            else {
                return;
            };
            let FloatingTabContent::ComputerWindowStream(ref s) = fw.content else {
                return;
            };
            (
                fw.bound_chat_id,
                s.stream_id.clone(),
                s.node_id.clone(),
                s.target.clone(),
                s.human_lease_session_id.clone(),
            )
        };

        if interactive {
            // Release any OTHER floating window's human takeover lease first so at most one
            // floating window holds an active local takeover lease at a time.
            let other_takeover_wids: Vec<String> = self
                .floating_tabs
                .windows
                .iter()
                .filter_map(|fw| {
                    if fw.id != window_id {
                        if let FloatingTabContent::ComputerWindowStream(ref s) = fw.content {
                            if s.human_lease_session_id.is_some() || s.is_interactive() {
                                return Some(fw.id.clone());
                            }
                        }
                    }
                    None
                })
                .collect();
            for other_wid in other_takeover_wids {
                self.release_floating_cua_human_lease(&other_wid);
                if let Some(other_s) = self.floating_tabs.cua_stream_state_mut(&other_wid) {
                    other_s.human_lease_session_id = None;
                    other_s.controller = TakeoverController::Agent;
                    other_s.active_mouse_button = None;
                    if other_s.mode == WindowStreamMode::Interactive {
                        other_s.mode = WindowStreamMode::Watch;
                    }
                }
                self.apply_adaptive_cua_stream_tuning(&other_wid);
                self.sync_cua_pip_window_state(&other_wid, cx);
            }

            self.preempt_agent_computer_lease();
            hide_desktop_local_cursor_overlay();
            let lease_sid = prev_lease
                .unwrap_or_else(|| format!("cua-float-human-{}", uuid::Uuid::new_v4().simple()));
            let engine = shared_remote_engine();
            if let Err(err) = engine.hub.acquire_exclusive_lease(
                RemoteSessionDto {
                    session_id: lease_sid.clone(),
                    controller_kind: RemoteControllerKind::OwnDevice,
                    controller_name: "Fabushi Human Takeover".to_string(),
                    controller_platform: std::env::consts::OS.to_string(),
                    controller_id: local_human_takeover_controller_id(chat_id),
                    target_node_id: node_id.clone(),
                    target_device_id: self.client.device_id(),
                    mode: RemoteControlMode::Desktop,
                    ..Default::default()
                },
                true,
            ) {
                if chat_id > 0 {
                    self.show_chat_toast(
                        chat_id,
                        format!(
                            "{}: {err}",
                            tr_str(&lang, "无法获取接管租约", "Failed to acquire takeover lease")
                        ),
                        2400,
                        cx,
                    );
                }
                cx.notify();
                return;
            }
            self.cua_runtime
                .active_human_lease_sessions
                .insert(window_id.to_string(), lease_sid.clone());
            if let Some(s) = self.floating_tabs.cua_stream_state_mut(window_id) {
                s.human_lease_session_id = Some(lease_sid);
                s.controller = TakeoverController::User;
                s.paused = false;
                if s.mode != WindowStreamMode::SystemPip {
                    s.mode = WindowStreamMode::Interactive;
                }
            }
            self.auto_expand_cua_window_for_takeover(window_id);
            if let Some(ws_tx) = self.cua_runtime.guestd_ws_senders.get(window_id) {
                let _ = ws_tx.send(GuestdMediaClientCmd::Takeover);
            } else {
                let _ = self.ensure_human_input_dispatcher(window_id);
            }
            self.apply_adaptive_cua_stream_tuning(window_id);
            self.ensure_fabushi_harness()
                .computer_use_coordinator()
                .emit_takeover_state_changed(
                    stream_id,
                    Some(chat_id),
                    node_id,
                    target,
                    TakeoverController::User,
                );
            if !self
                .floating_tabs
                .cua_stream_state(window_id)
                .is_some_and(|s| s.pip_open)
            {
                self.floating_tabs.focused_cua_stream_window_id = Some(window_id.to_string());
            }
            if chat_id > 0 {
                self.show_chat_toast(
                    chat_id,
                    tr_str(
                        &lang,
                        "已接管控制（助手租约已抢占暂停），完成后可一键交还助手",
                        "Interactive takeover active (Agent lease preempted) — click Hand Back when done",
                    )
                    .to_string(),
                    2200,
                    cx,
                );
            }
        } else {
            if let Some(ws_tx) = self.cua_runtime.guestd_ws_senders.get(window_id) {
                let _ = ws_tx.send(GuestdMediaClientCmd::Handback);
            }
            self.release_floating_cua_human_lease(window_id);
            if let Some(sid) = prev_lease {
                shared_remote_engine().hub.disconnect_session(&sid);
                shared_remote_engine().poll_kill_switch_events();
            }
            if let Some(s) = self.floating_tabs.cua_stream_state_mut(window_id) {
                s.human_lease_session_id = None;
                s.controller = TakeoverController::Agent;
                s.paused = false;
                s.active_mouse_button = None;
                if s.mode == WindowStreamMode::Interactive {
                    s.mode = WindowStreamMode::Watch;
                }
                s.checkpoint_banner = None;
                if s.latest_frame.is_some() {
                    s.status = FloatingCuaConnectionStatus::Live;
                }
            }
            // If no other floating window holds a human takeover lease, also clear any orphaned
            // local human takeover sessions from RemoteControlHub so AI is never permanently blocked.
            let any_other_human_lease = self.floating_tabs.windows.iter().any(|fw| {
                matches!(
                    &fw.content,
                    FloatingTabContent::ComputerWindowStream(s)
                        if s.human_lease_session_id.is_some()
                )
            });
            if !any_other_human_lease {
                let engine = shared_remote_engine();
                let mut cleared_orphan = false;
                for _ in 0..8 {
                    let Some(orphan_sid) = engine.hub.has_active_local_human_takeover() else {
                        break;
                    };
                    engine.hub.disconnect_session(&orphan_sid);
                    cleared_orphan = true;
                }
                if cleared_orphan {
                    engine.poll_kill_switch_events();
                }
            }
            shared_remote_engine().set_local_ai_control_enabled(true);
            self.maybe_restore_cua_window_after_takeover(window_id);
            self.apply_adaptive_cua_stream_tuning(window_id);
            self.ensure_fabushi_harness()
                .computer_use_coordinator()
                .emit_takeover_state_changed(
                    stream_id,
                    Some(chat_id),
                    node_id,
                    target,
                    TakeoverController::Agent,
                );
            if self.floating_tabs.focused_cua_stream_window_id.as_deref() == Some(window_id) {
                self.floating_tabs.focused_cua_stream_window_id = None;
            }
            if chat_id > 0 {
                self.show_chat_toast(
                    chat_id,
                    tr_str(
                        &lang,
                        "已交还控制权给 Fabushi 助手",
                        "Control handed back to Fabushi Agent",
                    )
                    .to_string(),
                    1800,
                    cx,
                );
            }
        }
        self.sync_cua_pip_window_state(window_id, cx);
        cx.notify();
    }

    /// Brings the real local OS application window behind `window_id` to the foreground (1-click
    /// "原窗口 / Focus App").
    pub fn focus_floating_cua_target_window(&mut self, window_id: &str, cx: &mut Context<Self>) {
        let lang = self.active_lang_id().to_string();
        let target_info = self.floating_tabs.windows.iter().find_map(|fw| {
            if fw.id == window_id {
                if let FloatingTabContent::ComputerWindowStream(ref s) = fw.content {
                    if let FloatingCuaSourceKind::LocalWindow {
                        pid,
                        window_id: wid,
                        ..
                    } = s.source
                    {
                        return Some((fw.bound_chat_id, pid, wid));
                    }
                }
            }
            None
        });
        let Some((chat_id, pid, wid)) = target_info else {
            return;
        };
        if let Err(err) = focus_desktop_local_target_window(pid, wid) {
            if chat_id > 0 {
                self.show_chat_toast(
                    chat_id,
                    format!(
                        "{}: {err}",
                        tr_str(&lang, "无法切换到原窗口", "Failed to focus target window")
                    ),
                    2400,
                    cx,
                );
            }
        }
    }

    /// Releases any active human takeover lease and cleans up PiP/frame resources when a floating
    /// CUA window is explicitly closed by the user.
    pub fn cleanup_closing_floating_cua_window(
        &mut self,
        window_id: &str,
        bound_chat_id: u64,
        mut state: FloatingComputerStreamState,
        cx: &mut Context<Self>,
    ) {
        if let Some(traj) = state.trajectory.take() {
            if bound_chat_id > 0 && !traj.steps.is_empty() {
                self.cua_runtime.record_trajectory(bound_chat_id, traj);
            }
        }
        if !state.is_replay_only {
            self.floating_tabs
                .mark_cua_stream_dismissed(bound_chat_id, &state.stream_id);
        }
        self.cua_runtime.mark_auto_pip_dismissed(&state.stream_id);
        self.cua_runtime.bump_stream_generation(window_id);
        self.cua_runtime.bump_timeline_playback_generation(window_id);
        hide_desktop_local_cursor_overlay();
        if let Some(ws_tx) = self.cua_runtime.guestd_ws_senders.remove(window_id) {
            let _ = ws_tx.send(GuestdMediaClientCmd::Close);
        }
        self.cua_runtime.local_stream_sessions.remove(window_id);
        self.release_floating_cua_human_lease(window_id);
        if self.floating_tabs.focused_cua_stream_window_id.as_deref() == Some(window_id) {
            self.floating_tabs.focused_cua_stream_window_id = None;
        }
        if let Some(sid) = state.human_lease_session_id.take() {
            shared_remote_engine().hub.disconnect_session(&sid);
            shared_remote_engine().poll_kill_switch_events();
        }
        shared_remote_engine().set_local_ai_control_enabled(true);
        replace_render_image_slot(&mut state.latest_frame, None);
        replace_render_image_slot(&mut state.replay_cached_frame, None);
        if !state.is_replay_only {
            shared_remote_engine()
                .cua_runtime
                .window_streams()
                .close_session(&state.stream_id);
        }
        self.close_cua_pip_window_for(window_id, cx);
    }

    /// Expands a chat-bound floating CUA window into the full `ComputerWorkbench` overlay.
    pub fn expand_floating_cua_to_workbench(&mut self, window_id: &str, cx: &mut Context<Self>) {
        let Some(node_id) = self
            .floating_tabs
            .cua_stream_state(window_id)
            .map(|s| s.node_id.clone())
        else {
            return;
        };
        let target_node = if node_id.trim().is_empty() || node_id.starts_with("local:") {
            self.computers
                .current_host_node_id
                .clone()
                .unwrap_or(node_id)
        } else {
            node_id
        };
        self.open_remote_workbench_for_node(target_node, cx);
    }

    /// Docks an open OS System PiP window cleanly back into the single in-app chat floating card
    /// (guaranteeing two overlapping windows NEVER stay open simultaneously).
    pub fn dock_cua_pip_back_to_chat(&mut self, window_id: &str, cx: &mut Context<Self>) {
        if let Some(sid) = self
            .floating_tabs
            .cua_stream_state(window_id)
            .map(|s| s.stream_id.clone())
        {
            self.cua_runtime.mark_auto_pip_dismissed(&sid);
        }
        self.close_cua_pip_window_for(window_id, cx);
        if let Some(fw) = self
            .floating_tabs
            .windows
            .iter_mut()
            .find(|w| w.id == window_id)
        {
            fw.collapsed = false;
        }
        self.floating_tabs.bring_to_front(window_id);
        self.apply_adaptive_cua_stream_tuning(window_id);
    }

    /// Ensures the borderless always-on-top System PiP / Dynamic-Notch HUD window is open for
    /// `window_id` (no-op if already open or running under headless tests).
    pub fn ensure_cua_system_pip_open_for_window(
        &mut self,
        window_id: &str,
        cx: &mut Context<Self>,
    ) {
        if cfg!(test) || std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
            return;
        }
        if self.cua_runtime.pip_windows.contains_key(window_id) {
            self.sync_cua_pip_window_state(window_id, cx);
            return;
        }
        let Some((bound_chat_id, shared_state)) = self.floating_tabs.windows.iter().find_map(|fw| {
            if fw.id == window_id {
                if let FloatingTabContent::ComputerWindowStream(ref s) = fw.content {
                    let is_zh = self.active_lang_id().starts_with("zh");
                    let pal = self.theme_state.palette;
                    return Some((
                        fw.bound_chat_id,
                        s.to_pip_shared_state(window_id, fw.bound_chat_id, is_zh, pal),
                    ));
                }
            }
            None
        }) else {
            return;
        };

        let shared = Arc::new(RwLock::new(shared_state));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<CuaPipAction>();
        match open_cua_pip_window(Arc::clone(&shared), tx, cx) {
            Ok(handle) => {
                self.cua_runtime.pip_windows.insert(
                    window_id.to_string(),
                    ActiveCuaPipHandle {
                        window_handle: handle,
                        shared,
                    },
                );
                if let Some(s) = self.floating_tabs.cua_stream_state_mut(window_id) {
                    s.pip_open = true;
                    s.mode = WindowStreamMode::SystemPip;
                }
                if self.floating_tabs.focused_cua_stream_window_id.as_deref() == Some(window_id) {
                    self.floating_tabs.focused_cua_stream_window_id = None;
                }
                self.apply_adaptive_cua_stream_tuning(window_id);
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    while let Some(action) = rx.recv().await {
                        let keep_going = weak
                            .update(app, |shell, cx| {
                                shell.handle_cua_pip_action(action, cx)
                            })
                            .unwrap_or(false);
                        if !keep_going {
                            break;
                        }
                    }
                })
                .detach();
                cx.notify();
            }
            Err(err) => {
                if bound_chat_id > 0 {
                    self.show_chat_toast(bound_chat_id, err, 2600, cx);
                }
            }
        }
    }

    /// Pops the specified chat-bound CUA floating window out into a borderless always-on-top GPUI
    /// System PiP window (`WindowKind::PopUp`), or docks it back into chat if already popped out.
    pub fn toggle_cua_system_pip_for_window(&mut self, window_id: &str, cx: &mut Context<Self>) {
        if self.cua_runtime.pip_windows.contains_key(window_id) {
            self.dock_cua_pip_back_to_chat(window_id, cx);
            cx.notify();
            return;
        }
        if let Some(sid) = self
            .floating_tabs
            .cua_stream_state(window_id)
            .map(|s| s.stream_id.clone())
        {
            self.cua_runtime.clear_auto_pip_dismissed(&sid);
        }
        self.ensure_cua_system_pip_open_for_window(window_id, cx);
    }

    fn handle_cua_pip_action(&mut self, action: CuaPipAction, cx: &mut Context<Self>) -> bool {
        match action {
            CuaPipAction::OpenChat { chat_id, window_id } => {
                self.active_panel = crate::views::shell::ActiveWorkspacePanel::Chats;
                if chat_id > 0 {
                    self.sidebar.update(cx, |sb, scx| {
                        sb.select_dialog_from_user(chat_id);
                        scx.notify();
                    });
                }
                // Single Active Surface: close System PiP and dock back into the single in-app card.
                self.dock_cua_pip_back_to_chat(&window_id, cx);
                cx.activate(true);
                cx.notify();
                false
            }
            CuaPipAction::OpenTimeline { chat_id, window_id } => {
                self.active_panel = crate::views::shell::ActiveWorkspacePanel::Chats;
                if chat_id > 0 {
                    self.sidebar.update(cx, |sb, scx| {
                        sb.select_dialog_from_user(chat_id);
                        scx.notify();
                    });
                }
                // Single Active Surface: close System PiP and open the timeline drawer in-app.
                self.dock_cua_pip_back_to_chat(&window_id, cx);
                self.set_floating_cua_timeline_open(&window_id, true, cx);
                cx.activate(true);
                false
            }
            CuaPipAction::FocusTargetApp { window_id } => {
                self.focus_floating_cua_target_window(&window_id, cx);
                true
            }
            CuaPipAction::SetPresentation {
                window_id,
                presentation,
            } => {
                if let Some(s) = self.floating_tabs.cua_stream_state_mut(&window_id) {
                    s.pip_presentation = presentation;
                }
                self.sync_cua_pip_window_state(&window_id, cx);
                cx.notify();
                true
            }
            CuaPipAction::TogglePause { window_id, paused } => {
                self.set_floating_cua_paused(&window_id, paused, cx);
                true
            }
            CuaPipAction::StopAgentTurn { chat_id, window_id } => {
                self.stop_floating_cua_agent_turn(chat_id, &window_id, cx);
                true
            }
            CuaPipAction::SetInteractive {
                window_id,
                interactive,
            } => {
                self.set_floating_cua_interactive_mode(&window_id, interactive, cx);
                true
            }
            CuaPipAction::HandBackToAgent { window_id } => {
                self.set_floating_cua_interactive_mode(&window_id, false, cx);
                true
            }
            CuaPipAction::ClearDrawings { window_id } => {
                self.clear_floating_cua_drawings(&window_id, cx);
                true
            }
            CuaPipAction::ResolveConfirm {
                window_id,
                approved,
            } => {
                self.resolve_floating_cua_inline_confirm(&window_id, approved, cx);
                true
            }
            CuaPipAction::SetConfirmHovered { window_id, hovered } => {
                self.set_floating_cua_confirm_hovered(&window_id, hovered, cx);
                true
            }
            CuaPipAction::PointerEvent {
                window_id,
                action,
                button,
                click_count,
                nx,
                ny,
                dx,
                dy,
                modifiers,
            } => {
                self.dispatch_floating_cua_pointer_event_with_clicks(
                    &window_id,
                    action,
                    button,
                    click_count,
                    nx,
                    ny,
                    dx,
                    dy,
                    modifiers,
                    cx,
                );
                true
            }
            CuaPipAction::KeyEvent {
                window_id,
                action,
                key,
                text,
                modifiers,
            } => {
                self.dispatch_floating_cua_key_event(&window_id, action, key, text, modifiers, cx);
                true
            }
            CuaPipAction::Close { window_id } => {
                self.cua_runtime.pip_windows.remove(&window_id);
                hide_desktop_local_cursor_overlay();
                let was_holding_takeover = self
                    .floating_tabs
                    .cua_stream_state(&window_id)
                    .is_some_and(|s| s.human_lease_session_id.is_some() || s.is_interactive());
                if was_holding_takeover {
                    self.set_floating_cua_interactive_mode(&window_id, false, cx);
                } else {
                    self.release_floating_cua_human_lease(&window_id);
                    shared_remote_engine().set_local_ai_control_enabled(true);
                }
                if let Some(s) = self.floating_tabs.cua_stream_state_mut(&window_id) {
                    let sid = s.stream_id.clone();
                    s.pip_open = false;
                    s.controller = TakeoverController::Agent;
                    s.active_mouse_button = None;
                    if matches!(s.mode, WindowStreamMode::SystemPip | WindowStreamMode::Interactive)
                    {
                        s.mode = WindowStreamMode::Watch;
                    }
                    self.cua_runtime.mark_auto_pip_dismissed(&sid);
                }
                self.apply_adaptive_cua_stream_tuning(&window_id);
                cx.notify();
                false
            }
        }
    }

    pub fn close_cua_pip_window_for(&mut self, window_id: &str, cx: &mut Context<Self>) {
        if let Some(handle) = self.cua_runtime.pip_windows.remove(window_id) {
            let _ = handle.window_handle.update(cx, |_, window, _| {
                window.remove_window();
            });
        }
        if let Some(s) = self.floating_tabs.cua_stream_state_mut(window_id) {
            s.pip_open = false;
            if s.mode == WindowStreamMode::SystemPip {
                s.mode = if s.controller == TakeoverController::User {
                    WindowStreamMode::Interactive
                } else {
                    WindowStreamMode::Watch
                };
            }
        }
    }

    pub fn sync_cua_pip_window_state(&mut self, window_id: &str, cx: &mut Context<Self>) {
        let Some(handle) = self.cua_runtime.pip_windows.get(window_id) else {
            return;
        };
        let next_opt = self.floating_tabs.windows.iter().find_map(|fw| {
            if fw.id == window_id {
                if let FloatingTabContent::ComputerWindowStream(ref s) = fw.content {
                    let is_zh = self.active_lang_id().starts_with("zh");
                    return Some(s.to_pip_shared_state(
                        window_id,
                        fw.bound_chat_id,
                        is_zh,
                        self.theme_state.palette,
                    ));
                }
            }
            None
        });
        if let Some(next) = next_opt {
            *handle.shared.write() = next;
            let _ = handle.window_handle.update(cx, |_, _, view_cx| {
                view_cx.notify();
            });
        }
    }

    fn cua_fusion_session_key_for_window(&self, window_id: &str) -> String {
        self.floating_tabs
            .cua_stream_state(window_id)
            .map(|s| s.stream_id.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| window_id.to_string())
    }

    /// Refreshes a floating window's `fusion_ui` snapshot from Layer-1 [`CuaFusionSessionController`]
    /// (active drawings, kept count, latest Markdown `Answer` card, and Six-Clock latency samples).
    pub fn refresh_floating_cua_fusion_state(&mut self, window_id: &str) {
        let sid = self.cua_fusion_session_key_for_window(window_id);
        let coord = self.ensure_fabushi_harness().computer_use_coordinator();
        let fusion = coord.fusion();
        let now_ms = now_unix_ms().max(0) as u64;
        let snap = fusion.mode_snapshot(&sid);
        let draw_items = fusion.draw_items(&sid, now_ms);
        let clocks: Vec<CuaSixClocks> = fusion
            .clock_history(&sid)
            .into_iter()
            .map(|sample| sample.clocks())
            .collect();
        let latest_answer = draw_items
            .iter()
            .rev()
            .find(|item| item.spec.verb == DrawVerb::Answer)
            .map(|item| {
                ActiveCuaAnswerCard::new(
                    item.item_id.clone(),
                    item.spec
                        .options
                        .id
                        .clone()
                        .unwrap_or_else(|| "Answer".to_string()),
                    item.spec.text.as_deref().unwrap_or(""),
                    item.created_ms,
                )
            });

        if let Some(st) = self.floating_tabs.cua_stream_state_mut(window_id) {
            st.fusion_ui.interaction_mode = snap.mode;
            st.fusion_ui.drive_consent = snap.drive_consent;
            st.fusion_ui.private_app_scope = snap.capture_scope.is_private();
            st.fusion_ui.private_app_label = snap
                .capture_scope
                .target_app_name()
                .map(ToString::to_string);
            st.fusion_ui.draw_visible = snap.draw_visible;
            st.fusion_ui.active_draw_count = draw_items.len();
            st.fusion_ui.kept_draw_count = snap.kept_draw_count;
            st.fusion_ui.recent_clocks = clocks;
            if let Some(card) = latest_answer {
                st.fusion_ui.active_answer_card = Some(card);
            }
            if !st.fusion_ui.active_vendor.trim().is_empty() {
                let v = st.fusion_ui.active_vendor.clone();
                st.fusion_ui.vendor_consented = fusion.check_vendor_disclosure(&sid, &v)
                    || v.eq_ignore_ascii_case("Fabushi AI");
            }
        }
    }

    /// Switches CUA 3.0 interaction mode (`DryRun`/`Background`/`Drive`/`Guide`) from Desktop UI.
    ///
    /// - Entering `Drive` requires explicit `explicit_drive_consent == true` and activates the
    ///   native listen-only `CGEventTap` human-input monitor (`Esc × 2` kill switch + auto-yield).
    /// - Revoking `Drive` consent (or clicking active `Drive` to disarm) immediately revokes
    ///   consent, stops the tap, and reverts to `DryRun`.
    /// - Leaving the active state automatically fails-closed any pending inline confirmation.
    pub fn set_floating_cua_interaction_mode(
        &mut self,
        window_id: &str,
        requested_mode: CuaInteractionMode,
        explicit_drive_consent: bool,
        cx: &mut Context<Self>,
    ) {
        let sid = self.cua_fusion_session_key_for_window(window_id);
        let coord = self.ensure_fabushi_harness().computer_use_coordinator();
        let is_zh = self.active_lang_id().starts_with("zh");

        // Fail-closed auto-deny on any pending confirmation when changing execution modes.
        if let Some(st) = self.floating_tabs.cua_stream_state_mut(window_id) {
            if let Some(conf) = st.fusion_ui.pending_confirm.as_mut() {
                conf.auto_deny_on_state_exit();
            }
            st.fusion_ui.pending_confirm = None;
            st.fusion_ui.dry_run_replay_active = requested_mode == CuaInteractionMode::DryRun
                && st.fusion_ui.dry_run_replay_active;
        }

        let current_snap = coord.fusion().mode_snapshot(&sid);
        let revoking_drive = current_snap.mode == CuaInteractionMode::Drive
            && requested_mode == CuaInteractionMode::Drive
            && !explicit_drive_consent;

        if revoking_drive {
            deactivate_drive_human_input_tap(&coord, &sid);
            if let Some(st) = self.floating_tabs.cua_stream_state_mut(window_id) {
                st.fusion_ui.interaction_mode = CuaInteractionMode::DryRun;
                st.fusion_ui.drive_consent = false;
                st.fusion_ui.human_yielded_banner = None;
            }
            self.sync_cua_pip_window_state(window_id, cx);
            cx.notify();
            return;
        }

        let drive_consent_opt = if requested_mode == CuaInteractionMode::Drive {
            Some(explicit_drive_consent)
        } else if current_snap.mode == CuaInteractionMode::Drive {
            deactivate_drive_human_input_tap(&coord, &sid);
            Some(false)
        } else {
            None
        };

        let effective_mode = if requested_mode == CuaInteractionMode::Drive && !explicit_drive_consent
        {
            CuaInteractionMode::DryRun
        } else {
            requested_mode
        };

        // Ensure any busy turn is ended cleanly before mode transition when user explicitly clicks UI.
        coord.fusion().end_turn(&sid);
        if let Ok(snap) = coord
            .fusion()
            .set_mode(&sid, effective_mode, drive_consent_opt, None)
        {
            let tol = self
                .floating_tabs
                .cua_stream_state(window_id)
                .map(|s| s.fusion_ui.pointer_tolerance)
                .unwrap_or(PointerTolerance::Standard);
            let arbiter = shared_remote_engine().cua_runtime.input_arbiter();
            arbiter.set_mode(interaction_mode_to_arbiter_mode(snap.mode));
            arbiter.set_pointer_tolerance(tol);

            if snap.mode == CuaInteractionMode::Drive && snap.drive_consent {
                let win_id_owned = window_id.to_string();
                let yielded_text = if is_zh {
                    "已暂停 · 控制权已交还给你".to_string()
                } else {
                    "Paused · Handed back to you".to_string()
                };
                let weak_self = cx.entity().downgrade();
                let _tap_status = activate_drive_human_input_tap(
                    Arc::clone(&coord),
                    sid.clone(),
                    Some(Arc::new(move |_reason| {
                        // Best-effort UI yield notice on next frame via shared remote engine state.
                        let _ = (&weak_self, &win_id_owned, &yielded_text);
                    })),
                );
            }

            if let Some(st) = self.floating_tabs.cua_stream_state_mut(window_id) {
                st.fusion_ui.interaction_mode = snap.mode;
                st.fusion_ui.drive_consent = snap.drive_consent;
                st.fusion_ui.human_yielded_banner = None;
            }
        }
        self.sync_cua_pip_window_state(window_id, cx);
        cx.notify();
    }

    /// Toggles `CapturePrivacyScope::AppPrivate` (bound to `(pid, start_time_us)`) vs `Screen`.
    pub fn toggle_floating_cua_private_scope(&mut self, window_id: &str, cx: &mut Context<Self>) {
        let sid = self.cua_fusion_session_key_for_window(window_id);
        let coord = self.ensure_fabushi_harness().computer_use_coordinator();
        let (currently_private, target_app) = self
            .floating_tabs
            .cua_stream_state(window_id)
            .map(|s| {
                let app = match &s.source {
                    FloatingCuaSourceKind::LocalWindow { pid, app_name, .. } => {
                        Some((*pid, app_name.clone()))
                    }
                    _ => None,
                };
                (s.fusion_ui.private_app_scope, app)
            })
            .unwrap_or((false, None));

        let next_scope = if currently_private {
            CapturePrivacyScope::Screen
        } else if let Some((pid, app_name)) = target_app {
            let start_time_us = probe_process_identity(pid)
                .map(|id| id.start_time_us)
                .unwrap_or(1);
            CapturePrivacyScope::AppPrivate {
                pid,
                process_start_time_us: start_time_us.max(1),
                app_name,
            }
        } else {
            let self_pid = std::process::id();
            let start_time_us = probe_process_identity(self_pid)
                .map(|id| id.start_time_us)
                .unwrap_or(1);
            CapturePrivacyScope::AppPrivate {
                pid: self_pid,
                process_start_time_us: start_time_us.max(1),
                app_name: "Focused App".to_string(),
            }
        };

        let cur_mode = coord.fusion().mode_snapshot(&sid).mode;
        coord.fusion().end_turn(&sid);
        if let Ok(snap) = coord.fusion().set_mode(&sid, cur_mode, None, Some(next_scope)) {
            if let Some(st) = self.floating_tabs.cua_stream_state_mut(window_id) {
                st.fusion_ui.private_app_scope = snap.capture_scope.is_private();
                st.fusion_ui.private_app_label = snap
                    .capture_scope
                    .target_app_name()
                    .map(ToString::to_string);
            }
        }
        self.sync_cua_pip_window_state(window_id, cx);
        cx.notify();
    }

    /// Toggles whether Fabushi's Guide/Draw overlays are visible to ScreenCaptureKit / VLM capture.
    pub fn toggle_floating_cua_draw_visible(&mut self, window_id: &str, cx: &mut Context<Self>) {
        let sid = self.cua_fusion_session_key_for_window(window_id);
        let coord = self.ensure_fabushi_harness().computer_use_coordinator();
        let next_vis = !coord.fusion().mode_snapshot(&sid).draw_visible;
        let snap = coord.fusion().set_draw_visible(&sid, next_vis);
        sync_session_draw_overlay(&coord, &sid);
        if let Some(st) = self.floating_tabs.cua_stream_state_mut(window_id) {
            st.fusion_ui.draw_visible = snap.draw_visible;
        }
        self.sync_cua_pip_window_state(window_id, cx);
        cx.notify();
    }

    /// Cycles [`PointerTolerance`] (`Sensitive` -> `Standard` -> `Assistive`) and updates the
    /// native `HumanInputArbiter`.
    pub fn cycle_floating_cua_pointer_tolerance(&mut self, window_id: &str, cx: &mut Context<Self>) {
        let next_tol = if let Some(st) = self.floating_tabs.cua_stream_state_mut(window_id) {
            let next = FloatingCuaFusionUiState::next_pointer_tolerance(st.fusion_ui.pointer_tolerance);
            st.fusion_ui.pointer_tolerance = next;
            next
        } else {
            return;
        };
        shared_remote_engine()
            .cua_runtime
            .input_arbiter()
            .set_pointer_tolerance(next_tol);
        cx.notify();
    }

    /// Grants explicit per-vendor screen/audio disclosure consent for `vendor` on `window_id`.
    pub fn grant_floating_cua_vendor_disclosure(
        &mut self,
        window_id: &str,
        vendor: String,
        cx: &mut Context<Self>,
    ) {
        let sid = self.cua_fusion_session_key_for_window(window_id);
        let coord = self.ensure_fabushi_harness().computer_use_coordinator();
        let _ = coord.fusion().set_vendor_disclosure(&sid, &vendor, true);
        if let Some(st) = self.floating_tabs.cua_stream_state_mut(window_id) {
            st.fusion_ui.active_vendor = vendor;
            st.fusion_ui.vendor_consented = true;
        }
        cx.notify();
    }

    /// Immediately clears all active Guide/Draw screen annotations and resets draw counters.
    pub fn clear_floating_cua_drawings(&mut self, window_id: &str, cx: &mut Context<Self>) {
        let sid = self.cua_fusion_session_key_for_window(window_id);
        let coord = self.ensure_fabushi_harness().computer_use_coordinator();
        coord.fusion().clear_drawings(&sid);
        let _ = shared_remote_engine().cua_runtime.clear_draw_overlay();
        if let Some(st) = self.floating_tabs.cua_stream_state_mut(window_id) {
            st.fusion_ui.active_draw_count = 0;
            st.fusion_ui.kept_draw_count = 0;
            st.fusion_ui.active_answer_card = None;
        }
        self.sync_cua_pip_window_state(window_id, cx);
        cx.notify();
    }

    /// Marks the inline confirmation pill hovered (`hovered == true` pauses the fail-closed countdown).
    pub fn set_floating_cua_confirm_hovered(
        &mut self,
        window_id: &str,
        hovered: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(st) = self.floating_tabs.cua_stream_state_mut(window_id) {
            if let Some(conf) = st.fusion_ui.pending_confirm.as_mut() {
                conf.set_hovered(hovered);
            }
        }
        self.sync_cua_pip_window_state(window_id, cx);
        cx.notify();
    }

    /// Resolves the inline hover-to-pause risky-action confirmation pill (fail-closed on cancel).
    pub fn resolve_floating_cua_inline_confirm(
        &mut self,
        window_id: &str,
        approved: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(st) = self.floating_tabs.cua_stream_state_mut(window_id) {
            if let Some(mut conf) = st.fusion_ui.pending_confirm.take() {
                let _ = conf.resolve(approved);
            }
            if !approved {
                let sid = st.stream_id.clone();
                let coord = self.ensure_fabushi_harness().computer_use_coordinator();
                coord
                    .fusion()
                    .mark_session_stopped(&sid, now_unix_ms().max(0) as u64);
            }
        }
        self.sync_cua_pip_window_state(window_id, cx);
        cx.notify();
    }

    /// Handles Copy, Safe Insert, or Dismiss actions on an active Markdown [`ActiveCuaAnswerCard`].
    pub fn handle_floating_cua_answer_card_action(
        &mut self,
        window_id: &str,
        action: &str,
        cx: &mut Context<Self>,
    ) {
        let is_zh = self.active_lang_id().starts_with("zh");
        let card_opt = self
            .floating_tabs
            .cua_stream_state(window_id)
            .and_then(|s| s.fusion_ui.active_answer_card.clone());
        let Some(card) = card_opt else {
            return;
        };
        match action {
            "copy" => {
                cx.write_to_clipboard(ClipboardItem::new_string(card.sanitized_body.clone()));
                if let Some(st) = self.floating_tabs.cua_stream_state_mut(window_id) {
                    st.fusion_ui.last_answer_status = Some(
                        tr_str(if is_zh { "zh-CN" } else { "en" }, "已复制到剪贴板", "Copied to clipboard")
                            .to_string(),
                    );
                }
                cx.notify();
            }
            "insert" => {
                let sid = self.cua_fusion_session_key_for_window(window_id);
                let coord = self.ensure_fabushi_harness().computer_use_coordinator();
                let target = self
                    .floating_tabs
                    .cua_stream_state(window_id)
                    .map(|s| match &s.source {
                        FloatingCuaSourceKind::LocalWindow { pid, window_id, .. } => {
                            ActionTarget::Window {
                                pid: *pid,
                                window_id: *window_id,
                            }
                        }
                        FloatingCuaSourceKind::LocalDesktop { display_id, .. } => {
                            ActionTarget::Desktop {
                                display_id: display_id
                                    .map(|d| d.to_string())
                                    .unwrap_or_else(|| "primary".to_string()),
                            }
                        }
                        _ => ActionTarget::Desktop {
                            display_id: "primary".to_string(),
                        },
                    })
                    .unwrap_or(ActionTarget::Desktop {
                        display_id: "primary".to_string(),
                    });
                let body = card.sanitized_body.clone();
                let wid = window_id.to_string();
                let handle = self.client.runtime().handle().clone();
                cx.spawn(async move |this, cx| {
                    let res = handle
                        .spawn(async move {
                            execute_safe_answer_insert(&coord, &sid, &body, target).await
                        })
                        .await
                        .unwrap_or_else(|e| Err(format!("insert task failed: {e}")));
                    let _ = this.update(cx, |this, cx| {
                        if let Some(st) = this.floating_tabs.cua_stream_state_mut(&wid) {
                            st.fusion_ui.last_answer_status = Some(match res {
                                Ok(_) => tr_str(
                                    if is_zh { "zh-CN" } else { "en" },
                                    "已安全插入文本",
                                    "Inserted safely",
                                )
                                .to_string(),
                                Err(err) => err,
                            });
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            "dismiss" => {
                if let Some(st) = self.floating_tabs.cua_stream_state_mut(window_id) {
                    st.fusion_ui.active_answer_card = None;
                    st.fusion_ui.last_answer_status = None;
                }
                cx.notify();
            }
            _ => {}
        }
    }

    /// Replays the current trajectory strictly in `DryRun` mode (`replay: true` — zero real OS
    /// input synthesized and never pollutes user memory!).
    pub fn start_floating_cua_dry_run_replay(&mut self, window_id: &str, cx: &mut Context<Self>) {
        self.set_floating_cua_interaction_mode(window_id, CuaInteractionMode::DryRun, false, cx);
        if let Some(st) = self.floating_tabs.cua_stream_state_mut(window_id) {
            st.fusion_ui.dry_run_replay_active = true;
            st.timeline_open = true;
            st.scrub_step(0);
        }
        self.toggle_floating_cua_timeline_playback(window_id, cx);
    }

    /// Forwards an interactive pointer event from a floating CUA window (or System PiP) to the
    /// target window/sandbox/node via the zero-lag single-worker coalescing pipeline (zero
    /// per-event `cx.spawn` storms, full `down`/`move(drag)`/`up`/`click_count`/`scroll` support).
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_floating_cua_pointer_event_with_clicks(
        &mut self,
        window_id: &str,
        action: String,
        button: Option<String>,
        click_count: u8,
        nx: f32,
        ny: f32,
        dx: Option<f32>,
        dy: Option<f32>,
        modifiers: Vec<String>,
        _cx: &mut Context<Self>,
    ) {
        if let Some(ws_tx) = self.cua_runtime.guestd_ws_senders.get(window_id) {
            let mapped_action = match (action.as_str(), button.as_deref()) {
                ("down", Some("right")) => "right_click",
                ("down", Some("middle")) => "middle_click",
                ("down", _) if click_count >= 2 => "double_click",
                ("down", _) => "click",
                ("scroll", _) => "scroll",
                ("move", _) => "move",
                _ => return,
            };
            let _ = ws_tx.send(GuestdMediaClientCmd::Pointer {
                action: mapped_action.to_string(),
                nx: nx.clamp(0.0, 1.0),
                ny: ny.clamp(0.0, 1.0),
                scroll_x: dx.map(|v| v.round() as i32),
                scroll_y: dy.map(|v| v.round() as i32),
            });
            return;
        }

        self.note_interactive_input_burst(window_id);
        let Some(dispatcher) = self.ensure_human_input_dispatcher(window_id) else {
            return;
        };
        match action.as_str() {
            "move" => dispatcher.enqueue_move(nx, ny, button, modifiers),
            "scroll" => {
                dispatcher.enqueue_scroll(
                    nx,
                    ny,
                    dx.unwrap_or(0.0),
                    dy.unwrap_or(0.0),
                    modifiers,
                );
            }
            "down" => dispatcher.enqueue_discrete(DiscreteHumanInput::MouseDown {
                nx,
                ny,
                button: button.unwrap_or_else(|| "left".to_string()),
                click_count: click_count.max(1),
                modifiers,
            }),
            "up" => dispatcher.enqueue_discrete(DiscreteHumanInput::MouseUp {
                nx,
                ny,
                button: button.unwrap_or_else(|| "left".to_string()),
                click_count: click_count.max(1),
                modifiers,
            }),
            _ => {}
        }
    }

    /// Compatibility wrapper delegating to [`Self::dispatch_floating_cua_pointer_event_with_clicks`]
    /// with `click_count = 1`.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_floating_cua_pointer_event(
        &mut self,
        window_id: &str,
        action: String,
        button: Option<String>,
        nx: f32,
        ny: f32,
        dx: Option<f32>,
        dy: Option<f32>,
        modifiers: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        self.dispatch_floating_cua_pointer_event_with_clicks(
            window_id, action, button, 1, nx, ny, dx, dy, modifiers, cx,
        );
    }

    /// Forwards an interactive keyboard/text event from a focused floating CUA window (or System PiP)
    /// through the ordered single-worker human input pipeline.
    pub fn dispatch_floating_cua_key_event(
        &mut self,
        window_id: &str,
        action: String,
        key: Option<String>,
        text: Option<String>,
        modifiers: Vec<String>,
        _cx: &mut Context<Self>,
    ) {
        let mapped_action = if text.is_some() {
            "type".to_string()
        } else if !modifiers.is_empty() {
            "hotkey".to_string()
        } else if action == "press" {
            "key".to_string()
        } else {
            action
        };
        if let Some(ws_tx) = self.cua_runtime.guestd_ws_senders.get(window_id) {
            let _ = ws_tx.send(GuestdMediaClientCmd::Keyboard {
                action: mapped_action,
                key,
                text,
                modifiers,
            });
            return;
        }
        self.note_interactive_input_burst(window_id);
        let Some(dispatcher) = self.ensure_human_input_dispatcher(window_id) else {
            return;
        };
        dispatcher.enqueue_discrete(DiscreteHumanInput::Key {
            action: mapped_action,
            key,
            text,
            modifiers,
        });
    }

    /// Opens the Consented Teleport checklist modal when the user drops files onto a sandbox
    /// floating window or clicks "Teleport" in the sandbox floating window toolbar.
    ///
    /// Every manifest item ALWAYS starts unchecked (`default_selected = false`).
    pub fn open_cua_teleport_modal_for_paths(
        &mut self,
        window_id: &str,
        paths: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let Some((bound_chat_id, target_sandbox_id, source_app)) =
            self.floating_tabs.windows.iter().find_map(|fw| {
                if fw.id == window_id {
                    if let FloatingTabContent::ComputerWindowStream(ref s) = fw.content {
                        let sbx = s
                            .source
                            .sandbox_id()
                            .map(ToString::to_string)
                            .unwrap_or_else(|| s.node_id.clone());
                        return Some((fw.bound_chat_id, sbx, s.display_title(false)));
                    }
                }
                None
            })
        else {
            return;
        };
        let local_manifest = PendingCuaTeleportModal::build_manifest_from_local_paths(
            source_app.clone(),
            target_sandbox_id.clone(),
            &paths,
        );
        let proposal_req = fabushi_harness::computer_use::TeleportManifestProposalRequest {
            source_app,
            target_sandbox_id,
            candidates: local_manifest
                .items
                .iter()
                .map(|it| fabushi_harness::computer_use::TeleportCandidateInput {
                    kind: it.kind,
                    label: it.label.clone(),
                    path_hint: it.path_hint.clone(),
                    size_bytes: Some(it.size_bytes),
                    sensitive_hint: it.is_sensitive(),
                })
                .collect(),
        };
        let manifest = self
            .ensure_fabushi_harness()
            .computer_use_coordinator()
            .prepare_teleport_manifest(proposal_req)
            .unwrap_or(local_manifest);
        self.cua_runtime.pending_teleport_modal = Some(PendingCuaTeleportModal::from_manifest(
            bound_chat_id,
            window_id.to_string(),
            manifest,
            paths,
        ));
        cx.notify();
    }

    /// Confirms the active Consented Teleport modal, computes the SHA-256 digest over the
    /// explicitly selected payload, validates sensitive-item acknowledgements, and dispatches
    /// the verified transfer via Layer-1 `LiveComputerUseCoordinator` (`ApprovalLedger::grant_once`
    /// single-use consumption + per-sandbox Bearer auth) or direct loopback `fabushi-guestd`.
    pub fn confirm_cua_teleport_modal(&mut self, cx: &mut Context<Self>) {
        let lang = self.active_lang_id().to_string();
        let Some(modal) = self.cua_runtime.pending_teleport_modal.as_mut() else {
            return;
        };
        if !modal.can_confirm() {
            modal.error = Some(
                tr_str(
                    &lang,
                    "请先勾选要传输的项目，并对所有敏感项目勾选风险确认",
                    "Select at least one item and explicitly acknowledge every selected sensitive item",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let payload_bytes = match modal.build_selected_payload_bytes() {
            Ok(b) => b,
            Err(err) => {
                modal.error = Some(err);
                cx.notify();
                return;
            }
        };
        let local_approval = match modal.build_approval_dto(&payload_bytes) {
            Ok(a) => a,
            Err(err) => {
                modal.error = Some(err);
                cx.notify();
                return;
            }
        };
        let manifest = modal.manifest.clone();
        let bound_chat_id = modal.bound_chat_id;
        let window_id = modal.floating_window_id.clone();
        let guestd_endpoint = self
            .floating_tabs
            .cua_stream_state(&window_id)
            .and_then(|s| s.guestd_endpoint_loopback.clone());

        modal.in_flight = true;
        modal.error = None;
        cx.notify();

        let coordinator = self.ensure_fabushi_harness().computer_use_coordinator();
        let session_id = format!("desktop-chat-{bound_chat_id}");
        let runtime = self.client.runtime().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let result = runtime
                .spawn(async move {
                    let has_coord_manifest = coordinator
                        .teleport_coordinator()
                        .get_pending_manifest(&manifest.manifest_id)
                        .is_some();
                    let has_coord_binding = coordinator
                        .sandbox_manager()
                        .guest_binding_info(&manifest.target_sandbox_id)
                        .is_some();
                    if has_coord_manifest && has_coord_binding {
                        match coordinator.mint_teleport_host_approval(
                            &session_id,
                            &manifest.manifest_id,
                            local_approval.approved_item_ids.clone(),
                            local_approval.acknowledged_sensitive_ids.clone(),
                            &payload_bytes,
                        ) {
                            Ok(host_approval) => {
                                return match coordinator
                                    .execute_teleport(&session_id, &host_approval, &payload_bytes)
                                    .await
                                {
                                    Ok(dto) => dto,
                                    Err(err) => TeleportTransferResultDto {
                                        manifest_id: manifest.manifest_id,
                                        status: TeleportTransferStatus::Failed,
                                        imported_count: 0,
                                        sha256_verified: false,
                                        destination_hint: String::new(),
                                        error: Some(err.to_string()),
                                    },
                                };
                            }
                            Err(err) => {
                                return TeleportTransferResultDto {
                                    manifest_id: manifest.manifest_id,
                                    status: TeleportTransferStatus::Rejected,
                                    imported_count: 0,
                                    sha256_verified: false,
                                    destination_hint: String::new(),
                                    error: Some(err.to_string()),
                                };
                            }
                        }
                    }

                    let Some(endpoint) = guestd_endpoint
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        return TeleportTransferResultDto {
                            manifest_id: manifest.manifest_id,
                            status: TeleportTransferStatus::Rejected,
                            imported_count: 0,
                            sha256_verified: false,
                            destination_hint: String::new(),
                            error: Some(
                                "Target sandbox does not have an active loopback fabushi-guestd endpoint"
                                    .to_string(),
                            ),
                        };
                    };
                    let tok_env = std::env::var("FABUSHI_GUESTD_TOKEN").ok();
                    match guestd_import_teleport(
                        endpoint,
                        tok_env.as_deref(),
                        &manifest,
                        &local_approval,
                        &payload_bytes,
                    )
                    .await
                    {
                        Ok(dto) => dto,
                        Err(e) => TeleportTransferResultDto {
                            manifest_id: manifest.manifest_id,
                            status: TeleportTransferStatus::Failed,
                            imported_count: 0,
                            sha256_verified: false,
                            destination_hint: String::new(),
                            error: Some(e),
                        },
                    }
                })
                .await
                .unwrap_or_else(|e| TeleportTransferResultDto {
                    manifest_id: String::new(),
                    status: TeleportTransferStatus::Failed,
                    imported_count: 0,
                    sha256_verified: false,
                    destination_hint: String::new(),
                    error: Some(format!("Teleport task failed: {e}")),
                });

            let _ = weak.update(app, |shell, cx| {
                let lang = shell.active_lang_id().to_string();
                let ok = result.status == TeleportTransferStatus::Completed && result.sha256_verified;
                if let Some(m) = shell.cua_runtime.pending_teleport_modal.as_mut() {
                    m.in_flight = false;
                    m.error = result.error.clone();
                    m.transfer_result = Some(result.clone());
                }
                if ok {
                    let msg = if lang.starts_with("zh") {
                        format!(
                            "Teleport 传输完成（{} 项，SHA-256 校验通过）",
                            result.imported_count
                        )
                    } else {
                        format!(
                            "Teleport complete ({} items, SHA-256 verified)",
                            result.imported_count
                        )
                    };
                    shell.show_chat_toast(bound_chat_id, msg, 2600, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Spawns a bounded live frame stream pump for a chat-bound CUA floating window:
    /// - Local windows use `FabushiCuaRuntime::window_streams()` (`WindowStreamHub`) single-window
    ///   capture with zero-base64 direct `RenderImage` decoding (NEVER full desktop mirror!).
    /// - Sandbox/remote windows with a `WindowStreamTicketDto` or loopback `fabushi-guestd`
    ///   endpoint connect over ticketed WebSocket `/media` (`spawn_guestd_media_ws_stream`).
    pub fn spawn_floating_cua_frame_loop(&mut self, window_id: String, cx: &mut Context<Self>) {
        if cfg!(test) || std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
            return;
        }
        let my_gen = self.cua_runtime.bump_stream_generation(&window_id);
        let runtime = self.client.runtime().clone();

        let init_info = self.floating_tabs.windows.iter().find_map(|fw| {
            if fw.id == window_id {
                if let FloatingTabContent::ComputerWindowStream(ref s) = fw.content {
                    if s.is_replay_only {
                        return None;
                    }
                    let display_w = if s.pip_open {
                        CUA_PIP_DEFAULT_W
                    } else {
                        fw.width
                    };
                    return Some((
                        fw.bound_chat_id,
                        s.source.clone(),
                        s.target.clone(),
                        s.stream_id.clone(),
                        s.media_ticket.clone(),
                        s.guestd_endpoint_loopback.clone(),
                        s.is_interactive(),
                        display_w,
                    ));
                }
            }
            None
        });
        let Some((
            bound_chat_id,
            source,
            target,
            stream_id,
            ticket_opt,
            guestd_endpoint_opt,
            initial_interactive,
            initial_display_w,
        )) = init_info
        else {
            return;
        };

        let (init_fps, init_dim) =
            compute_adaptive_cua_stream_tuning(initial_interactive, false, initial_display_w);

        // Branch 1: Local single-window OR local desktop live stream backed directly by
        // `WindowStreamHub` (zero base64, native ScreenCaptureKit / WGC / X11 capture).
        let local_stream_cfg = match source {
            FloatingCuaSourceKind::LocalWindow {
                pid,
                window_id: wid,
                app_name,
                window_title,
            } => {
                if is_blocked_self_mirror_window(pid, wid, &window_title) {
                    if let Some(st) = self.floating_tabs.cua_stream_state_mut(&window_id) {
                        st.status = FloatingCuaConnectionStatus::Unavailable(
                            "Blocked capturing Fabushi's own window to prevent mirror recursion"
                                .to_string(),
                        );
                    }
                    self.sync_cua_pip_window_state(&window_id, cx);
                    cx.notify();
                    return;
                }
                if wid == 0 {
                    if let Some(st) = self.floating_tabs.cua_stream_state_mut(&window_id) {
                        st.status = FloatingCuaConnectionStatus::Closed(
                            "Target window is no longer active (window_id=0)".to_string(),
                        );
                    }
                    self.sync_cua_pip_window_state(&window_id, cx);
                    cx.notify();
                    return;
                }
                let mut cfg =
                    fabushi_remote_engine::capture::window_stream::WindowStreamConfig::for_window(
                        pid,
                        wid,
                        app_name,
                        window_title,
                    );
                cfg.codec = fabushi_remote_engine::capture::window_stream::WindowStreamCodec::Bgra8;
                cfg.max_fps = init_fps;
                cfg.max_dimension = init_dim;
                Some(cfg)
            }
            FloatingCuaSourceKind::LocalDesktop { display_id, .. } => {
                let mut cfg =
                    fabushi_remote_engine::capture::window_stream::WindowStreamConfig::for_desktop(
                        display_id,
                    );
                cfg.codec = fabushi_remote_engine::capture::window_stream::WindowStreamCodec::Bgra8;
                cfg.max_fps = init_fps;
                cfg.max_dimension = init_dim;
                Some(cfg)
            }
            _ => None,
        };

        if let Some(cfg) = local_stream_cfg {
            struct DecodedLocalFrame {
                image: Arc<gpui::RenderImage>,
                width: u32,
                height: u32,
                seq: u64,
                timestamp_ms: i64,
                cursor_overlay: Vec<AgentCursorPresenceDto>,
            }

            let target_for_bounds = target.clone();
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                let hub = shared_remote_engine().cua_runtime.window_streams();
                let session_res = hub.open_session_with_id(stream_id.clone(), cfg);
                let session = match session_res {
                    Ok(s) => s,
                    Err(err) => {
                        let msg = err.to_string();
                        let _ = weak.update(app, |shell, cx| {
                            if let Some(st) = shell.floating_tabs.cua_stream_state_mut(&window_id) {
                                let low = msg.to_ascii_lowercase();
                                st.status = if low.contains("permission")
                                    || low.contains("screen_recording")
                                    || low.contains("-3801")
                                {
                                    FloatingCuaConnectionStatus::PermissionRequired(msg)
                                } else {
                                    FloatingCuaConnectionStatus::Unavailable(msg)
                                };
                            }
                            shell.sync_cua_pip_window_state(&window_id, cx);
                            cx.notify();
                        });
                        return;
                    }
                };
                let registered_session = weak
                    .update(app, |shell, _| {
                        if shell.cua_runtime.current_stream_generation(&window_id) != my_gen {
                            return false;
                        }
                        shell
                            .cua_runtime
                            .local_stream_sessions
                            .insert(window_id.clone(), Arc::clone(&session));
                        shell.apply_adaptive_cua_stream_tuning(&window_id);
                        true
                    })
                    .unwrap_or(false);
                if !registered_session {
                    hub.close_session(&stream_id);
                    return;
                }

                let mut rx = session.subscribe_latest();
                let pump_session = Arc::clone(&session);
                let _pump_handle = runtime.spawn(async move {
                    let _ = pump_session.spawn_background_pump().await;
                });

                let mut last_bounds_refresh: Option<Instant> = None;
                let mut cached_logical_bounds: Option<[i32; 4]> = None;
                let mut last_decoded_seq: u64 = 0;
                let mut last_traj_rev: u64 = 0;

                loop {
                    let should_refresh_bounds = last_bounds_refresh
                        .is_none_or(|prev| prev.elapsed() >= Duration::from_secs(1));
                    let target_bg = target_for_bounds.clone();
                    let prev_decoded_seq = last_decoded_seq;
                    let prev_traj_rev = last_traj_rev;
                    let changed = runtime
                        .spawn({
                            let mut rx_wait = rx.clone();
                            async move {
                                let res = tokio::time::timeout(
                                    Duration::from_millis(600),
                                    rx_wait.changed(),
                                )
                                .await;
                                let frame_opt = rx_wait.borrow().clone();
                                let decoded_frame = frame_opt.and_then(|frame_arc| {
                                    if frame_arc.seq == prev_decoded_seq && prev_decoded_seq > 0 {
                                        return None;
                                    }
                                    let seq = frame_arc.seq;
                                    let timestamp_ms = frame_arc.timestamp_ms;
                                    if frame_arc.codec.eq_ignore_ascii_case("bgra8") {
                                        match Arc::try_unwrap(frame_arc) {
                                            Ok(owned) => {
                                                let image = raw_bgra8_owned_to_render_image(
                                                    owned.width,
                                                    owned.height,
                                                    owned.data,
                                                )?;
                                                Some(DecodedLocalFrame {
                                                    image,
                                                    width: owned.width,
                                                    height: owned.height,
                                                    seq,
                                                    timestamp_ms,
                                                    cursor_overlay: owned.cursor_overlay,
                                                })
                                            }
                                            Err(shared) => {
                                                let image = raw_bgra8_owned_to_render_image(
                                                    shared.width,
                                                    shared.height,
                                                    shared.data.clone(),
                                                )?;
                                                Some(DecodedLocalFrame {
                                                    image,
                                                    width: shared.width,
                                                    height: shared.height,
                                                    seq,
                                                    timestamp_ms,
                                                    cursor_overlay: shared.cursor_overlay.clone(),
                                                })
                                            }
                                        }
                                    } else {
                                        let (image, w, h) =
                                            decode_encoded_bytes_to_render_image(&frame_arc.data)?;
                                        Some(DecodedLocalFrame {
                                            image,
                                            width: w,
                                            height: h,
                                            seq,
                                            timestamp_ms,
                                            cursor_overlay: frame_arc.cursor_overlay.clone(),
                                        })
                                    }
                                });
                                let refreshed_meta = if should_refresh_bounds {
                                    resolve_live_target_bounds_and_title(&target_bg)
                                } else {
                                    None
                                };
                                let cursors = shared_remote_engine().cua_runtime.list_presence();
                                let cur_traj_rev = local_cua_trajectory_revision();
                                let latest_traj = if cur_traj_rev != prev_traj_rev {
                                    shared_remote_engine()
                                        .cua_runtime
                                        .list_trajectories()
                                        .into_iter()
                                        .last()
                                } else {
                                    None
                                };
                                (
                                    res,
                                    decoded_frame,
                                    rx_wait,
                                    refreshed_meta,
                                    cursors,
                                    cur_traj_rev,
                                    latest_traj,
                                )
                            }
                        })
                        .await;
                    let Ok((
                        wait_res,
                        decoded_opt,
                        next_rx,
                        refreshed_meta,
                        cursors,
                        cur_traj_rev,
                        latest_traj,
                    )) = changed
                    else {
                        break;
                    };
                    rx = next_rx;
                    last_traj_rev = cur_traj_rev;
                    if let Some(ref df) = decoded_opt {
                        last_decoded_seq = df.seq;
                    }
                    let mut live_window_meta: Option<(String, String)> = None;
                    if should_refresh_bounds {
                        last_bounds_refresh = Some(Instant::now());
                        if let Some((bounds, app_name, title)) = refreshed_meta {
                            if let Some(b) = bounds {
                                cached_logical_bounds = Some(b);
                            }
                            if !app_name.is_empty() || !title.is_empty() {
                                live_window_meta = Some((app_name, title));
                            }
                        }
                    }

                    let metrics = session.metrics();
                    let live_logical_bounds = cached_logical_bounds;

                    let keep = weak
                        .update(app, |shell, cx| {
                            if shell.cua_runtime.current_stream_generation(&window_id) != my_gen {
                                return false;
                            }
                            let merged_traj = if latest_traj.is_some() {
                                let chat_opt = (bound_chat_id > 0).then_some(bound_chat_id);
                                let existing_traj = shell
                                    .floating_tabs
                                    .cua_stream_state(&window_id)
                                    .and_then(|s| s.trajectory.clone());
                                let best = shell.resolve_best_trajectory_for_chat(
                                    chat_opt,
                                    existing_traj.as_ref(),
                                );
                                merge_cua_trajectories(best, latest_traj)
                            } else {
                                None
                            };
                            if let Some(ref t) = merged_traj {
                                if bound_chat_id > 0 {
                                    shell.cua_runtime.record_trajectory(bound_chat_id, t.clone());
                                }
                            }
                            let mut dispatcher_geom: Option<(
                                StreamTargetKind,
                                Option<[i32; 4]>,
                                u32,
                                u32,
                            )> = None;
                            let mut should_keep = true;
                            if let Some(st) = shell.floating_tabs.cua_stream_state_mut(&window_id) {
                                st.last_frame_age_ms = metrics.last_frame_age_ms;
                                st.target_idle = metrics.target_idle;
                                if let Some(b) = live_logical_bounds {
                                    st.target_logical_bounds = Some(b);
                                }
                                if let Some((ref live_app, ref live_title)) = live_window_meta {
                                    if let FloatingCuaSourceKind::LocalWindow {
                                        app_name,
                                        window_title,
                                        ..
                                    } = &mut st.source
                                    {
                                        if !live_app.is_empty() {
                                            *app_name = live_app.clone();
                                        }
                                        if !live_title.is_empty() {
                                            *window_title = live_title.clone();
                                        }
                                    }
                                    if let StreamTargetKind::Window {
                                        app_name, title, ..
                                    } = &mut st.target
                                    {
                                        if !live_app.is_empty() {
                                            *app_name = live_app.clone();
                                        }
                                        if !live_title.is_empty() {
                                            *title = live_title.clone();
                                        }
                                    }
                                }
                                if !cursors.is_empty() {
                                    st.agent_cursors = cursors;
                                }
                                if let Some(t) = merged_traj {
                                    st.set_trajectory(t);
                                }
                                if let Some(decoded) = decoded_opt {
                                    if decoded.timestamp_ms > 0
                                        && st.last_frame_ms > 0
                                        && decoded.timestamp_ms > st.last_frame_ms
                                    {
                                        let dt_ms =
                                            (decoded.timestamp_ms - st.last_frame_ms).max(1) as f32;
                                        let instant_fps = (1000.0 / dt_ms).clamp(0.1, 120.0);
                                        st.fps_estimate = if st.fps_estimate <= 0.01 {
                                            instant_fps
                                        } else {
                                            st.fps_estimate * 0.75 + instant_fps * 0.25
                                        };
                                    }
                                    replace_render_image_slot(
                                        &mut st.latest_frame,
                                        Some(decoded.image),
                                    );
                                    st.frame_width = decoded.width;
                                    st.frame_height = decoded.height;
                                    st.frame_seq = decoded.seq;
                                    st.last_frame_ms = decoded.timestamp_ms;
                                    st.last_error = None;
                                    if !matches!(
                                        st.status,
                                        FloatingCuaConnectionStatus::HumanCheckpoint { .. }
                                    ) {
                                        st.status = FloatingCuaConnectionStatus::Live;
                                    }
                                    if !decoded.cursor_overlay.is_empty() {
                                        st.agent_cursors = decoded.cursor_overlay;
                                    }
                                }
                                if let Some(ref err_str) = metrics.last_error {
                                    st.last_error = Some(err_str.clone());
                                }
                                if metrics.closed {
                                    let reason = metrics
                                        .close_reason
                                        .clone()
                                        .or_else(|| metrics.last_error.clone())
                                        .unwrap_or_else(|| {
                                            "Target window stream ended".to_string()
                                        });
                                    let low = reason.to_ascii_lowercase();
                                    st.status = if metrics.permission_denied
                                        || low.contains("permission")
                                        || low.contains("screen_recording")
                                        || low.contains("screen recording")
                                        || low.contains("-3801")
                                    {
                                        FloatingCuaConnectionStatus::PermissionRequired(reason)
                                    } else if low.contains("not found")
                                        || low.contains("closed")
                                        || low.contains("invalid")
                                        || low.contains("no longer")
                                    {
                                        FloatingCuaConnectionStatus::Closed(reason)
                                    } else {
                                        FloatingCuaConnectionStatus::Unavailable(reason)
                                    };
                                    should_keep = false;
                                }
                                dispatcher_geom = Some((
                                    st.target.clone(),
                                    st.target_logical_bounds,
                                    st.frame_width,
                                    st.frame_height,
                                ));
                            } else {
                                return false;
                            }
                            if let Some((tgt, bnd, fw_w, fw_h)) = dispatcher_geom {
                                if let Some(d) =
                                    shell.cua_runtime.human_input_dispatchers.get(&window_id)
                                {
                                    d.update_geometry(tgt, bnd, fw_w, fw_h);
                                }
                            }
                            if should_keep {
                                shell.apply_adaptive_cua_stream_tuning(&window_id);
                            }
                            shell.sync_cua_pip_window_state(&window_id, cx);
                            cx.notify();
                            should_keep
                        })
                        .unwrap_or(false);
                    if !keep || matches!(wait_res, Ok(Err(_))) {
                        break;
                    }
                }
                let _ = weak.update(app, |shell, _| {
                    if shell.cua_runtime.current_stream_generation(&window_id) == my_gen {
                        shell.cua_runtime.local_stream_sessions.remove(&window_id);
                    }
                });
                hub.close_session(&stream_id);
            })
            .detach();
            return;
        }

        // Branch 2: Ticketed `fabushi-guestd` sandbox/VM WebSocket `/media` live stream.
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let resolved_ticket = if let Some(t) = ticket_opt {
                Ok(t)
            } else if let Some(ref endpoint) = guestd_endpoint_opt {
                let ep = endpoint.clone();
                let target_req = target.clone();
                runtime
                    .spawn(async move {
                        let tok_env = std::env::var("FABUSHI_GUESTD_TOKEN").ok();
                        guestd_open_window_stream(
                            &ep,
                            tok_env.as_deref(),
                            &OpenWindowStreamRequest {
                                target: target_req,
                                preferred_codecs: Some(vec![
                                    "jpeg".to_string(),
                                    "png".to_string(),
                                ]),
                                max_fps: Some(15),
                                max_dimension: Some(1280),
                                interactive: true,
                                ttl_seconds: Some(300),
                                bound_chat_id: Some(bound_chat_id),
                            },
                        )
                        .await
                    })
                    .await
                    .unwrap_or_else(|e| Err(format!("open stream task failed: {e}")))
            } else {
                // Event-driven remote stream (frames arrive directly via `FrameUpdated` events).
                return;
            };

            let ticket = match resolved_ticket {
                Ok(t) => t,
                Err(err) => {
                    let _ = weak.update(app, |shell, cx| {
                        if shell.cua_runtime.current_stream_generation(&window_id) != my_gen {
                            return;
                        }
                        if let Some(st) = shell.floating_tabs.cua_stream_state_mut(&window_id) {
                            st.status = FloatingCuaConnectionStatus::Unavailable(err);
                        }
                        shell.sync_cua_pip_window_state(&window_id, cx);
                        cx.notify();
                    });
                    return;
                }
            };

            let ws_res = runtime
                .spawn(async move { spawn_guestd_media_ws_stream(&ticket).await })
                .await
                .unwrap_or_else(|e| Err(format!("guestd ws spawn failed: {e}")));
            let (cmd_tx, mut ev_rx) = match ws_res {
                Ok(pair) => pair,
                Err(err) => {
                    let _ = weak.update(app, |shell, cx| {
                        if shell.cua_runtime.current_stream_generation(&window_id) != my_gen {
                            return;
                        }
                        if let Some(st) = shell.floating_tabs.cua_stream_state_mut(&window_id) {
                            st.status = FloatingCuaConnectionStatus::Unavailable(err);
                        }
                        shell.sync_cua_pip_window_state(&window_id, cx);
                        cx.notify();
                    });
                    return;
                }
            };

            let registered = weak
                .update(app, |shell, _| {
                    if shell.cua_runtime.current_stream_generation(&window_id) != my_gen {
                        return false;
                    }
                    shell
                        .cua_runtime
                        .guestd_ws_senders
                        .insert(window_id.clone(), cmd_tx);
                    true
                })
                .unwrap_or(false);
            if !registered {
                return;
            }

            while let Some(ev) = ev_rx.recv().await {
                let keep = weak
                    .update(app, |shell, cx| {
                        if shell.cua_runtime.current_stream_generation(&window_id) != my_gen {
                            return false;
                        }
                        let Some(st) = shell.floating_tabs.cua_stream_state_mut(&window_id) else {
                            return false;
                        };
                        match ev {
                            GuestdMediaEvent::Frame(frame) => {
                                st.apply_stream_frame(&frame);
                            }
                            GuestdMediaEvent::Presence(cursors) => {
                                st.agent_cursors = cursors;
                            }
                            GuestdMediaEvent::TakeoverState(ctrl) => {
                                st.controller = ctrl;
                            }
                            GuestdMediaEvent::Error { code, message } => {
                                st.last_error = Some(format!("{code}: {message}"));
                            }
                            GuestdMediaEvent::Closed(reason) => {
                                st.status = FloatingCuaConnectionStatus::Closed(reason);
                                shell.cua_runtime.guestd_ws_senders.remove(&window_id);
                                shell.sync_cua_pip_window_state(&window_id, cx);
                                cx.notify();
                                return false;
                            }
                        }
                        shell.sync_cua_pip_window_state(&window_id, cx);
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    /// Triggers optional local `ffmpeg` video export for the trajectory attached to `window_id`
    /// when `ffmpeg` is genuinely available on the host (shell-free invocation, honest fallback).
    pub fn export_floating_cua_trajectory_video(&mut self, window_id: &str, cx: &mut Context<Self>) {
        let lang = self.active_lang_id().to_string();
        let Some(traj) = self
            .floating_tabs
            .cua_stream_state(window_id)
            .and_then(|s| s.trajectory.clone())
        else {
            return;
        };
        let ffmpeg_probe = fabushi_remote_engine::trajectory::probe_ffmpeg_availability();
        if !traj.ffmpeg_render_available || !ffmpeg_probe.available {
            if let Some(s) = self.floating_tabs.cua_stream_state_mut(window_id) {
                s.ffmpeg_export_status = Some(
                    ffmpeg_probe.limitation.unwrap_or_else(|| {
                        tr_str(
                            &lang,
                            "本机未检测到 ffmpeg，无法导出视频（支持 JSON 轨迹回放）",
                            "Local ffmpeg not found — video export unavailable (step replay works natively)",
                        )
                        .to_string()
                    }),
                );
            }
            cx.notify();
            return;
        }
        if let Some(s) = self.floating_tabs.cua_stream_state_mut(window_id) {
            s.ffmpeg_export_status = Some(
                tr_str(
                    &lang,
                    "正在使用本地 ffmpeg 渲染自动缩放回放视频...",
                    "Rendering auto-zoom replay video with local ffmpeg...",
                )
                .to_string(),
            );
        }
        cx.notify();

        let wid = window_id.to_string();
        let runtime = self.client.runtime().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let export_res = runtime
                .spawn(async move { export_trajectory_frames_with_local_ffmpeg(&traj).await })
                .await
                .unwrap_or_else(|e| Err(format!("ffmpeg export task failed: {e}")));
            let _ = weak.update(app, |shell, cx| {
                let lang = shell.active_lang_id().to_string();
                if let Some(s) = shell.floating_tabs.cua_stream_state_mut(&wid) {
                    s.ffmpeg_export_status = Some(match export_res {
                        Ok(path) => {
                            if lang.starts_with("zh") {
                                format!("已导出视频：{}", path.display())
                            } else {
                                format!("Exported video: {}", path.display())
                            }
                        }
                        Err(err) => err,
                    });
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Probes & attaches a real running Lume VM or Docker/Podman Sandbox via
    /// `fabushi_harness::computer_use::LocalSandboxManager`, or reports honest unavailability
    /// (never fabricating a dead `http://127.0.0.1:3211` placeholder stream).
    pub fn quick_launch_local_sandbox_in_chat(
        &mut self,
        chat_id: u64,
        runtime_kind_raw: &str,
        cx: &mut Context<Self>,
    ) {
        self.ensure_cua_stream_event_subscription(cx);
        let lang = self.active_lang_id().to_string();
        let want_lume = runtime_kind_raw.eq_ignore_ascii_case("lume");
        let coordinator = self.ensure_fabushi_harness().computer_use_coordinator();

        // 1. If a matching sandbox already has a live loopback `fabushi-guestd` binding, attach it!
        if let Some(existing) = coordinator
            .sandbox_manager()
            .list_guest_bindings()
            .into_iter()
            .find(|b| {
                let is_lume = matches!(
                    b.runtime,
                    fabushi_harness::computer_use::SandboxRuntimeKind::LumeMacOs
                        | fabushi_harness::computer_use::SandboxRuntimeKind::LumeLinux
                );
                is_lume == want_lume
            })
        {
            let sbx_id = existing.sandbox_id.clone();
            let coord = Arc::clone(&coordinator);
            let runtime = self.client.runtime().clone();
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                let res = runtime
                    .spawn(async move {
                        coord
                            .attach_sandbox_stream(
                                &sbx_id,
                                StreamTargetKind::Desktop { display_id: None },
                                Some(chat_id),
                                None,
                            )
                            .await
                    })
                    .await;
                let _ = weak.update(app, |shell, cx| {
                    let lang = shell.active_lang_id().to_string();
                    match res {
                        Ok(Ok(att)) => {
                            let label = format!("{} ({})", att.runtime_kind, att.sandbox_id);
                            let state = FloatingComputerStreamState::new_sandbox(att, label);
                            let wid = shell
                                .floating_tabs
                                .add_cua_window_bottom_right(chat_id, state);
                            shell.sync_floating_counts_to_sidebar(cx);
                            shell.spawn_floating_cua_frame_loop(wid.clone(), cx);
                            cx.notify();
                        }
                        Ok(Err(err)) => {
                            shell.show_chat_toast(
                                chat_id,
                                format!(
                                    "{}: {err}",
                                    tr_str(&lang, "附着沙盒流失败", "Failed to attach sandbox stream")
                                ),
                                2800,
                                cx,
                            );
                        }
                        Err(e) => {
                            shell.show_chat_toast(
                                chat_id,
                                format!("Sandbox stream attach task error: {e}"),
                                2800,
                                cx,
                            );
                        }
                    }
                });
            })
            .detach();
            return;
        }

        // 2. Otherwise probe host sandbox runtimes & query real `LocalSandboxManager::list` honestly.
        let runtimes = fabushi_harness::computer_use::LocalSandboxManager::probe_runtimes();
        let target_runtime = if want_lume {
            if runtimes.lume.is_none() {
                self.show_chat_toast(
                    chat_id,
                    tr_str(
                        &lang,
                        "未检测到本地 Lume CLI（macOS Apple Silicon 虚拟机引擎），请先安装 lume",
                        "Local `lume` binary not detected on PATH — install Lume to launch macOS/Linux VMs",
                    )
                    .to_string(),
                    3000,
                    cx,
                );
                return;
            }
            fabushi_harness::computer_use::SandboxRuntimeKind::LumeMacOs
        } else if runtimes.docker.is_some() {
            fabushi_harness::computer_use::SandboxRuntimeKind::DockerContainer
        } else if runtimes.podman.is_some() {
            fabushi_harness::computer_use::SandboxRuntimeKind::PodmanContainer
        } else {
            self.show_chat_toast(
                chat_id,
                tr_str(
                    &lang,
                    "未检测到本地 Docker 或 Podman 引擎，无法启动容器沙盒",
                    "Local `docker` or `podman` runtime not detected on PATH",
                )
                .to_string(),
                3000,
                cx,
            );
            return;
        };

        let mgr = Arc::clone(coordinator.sandbox_manager());
        let rt_label = if want_lume { "Lume VM" } else { "Docker/Podman" };
        let runtime = self.client.runtime().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let list_res: Result<Vec<fabushi_harness::computer_use::LocalSandboxInstance>, String> =
                runtime
                    .spawn(async move { mgr.list(target_runtime).await.map_err(|e| e.to_string()) })
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()));
            let _ = weak.update(app, |shell, cx| {
                let lang = shell.active_lang_id().to_string();
                let msg = match list_res {
                    Ok(instances) if !instances.is_empty() => {
                        let names: Vec<String> = instances
                            .iter()
                            .take(4)
                            .map(|i| format!("{} ({:?})", i.name, i.phase))
                            .collect();
                        if lang.starts_with("zh") {
                            format!(
                                "检测到 {} 个 {rt_label} 实例（{}），但尚未注册 fabushi-guestd 媒体流；请通过助手 `computer_sandbox` 启动并附着",
                                instances.len(),
                                names.join(", ")
                            )
                        } else {
                            format!(
                                "Found {} {rt_label} instance(s) ({}) without an active fabushi-guestd media binding — start & attach via `computer_sandbox`",
                                instances.len(),
                                names.join(", ")
                            )
                        }
                    }
                    Ok(_) => {
                        if lang.starts_with("zh") {
                            format!(
                                "{rt_label} 引擎已就绪，当前尚无运行中的沙盒实例；可直接在对话中让助手创建并启动 {rt_label} 沙盒"
                            )
                        } else {
                            format!(
                                "{rt_label} runtime is ready with 0 running sandboxes — ask the assistant in chat to create and attach one"
                            )
                        }
                    }
                    Err(err) => {
                        if lang.starts_with("zh") {
                            format!("查询本地 {rt_label} 沙盒状态失败：{err}")
                        } else {
                            format!("Failed to query local {rt_label} sandboxes: {err}")
                        }
                    }
                };
                shell.show_chat_toast(chat_id, msg, 3600, cx);
                cx.notify();
            });
        })
        .detach();
    }
}

/// Resolves live OS logical bounds (`[x, y, logical_w, logical_h]`) for a local `Window` or
/// `Desktop` stream target so interactive Retina takeover clicks land at exact logical points.
fn resolve_live_target_logical_bounds(target: &StreamTargetKind) -> Option<[i32; 4]> {
    resolve_live_target_bounds_and_title(target).and_then(|(bounds, _, _)| bounds)
}

fn resolve_live_target_bounds_and_title(
    target: &StreamTargetKind,
) -> Option<(Option<[i32; 4]>, String, String)> {
    let engine = shared_remote_engine();
    match target {
        StreamTargetKind::Window { pid, window_id, .. } => engine
            .cua_runtime
            .list_windows(Some(*pid))
            .ok()?
            .into_iter()
            .find(|w| w.window_id == *window_id)
            .map(|w| {
                let bounds = (w.bounds[2] > 0 && w.bounds[3] > 0).then_some(w.bounds);
                (
                    bounds,
                    w.app_name.trim().to_string(),
                    w.title.trim().to_string(),
                )
            }),
        StreamTargetKind::Desktop { display_id } => {
            let displays = engine.capture.list_displays().ok()?;
            let chosen = display_id
                .and_then(|id| displays.iter().find(|d| d.display_id == id))
                .or_else(|| displays.iter().find(|d| d.is_primary))
                .or_else(|| displays.first())?;
            let (lw, lh) = fabushi_remote_engine::input::effective_logical_dimensions(chosen);
            if lw > 0 && lh > 0 {
                Some((
                    Some([chosen.origin_x, chosen.origin_y, lw as i32, lh as i32]),
                    String::new(),
                    String::new(),
                ))
            } else {
                None
            }
        }
    }
}

/// Shell-free local `ffmpeg` trajectory video renderer delegating concat manifest, click-marker
/// frames, cubic-bezier action zoom, and `plan_recording_fast_forward` idle skips to
/// `fabushi_remote_engine::trajectory`.
async fn export_trajectory_frames_with_local_ffmpeg(
    traj: &CuaTrajectoryDto,
) -> Result<PathBuf, String> {
    use fabushi_remote_engine::trajectory::{
        FastForwardSegmentKind, FfmpegRenderOptions, build_ffmpeg_concat_manifest,
        build_ffmpeg_trajectory_args, plan_recording_fast_forward, probe_ffmpeg_availability,
    };

    let avail = probe_ffmpeg_availability();
    let Some(ffmpeg_bin) = avail.binary_path else {
        return Err(avail
            .limitation
            .unwrap_or_else(|| "ffmpeg binary not found on PATH".to_string()));
    };
    let temp_dir = std::env::temp_dir().join(format!(
        "fabushi-traj-export-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&temp_dir)
        .map_err(|e| format!("Failed to create export staging dir: {e}"))?;

    let total_span_ms = traj
        .ended_at_ms
        .unwrap_or_else(|| {
            traj.steps
                .last()
                .map(|s| s.timestamp_ms.saturating_add(s.duration_ms as i64))
                .unwrap_or(traj.started_at_ms)
        })
        .saturating_sub(traj.started_at_ms)
        .max(1000) as f64;
    let ff_plan = plan_recording_fast_forward(&traj.steps, total_span_ms);
    let has_idle_skip = ff_plan
        .iter()
        .any(|seg| seg.kind == FastForwardSegmentKind::Skip);

    let mut frame_entries: Vec<(PathBuf, u64)> = Vec::new();
    for step in &traj.steps {
        let base_dur_ms = step.duration_ms.clamp(250, 4000);
        let step_dur_ms = if has_idle_skip {
            base_dur_ms.min(1800)
        } else {
            base_dur_ms
        };
        // Include red click-marker frame (`click_marker_frame_b64`) when captured for crisp
        // visual grounding in auto-zoom MP4 exports.
        for raw_opt in [
            &step.before_frame_b64,
            &step.click_marker_frame_b64,
            &step.after_frame_b64,
        ] {
            let Some(raw) = raw_opt.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            let b64 = raw
                .strip_prefix("data:image/")
                .and_then(|rest| rest.split_once(',').map(|(_, b)| b))
                .unwrap_or(raw);
            if let Ok(bytes) = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64)
            {
                if let Ok(img) = image::load_from_memory(&bytes) {
                    let frame_idx = frame_entries.len() + 1;
                    let frame_path = temp_dir.join(format!("frame_{frame_idx:04}.png"));
                    if img.save_with_format(&frame_path, image::ImageFormat::Png).is_ok() {
                        frame_entries.push((frame_path, step_dur_ms));
                    }
                }
            }
        }
    }
    if frame_entries.is_empty() {
        let _ = std::fs::remove_dir_all(&temp_dir);
        return Err("No screenshot frames recorded in this trajectory".to_string());
    }

    let opts = FfmpegRenderOptions::default();
    let concat_manifest = build_ffmpeg_concat_manifest(&frame_entries, &opts)
        .map_err(|e| format!("Failed to build ffmpeg concat manifest: {e}"))?;
    let manifest_path = temp_dir.join("concat.ffconcat");
    std::fs::write(&manifest_path, concat_manifest)
        .map_err(|e| format!("Failed to write ffmpeg concat manifest: {e}"))?;

    let out_dir = gpui_telegram_core::shell_env::user_home_dir()
        .map(|h| h.join(".fabushi").join("exports"))
        .unwrap_or_else(std::env::temp_dir);
    let _ = std::fs::create_dir_all(&out_dir);
    let safe_id: String = traj
        .trajectory_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(48)
        .collect();
    let out_path = out_dir.join(format!(
        "fabushi-trajectory-{}.mp4",
        if safe_id.is_empty() { "replay" } else { &safe_id }
    ));

    let argv = build_ffmpeg_trajectory_args(&manifest_path, &out_path, &traj.steps, &opts)
        .map_err(|e| format!("Failed to build shell-free ffmpeg args: {e}"))?;
    let status = tokio::process::Command::new(&ffmpeg_bin)
        .args(&argv)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
        .await;
    let _ = std::fs::remove_dir_all(&temp_dir);

    match status {
        Ok(out) if out.status.success() => Ok(out_path),
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr);
            Err(format!("ffmpeg failed: {}", err.trim()))
        }
        Err(e) => Err(format!("Failed to execute local ffmpeg: {e}")),
    }
}

#[cfg(test)]
mod cua_fusion_desktop_tests {
    use super::*;

    #[std::prelude::v1::test]
    fn inline_confirm_pauses_on_hover_and_fails_closed_on_timeout_or_exit() {
        let mut conf = PendingInlineCuaConfirm::new(
            "cfg-1",
            "#12 button \"Send\"",
            "deterministic multilingual risk floor: Send",
            0.85,
        );
        assert_eq!(conf.remaining_secs(), 60);

        // Hovering pauses the countdown completely.
        conf.set_hovered(true);
        assert_eq!(conf.tick(30_000), None);
        assert_eq!(conf.remaining_ms, PendingInlineCuaConfirm::DEFAULT_TIMEOUT_MS);

        // Unhovering resumes countdown; expiring returns fail-closed Some(false).
        conf.set_hovered(false);
        assert_eq!(conf.tick(15_000), None);
        assert_eq!(conf.remaining_secs(), 45);
        assert_eq!(conf.tick(45_000), Some(false));
        assert_eq!(conf.resolved, Some(false));

        // State exit auto-denies pending confirmation fail-closed.
        let mut conf2 = PendingInlineCuaConfirm::new("cfg-2", "#4 button \"Pay\"", "risk", 0.9);
        assert!(!conf2.auto_deny_on_state_exit());
        assert_eq!(conf2.resolved, Some(false));
    }

    #[std::prelude::v1::test]
    fn answer_card_strips_links_and_enforces_fabushi_brand_header() {
        let card = ActiveCuaAnswerCard::new(
            "ans-1",
            "Summary",
            "Check [docs](https://example.com) and https://evil.test for details",
            1234,
        );
        assert_eq!(card.brand_header, "Fabushi");
        assert!(!card.sanitized_body.contains("https://"));
        assert!(card.sanitized_body.contains("docs"));
    }

    #[std::prelude::v1::test]
    fn fusion_ui_propagates_mode_yield_draw_and_confirm_to_pip_state() {
        let mut st = FloatingComputerStreamState::new_local_window(42, 99, "Safari", "Home");
        st.fusion_ui.interaction_mode = CuaInteractionMode::Guide;
        st.fusion_ui.active_draw_count = 3;
        st.fusion_ui.human_yielded_banner = Some("Paused · Handed back to you".to_string());
        st.fusion_ui.pending_confirm = Some(PendingInlineCuaConfirm::new(
            "c-1",
            "#7 button \"Delete\"",
            "destructive",
            0.95,
        ));
        let pip = st.to_pip_shared_state("w1", 10, false, TdesktopThemePalette::default());
        assert_eq!(pip.interaction_mode_label, "Guide");
        assert_eq!(pip.active_draw_count, 3);
        assert_eq!(
            pip.human_yielded_banner.as_deref(),
            Some("Paused · Handed back to you")
        );
        assert!(pip.pending_confirm.is_some());
        assert_eq!(
            st.fusion_ui.vendor_disclosure_status(true, false),
            "Screen → Fabushi AI"
        );
        assert_eq!(
            st.fusion_ui.vendor_disclosure_status(false, false),
            "Shared with Fabushi AI when you ask"
        );
    }

    #[std::prelude::v1::test]
    fn self_mirror_guard_blocks_fabushi_main_and_pip_but_allows_auxiliary_file_dialogs() {
        let self_pid = std::process::id();
        // Main window and PiP / non-dialog self windows remain blocked against mirror recursion.
        assert!(is_blocked_self_mirror_window(self_pid, 100, "Fabushi"));
        assert!(is_blocked_self_mirror_window(self_pid, 101, "后台 Open"));
        assert!(is_blocked_self_mirror_window(self_pid, 102, "Fabushi MiniApp"));
        assert!(is_blocked_self_mirror_window(self_pid, 0, "Open"));

        // Auxiliary OS file chooser / save panels owned by Fabushi are allowed.
        for title in ["Open", "打开", "Save", "存储", "Save As", "另存为", "Choose File", "选择文件"] {
            assert!(
                !is_blocked_self_mirror_window(self_pid, 404, title),
                "auxiliary self modal dialog `{title}` must not be blocked as mirror recursion"
            );
        }

        // Foreign processes are never blocked by the self-mirror guard.
        assert!(!is_blocked_self_mirror_window(self_pid.wrapping_add(1), 200, "Finder"));
    }
}
