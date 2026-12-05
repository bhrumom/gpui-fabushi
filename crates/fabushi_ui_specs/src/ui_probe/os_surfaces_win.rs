//! Pure-Rust OS surface state models: MainWindow, ChatWindow, DynamicIsland (zero GPUI).

use std::fmt;

use openbot_contracts::avatar::{AvatarHue, AvatarMood};
use openbot_contracts::dynamic_island::{
    DEFAULT_NOTCH_WIDTH, DYNAMIC_ISLAND_DEFAULT_COMPACT_HEIGHT, DynamicIslandMode,
    DynamicIslandPreference, DynamicIslandPresentation, DynamicIslandViewState, HEIGHT_PERCENT_MAX,
    HEIGHT_PERCENT_MIN, SIZE_PERCENT_STEP, WIDTH_PERCENT_MAX, WIDTH_PERCENT_MIN,
    dynamic_island_compact_height, interaction_locks_presentation,
};
use openbot_contracts::limits::utf16_len;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SURFACE_NAMES: [&str; 7] = [
    "Main",
    "ChatWindow",
    "DynamicIsland",
    "AgentDock",
    "BrowserDock",
    "CUA",
    "Recovery",
];

/// Enumeration of all 7 OpenBot Desktop OS Surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DesktopOsSurfaceKind {
    Main,
    ChatWindow,
    DynamicIsland,
    AgentDock,
    BrowserDock,
    Cua,
    Recovery,
}

impl DesktopOsSurfaceKind {
    pub const ALL: [Self; 7] = [
        Self::Main,
        Self::ChatWindow,
        Self::DynamicIsland,
        Self::AgentDock,
        Self::BrowserDock,
        Self::Cua,
        Self::Recovery,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Main => "Main",
            Self::ChatWindow => "ChatWindow",
            Self::DynamicIsland => "DynamicIsland",
            Self::AgentDock => "AgentDock",
            Self::BrowserDock => "BrowserDock",
            Self::Cua => "CUA",
            Self::Recovery => "Recovery",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "main" => Some(Self::Main),
            "chatwindow" | "chat-window" | "chat_window" => Some(Self::ChatWindow),
            "dynamicisland" | "dynamic-island" | "dynamic_island" => Some(Self::DynamicIsland),
            "agentdock" | "agent-dock" | "agent_dock" => Some(Self::AgentDock),
            "browserdock" | "browser-dock" | "browser_dock" => Some(Self::BrowserDock),
            "cua" | "computer-use" | "computer_use" => Some(Self::Cua),
            "recovery" => Some(Self::Recovery),
            _ => None,
        }
    }
}

/// Domain validation error returned by OS Surface evaluators & validators.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OsSurfaceValidationError {
    pub field: String,
    pub message: String,
}

impl OsSurfaceValidationError {
    pub fn new(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for OsSurfaceValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.field, self.message)
    }
}

impl std::error::Error for OsSurfaceValidationError {}


pub const MAIN_MIN_WIDTH_PX: u32 = 960;
pub const MAIN_MIN_HEIGHT_PX: u32 = 640;
pub const MAIN_BG_HEX: &str = "#0b0d0e";
pub const MAIN_AUTO_ZOOM_THRESHOLD_PX: u32 = 721;
pub const CLOSE_GUARD_BUTTONS: [&str; 3] = ["Keep Running", "Quit", "Cancel"];
pub const CMD_Q_HOLD_MS: u64 = 650;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CloseGuardChoice {
    KeepRunning,
    Quit,
    Cancel,
}

impl CloseGuardChoice {
    pub const fn label(self) -> &'static str {
        match self {
            Self::KeepRunning => "Keep Running",
            Self::Quit => "Quit",
            Self::Cancel => "Cancel",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MainWindowState {
    pub width_px: u32,
    pub height_px: u32,
    pub working_agents_count: usize,
    pub attempt_close: bool,
    pub glass_enabled: bool,
    pub frameless_titlebar: bool,
    pub cmd_q_hold_ms: u64,
    pub cmd_q_hold_progress: f32,
    pub close_guard_selected: Option<CloseGuardChoice>,
}

impl Default for MainWindowState {
    fn default() -> Self {
        Self {
            width_px: 1280,
            height_px: 800,
            working_agents_count: 0,
            attempt_close: false,
            glass_enabled: false,
            frameless_titlebar: true,
            cmd_q_hold_ms: 0,
            cmd_q_hold_progress: 0.0,
            close_guard_selected: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MainWindowReport {
    pub min_width_px: u32,
    pub min_height_px: u32,
    pub bg_hex: String,
    pub width_px: u32,
    pub height_px: u32,
    pub auto_zoomed: bool,
    pub zoom_factor: f32,
    pub working_agents_count: usize,
    pub close_guard_prompted: bool,
    pub close_guard_buttons: Vec<String>,
    pub cmd_q_hold_progress: f32,
}

impl MainWindowState {
    pub fn new(width_px: u32, height_px: u32) -> Self {
        Self {
            width_px,
            height_px,
            ..Self::default()
        }
    }

    pub const fn auto_zoomed(&self) -> bool {
        self.width_px < MAIN_AUTO_ZOOM_THRESHOLD_PX
    }

    pub fn effective_zoom_factor(&self) -> f32 {
        if self.auto_zoomed() {
            (self.width_px.max(320) as f32 / MAIN_MIN_WIDTH_PX as f32).clamp(0.55, 1.0)
        } else {
            1.0
        }
    }

    pub const fn clamped_size(&self) -> (u32, u32) {
        let w = if self.width_px < MAIN_MIN_WIDTH_PX {
            MAIN_MIN_WIDTH_PX
        } else {
            self.width_px
        };
        let h = if self.height_px < MAIN_MIN_HEIGHT_PX {
            MAIN_MIN_HEIGHT_PX
        } else {
            self.height_px
        };
        (w, h)
    }

    pub const fn close_guard_prompted(&self) -> bool {
        self.attempt_close && self.working_agents_count > 0
    }

    pub fn update_cmd_q_hold(&mut self, elapsed_ms: u64) -> f32 {
        self.cmd_q_hold_ms = elapsed_ms;
        self.cmd_q_hold_progress = (elapsed_ms as f32 / CMD_Q_HOLD_MS as f32).clamp(0.0, 1.0);
        self.cmd_q_hold_progress
    }

    pub fn should_quit_from_hold(&self) -> bool {
        self.cmd_q_hold_progress >= 1.0
    }

    pub fn resolve_close_guard(&mut self, choice: CloseGuardChoice) {
        self.close_guard_selected = Some(choice);
        if matches!(choice, CloseGuardChoice::Cancel | CloseGuardChoice::KeepRunning) {
            self.attempt_close = false;
        }
    }

    pub fn report(&self) -> MainWindowReport {
        MainWindowReport {
            min_width_px: MAIN_MIN_WIDTH_PX,
            min_height_px: MAIN_MIN_HEIGHT_PX,
            bg_hex: MAIN_BG_HEX.to_string(),
            width_px: self.width_px,
            height_px: self.height_px,
            auto_zoomed: self.auto_zoomed(),
            zoom_factor: self.effective_zoom_factor(),
            working_agents_count: self.working_agents_count,
            close_guard_prompted: self.close_guard_prompted(),
            close_guard_buttons: CLOSE_GUARD_BUTTONS.iter().map(|s| (*s).to_string()).collect(),
            cmd_q_hold_progress: self.cmd_q_hold_progress,
        }
    }
}

/// Renders Surface 1's Close-While-Working Guard dialog (`Keep Running` / `Quit` / `Cancel`)
/// plus optional `Cmd+Q` hold progress bar.

pub const CHAT_WINDOW_MIN_WIDTH_PX: u32 = 380;
pub const CHAT_WINDOW_MIN_HEIGHT_PX: u32 = 480;
pub const CHAT_WINDOW_HIDDEN_SETTINGS_TABS: [&str; 2] = ["dynamic-island", "agent-dock"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatWindowState {
    pub agent_id: String,
    pub agent_name: String,
    pub avatar_seed: String,
    pub avatar_hue: Option<AvatarHue>,
    pub avatar_color: Option<String>,
    pub width_px: u32,
    pub height_px: u32,
    pub rails_hidden: bool,
    pub sidebar_hidden: bool,
    pub side_panel_open: bool,
    pub target_agent_deleted: bool,
    pub auto_closed: bool,
    pub mood: AvatarMood,
}

impl Default for ChatWindowState {
    fn default() -> Self {
        Self::new("agent-1")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatWindowReport {
    pub agent_id: String,
    pub min_width_px: u32,
    pub min_height_px: u32,
    pub effective_width_px: u32,
    pub effective_height_px: u32,
    pub rails_hidden: bool,
    pub sidebar_hidden: bool,
    pub hidden_settings_tabs: Vec<String>,
    pub auto_closed: bool,
}

impl ChatWindowState {
    pub fn new(agent_id: impl Into<String>) -> Self {
        let id = agent_id.into();
        let seed = if id.is_empty() {
            "agent-1".to_string()
        } else {
            id.clone()
        };
        Self {
            agent_id: id.clone(),
            agent_name: id,
            avatar_seed: seed,
            avatar_hue: None,
            avatar_color: None,
            width_px: 520,
            height_px: 720,
            rails_hidden: true,
            sidebar_hidden: true,
            side_panel_open: false,
            target_agent_deleted: false,
            auto_closed: false,
            mood: AvatarMood::Idle,
        }
    }

    pub const fn effective_width_px(&self) -> u32 {
        if self.width_px < CHAT_WINDOW_MIN_WIDTH_PX {
            CHAT_WINDOW_MIN_WIDTH_PX
        } else {
            self.width_px
        }
    }

    pub const fn effective_height_px(&self) -> u32 {
        if self.height_px < CHAT_WINDOW_MIN_HEIGHT_PX {
            CHAT_WINDOW_MIN_HEIGHT_PX
        } else {
            self.height_px
        }
    }

    pub fn on_agent_deleted(&mut self, deleted_agent_id: &str) -> bool {
        if deleted_agent_id == self.agent_id {
            self.target_agent_deleted = true;
            self.auto_closed = true;
            true
        } else {
            false
        }
    }

    pub fn set_target_deleted(&mut self, deleted: bool) {
        self.target_agent_deleted = deleted;
        self.auto_closed = deleted;
    }

    pub fn is_settings_tab_visible(&self, tab_id: &str) -> bool {
        !CHAT_WINDOW_HIDDEN_SETTINGS_TABS.contains(&tab_id)
    }

    pub const fn hidden_settings_tabs(&self) -> &'static [&'static str] {
        &CHAT_WINDOW_HIDDEN_SETTINGS_TABS
    }

    pub fn report(&self) -> ChatWindowReport {
        ChatWindowReport {
            agent_id: self.agent_id.clone(),
            min_width_px: CHAT_WINDOW_MIN_WIDTH_PX,
            min_height_px: CHAT_WINDOW_MIN_HEIGHT_PX,
            effective_width_px: self.effective_width_px(),
            effective_height_px: self.effective_height_px(),
            rails_hidden: self.rails_hidden,
            sidebar_hidden: self.sidebar_hidden,
            hidden_settings_tabs: CHAT_WINDOW_HIDDEN_SETTINGS_TABS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            auto_closed: self.auto_closed,
        }
    }
}

/// Renders Surface 2's detached 1-on-1 `ChatWindow` chrome (`min 380x480`, rails & sidebar hidden).

pub const NOTCH_WIDTH_PX: u32 = DEFAULT_NOTCH_WIDTH;
pub const NOTCH_HEIGHT_PX: u32 = DYNAMIC_ISLAND_DEFAULT_COMPACT_HEIGHT;
pub const AVATAR_SIZE_PX: f32 = 20.0;
pub const AVATAR_OVERLAP_PX: f32 = -6.0;
pub const STATUS_COMPACT_NOTCH_WIDTH_PX: u32 = 412;
pub const STATUS_COMPACT_ISLAND_WIDTH_PX: u32 = 280;
pub const STATUS_COMPACT_MIN_NOTCH_WIDTH_PX: u32 = 360;
pub const STATUS_COMPACT_MIN_ISLAND_WIDTH_PX: u32 = 212;
pub const IDLE_COMPACT_MIN_ISLAND_WIDTH_PX: u32 = 74;
pub const SPRING_OPEN: [f64; 2] = [0.5_f64, 0.8_f64];
pub const SPRING_CLOSE: [f64; 2] = [0.45_f64, 1.0_f64];
pub const SPRING_CONTENT: [f64; 2] = [0.34_f64, 0.88_f64];
pub const IDLE_GREETING_INTERVAL_MS: u64 = 8_000;
pub const IDLE_GREETING_FRONT_EMOJIS: [&str; 4] = ["👋", "😊", "🙌", "✨"];
pub const IDLE_GREETING_BACK_EMOJIS: [&str; 4] = ["🫶", "😄", "👏", "✨"];
pub const INLINE_REPLY_MAX_CHARS: usize = 20_000;
pub const HOVER_LEADING_SCALE: f32 = 1.22;
pub const HOVER_TRAILING_SCALE: f32 = 1.08;
pub const HOVER_OUTWARD_TRANSLATE_X: f32 = 10.0;
pub const HOVER_TRANSLATE_Y: f32 = 4.0;
pub const MOTION_ROOM_PX: u32 = 2;

/// Strict validator for `DynamicIslandPreference` dimension ranges and step-5 increments.
#[derive(Debug, Clone, Copy, Default)]
pub struct DynamicIslandPreferenceValidator;

impl DynamicIslandPreferenceValidator {
    pub fn validate_dimensions(width_percent: u32, height_percent: u32) -> Result<(), String> {
        if !(WIDTH_PERCENT_MIN..=WIDTH_PERCENT_MAX).contains(&width_percent) {
            return Err(format!(
                "widthPercent {width_percent} is out of range (must be between {WIDTH_PERCENT_MIN} and {WIDTH_PERCENT_MAX} in step {SIZE_PERCENT_STEP})"
            ));
        }
        if width_percent % SIZE_PERCENT_STEP != 0 {
            return Err(format!(
                "widthPercent {width_percent} has invalid step: must be a multiple of 5"
            ));
        }
        if !(HEIGHT_PERCENT_MIN..=HEIGHT_PERCENT_MAX).contains(&height_percent) {
            return Err(format!(
                "heightPercent {height_percent} is out of range (must be between {HEIGHT_PERCENT_MIN} and {HEIGHT_PERCENT_MAX} in step {SIZE_PERCENT_STEP})"
            ));
        }
        if height_percent % SIZE_PERCENT_STEP != 0 {
            return Err(format!(
                "heightPercent {height_percent} has invalid step: must be a multiple of 5"
            ));
        }
        Ok(())
    }

    pub fn validate(pref: &DynamicIslandPreference) -> Result<(), String> {
        Self::validate_dimensions(pref.width_percent, pref.height_percent)?;
        if !pref.is_valid() {
            return Err(
                "invalid DynamicIslandPreference: server visibility exceeds limits or contains invalid server identifier"
                    .to_string(),
            );
        }
        Ok(())
    }
}

/// Validates inline reply text submitted from the Dynamic Island composer.
pub fn validate_inline_reply(text: &str) -> Result<(), String> {
    if text.trim().is_empty() {
        return Err("inline reply cannot be empty or blank".to_string());
    }
    let char_len = text.chars().count();
    let code_units = utf16_len(text);
    if char_len > INLINE_REPLY_MAX_CHARS || code_units > INLINE_REPLY_MAX_CHARS {
        return Err(format!(
            "inline reply length ({char_len}) exceeds 20000 character limit"
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DynamicIslandDisplayMode {
    Notch,
    Island,
}

fn default_local_server_id() -> String {
    "local".to_string()
}

fn deserialize_opt_string_or_int<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Option::<Value>::deserialize(deserializer)?;
    match val {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(Value::Number(n)) => Ok(Some(n.to_string())),
        Some(other) => Err(serde::de::Error::custom(format!(
            "expected string or integer request id, got {other}"
        ))),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DynamicIslandPresentationItem {
    pub mode: DynamicIslandMode,
    #[serde(default = "default_local_server_id", alias = "server_id")]
    pub server_id: String,
    #[serde(
        default,
        alias = "request_id",
        deserialize_with = "deserialize_opt_string_or_int"
    )]
    pub request_id: Option<String>,
    #[serde(
        default,
        alias = "resolved_request_id",
        deserialize_with = "deserialize_opt_string_or_int"
    )]
    pub resolved_request_id: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default, alias = "agent_ids")]
    pub agent_ids: Vec<String>,
}

impl Default for DynamicIslandPresentationItem {
    fn default() -> Self {
        Self {
            mode: DynamicIslandMode::Idle,
            server_id: default_local_server_id(),
            request_id: None,
            resolved_request_id: None,
            title: String::new(),
            body: String::new(),
            agent_ids: Vec::new(),
        }
    }
}

impl DynamicIslandPresentationItem {
    pub const fn is_critical(&self) -> bool {
        self.mode.is_critical()
    }

    pub fn identity(&self) -> String {
        let sid = if self.server_id.is_empty() {
            "local"
        } else {
            self.server_id.as_str()
        };
        let mode = self.mode.as_str();
        match self.request_id.as_deref() {
            Some(req) if !req.is_empty() => format!("{sid}:{mode}:{req}"),
            _ if !self.title.is_empty() => format!("{sid}:{mode}:{}", self.title),
            _ => format!("{sid}:{mode}"),
        }
    }
}

/// Exact contract priority (`0..=6` aligned with `openbot_contracts::dynamic_island`).
pub const fn contract_priority(mode: DynamicIslandMode) -> u8 {
    mode.priority()
}

/// Compact probe priority (`question`/`approval` = 0, `message` = 1, `working` = 2, `idle` = 3).
pub const fn compact_probe_priority(mode: DynamicIslandMode) -> u8 {
    match mode {
        DynamicIslandMode::Question
        | DynamicIslandMode::Approval
        | DynamicIslandMode::Takeover
        | DynamicIslandMode::Failed => 0,
        DynamicIslandMode::Message => 1,
        DynamicIslandMode::Working => 2,
        DynamicIslandMode::Idle => 3,
    }
}

/// Hover-exit collapses the expanded island unless keyboard focus is inside an active text field.
pub const fn should_collapse_on_hover_exit(
    keyboard_inside: bool,
    text_field_focused: bool,
) -> bool {
    !(keyboard_inside && text_field_focused)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DynamicIslandTransitionResult {
    pub locked: bool,
    pub critical_lock: bool,
    pub active_mode: DynamicIslandMode,
    pub queued_mode: Option<DynamicIslandMode>,
    pub held_request_ended: bool,
}

/// Exact `interactionLocksPresentation` state transition evaluator.
pub fn evaluate_presentation_transition(
    current: &DynamicIslandPresentationItem,
    next: &DynamicIslandPresentationItem,
    interacting: bool,
    typing: bool,
) -> DynamicIslandTransitionResult {
    let resolved_matches_current = current
        .request_id
        .as_deref()
        .zip(next.resolved_request_id.as_deref())
        .is_some_and(|(cur_id, res_id)| !cur_id.is_empty() && cur_id == res_id);

    let different_identity = current.identity() != next.identity();
    let should_lock = interacting
        && (typing || current.is_critical())
        && !resolved_matches_current
        && different_identity;

    if should_lock {
        DynamicIslandTransitionResult {
            locked: true,
            critical_lock: true,
            active_mode: current.mode,
            queued_mode: Some(next.mode),
            held_request_ended: false,
        }
    } else {
        let ended = resolved_matches_current
            || (current.is_critical() && next.mode.priority() > current.mode.priority());
        DynamicIslandTransitionResult {
            locked: false,
            critical_lock: false,
            active_mode: next.mode,
            queued_mode: None,
            held_request_ended: ended,
        }
    }
}

/// Bridges full `openbot_contracts::dynamic_island::DynamicIslandPresentation` transitions
/// directly through `interaction_locks_presentation`.
pub fn evaluate_contract_presentation_transition(
    current: &DynamicIslandPresentation,
    next: &DynamicIslandPresentation,
    interacting: bool,
    typing: bool,
) -> DynamicIslandTransitionResult {
    let locked = interaction_locks_presentation(current, next, interacting, typing);
    if locked {
        DynamicIslandTransitionResult {
            locked: true,
            critical_lock: true,
            active_mode: current.mode(),
            queued_mode: Some(next.mode()),
            held_request_ended: false,
        }
    } else {
        DynamicIslandTransitionResult {
            locked: false,
            critical_lock: false,
            active_mode: next.mode(),
            queued_mode: None,
            held_request_ended: current.mode().is_critical()
                && next.mode().priority() > current.mode().priority(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DynamicIslandState {
    pub display_mode: DynamicIslandDisplayMode,
    pub view_state: DynamicIslandViewState,
    pub preference: DynamicIslandPreference,
    pub notch_width_px: u32,
    pub notch_height_px: u32,
    pub current: DynamicIslandPresentationItem,
    pub queued: Option<DynamicIslandPresentationItem>,
    pub interacting: bool,
    pub typing: bool,
    pub critical_lock: bool,
    pub inline_reply_draft: String,
    pub reduced_motion: bool,
    pub idle_elapsed_ms: u64,
}

impl Default for DynamicIslandState {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DynamicIslandReport {
    pub width_px: u32,
    pub height_px: u32,
    pub compact_height_px: u32,
    pub avatar_size_px: f32,
    pub avatar_overlap_px: f32,
    pub priority: u8,
    pub contract_priority: u8,
    pub spring_open: [f64; 2],
    pub spring_close: [f64; 2],
    pub spring_content: [f64; 2],
    pub mode: String,
    pub queued_mode: Option<String>,
    pub locked: bool,
    pub critical_lock: bool,
}

impl DynamicIslandState {
    pub fn new() -> Self {
        Self {
            display_mode: DynamicIslandDisplayMode::Notch,
            view_state: DynamicIslandViewState::Compact,
            preference: DynamicIslandPreference::default(),
            notch_width_px: NOTCH_WIDTH_PX,
            notch_height_px: NOTCH_HEIGHT_PX,
            current: DynamicIslandPresentationItem::default(),
            queued: None,
            interacting: false,
            typing: false,
            critical_lock: false,
            inline_reply_draft: String::new(),
            reduced_motion: false,
            idle_elapsed_ms: 0,
        }
    }

    pub fn compact_height_px(&self) -> u32 {
        dynamic_island_compact_height(Some(self.notch_height_px), self.preference.height_percent)
    }

    pub fn compact_width_px(&self) -> u32 {
        let base = match (self.display_mode, self.current.mode) {
            (DynamicIslandDisplayMode::Notch, DynamicIslandMode::Idle) => self.notch_width_px,
            (DynamicIslandDisplayMode::Notch, _) => STATUS_COMPACT_NOTCH_WIDTH_PX,
            (DynamicIslandDisplayMode::Island, DynamicIslandMode::Idle) => {
                IDLE_COMPACT_MIN_ISLAND_WIDTH_PX
            }
            (DynamicIslandDisplayMode::Island, _) => STATUS_COMPACT_ISLAND_WIDTH_PX,
        };
        let scaled = ((base as f64 * self.preference.width_percent as f64) / 100.0).round() as u32;
        match (self.display_mode, self.current.mode) {
            (DynamicIslandDisplayMode::Notch, DynamicIslandMode::Idle) => {
                scaled.max(self.notch_width_px)
            }
            (DynamicIslandDisplayMode::Notch, _) => scaled.max(STATUS_COMPACT_MIN_NOTCH_WIDTH_PX),
            (DynamicIslandDisplayMode::Island, DynamicIslandMode::Idle) => {
                scaled.max(IDLE_COMPACT_MIN_ISLAND_WIDTH_PX)
            }
            (DynamicIslandDisplayMode::Island, _) => scaled.max(STATUS_COMPACT_MIN_ISLAND_WIDTH_PX),
        }
    }

    pub fn idle_greeting(&self) -> (&'static str, &'static str) {
        let idx = ((self.idle_elapsed_ms / IDLE_GREETING_INTERVAL_MS) as usize)
            % IDLE_GREETING_FRONT_EMOJIS.len();
        (IDLE_GREETING_FRONT_EMOJIS[idx], IDLE_GREETING_BACK_EMOJIS[idx])
    }

    pub fn apply_incoming(
        &mut self,
        next: DynamicIslandPresentationItem,
    ) -> DynamicIslandTransitionResult {
        let tr = evaluate_presentation_transition(&self.current, &next, self.interacting, self.typing);
        self.critical_lock = tr.critical_lock;
        if tr.locked {
            self.queued = Some(next);
            self.view_state = DynamicIslandViewState::CriticalPromptLock;
        } else {
            self.current = next;
            self.queued = None;
            if self.view_state == DynamicIslandViewState::CriticalPromptLock {
                self.view_state = DynamicIslandViewState::Expanded;
            }
        }
        tr
    }

    pub fn submit_inline_reply(&mut self, text: &str) -> Result<String, String> {
        validate_inline_reply(text)?;
        let trimmed = text.trim().to_string();
        self.inline_reply_draft.clear();
        Ok(trimmed)
    }

    pub fn set_preference(&mut self, pref: DynamicIslandPreference) -> Result<(), String> {
        DynamicIslandPreferenceValidator::validate(&pref)?;
        self.preference = pref;
        Ok(())
    }

    pub fn report(&self) -> DynamicIslandReport {
        DynamicIslandReport {
            width_px: self.notch_width_px,
            height_px: self.notch_height_px,
            compact_height_px: self.compact_height_px(),
            avatar_size_px: AVATAR_SIZE_PX,
            avatar_overlap_px: AVATAR_OVERLAP_PX,
            priority: compact_probe_priority(self.current.mode),
            contract_priority: contract_priority(self.current.mode),
            spring_open: SPRING_OPEN,
            spring_close: SPRING_CLOSE,
            spring_content: SPRING_CONTENT,
            mode: self.current.mode.as_str().to_string(),
            queued_mode: self.queued.as_ref().map(|q| q.mode.as_str().to_string()),
            locked: self.critical_lock,
            critical_lock: self.critical_lock,
        }
    }
}


