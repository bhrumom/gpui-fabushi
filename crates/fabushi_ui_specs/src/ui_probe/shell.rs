//! Headless `openbot-shell` probe evaluator (`OB-F14`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use openbot_contracts::limits::INPUT_LIMITS;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::UiProbeError;
use super::shell_sidebar::{
    AGENT_SETTINGS_MIN_PX, CONVERSATION_MIN_WIDTH, HIDDEN_FOLDER_PREVIEW_COUNT,
    LEFT_PANEL_COLLAPSE_THRESHOLD, LEFT_PANEL_COMPACT, LEFT_PANEL_DEFAULT, LEFT_PANEL_MAX,
    LEFT_PANEL_MIN, MAC_SERVER_RAIL_WIDTH, NARROW_SERVER_RAIL_WIDTH, NARROW_WINDOW_BREAKPOINT_PX,
    OpenBotPage, PAGE_RAIL_DEFAULT_PINNED_PAGES, PAGE_RAIL_HIDEABLE_ITEMS,
    PAGE_RAIL_PINNABLE_PAGES, PageRailHideableItem, RAIL_PREF_FILE, RailPersistedState,
    RawSidebarPinEntry, SERVER_BEAM_DURATION_MS, SERVER_RAIL_WIDTH, SIDEBAR_FOLDER_LEVELS,
    SIDEBAR_GROUP_ORDER, SIDEBAR_PREF_FILE, ServerPlatform, ServerViewMode, ShellValidationError,
    SidebarBottomCardKind, SidebarLayoutSnapshot, SidebarPersistedState, SidebarPinEntry,
    UsageRingSpec, load_json_or_default, resolve_folder_depths, validate_raw_sidebar_pins,
    validate_sidebar_layout, validate_sidebar_pins, write_json_atomic,
};

pub const GLOBAL_SEARCH_IDLE_MS: u64 = 500;
pub const GLOBAL_SEARCH_GAZE_REACH: f64 = 160.0;
pub const GLOBAL_SEARCH_LOOK_PX: f64 = 4.0;
pub const GLOBAL_SEARCH_DART_MS: f64 = 760.0;
pub const GLOBAL_SEARCH_TILT_MS: f64 = 900.0;
pub const GLOBAL_SEARCH_TILT_DEG: f64 = -10.0;

pub const FIRST_AGENT_FACE_COUNT: usize = 12;
pub const FACE_CHOICE_EYE_SCALE: f64 = 1.25;
pub const FIRST_AGENT_COLOR_CHOICES_COUNT: usize = 17;
pub const FIRST_AGENT_SUGGESTIONS_COUNT: usize = 6;
pub const FIRST_AGENT_PURPOSE_MAX_CHARS: usize = INPUT_LIMITS.agent_instructions_file;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FirstAgentSuggestion {
    pub id: &'static str,
    pub default_name: &'static str,
    pub prompt: &'static str,
}

pub const FIRST_AGENT_SUGGESTIONS: [FirstAgentSuggestion; FIRST_AGENT_SUGGESTIONS_COUNT] = [
    FirstAgentSuggestion {
        id: "inbox-helper",
        default_name: "Inbox Helper",
        prompt: "Help me triage my inbox, summarize urgent threads, and draft polite replies.",
    },
    FirstAgentSuggestion {
        id: "trip-planner",
        default_name: "Trip Planner",
        prompt: "Plan trips with day-by-day itineraries, transit options, and local food picks.",
    },
    FirstAgentSuggestion {
        id: "personal-organizer",
        default_name: "Personal Organizer",
        prompt: "Keep my tasks, calendar routines, and weekly goals organized.",
    },
    FirstAgentSuggestion {
        id: "shopping-scout",
        default_name: "Shopping Scout",
        prompt: "Research products, compare verified specs and prices, and spot trade-offs.",
    },
    FirstAgentSuggestion {
        id: "writing-partner",
        default_name: "Writing Partner",
        prompt: "Collaborate with me on outlines, clear prose, and editorial feedback.",
    },
    FirstAgentSuggestion {
        id: "learning-coach",
        default_name: "Learning Coach",
        prompt: "Teach me new subjects step by step with concise examples and quizzes.",
    },
];

pub fn find_first_agent_suggestion(id: &str) -> Option<&'static FirstAgentSuggestion> {
    let trimmed = id.trim();
    FIRST_AGENT_SUGGESTIONS.iter().find(|s| s.id == trimmed)
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GlobalSearchPlushMetrics {
    pub gaze_x: f64,
    pub gaze_y: f64,
    pub idle_ms: u64,
    pub look_px: u32,
    pub dart_ms: u32,
    pub tilt_ms: u32,
    pub tilt_deg: f64,
    pub animated: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct HeadlessGlobalSearchState {
    reduced_motion: bool,
    searching: bool,
    caret_x: f64,
}

impl HeadlessGlobalSearchState {
    fn new(reduced_motion: bool) -> Self {
        Self {
            reduced_motion,
            searching: false,
            caret_x: 0.0,
        }
    }

    fn set_reduced_motion(&mut self, reduced_motion: bool) {
        self.reduced_motion = reduced_motion;
    }

    fn set_caret_x(&mut self, caret_x: f64) {
        self.caret_x = if caret_x.is_finite() { caret_x } else { 0.0 };
    }

    fn set_searching(&mut self, searching: bool) {
        self.searching = searching;
    }

    fn plush_metrics(&self) -> GlobalSearchPlushMetrics {
        if self.reduced_motion {
            return GlobalSearchPlushMetrics {
                gaze_x: 0.0,
                gaze_y: 0.0,
                idle_ms: GLOBAL_SEARCH_IDLE_MS,
                look_px: GLOBAL_SEARCH_LOOK_PX as u32,
                dart_ms: GLOBAL_SEARCH_DART_MS as u32,
                tilt_ms: GLOBAL_SEARCH_TILT_MS as u32,
                tilt_deg: 0.0,
                animated: false,
            };
        }
        let gaze_x = if self.caret_x.is_finite() {
            (self.caret_x / GLOBAL_SEARCH_GAZE_REACH).clamp(-1.0, 1.0)
        } else {
            0.0
        };
        GlobalSearchPlushMetrics {
            gaze_x,
            gaze_y: 0.0,
            idle_ms: GLOBAL_SEARCH_IDLE_MS,
            look_px: GLOBAL_SEARCH_LOOK_PX as u32,
            dart_ms: GLOBAL_SEARCH_DART_MS as u32,
            tilt_ms: GLOBAL_SEARCH_TILT_MS as u32,
            tilt_deg: GLOBAL_SEARCH_TILT_DEG,
            animated: true,
        }
    }
}

#[derive(Debug, Clone, Default)]
struct HeadlessFirstAgentSetupState {
    name: String,
    purpose: String,
    matched_suggestion_id: Option<String>,
}

impl HeadlessFirstAgentSetupState {
    fn select_suggestion(&mut self, suggestion_id: &str) -> bool {
        let Some(suggestion) = find_first_agent_suggestion(suggestion_id) else {
            return false;
        };
        self.matched_suggestion_id = Some(suggestion.id.to_string());
        if self.name.trim().is_empty() {
            self.name = suggestion.default_name.to_string();
        }
        self.purpose = suggestion.prompt.to_string();
        true
    }

    fn set_purpose(&mut self, purpose: &str) -> Result<(), ShellValidationError> {
        let len = purpose.chars().count();
        if len > FIRST_AGENT_PURPOSE_MAX_CHARS {
            return Err(ShellValidationError::new(
                "setup_purpose_too_long",
                format!(
                    "setup purpose instruction is too long ({len}): maximum limit is {FIRST_AGENT_PURPOSE_MAX_CHARS} characters"
                ),
            ));
        }
        self.matched_suggestion_id = None;
        self.purpose = purpose.to_string();
        Ok(())
    }
}

#[derive(Debug, Clone)]
struct HeadlessPageRailState {
    active_page: OpenBotPage,
    pinned_pages: Vec<OpenBotPage>,
    hidden_items: Vec<PageRailHideableItem>,
}

impl HeadlessPageRailState {
    fn new() -> Self {
        Self {
            active_page: OpenBotPage::Agents,
            pinned_pages: PAGE_RAIL_DEFAULT_PINNED_PAGES.to_vec(),
            hidden_items: Vec::new(),
        }
    }

    fn set_pinned_pages(&mut self, pages: Vec<OpenBotPage>) {
        let mut unique = Vec::new();
        for page in pages {
            if page.is_pinnable() && !unique.contains(&page) {
                unique.push(page);
            }
        }
        self.pinned_pages = unique;
    }

    fn set_hidden_items(&mut self, items: Vec<PageRailHideableItem>) {
        let mut unique = Vec::new();
        for item in items {
            if !unique.contains(&item) {
                unique.push(item);
            }
        }
        self.hidden_items = unique;
    }
}

#[derive(Debug, Clone)]
struct HeadlessServerRailState {
    view_mode: ServerViewMode,
    active_server_id: String,
    server_ids: Vec<String>,
}

impl HeadlessServerRailState {
    fn new() -> Self {
        Self {
            view_mode: ServerViewMode::Menu,
            active_server_id: "local".to_string(),
            server_ids: vec!["local".to_string()],
        }
    }

    const fn effective_width_px(&self, platform: ServerPlatform, window_width_px: u32) -> f32 {
        match self.view_mode {
            ServerViewMode::Menu => 0.0,
            ServerViewMode::Rail => {
                if window_width_px <= NARROW_WINDOW_BREAKPOINT_PX {
                    NARROW_SERVER_RAIL_WIDTH
                } else {
                    match platform {
                        ServerPlatform::MacOs => MAC_SERVER_RAIL_WIDTH,
                        ServerPlatform::Linux | ServerPlatform::Windows => SERVER_RAIL_WIDTH,
                    }
                }
            }
        }
    }

    const fn beam_duration_ms(reduced_motion: bool) -> u32 {
        if reduced_motion {
            0
        } else {
            SERVER_BEAM_DURATION_MS
        }
    }
}

#[derive(Debug, Clone)]
struct HeadlessSidebarState {
    width_px: f32,
    compact: bool,
    closed: bool,
    layout: SidebarLayoutSnapshot,
    pins: Vec<SidebarPinEntry>,
    dismissed_bottom_cards: Vec<SidebarBottomCardKind>,
}

impl HeadlessSidebarState {
    fn new() -> Self {
        Self {
            width_px: LEFT_PANEL_DEFAULT,
            compact: false,
            closed: false,
            layout: SidebarLayoutSnapshot::default(),
            pins: Vec::new(),
            dismissed_bottom_cards: Vec::new(),
        }
    }

    fn snap_drag_width(&mut self, drag_px: f32) {
        if !drag_px.is_finite() {
            return;
        }
        self.closed = false;
        if drag_px < LEFT_PANEL_COLLAPSE_THRESHOLD {
            self.compact = true;
        } else {
            self.compact = false;
            self.width_px = drag_px.clamp(LEFT_PANEL_MIN, LEFT_PANEL_MAX);
        }
    }

    fn effective_width_px(&self) -> f32 {
        if self.closed {
            0.0
        } else if self.compact {
            LEFT_PANEL_COMPACT
        } else if self.width_px.is_finite() {
            self.width_px.clamp(LEFT_PANEL_MIN, LEFT_PANEL_MAX)
        } else {
            LEFT_PANEL_DEFAULT
        }
    }

    fn resolved_folder_depths(&self) -> BTreeMap<String, usize> {
        resolve_folder_depths(&self.layout.sections)
    }

    fn to_persisted(&self) -> SidebarPersistedState {
        SidebarPersistedState {
            version: 1,
            width_px: self.width_px.clamp(LEFT_PANEL_MIN, LEFT_PANEL_MAX),
            compact: self.compact,
            closed: self.closed,
            layout: self.layout.clone(),
            pins: self.pins.clone(),
            dismissed_bottom_cards: self.dismissed_bottom_cards.clone(),
        }
    }

    fn apply_persisted(&mut self, persisted: SidebarPersistedState) {
        self.width_px = if persisted.width_px.is_finite() {
            persisted.width_px.clamp(LEFT_PANEL_MIN, LEFT_PANEL_MAX)
        } else {
            LEFT_PANEL_DEFAULT
        };
        self.compact = persisted.compact;
        self.closed = persisted.closed;
        if validate_sidebar_layout(&persisted.layout).is_ok() {
            self.layout = persisted.layout;
        } else {
            self.layout = SidebarLayoutSnapshot::default();
        }
        if validate_sidebar_pins(&persisted.pins).is_ok() {
            self.pins = persisted.pins;
        } else {
            self.pins = Vec::new();
        }
        self.dismissed_bottom_cards = persisted.dismissed_bottom_cards;
    }
}

#[derive(Debug, Clone)]
struct HeadlessShellState {
    platform: ServerPlatform,
    window_width_px: u32,
    reduced_motion: bool,
    page_rail: HeadlessPageRailState,
    server_rail: HeadlessServerRailState,
    sidebar: HeadlessSidebarState,
    global_search: HeadlessGlobalSearchState,
    first_agent_setup: HeadlessFirstAgentSetupState,
}

impl HeadlessShellState {
    fn new(platform: ServerPlatform, window_width_px: u32, reduced_motion: bool) -> Self {
        Self {
            platform,
            window_width_px,
            reduced_motion,
            page_rail: HeadlessPageRailState::new(),
            server_rail: HeadlessServerRailState::new(),
            sidebar: HeadlessSidebarState::new(),
            global_search: HeadlessGlobalSearchState::new(reduced_motion),
            first_agent_setup: HeadlessFirstAgentSetupState::default(),
        }
    }

    fn set_reduced_motion(&mut self, reduced_motion: bool) {
        self.reduced_motion = reduced_motion;
        self.global_search.set_reduced_motion(reduced_motion);
    }

    fn effective_server_rail_px(&self) -> f32 {
        self.server_rail
            .effective_width_px(self.platform, self.window_width_px)
    }

    fn effective_sidebar_px(&self) -> f32 {
        self.sidebar.effective_width_px()
    }

    fn beam_duration_ms(&self) -> u32 {
        HeadlessServerRailState::beam_duration_ms(self.reduced_motion)
    }

    fn load_from_data_dir(&mut self, data_dir: &Path) {
        let sidebar_path = data_dir.join(SIDEBAR_PREF_FILE);
        let sidebar_pref: SidebarPersistedState = load_json_or_default(&sidebar_path);
        self.sidebar.apply_persisted(sidebar_pref);

        let rail_path = data_dir.join(RAIL_PREF_FILE);
        let rail_pref: RailPersistedState = load_json_or_default(&rail_path);
        self.page_rail.active_page = rail_pref.active_page;
        self.page_rail.set_pinned_pages(rail_pref.pinned_pages);
        self.page_rail.set_hidden_items(rail_pref.hidden_items);
        self.server_rail.view_mode = rail_pref.server_view_mode;
        if self
            .server_rail
            .server_ids
            .iter()
            .any(|id| id == &rail_pref.active_server_id)
        {
            self.server_rail.active_server_id = rail_pref.active_server_id;
        }
    }

    fn save_to_data_dir(&self, data_dir: &Path) -> std::io::Result<Vec<PathBuf>> {
        let sidebar_path = data_dir.join(SIDEBAR_PREF_FILE);
        write_json_atomic(&sidebar_path, &self.sidebar.to_persisted())?;

        let rail_path = data_dir.join(RAIL_PREF_FILE);
        let rail_pref = RailPersistedState {
            version: 1,
            active_page: self.page_rail.active_page,
            pinned_pages: self.page_rail.pinned_pages.clone(),
            hidden_items: self.page_rail.hidden_items.clone(),
            server_view_mode: self.server_rail.view_mode,
            active_server_id: self.server_rail.active_server_id.clone(),
        };
        write_json_atomic(&rail_path, &rail_pref)?;
        Ok(vec![sidebar_path, rail_path])
    }
}

pub(crate) fn eval_openbot_shell(params: &Value, data_dir: &Path) -> Result<Value, UiProbeError> {
    let platform = params
        .get("platform")
        .and_then(Value::as_str)
        .and_then(ServerPlatform::parse)
        .unwrap_or(ServerPlatform::Linux);
    let explicit_window_width = params
        .get("window_width_px")
        .and_then(Value::as_u64)
        .map(|w| w as u32);
    let window_width_px = explicit_window_width.unwrap_or(1280);
    let reduced_motion = params
        .get("reduced_motion")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut shell = HeadlessShellState::new(platform, window_width_px, reduced_motion);
    shell.load_from_data_dir(data_dir);
    shell.platform = platform;
    shell.window_width_px = window_width_px;
    shell.set_reduced_motion(reduced_motion);

    if let Some(sv) = params.get("server_view").and_then(Value::as_str) {
        let mode = ServerViewMode::parse(sv).ok_or_else(|| {
            UiProbeError::Validation(format!(
                "invalid server_view '{sv}': expected 'rail' or 'menu'"
            ))
        })?;
        shell.server_rail.view_mode = mode;
    }

    if let Some(pin_arr) = params.get("pin_pages").and_then(Value::as_array) {
        let mut parsed = Vec::with_capacity(pin_arr.len());
        for entry in pin_arr {
            if let Some(raw) = entry.as_str()
                && let Some(page) = OpenBotPage::parse(raw)
            {
                parsed.push(page);
            }
        }
        shell.page_rail.set_pinned_pages(parsed);
    }

    if let Some(hide_arr) = params.get("hide_items").and_then(Value::as_array) {
        let mut parsed = Vec::with_capacity(hide_arr.len());
        for entry in hide_arr {
            if let Some(raw) = entry.as_str()
                && let Some(item) = PageRailHideableItem::parse(raw)
            {
                parsed.push(item);
            }
        }
        shell.page_rail.set_hidden_items(parsed);
    }

    if let Some(layout_val) = params.get("sidebar_layout").filter(|v| !v.is_null()) {
        let layout: SidebarLayoutSnapshot = serde_json::from_value(layout_val.clone())
            .map_err(|err| UiProbeError::Validation(format!("invalid sidebar_layout: {err}")))?;
        validate_sidebar_layout(&layout)
            .map_err(|err| UiProbeError::Validation(err.to_string()))?;
        shell.sidebar.layout = layout;
    }

    if let Some(pins_val) = params.get("sidebar_pins").filter(|v| !v.is_null()) {
        let raw_pins: Vec<RawSidebarPinEntry> = serde_json::from_value(pins_val.clone())
            .map_err(|err| UiProbeError::Validation(format!("invalid sidebar_pins: {err}")))?;
        let valid_pins = validate_raw_sidebar_pins(&raw_pins)
            .map_err(|err| UiProbeError::Validation(err.to_string()))?;
        shell.sidebar.pins = valid_pins;
    }

    if let Some(drag_px) = params.get("drag_sidebar_px").and_then(Value::as_i64) {
        shell.sidebar.snap_drag_width(drag_px as f32);
    } else if let Some(w_px) = explicit_window_width {
        shell.sidebar.closed = false;
        let server_px = shell.effective_server_rail_px();
        let expanded_width = shell.sidebar.width_px.clamp(LEFT_PANEL_MIN, LEFT_PANEL_MAX);
        let remaining = (w_px as f32) - server_px - expanded_width;
        shell.sidebar.compact = remaining < CONVERSATION_MIN_WIDTH;
    }

    if params
        .get("toggle_cmd_b")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        shell.sidebar.closed = true;
    }

    let search_caret_x = params
        .get("search_caret_x")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let searching = params
        .get("searching")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    shell.global_search.set_caret_x(search_caret_x);
    shell.global_search.set_searching(searching);
    let plush_metrics = shell.global_search.plush_metrics();

    if let Some(purpose) = params.get("setup_purpose").and_then(Value::as_str) {
        shell
            .first_agent_setup
            .set_purpose(purpose)
            .map_err(|err| UiProbeError::Validation(err.to_string()))?;
    }
    let matched_suggestion = params
        .get("setup_suggestion_id")
        .and_then(Value::as_str)
        .and_then(|id| {
            shell.first_agent_setup.select_suggestion(id);
            find_first_agent_suggestion(id).map(|s| s.id.to_string())
        });

    let persisted_paths = shell
        .save_to_data_dir(data_dir)
        .map_err(|err| UiProbeError::Execution(format!("failed to persist shell prefs: {err}")))?;
    let persisted_files: Vec<String> = persisted_paths
        .iter()
        .map(|p| p.display().to_string())
        .collect();

    let page_rail_pages: Vec<&str> = OpenBotPage::ALL.iter().map(|p| p.as_str()).collect();
    let pinnable_pages: Vec<&str> = PAGE_RAIL_PINNABLE_PAGES
        .iter()
        .map(|p| p.as_str())
        .collect();
    let pinned_pages: Vec<&str> = shell
        .page_rail
        .pinned_pages
        .iter()
        .map(|p| p.as_str())
        .collect();
    let hidden_items: Vec<&str> = shell
        .page_rail
        .hidden_items
        .iter()
        .map(|i| i.as_str())
        .collect();
    let ring = UsageRingSpec::DEFAULT;
    let resolved_folder_depths = shell.sidebar.resolved_folder_depths();

    Ok(json!({
        "openbot_shell": {
            "page_rail_count": page_rail_pages.len(),
            "page_rail_pages": page_rail_pages,
            "pinnable_pages": pinnable_pages,
            "pinned_pages": pinned_pages,
            "hideable_items": PAGE_RAIL_HIDEABLE_ITEMS,
            "hidden_items": hidden_items,
            "usage_ring_spec": {
                "size_px": ring.size_px as u32,
                "stroke_px": ring.stroke_px,
                "spacing_px": ring.spacing_px,
            },
            "server_rail_px": shell.effective_server_rail_px().round() as u32,
            "hidden_server_preview_limit": HIDDEN_FOLDER_PREVIEW_COUNT,
            "beam_duration_ms": shell.beam_duration_ms(),
            "sidebar_width_px": shell.sidebar.width_px.clamp(LEFT_PANEL_MIN, LEFT_PANEL_MAX).round() as u32,
            "sidebar_compact": shell.sidebar.compact,
            "sidebar_compact_px": LEFT_PANEL_COMPACT as u32,
            "sidebar_closed": shell.sidebar.closed,
            "sidebar_effective_px": shell.effective_sidebar_px().round() as u32,
            "sidebar_clamp_px": [LEFT_PANEL_MIN as u32, LEFT_PANEL_MAX as u32],
            "sidebar_group_order": &SIDEBAR_GROUP_ORDER[..5],
            "folder_levels_max": SIDEBAR_FOLDER_LEVELS,
            "resolved_folder_depths": resolved_folder_depths,
            "global_search_plush": {
                "gaze_x": plush_metrics.gaze_x,
                "gaze_y": plush_metrics.gaze_y,
                "idle_ms": plush_metrics.idle_ms,
                "look_px": plush_metrics.look_px,
                "animated": plush_metrics.animated,
            },
            "first_agent_setup": {
                "face_count": FIRST_AGENT_FACE_COUNT,
                "eye_scale": FACE_CHOICE_EYE_SCALE,
                "color_choices": FIRST_AGENT_COLOR_CHOICES_COUNT,
                "suggestions_count": FIRST_AGENT_SUGGESTIONS_COUNT,
                "matched_suggestion": matched_suggestion,
            },
            "agent_settings_min_px": AGENT_SETTINGS_MIN_PX as u32,
            "persisted_files": persisted_files,
        }
    }))
}
