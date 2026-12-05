//! Pure-Rust OS surface state models: CUA, Recovery, and `evaluate_desktop_os_surfaces_probe`.

use openbot_contracts::dynamic_island::DynamicIslandPreference;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::os_surfaces_dock::*;
use super::os_surfaces_win::*;

/// Headless pure-Rust `cloe` 4-slice `plus-lighter` recovery SVG template (zero GPUI/asset I/O).
pub fn recovery_plush_svg() -> String {
    let slice = |x: &str, w: &str, vb: &str| -> String {
        format!(
            "<svg preserveAspectRatio=\"none\" x=\"{x}\" y=\"-28.54\" width=\"{w}\" height=\"57.07\" viewBox=\"{vb}\" style=\"mix-blend-mode:plus-lighter\"><use href=\"#plush-eye-texture\"/></svg>"
        )
    };
    let eye_slices = [
        slice("-36.65", "32.15", "0 0 0.5 1"),
        slice("4.5", "32.15", "0.5 0 0.5 1"),
        slice("-4.5", "4.5", "0.5 0 0.07 1"),
        slice("0", "4.5", "0.43 0 0.07 1"),
    ]
    .concat();
    format!(
        "<svg class=\"plush\" viewBox=\"-110 -120 220 200\" aria-hidden=\"true\" focusable=\"false\"><defs><g id=\"plush-eye\" style=\"isolation:isolate\">{eye_slices}</g></defs><g class=\"plush-eyes\"><use href=\"#plush-eye\" transform=\"translate(2.46,-3.84) matrix(0.85,-0.4,0.45,0.89,-31.31,22.88)\"/><use href=\"#plush-eye\" transform=\"translate(-4.15,-3.95) matrix(0.81,0.39,-0.44,0.9,44.26,22.41)\"/></g></svg>"
    )
}

pub const CUA_POLL_MS: u64 = 33;
pub const CUA_CORNER_RADIUS_PX: u32 = 12;
pub const CUA_IDLE_TIMEOUT_MS: u64 = 60_000;
pub const CUA_CURSOR_VIEWBOX: (f32, f32) = (45.0, 49.0);
pub const CUA_CURSOR_SVG_PATH: &str = "M0 0 L45 20 L27 31 L14 49 Z";
pub const CUA_CURSOR_POINTS: [(f32, f32); 4] = [
    (0.0, 0.0),
    (45.0, 20.0),
    (27.0, 31.0),
    (14.0, 49.0),
];

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CuaRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Default for CuaRect {
    fn default() -> Self {
        Self {
            x: 24.0,
            y: 24.0,
            width: 640.0,
            height: 420.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CuaCursorPlan {
    pub from: (f32, f32),
    pub to: (f32, f32),
    pub control: (f32, f32),
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CuaOverlayState {
    pub active: bool,
    pub idle_ms: u64,
    pub reduced_motion: bool,
    pub target_rect: CuaRect,
    pub occluded_rects: Vec<CuaRect>,
    pub cursor_pos: (f32, f32),
    pub cursor_label: Option<String>,
    pub cursor_plan: Option<CuaCursorPlan>,
}

impl Default for CuaOverlayState {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CuaOverlayReport {
    pub poll_ms: u64,
    pub corner_radius_px: u32,
    pub idle_timeout_ms: u64,
    pub cursor_viewbox: [f32; 2],
    pub cursor_svg_path: String,
    pub visible: bool,
    pub cursor_active: bool,
    pub cursor_pos: [f32; 2],
    pub occluded_count: usize,
}

impl CuaOverlayState {
    pub fn new() -> Self {
        Self {
            active: false,
            idle_ms: 0,
            reduced_motion: false,
            target_rect: CuaRect::default(),
            occluded_rects: Vec::new(),
            cursor_pos: (160.0, 120.0),
            cursor_label: None,
            cursor_plan: None,
        }
    }

    pub const fn is_visible(&self) -> bool {
        self.active && self.idle_ms < CUA_IDLE_TIMEOUT_MS
    }

    pub const fn is_cursor_active(&self) -> bool {
        self.is_visible()
    }

    pub fn plan_agent_cursor_move(&mut self, to: (f32, f32)) -> CuaCursorPlan {
        let from = self.cursor_pos;
        if self.reduced_motion {
            self.cursor_pos = to;
            let plan = CuaCursorPlan {
                from,
                to,
                control: ((from.0 + to.0) * 0.5, (from.1 + to.1) * 0.5),
                duration_ms: 0,
            };
            self.cursor_plan = Some(plan);
            return plan;
        }
        let dx = to.0 - from.0;
        let dy = to.1 - from.1;
        let dist = (dx * dx + dy * dy).sqrt();
        let arc_offset = (dist * 0.14).clamp(12.0, 56.0);
        let nx = if dist > 1e-3 { -dy / dist } else { 0.0 };
        let ny = if dist > 1e-3 { dx / dist } else { -1.0 };
        let control = (
            (from.0 + to.0) * 0.5 + nx * arc_offset,
            (from.1 + to.1) * 0.5 + ny * arc_offset,
        );
        let duration_ms = ((160.0 + dist * 0.45).clamp(160.0, 480.0)).round() as u64;
        let plan = CuaCursorPlan {
            from,
            to,
            control,
            duration_ms,
        };
        self.cursor_plan = Some(plan);
        plan
    }

    pub fn sample_cursor_position(&self, progress_01: f32) -> (f32, f32) {
        if self.reduced_motion {
            return self.cursor_pos;
        }
        let Some(plan) = self.cursor_plan else {
            return self.cursor_pos;
        };
        let u = progress_01.clamp(0.0, 1.0);
        let t = 1.0 - (1.0 - u).powi(3);
        let omt = 1.0 - t;
        let x = omt * omt * plan.from.0 + 2.0 * omt * t * plan.control.0 + t * t * plan.to.0;
        let y = omt * omt * plan.from.1 + 2.0 * omt * t * plan.control.1 + t * t * plan.to.1;
        (x, y)
    }

    pub fn report(&self) -> CuaOverlayReport {
        CuaOverlayReport {
            poll_ms: CUA_POLL_MS,
            corner_radius_px: CUA_CORNER_RADIUS_PX,
            idle_timeout_ms: CUA_IDLE_TIMEOUT_MS,
            cursor_viewbox: [CUA_CURSOR_VIEWBOX.0, CUA_CURSOR_VIEWBOX.1],
            cursor_svg_path: CUA_CURSOR_SVG_PATH.to_string(),
            visible: self.is_visible(),
            cursor_active: self.is_cursor_active(),
            cursor_pos: [self.cursor_pos.0, self.cursor_pos.1],
            occluded_count: self.occluded_rects.len(),
        }
    }
}


pub const RECOVERY_WINDOW_WIDTH_PX: u32 = 520;
pub const RECOVERY_WINDOW_HEIGHT_PX: u32 = 640;
pub const RECOVERY_WINDOW_MIN_WIDTH_PX: u32 = 420;
pub const RECOVERY_WINDOW_MIN_HEIGHT_PX: u32 = 420;
pub const RECOVERY_CRASH_THRESHOLD: usize = 4;
pub const RECOVERY_WINDOW_MS: u64 = 60_000;
pub const RECOVERY_SHOW_TIMEOUT_MS: u64 = 15_000;
pub const RECOVERY_DARK_BG_HEX: &str = "#1c1c1e";
pub const RECOVERY_LIGHT_BG_HEX: &str = "#ffffff";
pub const RECOVERY_PLUSH_CHARACTER: &str = "cloe";
pub const RECOVERY_ACTIONS: [&str; 6] = [
    "retry",
    "previous-version",
    "latest-version",
    "export-diagnostics",
    "open-data-folder",
    "quit",
];

/// Returns `true` iff any sliding window of `4` crashes (`> 3`) spans `<= 60_000ms`.
pub fn should_trigger_recovery(crash_timestamps_ms: &[u64]) -> bool {
    if crash_timestamps_ms.len() < RECOVERY_CRASH_THRESHOLD {
        return false;
    }
    let mut sorted = crash_timestamps_ms.to_vec();
    sorted.sort_unstable();
    sorted
        .windows(RECOVERY_CRASH_THRESHOLD)
        .any(|w| w[RECOVERY_CRASH_THRESHOLD - 1].saturating_sub(w[0]) <= RECOVERY_WINDOW_MS)
}

/// Zero-bundle recovery isolation guard: blocks every URL except `data:`.
pub fn is_external_url_blocked(url: &str) -> bool {
    !url.trim().starts_with("data:")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RecoveryAction {
    Retry,
    PreviousVersion,
    LatestVersion,
    ExportDiagnostics,
    OpenDataFolder,
    Quit,
}

impl RecoveryAction {
    pub const ALL: [Self; 6] = [
        Self::Retry,
        Self::PreviousVersion,
        Self::LatestVersion,
        Self::ExportDiagnostics,
        Self::OpenDataFolder,
        Self::Quit,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Retry => "retry",
            Self::PreviousVersion => "previous-version",
            Self::LatestVersion => "latest-version",
            Self::ExportDiagnostics => "export-diagnostics",
            Self::OpenDataFolder => "open-data-folder",
            Self::Quit => "quit",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Retry => "Retry Launch",
            Self::PreviousVersion => "Switch to Previous Version",
            Self::LatestVersion => "Install Latest Version",
            Self::ExportDiagnostics => "Export Diagnostics",
            Self::OpenDataFolder => "Open Data Folder",
            Self::Quit => "Quit Fabushi",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "retry" => Some(Self::Retry),
            "previous-version" | "previous_version" => Some(Self::PreviousVersion),
            "latest-version" | "latest_version" => Some(Self::LatestVersion),
            "export-diagnostics" | "export_diagnostics" => Some(Self::ExportDiagnostics),
            "open-data-folder" | "open_data_folder" => Some(Self::OpenDataFolder),
            "quit" => Some(Self::Quit),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoverySurfaceState {
    pub crash_timestamps_ms: Vec<u64>,
    pub crash_reason: String,
    pub current_version: String,
    pub previous_version: Option<String>,
    pub latest_version: Option<String>,
    pub requested_url: Option<String>,
    pub selected_action: Option<RecoveryAction>,
}

impl Default for RecoverySurfaceState {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoverySurfaceReport {
    pub triggered: bool,
    pub window_width_px: u32,
    pub window_height_px: u32,
    pub min_width_px: u32,
    pub min_height_px: u32,
    pub crash_threshold: usize,
    pub window_ms: u64,
    pub plush_character: String,
    pub plush_svg_present: bool,
    pub actions: Vec<String>,
    pub external_url_blocked: bool,
}

impl RecoverySurfaceState {
    pub fn new() -> Self {
        Self {
            crash_timestamps_ms: Vec::new(),
            crash_reason: "Renderer exited repeatedly within 60 seconds".to_string(),
            current_version: "0.78.0".to_string(),
            previous_version: Some("0.77.2".to_string()),
            latest_version: Some("0.78.1".to_string()),
            requested_url: None,
            selected_action: None,
        }
    }

    pub fn is_triggered(&self) -> bool {
        should_trigger_recovery(&self.crash_timestamps_ms)
    }

    pub fn external_url_blocked(&self) -> bool {
        self.requested_url
            .as_deref()
            .is_some_and(is_external_url_blocked)
    }

    pub fn plush_svg(&self) -> String {
        recovery_plush_svg()
    }

    /// Generates the zero-bundle self-contained `data:text/html` document embedding M2's
    /// `cloe` 4-slice `plus-lighter` `recovery_plush_svg()` and all 6 recovery actions.
    pub fn build_zero_bundle_data_url(&self) -> String {
        let svg = recovery_plush_svg();
        let actions_html: String = RecoveryAction::ALL
            .iter()
            .map(|a| format!("<button data-action=\"{}\">{}</button>", a.as_str(), a.label()))
            .collect();
        let html = format!(
            "<!doctype html><html><body data-character=\"{RECOVERY_PLUSH_CHARACTER}\">{svg}<h1>Fabushi Recovery</h1><p>{}</p><div>{actions_html}</div></body></html>",
            self.crash_reason
        );
        format!("data:text/html;charset=utf-8,{html}")
    }

    pub fn report(&self) -> RecoverySurfaceReport {
        let svg = recovery_plush_svg();
        RecoverySurfaceReport {
            triggered: self.is_triggered(),
            window_width_px: RECOVERY_WINDOW_WIDTH_PX,
            window_height_px: RECOVERY_WINDOW_HEIGHT_PX,
            min_width_px: RECOVERY_WINDOW_MIN_WIDTH_PX,
            min_height_px: RECOVERY_WINDOW_MIN_HEIGHT_PX,
            crash_threshold: RECOVERY_CRASH_THRESHOLD,
            window_ms: RECOVERY_WINDOW_MS,
            plush_character: RECOVERY_PLUSH_CHARACTER.to_string(),
            plush_svg_present: !svg.is_empty(),
            actions: RECOVERY_ACTIONS.iter().map(|s| (*s).to_string()).collect(),
            external_url_blocked: self.external_url_blocked(),
        }
    }
}

/// Aggregate state of all 7 Desktop OS surfaces (`OB-F19`).
#[derive(Debug, Clone, Default)]
pub struct DesktopOsSurfacesState {
    pub main_window: MainWindowState,
    pub chat_window: ChatWindowState,
    pub dynamic_island: DynamicIslandState,
    pub agent_dock: AgentDockState,
    pub browser_dock: BrowserDockState,
    pub cua: CuaOverlayState,
    pub recovery: RecoverySurfaceState,
}

impl DesktopOsSurfacesState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn to_report_json(&self) -> Value {
        json!({
            "surfaces": SURFACE_NAMES,
            "main_window": self.main_window.report(),
            "chat_window": self.chat_window.report(),
            "dynamic_island": self.dynamic_island.report(),
            "agent_dock": self.agent_dock.report(),
            "browser_dock": self.browser_dock.report(),
            "cua": self.cua.report(),
            "recovery": self.recovery.report(),
        })
    }
}

fn json_u64(input: &Value, key: &str, default_val: u64) -> u64 {
    input.get(key).and_then(Value::as_u64).unwrap_or(default_val)
}

fn json_bool(input: &Value, key: &str, default_val: bool) -> bool {
    input.get(key).and_then(Value::as_bool).unwrap_or(default_val)
}

/// Deterministic evaluator backing `ui-probe --scenario desktop-os-surfaces` (`OB-F19`).
pub fn evaluate_desktop_os_surfaces_probe(
    input: &Value,
) -> Result<Value, OsSurfaceValidationError> {
    let mut surfaces = DesktopOsSurfacesState::new();
    let reduced_motion = json_bool(input, "reduced_motion", false);

    // 1. MainWindow
    surfaces.main_window.width_px = json_u64(input, "main_width_px", 1280) as u32;
    surfaces.main_window.height_px = json_u64(input, "main_height_px", 800) as u32;
    surfaces.main_window.working_agents_count =
        json_u64(input, "working_agents_count", 0) as usize;
    surfaces.main_window.attempt_close = json_bool(input, "attempt_close_main", false);
    if let Some(hold_ms) = input.get("cmd_q_hold_ms").and_then(Value::as_u64) {
        surfaces.main_window.update_cmd_q_hold(hold_ms);
    }

    // 2. ChatWindow
    let cw_agent_id = input
        .get("chat_window_agent_id")
        .and_then(Value::as_str)
        .unwrap_or("agent-1");
    surfaces.chat_window = ChatWindowState::new(cw_agent_id);
    surfaces.chat_window.width_px = json_u64(input, "chat_window_width_px", 520) as u32;
    surfaces.chat_window.height_px = json_u64(input, "chat_window_height_px", 720) as u32;
    if json_bool(input, "delete_chat_window_agent", false) {
        surfaces.chat_window.set_target_deleted(true);
    }

    // 3. DynamicIsland
    surfaces.dynamic_island.reduced_motion = reduced_motion;
    if let Some(pref_val) = input.get("island_preference").filter(|v| !v.is_null()) {
        let wp_raw = match pref_val
            .get("widthPercent")
            .or_else(|| pref_val.get("width_percent"))
        {
            Some(v) => v.as_i64().ok_or_else(|| {
                OsSurfaceValidationError::new(
                    "island_preference",
                    "widthPercent must be an integer multiple of 5 within range 20..=130",
                )
            })?,
            None => 100,
        };
        let hp_raw = match pref_val
            .get("heightPercent")
            .or_else(|| pref_val.get("height_percent"))
        {
            Some(v) => v.as_i64().ok_or_else(|| {
                OsSurfaceValidationError::new(
                    "island_preference",
                    "heightPercent must be an integer multiple of 5 within range 75..=125",
                )
            })?,
            None => 100,
        };
        if wp_raw < 0 || hp_raw < 0 {
            return Err(OsSurfaceValidationError::new(
                "island_preference",
                "widthPercent and heightPercent must be non-negative and within valid range",
            ));
        }
        DynamicIslandPreferenceValidator::validate_dimensions(wp_raw as u32, hp_raw as u32)
            .map_err(|msg| OsSurfaceValidationError::new("island_preference", msg))?;
        if let Ok(pref) = serde_json::from_value::<DynamicIslandPreference>(pref_val.clone()) {
            surfaces
                .dynamic_island
                .set_preference(pref)
                .map_err(|msg| OsSurfaceValidationError::new("island_preference", msg))?;
        }
    }

    if let Some(reply_val) = input.get("island_inline_reply").and_then(Value::as_str) {
        surfaces
            .dynamic_island
            .submit_inline_reply(reply_val)
            .map_err(|msg| OsSurfaceValidationError::new("island_inline_reply", msg))?;
    }

    surfaces.dynamic_island.interacting = json_bool(input, "island_interacting", false);
    surfaces.dynamic_island.typing = json_bool(input, "island_typing", false);

    if let Some(cur_val) = input.get("island_current").filter(|v| !v.is_null()) {
        let cur: DynamicIslandPresentationItem = serde_json::from_value(cur_val.clone())
            .map_err(|err| OsSurfaceValidationError::new("island_current", err.to_string()))?;
        surfaces.dynamic_island.current = cur;
    }
    if let Some(next_val) = input.get("island_next").filter(|v| !v.is_null()) {
        let next: DynamicIslandPresentationItem = serde_json::from_value(next_val.clone())
            .map_err(|err| OsSurfaceValidationError::new("island_next", err.to_string()))?;
        surfaces.dynamic_island.apply_incoming(next);
    }

    // 4. AgentDock
    let seats_count = json_u64(input, "dock_seats_count", 0) as usize;
    AgentDockState::validate_seat_count(seats_count)
        .map_err(|msg| OsSurfaceValidationError::new("dock_seats_count", msg))?;
    let seats = (0..seats_count)
        .map(|idx| AgentDockSeat::agent(format!("dock-agent-{idx}"), format!("Agent {idx}")))
        .collect();
    surfaces
        .agent_dock
        .set_seats(seats)
        .map_err(|msg| OsSurfaceValidationError::new("dock_seats_count", msg))?;
    surfaces.agent_dock.idle_ms = json_u64(input, "dock_idle_ms", 0);
    surfaces.agent_dock.popover_open = json_bool(input, "dock_popover_open", false);
    surfaces.agent_dock.pointer_in = json_bool(input, "dock_pointer_in", false);
    surfaces.agent_dock.near = json_bool(input, "dock_near", false);
    surfaces.agent_dock.dragging = json_bool(input, "dock_dragging", false);
    surfaces.agent_dock.shelf_shown = json_bool(input, "dock_shelf_shown", false);
    surfaces.agent_dock.menu_open = json_bool(input, "dock_menu_open", false);
    surfaces.agent_dock.reduced_motion = reduced_motion;

    // 5. BrowserDock
    if let Some(bd_val) = input.get("browser_dock_island").filter(|v| !v.is_null()) {
        if let Some(kind_str) = bd_val.get("kind").and_then(Value::as_str) {
            surfaces.browser_dock.kind = BrowserDockIslandKind::parse(kind_str);
        }
        surfaces.browser_dock.has_question = bd_val
            .get("question")
            .or_else(|| bd_val.get("has_question"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
    }
    surfaces.browser_dock.elapsed_ms = json_u64(input, "browser_dock_elapsed_ms", 0);

    // 6. CUA
    surfaces.cua.active = json_bool(input, "cua_active", false);
    surfaces.cua.idle_ms = json_u64(input, "cua_idle_ms", 0);
    surfaces.cua.reduced_motion = reduced_motion;

    // 7. Recovery
    if let Some(ts_arr) = input.get("crash_timestamps_ms").and_then(Value::as_array) {
        surfaces.recovery.crash_timestamps_ms =
            ts_arr.iter().filter_map(Value::as_u64).collect();
    }
    surfaces.recovery.requested_url = input
        .get("recovery_request_url")
        .and_then(Value::as_str)
        .map(str::to_string);

    Ok(surfaces.to_report_json())
}

