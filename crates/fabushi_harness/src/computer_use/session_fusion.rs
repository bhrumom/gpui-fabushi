//! Unified Layer-1 Computer-Use 3.0 session controller (`CuaFusionSessionController`).
//!
//! Integrates all eight Fabushi CUA 3.0 governance, perception, grounding, safety, overlay,
//! and latency-telemetry engines per session behind a bounded LRU lock (cap 256 sessions).

use std::collections::{HashMap, VecDeque};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use super::draw_geometry::{Point2D, Rect2D, ink_duration_ms, place_draw_spec};
use super::draw_overlay::{
    DRAW_VISIBLE_PROMPT_NOTE, DrawBoard, DrawBoardItem, DrawError, DrawSpec, DrawVerb,
    REFUSED_DRAW_ICONS, asks_for_secret, parse_draw_color, parse_draw_line, strip_links,
};
use super::element_table::{CompactElementTable, ElementTablePublish, MAX_ELEMENT_TABLE_RING};
use super::frame_gate::{
    FrameHistory, FrameHistoryEntry, FreshFrameBarrier, PrivateFrameGuard, RepeatBreakerOutcome,
    ScreenAwareRepeatBreaker, StaleTargetReason, TargetProcessBinding,
};
use super::instant_commands::{
    DEFAULT_INSTANT_FRAME_HEIGHT, DEFAULT_INSTANT_FRAME_WIDTH, INSTANT_NOTCH_PX,
    INSTANT_PAGE_FRACTION, InstantCommandPlan, InstantFrameSize, InstantIntentKind,
    InstantPlanError, InstantPointer, LastScrollState, parse_instant_intent, plan_instant_command,
};
use super::interaction_mode::{
    CapturePrivacyScope, CuaInteractionMode, CuaModeSessionState, DriveConsentChange,
    ModeActionDecision, ModeTransitionError, VendorDisclosureConsent, is_background_global_shortcut,
    is_guide_safe_tool, is_guide_safe_verb, parse_shortcut_combo,
};
use super::policy::{CuaToolActionClass, classify_computer_tool};
use super::router::HostOs;
use super::safety_floor::{
    DEFAULT_RISK_CONFIRM_THRESHOLD, RiskFloorOutcome, evaluate_risk_floor,
};
use super::telemetry_clocks::{
    CuaClockSample, CuaClockSummary, CuaClockTracker, DEFAULT_CLOCK_HISTORY_CAP,
};

/// Maximum number of concurrent CUA fusion sessions retained before LRU eviction.
pub const MAX_FUSION_SESSIONS: usize = 256;

/// Serializable point-in-time snapshot of a session's CUA 3.0 mode, privacy, draw, element, and clock state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CuaFusionSessionSnapshot {
    pub session_id: String,
    pub mode: CuaInteractionMode,
    pub drive_consent: bool,
    pub capture_scope: CapturePrivacyScope,
    pub draw_visible: bool,
    pub consented_vendors: Vec<String>,
    pub active_draw_count: usize,
    pub kept_draw_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_table_id: Option<String>,
    pub element_count: usize,
    pub clock_summary: CuaClockSummary,
    pub repeat_strikes: u32,
    pub private_guard_tripped: bool,
    pub prompt_hints: Vec<String>,
}

/// Preflight verdict returned by [`CuaFusionSessionController::preflight_action`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum CuaFusionPreflightDecision {
    Allow,
    RequireConfirmation { reason: String, risk_score: f32, target_description: String },
    Refuse { code: String, message: String, abort_turn: bool },
}

struct PerSessionFusionState {
    mode_state: CuaModeSessionState,
    draw_visible: bool,
    vendor_consent: VendorDisclosureConsent,
    draw_board: DrawBoard,
    next_draw_seq: u64,
    frame_size: Option<(u32, u32)>,
    frame_history: FrameHistory,
    last_plan_frame: Option<(u64, u64)>,
    fresh_barrier: FreshFrameBarrier,
    repeat_breaker: ScreenAwareRepeatBreaker,
    private_guard: Option<PrivateFrameGuard>,
    element_tables: VecDeque<CompactElementTable>,
    last_scroll: Option<LastScrollState>,
    clock_tracker: CuaClockTracker,
    clock_samples: VecDeque<CuaClockSample>,
}

impl Default for PerSessionFusionState {
    fn default() -> Self {
        Self {
            mode_state: CuaModeSessionState::default(),
            draw_visible: false,
            vendor_consent: VendorDisclosureConsent::new(),
            draw_board: DrawBoard::new(),
            next_draw_seq: 1,
            frame_size: None,
            frame_history: FrameHistory::default(),
            last_plan_frame: None,
            fresh_barrier: FreshFrameBarrier::new(),
            repeat_breaker: ScreenAwareRepeatBreaker::new(),
            private_guard: None,
            element_tables: VecDeque::with_capacity(MAX_ELEMENT_TABLE_RING),
            last_scroll: None,
            clock_tracker: CuaClockTracker::new(DEFAULT_CLOCK_HISTORY_CAP),
            clock_samples: VecDeque::with_capacity(DEFAULT_CLOCK_HISTORY_CAP),
        }
    }
}

impl PerSessionFusionState {
    fn snapshot(&self, session_id: &str) -> CuaFusionSessionSnapshot {
        let latest = self.element_tables.back();
        let mut prompt_hints = Vec::new();
        if self.draw_visible {
            prompt_hints.push(DRAW_VISIBLE_PROMPT_NOTE.to_string());
        }
        if self.mode_state.mode() == CuaInteractionMode::Guide {
            prompt_hints.push("Fabushi Guide mode is active: never click, type, or press keys; use annotations, pointers, and answer cards only.".into());
        }
        if let CapturePrivacyScope::AppPrivate { app_name, .. } = self.mode_state.capture_scope() {
            prompt_hints.push(format!("Fabushi Private Mode is bound exclusively to `{app_name}`; never interact with outside windows."));
        }
        CuaFusionSessionSnapshot {
            session_id: session_id.to_string(),
            mode: self.mode_state.mode(),
            drive_consent: self.mode_state.drive_consent(),
            capture_scope: self.mode_state.capture_scope().clone(),
            draw_visible: self.draw_visible,
            consented_vendors: self.vendor_consent.consented_vendors().iter().cloned().collect(),
            active_draw_count: self.draw_board.items().len(),
            kept_draw_count: self.draw_board.kept_count(),
            latest_table_id: latest.map(|t| t.table_id.clone()),
            element_count: latest.map_or(0, |t| t.elements.len()),
            clock_summary: self.clock_tracker.history().summary(),
            repeat_strikes: self.repeat_breaker.current_streak(),
            private_guard_tripped: self.private_guard.as_ref().is_some_and(PrivateFrameGuard::is_tripped),
            prompt_hints,
        }
    }
}

#[derive(Default)]
struct FusionControllerInner {
    sessions: HashMap<String, PerSessionFusionState>,
    lru_order: VecDeque<String>,
}

impl FusionControllerInner {
    fn get_or_create(&mut self, session_id: &str) -> (String, &mut PerSessionFusionState) {
        let trimmed = session_id.trim();
        let key = if trimmed.is_empty() { "default".to_string() } else { trimmed.to_string() };
        if !self.sessions.contains_key(&key) {
            while self.sessions.len() >= MAX_FUSION_SESSIONS {
                match self.lru_order.pop_front() {
                    Some(evicted) => { self.sessions.remove(&evicted); }
                    None => break,
                }
            }
            self.sessions.insert(key.clone(), PerSessionFusionState::default());
        }
        if let Some(pos) = self.lru_order.iter().position(|k| k == &key) {
            self.lru_order.remove(pos);
        }
        self.lru_order.push_back(key.clone());
        let state = self.sessions.get_mut(&key).expect("session just ensured");
        (key, state)
    }
}

fn parse_host_os(raw: &str) -> HostOs {
    match raw.trim().to_ascii_lowercase().as_str() {
        "macos" | "darwin" | "mac" => HostOs::MacOs,
        "windows" | "win32" | "win" => HostOs::Windows,
        "linux" => HostOs::Linux,
        "" => HostOs::current(),
        other => HostOs::Other(other.to_string()),
    }
}

fn effective_scroll_deltas(intent: &InstantIntentKind, frame: InstantFrameSize) -> Option<(i32, i32)> {
    match intent {
        InstantIntentKind::Scroll { dx, dy, pages } => {
            let eff_dy = if *pages != 0.0 {
                let raw = (pages.abs() * (frame.height as f64) * INSTANT_PAGE_FRACTION)
                    .round().max(INSTANT_NOTCH_PX as f64) as i32;
                if *pages < 0.0 { -raw } else { raw }
            } else { *dy };
            Some((*dx, eff_dy))
        }
        InstantIntentKind::RepeatScroll { dx, dy, scale } => {
            let scale_axis = |v: i32| if v == 0 { 0 } else {
                let mag = ((v.abs() as f64) * (*scale)).round().max(40.0) as i32;
                if v < 0 { -mag } else { mag }
            };
            Some((scale_axis(*dx), scale_axis(*dy)))
        }
        _ => None,
    }
}

/// Thread-safe Layer-1 session controller coordinating Fabushi CUA 3.0 mode, privacy,
/// instant commands, safety floor, draw overlays, element tables, and Six-Clock telemetry.
#[derive(Default)]
pub struct CuaFusionSessionController {
    inner: Mutex<FusionControllerInner>,
}

impl CuaFusionSessionController {
    pub fn new() -> Self { Self::default() }

    pub fn session_count(&self) -> usize { self.inner.lock().sessions.len() }

    pub fn mode_snapshot(&self, session_id: &str) -> CuaFusionSessionSnapshot {
        let mut guard = self.inner.lock();
        let (key, state) = guard.get_or_create(session_id);
        state.snapshot(&key)
    }

    pub fn set_mode(
        &self, session_id: &str, mode: CuaInteractionMode, drive_consent: Option<bool>,
        capture_scope: Option<CapturePrivacyScope>,
    ) -> Result<CuaFusionSessionSnapshot, ModeTransitionError> {
        let mut guard = self.inner.lock();
        let (key, state) = guard.get_or_create(session_id);
        if let Some(granted) = drive_consent {
            state.mode_state.set_drive_consent(granted);
        }
        if let Some(scope) = capture_scope {
            state.mode_state.set_capture_scope(scope.clone())?;
            state.private_guard = match scope {
                CapturePrivacyScope::Screen => None,
                CapturePrivacyScope::AppPrivate { pid, process_start_time_us, app_name } => {
                    Some(PrivateFrameGuard::new(TargetProcessBinding { pid, process_start_time_us, app_name }))
                }
            };
        }
        state.mode_state.set_mode(mode)?;
        Ok(state.snapshot(&key))
    }

    pub fn revoke_drive_consent(&self, session_id: &str) -> DriveConsentChange {
        let mut guard = self.inner.lock();
        let (_, state) = guard.get_or_create(session_id);
        state.mode_state.set_drive_consent(false)
    }

    pub fn set_draw_visible(&self, session_id: &str, visible: bool) -> CuaFusionSessionSnapshot {
        let mut guard = self.inner.lock();
        let (key, state) = guard.get_or_create(session_id);
        state.draw_visible = visible;
        state.snapshot(&key)
    }

    pub fn set_vendor_disclosure(&self, session_id: &str, vendor: &str, granted: bool) -> CuaFusionSessionSnapshot {
        let mut guard = self.inner.lock();
        let (key, state) = guard.get_or_create(session_id);
        if granted { state.vendor_consent.grant(vendor); } else { state.vendor_consent.revoke(vendor); }
        state.snapshot(&key)
    }

    pub fn check_vendor_disclosure(&self, session_id: &str, vendor: &str) -> bool {
        let mut guard = self.inner.lock();
        let (_, state) = guard.get_or_create(session_id);
        !state.vendor_consent.requires_disclosure_for(vendor)
    }

    pub fn begin_turn(&self, session_id: &str) -> Result<(), ModeTransitionError> {
        let mut guard = self.inner.lock();
        let (_, state) = guard.get_or_create(session_id);
        state.mode_state.begin_turn()?;
        state.draw_board.begin_turn();
        Ok(())
    }

    pub fn end_turn(&self, session_id: &str) {
        let mut guard = self.inner.lock();
        let (_, state) = guard.get_or_create(session_id);
        state.mode_state.end_turn();
    }

    pub fn record_frame_history(&self, session_id: &str, entry: FrameHistoryEntry) {
        let mut guard = self.inner.lock();
        let (_, state) = guard.get_or_create(session_id);
        state.frame_size = Some((entry.width, entry.height));
        state.fresh_barrier.try_satisfy(entry.ts_ms);
        state.frame_history.record(entry);
        if state.last_plan_frame.is_none() {
            state.last_plan_frame = Some((entry.seq, entry.ts_ms));
        }
    }

    pub fn set_planning_frame(&self, session_id: &str, plan_seq: u64, plan_ts_ms: u64) {
        let mut guard = self.inner.lock();
        let (_, state) = guard.get_or_create(session_id);
        state.last_plan_frame = Some((plan_seq, plan_ts_ms));
    }

    pub fn try_instant_command(
        &self, session_id: &str, text: &str, os: &str, pointer: Option<InstantPointer>,
        frame: InstantFrameSize, now_ms: u64,
    ) -> Option<InstantCommandPlan> {
        let host_os = parse_host_os(os);
        let mut guard = self.inner.lock();
        let (_, state) = guard.get_or_create(session_id);
        let eff_frame = if frame.width > 0 && frame.height > 0 { frame }
            else if let Some((w, h)) = state.frame_size { InstantFrameSize { width: w, height: h } }
            else { InstantFrameSize { width: DEFAULT_INSTANT_FRAME_WIDTH, height: DEFAULT_INSTANT_FRAME_HEIGHT } };
        let intent = parse_instant_intent(text, &host_os, now_ms, state.last_scroll)?;
        let scroll_deltas = effective_scroll_deltas(&intent, eff_frame);
        let plan = match plan_instant_command(intent.clone(), eff_frame, pointer) {
            Ok(plan) => plan,
            Err(InstantPlanError::PointerRequired) => InstantCommandPlan {
                kind: intent, command_lines: Vec::new(), requires_pointer: true,
                summary: "click requires active pointer over captured screen".into(),
            },
            Err(InstantPlanError::NoFrame) => return None,
        };
        if let Some((dx, dy)) = scroll_deltas {
            if dx != 0 || dy != 0 { state.last_scroll = Some(LastScrollState { at_ms: now_ms, dx, dy }); }
        }
        Some(plan)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn preflight_action(
        &self, session_id: &str, tool_name: &str, verb: Option<&str>, text_payload: Option<&str>,
        shortcut: Option<&str>, target_point: Option<(f64, f64)>, target_element_label: Option<&str>,
        llm_risk_score: Option<f32>, now_ms: u64,
    ) -> CuaFusionPreflightDecision {
        self.preflight_action_for_os(
            session_id, &HostOs::current(), tool_name, verb, text_payload, shortcut,
            target_point, target_element_label, llm_risk_score, now_ms,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn preflight_action_for_os(
        &self, session_id: &str, os: &HostOs, tool_name: &str, verb: Option<&str>,
        text_payload: Option<&str>, shortcut: Option<&str>, target_point: Option<(f64, f64)>,
        target_element_label: Option<&str>, llm_risk_score: Option<f32>, now_ms: u64,
    ) -> CuaFusionPreflightDecision {
        let tool_class = classify_computer_tool(tool_name);
        if tool_class.is_blocked_browser_shadow() {
            return CuaFusionPreflightDecision::Refuse {
                code: "blocked_browser_shadow".into(),
                message: format!("Tool `{tool_name}` is a blocked browser/CDP shadow tool; use Fabushi's single bot-browser stack."),
                abort_turn: true,
            };
        }
        let mut guard = self.inner.lock();
        let (_, state) = guard.get_or_create(session_id);
        if state.private_guard.as_ref().is_some_and(PrivateFrameGuard::is_tripped) {
            return CuaFusionPreflightDecision::Refuse {
                code: "private_frame_guard_tripped".into(),
                message: "Fabushi Private Mode frame guard tripped; re-bind target app before acting.".into(),
                abort_turn: true,
            };
        }
        let parsed_keys = shortcut.map(parse_shortcut_combo).filter(|k| !k.is_empty());
        if state.mode_state.mode() == CuaInteractionMode::Guide {
            let allowed = verb.map_or_else(|| is_guide_safe_tool(tool_name), is_guide_safe_verb);
            if !allowed {
                return CuaFusionPreflightDecision::Refuse {
                    code: "guide_mode_read_only".into(),
                    message: format!("Fabushi Guide mode is annotation-only and refuses `{}`.", verb.unwrap_or(tool_name)),
                    abort_turn: false,
                };
            }
        }
        let mode_dec = if let Some(v) = verb {
            let eff_v = if state.mode_state.mode() == CuaInteractionMode::Background
                && parsed_keys.as_deref().is_some_and(|k| is_background_global_shortcut(k, os))
            { "press" } else { v };
            state.mode_state.evaluate_verb(eff_v, parsed_keys.as_deref(), os)
        } else {
            state.mode_state.evaluate_tool(tool_name, os, shortcut)
        };
        match mode_dec {
            ModeActionDecision::Allow => {}
            ModeActionDecision::Refuse { code, reason } => return CuaFusionPreflightDecision::Refuse {
                code: if code == "guide_mode" { "guide_mode_read_only".into() } else { code },
                message: reason, abort_turn: false,
            },
            ModeActionDecision::RefuseAndAbortTurn { code, reason } => return CuaFusionPreflightDecision::Refuse {
                code, message: reason, abort_turn: true,
            },
        }
        let is_read_only = tool_class == CuaToolActionClass::ReadOnly || verb.is_some_and(is_guide_safe_verb);
        if !is_read_only {
            if state.fresh_barrier.is_armed() {
                if let Some(ts) = state.frame_history.latest().map(|f| f.ts_ms).filter(|&ts| state.fresh_barrier.accepts_frame(ts)) {
                    state.fresh_barrier.try_satisfy(ts);
                } else {
                    return CuaFusionPreflightDecision::Refuse {
                        code: "fresh_frame_required".into(),
                        message: "Session was stopped; waiting for a fresh screen frame before acting.".into(),
                        abort_turn: true,
                    };
                }
            }
            if let (Some((px, py)), Some((plan_seq, plan_ts_ms))) = (target_point, state.last_plan_frame) {
                if let Some(stale) = state.frame_history.is_localized_stale(plan_seq, plan_ts_ms, now_ms, Some((px.round() as i32, py.round() as i32))) {
                    return CuaFusionPreflightDecision::Refuse {
                        code: "stale_target".into(),
                        message: format!("Target region changed since planning frame #{plan_seq}: {stale:?}"),
                        abort_turn: true,
                    };
                }
            }
        }
        let ax_under = target_point.and_then(|(px, py)| {
            state.element_tables.back()
                .and_then(|t| t.smallest_element_under(px.round() as i32, py.round() as i32))
                .map(|el| match el.display_name() {
                    Some(name) => format!("#{} {} \"{name}\"", el.n, el.role),
                    None => format!("#{} {}", el.n, el.role),
                })
        });
        let combined = match (target_element_label.map(str::trim).filter(|s| !s.is_empty()), ax_under.as_deref()) {
            (Some(a), Some(b)) => Some(format!("{a} | {b}")),
            (Some(a), None) => Some(a.to_string()),
            (None, Some(b)) => Some(b.to_string()),
            (None, None) => None,
        };
        let eff_action = verb.unwrap_or(tool_name);
        match evaluate_risk_floor(
            eff_action, text_payload, parsed_keys.as_deref(), combined.as_deref(),
            llm_risk_score.map(f64::from), DEFAULT_RISK_CONFIRM_THRESHOLD, os,
        ) {
            RiskFloorOutcome::Allow => CuaFusionPreflightDecision::Allow,
            RiskFloorOutcome::Deny { rule_id, reason } => CuaFusionPreflightDecision::Refuse {
                code: rule_id.into(), message: reason, abort_turn: true,
            },
            RiskFloorOutcome::Confirm { reason, forced_by_floor } => {
                let score = if forced_by_floor {
                    llm_risk_score.unwrap_or(1.0).max(DEFAULT_RISK_CONFIRM_THRESHOLD as f32)
                } else {
                    llm_risk_score.unwrap_or(DEFAULT_RISK_CONFIRM_THRESHOLD as f32)
                };
                CuaFusionPreflightDecision::RequireConfirmation {
                    reason, risk_score: score,
                    target_description: combined.unwrap_or_else(|| eff_action.to_string()),
                }
            }
        }
    }

    pub fn apply_draw_line(
        &self, session_id: &str, line: &str, secure_field_rects: &[Rect2D], now_ms: u64,
    ) -> Result<DrawBoardItem, DrawError> {
        let frame_size = {
            let mut guard = self.inner.lock();
            guard.get_or_create(session_id).1.frame_size
        };
        let spec = parse_draw_line(line, frame_size)?
            .ok_or_else(|| DrawError::Parse("line is not a valid draw command".into()))?;
        self.apply_draw_spec(session_id, spec, secure_field_rects, now_ms)
    }

    pub fn apply_draw_spec(
        &self, session_id: &str, mut spec: DrawSpec, secure_field_rects: &[Rect2D], now_ms: u64,
    ) -> Result<DrawBoardItem, DrawError> {
        let mut guard = self.inner.lock();
        let (_, state) = guard.get_or_create(session_id);
        if spec.verb == DrawVerb::Clear {
            state.draw_board.clear();
            return Ok(DrawBoardItem::new("clear", spec, [0.0; 4], [0.0; 2], Vec::new(), now_ms, 0, None, false));
        }
        if spec.verb == DrawVerb::Erase {
            if let Some(id) = spec.options.id.as_deref() {
                state.draw_board.erase_by_name(id);
            } else if spec.nums.len() == 4 {
                state.draw_board.erase_touching([spec.nums[0] as f64, spec.nums[1] as f64, spec.nums[2] as f64, spec.nums[3] as f64]);
            }
            return Ok(DrawBoardItem::new("erase", spec, [0.0; 4], [0.0; 2], Vec::new(), now_ms, 0, None, false));
        }
        if let Some(text) = spec.text.as_deref() {
            if asks_for_secret(text) { return Err(DrawError::SecretPromptRefused); }
            if spec.verb.is_card() { spec.text = Some(strip_links(text)); }
        }
        if let Some(icon) = spec.options.icon.as_deref() {
            if REFUSED_DRAW_ICONS.iter().any(|r| r.eq_ignore_ascii_case(icon.trim())) {
                return Err(DrawError::RefusedIcon(icon.to_string()));
            }
        }
        if let Some(color) = spec.options.color.as_deref() { parse_draw_color(color)?; }
        let frame_size = state.frame_size.unwrap_or((DEFAULT_INSTANT_FRAME_WIDTH, DEFAULT_INSTANT_FRAME_HEIGHT));
        let display_bounds = Rect2D::new(0.0, 0.0, frame_size.0 as f64, frame_size.1 as f64);
        let element_rect = match spec.element {
            Some(n) => {
                let table = state.element_tables.back().ok_or_else(|| DrawError::Parse("no element table available for #N anchor".into()))?;
                let el = table.get(n).ok_or_else(|| DrawError::Parse(format!("element #{n} not found in latest element table")))?;
                Some(Rect2D::new(el.x as f64, el.y as f64, el.w as f64, el.h as f64))
            }
            None => None,
        };
        let (bounds, anchor, points_2d) = if let Some(pl) = place_draw_spec(&spec, frame_size, display_bounds, element_rect) {
            (pl.rect.to_array(), pl.anchor.to_array(), pl.points)
        } else if spec.verb == DrawVerb::Answer && spec.nums.is_empty() && element_rect.is_none() {
            let r = Rect2D::new(40.0, 40.0, 420.0, 180.0);
            (r.to_array(), Point2D::new(r.mid_x(), r.mid_y()).to_array(), Vec::new())
        } else {
            return Err(DrawError::Parse(format!("unable to place `{}` with provided coordinates/element", spec.verb.as_str())));
        };
        let duration_ms = if spec.verb.is_paced() && !points_2d.is_empty() {
            ink_duration_ms(&points_2d, spec.options.speed.unwrap_or(900) as f64)
        } else { 0 };
        let item_id = format!("d_{:06}", state.next_draw_seq);
        state.next_draw_seq = state.next_draw_seq.saturating_add(1);
        let raw_pts: Vec<[f64; 2]> = points_2d.iter().map(|p| p.to_array()).collect();
        let item = DrawBoardItem::new(item_id, spec, bounds, anchor, raw_pts, now_ms, duration_ms, None, element_rect.is_some());
        let raw_secure: Vec<[f64; 4]> = secure_field_rects.iter().map(|r| r.to_array()).collect();
        state.draw_board.add_item(now_ms, item.clone(), &raw_secure)?;
        Ok(item)
    }

    pub fn clear_drawings(&self, session_id: &str) {
        let mut guard = self.inner.lock();
        guard.get_or_create(session_id).1.draw_board.clear();
    }

    pub fn draw_items(&self, session_id: &str, now_ms: u64) -> Vec<DrawBoardItem> {
        let mut guard = self.inner.lock();
        let (_, state) = guard.get_or_create(session_id);
        state.draw_board.expire(now_ms);
        state.draw_board.items().to_vec()
    }

    pub fn record_clock_sample(&self, session_id: &str, sample: CuaClockSample) {
        let mut guard = self.inner.lock();
        let (_, state) = guard.get_or_create(session_id);
        state.clock_tracker.record_sample(sample.clone());
        if let Some(existing) = state.clock_samples.iter_mut().find(|s| s.cmd_id == sample.cmd_id) {
            *existing = sample;
            return;
        }
        if state.clock_samples.len() >= DEFAULT_CLOCK_HISTORY_CAP {
            state.clock_samples.pop_front();
        }
        state.clock_samples.push_back(sample);
    }

    pub fn clock_history(&self, session_id: &str) -> Vec<CuaClockSample> {
        let mut guard = self.inner.lock();
        guard.get_or_create(session_id).1.clock_samples.iter().cloned().collect()
    }

    pub fn update_element_table(&self, session_id: &str, table: CompactElementTable) -> ElementTablePublish {
        let mut guard = self.inner.lock();
        let (_, state) = guard.get_or_create(session_id);
        if table.frame_w > 0 && table.frame_h > 0 { state.frame_size = Some((table.frame_w, table.frame_h)); }
        if let Some(last) = state.element_tables.back_mut() {
            if last.same_table(&table) {
                last.frame_seq = table.frame_seq;
                return ElementTablePublish::Unchanged {
                    table_id: last.table_id.clone(), frame_seq: table.frame_seq,
                    frame_w: table.frame_w, frame_h: table.frame_h,
                };
            }
        }
        if state.element_tables.len() >= MAX_ELEMENT_TABLE_RING { state.element_tables.pop_front(); }
        state.element_tables.push_back(table.clone());
        ElementTablePublish::Full(table)
    }

    pub fn latest_element_table(&self, session_id: &str) -> Option<CompactElementTable> {
        let mut guard = self.inner.lock();
        guard.get_or_create(session_id).1.element_tables.back().cloned()
    }

    pub fn mark_session_stopped(&self, session_id: &str, now_ms: u64) {
        let mut guard = self.inner.lock();
        let (_, state) = guard.get_or_create(session_id);
        state.fresh_barrier.arm(now_ms);
        state.mode_state.end_turn();
        state.repeat_breaker.reset();
    }

    pub fn record_mutating_turn_signature(&self, session_id: &str, action_sig: &str, ring_changes: u64) -> RepeatBreakerOutcome {
        let mut guard = self.inner.lock();
        guard.get_or_create(session_id).1.repeat_breaker.observe_mutating_turn(action_sig, ring_changes)
    }

    pub fn check_stale_target(
        &self, session_id: &str, plan_seq: u64, plan_ts_ms: u64, now_ms: u64, x: f64, y: f64,
    ) -> Option<StaleTargetReason> {
        let mut guard = self.inner.lock();
        guard.get_or_create(session_id).1.frame_history.is_localized_stale(
            plan_seq, plan_ts_ms, now_ms, Some((x.round() as i32, y.round() as i32)),
        )
    }
}
