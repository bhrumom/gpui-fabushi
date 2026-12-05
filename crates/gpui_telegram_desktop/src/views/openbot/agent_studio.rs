//! 1:1 OpenBot `GlobalSearch` (+ `GlobalSearchPlush`), `FirstAgentSetup`, and `AgentSettingsPanel` (`OB-F14`).
//!
//! Mirrors upstream `nightly-labs/openbot`:
//! - `packages/ui/src/components/{GlobalSearch.tsx, GlobalSearchPlush.tsx}`
//! - `packages/ui/src/features/agents/{FirstAgentSetup.tsx, AgentSettingsPanel.tsx, agent-setting-links.ts}`

use gpui::prelude::FluentBuilder;
use gpui::*;
use openbot_contracts::agents::{
    AGENT_BACKUP_MODEL_LIMIT, AGENT_FOLDER_LIMIT, AgentAccess, AgentModelChoice,
    AgentReasoningEffort, AgentSummary, BusyMessageMode,
};
use openbot_contracts::avatar::{
    AVATAR_COLOR_CHOICES, AvatarColorChoice, AvatarHue, AvatarMood, AvatarStyle, BloubExpression,
    BloubShape, PlushTransition, avatar_seed_for_face,
};
use openbot_contracts::limits::INPUT_LIMITS;
use openbot_contracts::providers::AgentProviderId;
use serde::{Deserialize, Serialize};

/// Minimal empty-state avatar controller for Global Search.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GlobalSearchPlushState {
    pub reduced_motion: bool,
    pub looking_right: bool,
}

impl GlobalSearchPlushState {
    pub fn new(reduced_motion: bool) -> Self {
        Self {
            reduced_motion,
            looking_right: false,
        }
    }

    pub fn set_reduced_motion(&mut self, reduced: bool) {
        self.reduced_motion = reduced;
    }

    pub fn set_query(&mut self, query: &str) {
        self.looking_right = !query.trim().is_empty();
    }

    pub fn update_caret(&mut self, caret_x: f64, _cy: f64, _rx: f64, _ry: f64, _now_ms: f64) {
        self.looking_right = caret_x > 0.0;
    }

    pub fn set_searching(&mut self, searching: bool, _now_ms: f64) {
        self.looking_right = searching;
    }

    pub fn render_element(&self, _now_ms: f64, size_px: f32) -> Div {
        crate::components::avatar::render_plush_bot_avatar(
            "fabushi-search",
            None,
            None,
            None,
            size_px.max(24.0),
            openbot_contracts::avatar::AvatarMood::Idle,
            None,
        )
    }
}
use crate::views::sidebar::sidebar_search_view::split_highlight_segments;

pub const GLOBAL_SEARCH_IDLE_MS: u64 = 500;
pub const GLOBAL_SEARCH_GAZE_REACH: f64 = 160.0;
pub const GLOBAL_SEARCH_LOOK_PX: f64 = 4.0;
pub const GLOBAL_SEARCH_DART_MS: f64 = 760.0;
pub const GLOBAL_SEARCH_TILT_MS: f64 = 900.0;

/// Public alias matching OpenBot `ReasoningEffort` (`none..ultra`, zero temperature).
pub type ReasoningEffort = AgentReasoningEffort;

/// GlobalSearch debounce window in milliseconds (`GlobalSearch.tsx`).
pub const GLOBAL_SEARCH_DEBOUNCE_MS: u64 = 150;
/// Maximum results shown per category on the `All` tab (`ALL_SECTION_LIMIT = 5`).
pub const GLOBAL_SEARCH_ALL_SECTION_LIMIT: usize = 5;
/// Row height for each search hit (`RESULT_HEIGHT = 36px`).
pub const GLOBAL_SEARCH_RESULT_HEIGHT_PX: f32 = 36.0;
/// Section header height (`SECTION_HEIGHT = 28px`).
pub const GLOBAL_SEARCH_SECTION_HEIGHT_PX: f32 = 28.0;
/// Spaced section header height (`SPACED_SECTION_HEIGHT = 34px`).
pub const GLOBAL_SEARCH_SPACED_SECTION_HEIGHT_PX: f32 = 34.0;
/// Plush idle head-tilt angle in degrees (`-10deg`).
pub const GLOBAL_SEARCH_TILT_DEG: f64 = -10.0;

/// Exact 6 `GlobalSearch` tabs (`SEARCH_TABS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GlobalSearchTab {
    #[default]
    All,
    Agents,
    Channels,
    Messages,
    Files,
    Routines,
}

impl GlobalSearchTab {
    pub const ALL: [Self; 6] = [
        Self::All,
        Self::Agents,
        Self::Channels,
        Self::Messages,
        Self::Files,
        Self::Routines,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Agents => "agents",
            Self::Channels => "channels",
            Self::Messages => "messages",
            Self::Files => "files",
            Self::Routines => "routines",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Agents => "Agents",
            Self::Channels => "Channels",
            Self::Messages => "Messages",
            Self::Files => "Files",
            Self::Routines => "Routines",
        }
    }

    pub fn localized_label(self, lang_id: &str) -> &'static str {
        if lang_id.starts_with("zh") {
            match self {
                Self::All => "全部",
                Self::Agents => "助手",
                Self::Channels => "群聊",
                Self::Messages => "消息",
                Self::Files => "文件",
                Self::Routines => "定时任务",
            }
        } else {
            self.label()
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let lower = raw.trim().to_ascii_lowercase();
        Self::ALL.into_iter().find(|t| t.as_str() == lower)
    }
}

/// Categorized result sections inside `GlobalSearch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GlobalSearchSectionKind {
    Agents,
    Channels,
    Messages,
    Files,
    Routines,
    Actions,
    Settings,
}

impl GlobalSearchSectionKind {
    pub const ALL: [Self; 7] = [
        Self::Agents,
        Self::Channels,
        Self::Messages,
        Self::Files,
        Self::Routines,
        Self::Actions,
        Self::Settings,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Agents => "Agents",
            Self::Channels => "Channels",
            Self::Messages => "Messages",
            Self::Files => "Files",
            Self::Routines => "Routines",
            Self::Actions => "Actions",
            Self::Settings => "Settings",
        }
    }

    pub fn localized_label(self, lang_id: &str) -> &'static str {
        if lang_id.starts_with("zh") {
            match self {
                Self::Agents => "助手",
                Self::Channels => "群聊",
                Self::Messages => "消息",
                Self::Files => "文件",
                Self::Routines => "定时任务",
                Self::Actions => "快捷操作",
                Self::Settings => "设置",
            }
        } else {
            self.label()
        }
    }

    pub const fn matches_tab(self, tab: GlobalSearchTab) -> bool {
        match tab {
            GlobalSearchTab::All => true,
            GlobalSearchTab::Agents => matches!(self, Self::Agents),
            GlobalSearchTab::Channels => matches!(self, Self::Channels),
            GlobalSearchTab::Messages => matches!(self, Self::Messages),
            GlobalSearchTab::Files => matches!(self, Self::Files),
            GlobalSearchTab::Routines => matches!(self, Self::Routines),
        }
    }

    pub const fn singular_kind(self) -> &'static str {
        match self {
            Self::Agents => "agent",
            Self::Channels => "channel",
            Self::Messages => "message",
            Self::Files => "file",
            Self::Routines => "routine",
            Self::Actions => "action",
            Self::Settings => "settings",
        }
    }
}

/// Single search hit rendered inside `GlobalSearch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalSearchResultItem {
    pub id: String,
    pub section: GlobalSearchSectionKind,
    pub title: String,
    pub subtitle: String,
    pub badge: Option<String>,
    pub avatar_seed: Option<String>,
    pub shortcut_hint: Option<String>,
}

/// Deterministic telemetry snapshot of `GlobalSearchPlush` gaze and idle scan timings.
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

/// State controller for `Cmd/Ctrl+K` `GlobalSearch` and its interactive `GlobalSearchPlush`.
#[derive(Debug, Clone, PartialEq)]
pub struct GlobalSearchState {
    pub open: bool,
    pub active_tab: GlobalSearchTab,
    pub query: String,
    pub debounced_query: String,
    pub last_input_ms: u64,
    pub searching: bool,
    pub caret_x: f64,
    pub selected_index: usize,
    pub results: Vec<GlobalSearchResultItem>,
    pub plush: GlobalSearchPlushState,
    pub remote_request_seq: u64,
    pub remote_stale_discarded: u64,
    pub remote_error: Option<String>,
    pub last_activated_target_id: Option<String>,
}

/// Single-source-of-truth geometry snapshot for `GlobalSearch` (`min(640px, vw - 48px)`, `top = 112px`,
/// `48px` input bar, `36px` rows/footer, `56px` empty-state plush).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlobalSearchModalLayout {
    pub width_px: f32,
    pub top_px: f32,
    pub list_max_h_px: f32,
    pub bg_rgb: u32,
    pub bg_hex: &'static str,
    pub ring_border: bool,
    pub input_height_px: f32,
    pub footer_height_px: f32,
    pub footer_hints: [&'static str; 4],
    pub row_height_px: f32,
    pub section_header_height_px: f32,
    pub row_avatar_px: f32,
    pub plush_size_px: f32,
}

pub fn compute_global_search_modal_layout(
    viewport_w: f32,
    viewport_h: f32,
    is_dark: bool,
) -> GlobalSearchModalLayout {
    let vw = if viewport_w.is_finite() && viewport_w > 0.0 {
        viewport_w
    } else {
        1440.0
    };
    let vh = if viewport_h.is_finite() && viewport_h > 0.0 {
        viewport_h
    } else {
        900.0
    };
    let width_px = 640.0_f32.min((vw - 48.0).max(0.0));
    let top_px = if vh >= 240.0 {
        112.0
    } else {
        (vh * 0.14).max(16.0)
    };
    let list_max_h_px = (vh - top_px - 120.0).clamp(180.0, 400.0);
    GlobalSearchModalLayout {
        width_px,
        top_px,
        list_max_h_px,
        bg_rgb: if is_dark { 0x1E1E1E } else { 0xFFFFFF },
        bg_hex: if is_dark { "#1e1e1e" } else { "#ffffff" },
        ring_border: true,
        input_height_px: 48.0,
        footer_height_px: 36.0,
        footer_hints: ["↑↓ Navigate", "↵ Open", "Tab Filter", "Esc Close"],
        row_height_px: GLOBAL_SEARCH_RESULT_HEIGHT_PX,
        section_header_height_px: GLOBAL_SEARCH_SECTION_HEIGHT_PX,
        row_avatar_px: 20.0,
        plush_size_px: 56.0,
    }
}

/// View-model for a single visible `GlobalSearch` row (shared by GPUI rendering & runtime inspection).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GlobalSearchRowViewModel {
    pub id: String,
    pub kind: &'static str,
    pub title: String,
    pub subtitle: String,
    pub selected: bool,
    pub kbd_enter_visible: bool,
    pub avatar_px: f32,
    pub highlighted_marks: Vec<String>,
}

impl Default for GlobalSearchState {
    fn default() -> Self {
        Self::new(false)
    }
}

impl GlobalSearchState {
    pub fn new(reduced_motion: bool) -> Self {
        Self {
            open: false,
            active_tab: GlobalSearchTab::All,
            query: String::new(),
            debounced_query: String::new(),
            last_input_ms: 0,
            searching: false,
            caret_x: 0.0,
            selected_index: 0,
            results: Vec::new(),
            plush: GlobalSearchPlushState::new(reduced_motion),
            remote_request_seq: 0,
            remote_stale_discarded: 0,
            remote_error: None,
            last_activated_target_id: None,
        }
    }

    pub fn set_reduced_motion(&mut self, reduced_motion: bool) {
        self.plush.set_reduced_motion(reduced_motion);
    }

    pub fn set_query(&mut self, query: impl Into<String>, caret_x: f64, now_ms: u64) {
        self.query = query.into();
        self.caret_x = if caret_x.is_finite() { caret_x } else { 0.0 };
        self.last_input_ms = now_ms;
        self.selected_index = 0;
        self.plush
            .update_caret(self.caret_x, 0.0, 0.0, 0.0, now_ms as f64);
    }

    pub fn set_caret_x(&mut self, caret_x: f64, now_ms: u64) {
        self.caret_x = if caret_x.is_finite() { caret_x } else { 0.0 };
        self.plush
            .update_caret(self.caret_x, 0.0, 0.0, 0.0, now_ms as f64);
    }

    pub fn set_searching(&mut self, searching: bool, now_ms: u64) {
        self.searching = searching;
        self.plush.set_searching(searching, now_ms as f64);
    }

    pub fn should_flush_debounce(&self, now_ms: u64) -> bool {
        self.query != self.debounced_query
            && now_ms.saturating_sub(self.last_input_ms) >= GLOBAL_SEARCH_DEBOUNCE_MS
    }

    pub fn flush_debounce(&mut self) {
        self.debounced_query = self.query.clone();
    }

    /// Starts a remote search request when the debounce window has elapsed (returns monotonic sequence ID).
    pub fn begin_remote_search(&mut self, now_ms: u64) -> Option<u64> {
        if !self.should_flush_debounce(now_ms) || self.query.trim().is_empty() {
            return None;
        }
        self.flush_debounce();
        self.remote_request_seq = self.remote_request_seq.saturating_add(1);
        self.remote_error = None;
        self.set_searching(true, now_ms);
        Some(self.remote_request_seq)
    }

    /// Applies remote search results only when `seq` matches the latest in-flight sequence (drops stale responses).
    pub fn apply_remote_results(
        &mut self,
        seq: u64,
        items: Vec<GlobalSearchResultItem>,
    ) -> bool {
        if seq != self.remote_request_seq {
            self.remote_stale_discarded = self.remote_stale_discarded.saturating_add(1);
            return false;
        }
        self.results = items;
        self.selected_index = 0;
        self.searching = false;
        self.remote_error = None;
        true
    }

    /// Records a remote search failure for the active request sequence.
    pub fn fail_remote_search(&mut self, seq: u64, err: impl Into<String>) -> bool {
        if seq != self.remote_request_seq {
            self.remote_stale_discarded = self.remote_stale_discarded.saturating_add(1);
            return false;
        }
        self.searching = false;
        self.remote_error = Some(err.into());
        true
    }

    /// Retries the last debounced remote search query with a new monotonic sequence ID.
    pub fn retry_remote_search(&mut self, now_ms: u64) -> u64 {
        self.remote_request_seq = self.remote_request_seq.saturating_add(1);
        self.remote_error = None;
        self.set_searching(true, now_ms);
        self.remote_request_seq
    }

    /// Activates the currently selected result, recording `last_activated_target_id` and closing the palette.
    pub fn execute_selected(&mut self) -> Option<GlobalSearchResultItem> {
        let item = self.selected_result()?.clone();
        self.last_activated_target_id = Some(item.id.clone());
        self.close_palette();
        Some(item)
    }

    /// Single source of truth for whether the `56px` `GlobalSearchPlush` empty state is shown.
    pub fn is_plush_visible(&self) -> bool {
        self.flat_filtered_results().is_empty()
    }

    /// Percentage caret gaze offsets matching upstream `app-shell.css:L423-L424` (`±7%` X, `±5%` Y).
    pub fn plush_gaze_offset_pct(&self) -> (f64, f64) {
        let m = self.plush_metrics();
        (m.gaze_x * 7.0, m.gaze_y * 5.0)
    }

    /// Builds visible row view-models (highlight marks, `20px` avatar, `↵` kbd on selected row).
    pub fn build_visible_row_view_models(&self) -> Vec<GlobalSearchRowViewModel> {
        let flat = self.flat_filtered_results();
        let active_idx = if flat.is_empty() {
            0
        } else {
            self.selected_index.min(flat.len() - 1)
        };
        flat.into_iter()
            .enumerate()
            .map(|(idx, item)| {
                let mut marks = Vec::new();
                if !self.query.trim().is_empty() {
                    let (_, hit_title, _) = split_highlight_segments(&item.title, &self.query);
                    if !hit_title.is_empty() {
                        marks.push(hit_title);
                    }
                    let (_, hit_sub, _) = split_highlight_segments(&item.subtitle, &self.query);
                    if !hit_sub.is_empty() {
                        marks.push(hit_sub);
                    }
                }
                let selected = idx == active_idx;
                GlobalSearchRowViewModel {
                    id: item.id.clone(),
                    kind: item.section.singular_kind(),
                    title: item.title.clone(),
                    subtitle: item.subtitle.clone(),
                    selected,
                    kbd_enter_visible: selected,
                    avatar_px: 20.0,
                    highlighted_marks: marks,
                }
            })
            .collect()
    }

    /// Exact `GlobalSearchPlush` telemetry (`gaze_x = (caret_x / 160).clamp(-1, 1)`, `idle_ms = 500`, `look_px = 4`).
    /// Under `reduced_motion`, gaze & idle head tilt are strictly zeroed (`C10` fix).
    pub fn plush_metrics(&self) -> GlobalSearchPlushMetrics {
        if self.plush.reduced_motion {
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

    /// Groups search results by section, enforcing `ALL_SECTION_LIMIT = 5` on `GlobalSearchTab::All`.
    pub fn filtered_sections(&self) -> Vec<(GlobalSearchSectionKind, Vec<&GlobalSearchResultItem>)> {
        let q = self.query.trim().to_ascii_lowercase();
        let limit = if self.active_tab == GlobalSearchTab::All {
            GLOBAL_SEARCH_ALL_SECTION_LIMIT
        } else {
            usize::MAX
        };
        let mut out = Vec::new();
        for section in GlobalSearchSectionKind::ALL {
            if !section.matches_tab(self.active_tab) {
                continue;
            }
            let items: Vec<&GlobalSearchResultItem> = self
                .results
                .iter()
                .filter(|item| item.section == section)
                .filter(|item| {
                    q.is_empty()
                        || item.title.to_ascii_lowercase().contains(&q)
                        || item.subtitle.to_ascii_lowercase().contains(&q)
                })
                .take(limit)
                .collect();
            if !items.is_empty() {
                out.push((section, items));
            }
        }
        out
    }

    /// Opens the floating command palette and resets filter/query/selection cleanly.
    pub fn open_palette(&mut self) {
        self.open = true;
        self.active_tab = GlobalSearchTab::All;
        self.query.clear();
        self.debounced_query.clear();
        self.caret_x = 0.0;
        self.selected_index = 0;
        self.searching = false;
    }

    /// Opens the floating command palette only if no blocking modal is currently active (`UI-F07`).
    pub fn try_open_palette(&mut self, modal_open: bool) -> bool {
        if modal_open {
            self.open = false;
            self.searching = false;
            return false;
        }
        self.open_palette();
        true
    }

    /// Maps the current `GlobalSearchTab` onto the single unified Fabushi [`PaletteScope`].
    pub const fn palette_scope(&self) -> crate::views::openbot::command_palette::PaletteScope {
        crate::views::openbot::command_palette::PaletteScope::from_global_search_tab(self.active_tab)
    }

    /// Feeds this search state's live chats, agents, channels, messages, files, and actions
    /// directly into the canonical [`CommandPaletteState`] (`All` / `Sessions` / `QuickOpen`).
    pub fn feed_into_command_palette(
        &self,
        palette: &mut crate::views::openbot::command_palette::CommandPaletteState,
    ) {
        palette.sync_from_global_search_state(self);
    }

    /// Single-palette convergence entry point: enforces the modal-blocking guard and opens ONLY
    /// the unified [`CommandPaletteState`] (feeding live chats/messages into `All`/`Sessions`).
    pub fn try_open_unified_palette(
        &mut self,
        palette: &mut crate::views::openbot::command_palette::CommandPaletteState,
        modal_open: bool,
    ) -> bool {
        if !self.try_open_palette(modal_open) {
            palette.close();
            return false;
        }
        let scope = self.palette_scope();
        palette.open(scope);
        palette.sync_global_search_items(&self.results);
        true
    }

    /// Closes the floating command palette.
    pub fn close_palette(&mut self) {
        self.open = false;
        self.searching = false;
    }

    /// Returns flattened visible results across sections respecting `ALL_SECTION_LIMIT = 5`.
    pub fn flat_filtered_results(&self) -> Vec<&GlobalSearchResultItem> {
        self.filtered_sections()
            .into_iter()
            .flat_map(|(_, items)| items)
            .collect()
    }

    /// Wraps keyboard selection (`ArrowUp`/`ArrowDown`) across visible results (`shouldFocusWrap = true`).
    pub fn move_selection(&mut self, delta: isize) {
        let len = self.flat_filtered_results().len();
        if len == 0 {
            self.selected_index = 0;
            return;
        }
        let len_i = len as isize;
        let cur = (self.selected_index.min(len - 1)) as isize;
        let next = (cur + delta.rem_euclid(len_i)).rem_euclid(len_i) as usize;
        self.selected_index = next;
    }

    /// Cycles the active filter tab forward (`Tab`) or backward (`Shift+Tab`).
    pub fn cycle_tab(&mut self, forward: bool) {
        let all = GlobalSearchTab::ALL;
        let cur = all
            .iter()
            .position(|&t| t == self.active_tab)
            .unwrap_or(0);
        let next = if forward {
            (cur + 1) % all.len()
        } else {
            (cur + all.len() - 1) % all.len()
        };
        self.active_tab = all[next];
        self.selected_index = 0;
    }

    /// Returns the currently highlighted result hit, if any.
    pub fn selected_result(&self) -> Option<&GlobalSearchResultItem> {
        let flat = self.flat_filtered_results();
        if flat.is_empty() {
            return None;
        }
        let idx = self.selected_index.min(flat.len() - 1);
        flat.get(idx).copied()
    }

    /// Returns the 1-indexed result for `Cmd/Ctrl+1..9` direct jump (`GlobalSearch.tsx`).
    pub fn result_at_shortcut_digit(&self, digit_1_to_9: usize) -> Option<&GlobalSearchResultItem> {
        if !(1..=9).contains(&digit_1_to_9) {
            return None;
        }
        let flat = self.flat_filtered_results();
        flat.get(digit_1_to_9 - 1).copied()
    }

    /// Appends typed text to `query` and updates `GlobalSearchPlush` caret tracking.
    pub fn push_query_text(&mut self, text: &str, now_ms: u64) {
        if text.is_empty() {
            return;
        }
        let mut next = self.query.clone();
        next.push_str(text);
        let caret = (next.chars().count() as f64) * 8.0;
        self.set_query(next, caret, now_ms);
    }

    /// Removes the last Unicode scalar from `query` and updates `GlobalSearchPlush` caret tracking.
    pub fn backspace_query(&mut self, now_ms: u64) {
        let mut next = self.query.clone();
        if next.pop().is_some() {
            let caret = (next.chars().count() as f64) * 8.0;
            self.set_query(next, caret, now_ms);
        }
    }

    /// Clears `query` and resets selection + caret gaze.
    pub fn clear_query(&mut self, now_ms: u64) {
        self.set_query(String::new(), 0.0, now_ms);
    }
}


pub const FIRST_AGENT_FACE_COUNT: usize = 12;
/// Eye optical scale multiplier for `FirstAgentSetup` face cards (`FACE_CHOICE_EYE_SCALE = 1.25`).
pub const FACE_CHOICE_EYE_SCALE: f64 = 1.25;
/// Exact color choice swatch count in `FirstAgentSetup` (`"A"` auto + 16 explicit swatches = `17`).
pub const FIRST_AGENT_COLOR_CHOICES_COUNT: usize = 17;
/// Exact number of momentum-draggable starter suggestions (`6`).
pub const FIRST_AGENT_SUGGESTIONS_COUNT: usize = 6;
/// Maximum allowed purpose / instruction length in `FirstAgentSetup` (`32_000`).
pub const FIRST_AGENT_PURPOSE_MAX_CHARS: usize = INPUT_LIMITS.agent_instructions_file;
/// Momentum carousel friction (`0.88`), drag threshold (`8px`), max velocity (`1.75`).
pub const SUGGESTION_MOMENTUM_FRICTION: f32 = 0.88;
pub const SUGGESTION_DRAG_THRESHOLD_PX: f32 = 8.0;
pub const SUGGESTION_MAX_VELOCITY: f32 = 1.75;

/// Canonical `FirstAgentSetup` Create-Agent Studio geometry (`first-agent-setup.css:L7-L150`).
pub const FIRST_AGENT_FORM_WIDTH_PX: f32 = 420.0;
pub const FIRST_AGENT_HEADER_HEIGHT_PX: f32 = 38.0;
pub const FIRST_AGENT_HEADER_AVATAR_PX: f32 = 18.0;
pub const FIRST_AGENT_HERO_SIZE_PX: f32 = 72.0;
pub const FIRST_AGENT_SWATCH_COLS: usize = 9;
pub const FIRST_AGENT_SWATCH_ROWS: usize = 2;
pub const FIRST_AGENT_SWATCH_SIZE_PX: f32 = 18.0;
pub const FIRST_AGENT_FACE_BTN_PX: f32 = 33.0;
pub const FIRST_AGENT_FACE_PREVIEW_PX: f32 = 24.0;
pub const FIRST_AGENT_PURPOSE_MIN_HEIGHT_PX: f32 = 64.0;
pub const FIRST_AGENT_MODEL_ROW_HEIGHT_PX: f32 = 44.0;
pub const FIRST_AGENT_CTA_MIN_WIDTH_PX: f32 = 132.0;
pub const FIRST_AGENT_REC_CARD_WIDTH_PX: f32 = 256.0;
pub const FIRST_AGENT_REC_CARD_HEIGHT_PX: f32 = 112.0;
pub const FIRST_AGENT_REC_CARD_AVATAR_PX: f32 = 42.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FirstAgentSetupMode {
    #[default]
    First,
    Additional,
}

