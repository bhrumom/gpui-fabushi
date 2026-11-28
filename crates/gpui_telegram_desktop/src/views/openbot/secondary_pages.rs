//! Secondary OpenBot workspace pages (`OB-F18`):
//! - `RoutineCalendarState` & `render_routine_calendar` (`44`-day DST-safe window, `week/month/day`, `UPCOMING_LIMIT = 6`, inline create card)
//! - `TasksPanelState` & `render_tasks_panel` (`MAX_TASKS_PER_AGENT = 50`, resizable split)
//! - `LibraryPanelState` & `render_library_panel` (`Mosaic`/`List`, `marquee_selection = true`, `StorageUsageBar`, `MachineResources`)
//! - `MarketplacePageState` & `render_marketplace_page` (3 tabs `apps/agents/skills`, breadcrumbs, `fishing` alpha fallback via M2 `MarketplaceNoMatchPlushState`)
//! - `CrmPageState` & `render_crm_page` (13 SQLite tables, `customers`/`payments` with overdue `data-late` badge, Stripe Connectors, `CrmCustomerPanel` redaction, `ReviewPanel` `crm_propose`)
//! - `UsageAndCreditsState` & `render_usage_and_credits` (provider token/cost charts, quota bars, rolling metallic price display, credits wallet)

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::f32::consts::{FRAC_PI_2, TAU};

use chrono::{Datelike, Days, Duration as ChronoDuration, NaiveDate, Utc, Weekday};
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_client::net::HermesUsageSummaryDto;
use openbot_contracts::agents::{AgentTaskOutcome, AgentTaskState};
use openbot_contracts::avatar::AvatarMood;
use openbot_contracts::crm::{
    CrmActivity, CrmCustomer, CrmOverview, CrmPayment, CrmPrivateField, CrmProposal,
};
use openbot_contracts::routines::{
    ROUTINE_MINIMUM_INTERVAL_MINUTES, is_valid_timezone, routine_once_instant,
};
use openbot_storage::HostAnalytics;
use serde::{Deserialize, Serialize};

use crate::components::bloub_avatar::{
    AgentAvatarProps, MarketplaceNoMatchPlushState, render_agent_avatar,
};
use crate::components::openbot_model_picker::render_provider_icon;
use crate::i18n::tr_str;
use crate::theme::openbot_palette::{
    OpenBotColorScheme, OpenBotPalette, file_reference_badge, file_reference_tone,
    parse_css_color_to_rgba,
};
use crate::theme::{IconName, tg_icon_rgba};

fn pal_rgba(palette: &OpenBotPalette, key: &str, fallback_hex: u32) -> Rgba {
    palette.rgba(key).unwrap_or_else(|| rgb(fallback_hex))
}

// ============================================================================
// 1. RoutineCalendar (`RoutineCalendar.tsx`)
// ============================================================================

/// Exact calendar lookahead/window span (`INPUT_LIMITS.routine_calendar_days`).
pub const WINDOW_DAYS: usize = 44;
/// Maximum upcoming runs shown in the right-hand rail.
pub const UPCOMING_LIMIT: usize = 6;
/// Minimum routine interval in minutes (`>= 3m` / `180s`).
pub const ROUTINE_MIN_INTERVAL_MINUTES: u32 = ROUTINE_MINIMUM_INTERVAL_MINUTES;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CalendarViewMode {
    Month,
    #[default]
    Week,
    Day,
}

impl CalendarViewMode {
    pub const ALL: [Self; 3] = [Self::Month, Self::Week, Self::Day];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Month => "month",
            Self::Week => "week",
            Self::Day => "day",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Month => "Month",
            Self::Week => "Week",
            Self::Day => "Day",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "month" => Ok(Self::Month),
            "week" => Ok(Self::Week),
            "day" => Ok(Self::Day),
            other => Err(format!(
                "invalid routine calendar view '{other}': expected 'month', 'week', or 'day'"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RoutineStatusPill {
    Active,
    Paused,
    Failed,
    Completed,
}

impl RoutineStatusPill {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Failed => "failed",
            Self::Completed => "completed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutineCalendarItem {
    pub id: String,
    pub name: String,
    pub agent_id: String,
    pub date_ymd: String,
    pub time_hhmm: String,
    pub timezone: String,
    pub status: RoutineStatusPill,
    pub schedule_summary: String,
    pub is_webhook: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutineCalendarDayCell {
    pub date_ymd: String,
    pub day_of_month: u32,
    pub weekday_short: &'static str,
    pub in_current_month: bool,
    pub is_anchor_day: bool,
    pub is_dst_clock_change: bool,
    pub items: Vec<RoutineCalendarItem>,
    pub overflow_count: usize,
}

/// Inline `RoutineCalendarCreateCard` draft enforcing `>= 3m` interval or HMAC webhook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutineCalendarCreateCard {
    pub open: bool,
    pub name: String,
    pub agent_id: String,
    pub instruction: String,
    pub interval_minutes: u32,
    pub is_webhook: bool,
    pub webhook_secret: String,
    pub timezone: String,
}

impl Default for RoutineCalendarCreateCard {
    fn default() -> Self {
        Self {
            open: false,
            name: String::new(),
            agent_id: String::new(),
            instruction: String::new(),
            interval_minutes: 15,
            is_webhook: false,
            webhook_secret: String::new(),
            timezone: "UTC".to_string(),
        }
    }
}

impl RoutineCalendarCreateCard {
    pub fn validate(&self) -> Result<(), String> {
        let trimmed_name = self.name.trim();
        if trimmed_name.is_empty() || trimmed_name.chars().count() > 80 {
            return Err("routine name must be between 1 and 80 characters".to_string());
        }
        if !is_valid_timezone(&self.timezone) {
            return Err(format!("invalid routine timezone '{}'", self.timezone));
        }
        if !self.is_webhook && self.interval_minutes < ROUTINE_MIN_INTERVAL_MINUTES {
            return Err(format!(
                "routine interval {}m is below the minimum {} minutes (180s)",
                self.interval_minutes, ROUTINE_MIN_INTERVAL_MINUTES
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutineCalendarState {
    pub view: CalendarViewMode,
    pub anchor_date: String,
    pub timezone: String,
    pub items: Vec<RoutineCalendarItem>,
    pub create_card: RoutineCalendarCreateCard,
    pub selected_day: Option<String>,
}

impl Default for RoutineCalendarState {
    fn default() -> Self {
        let today = Utc::now().format("%Y-%m-%d").to_string();
        Self::new(CalendarViewMode::Week, &today, "UTC")
    }
}

impl RoutineCalendarState {
    pub fn new(view: CalendarViewMode, anchor_date: &str, timezone: &str) -> Self {
        Self {
            view,
            anchor_date: anchor_date.to_string(),
            timezone: timezone.to_string(),
            items: Vec::new(),
            create_card: RoutineCalendarCreateCard {
                timezone: timezone.to_string(),
                ..RoutineCalendarCreateCard::default()
            },
            selected_day: Some(anchor_date.to_string()),
        }
    }

    pub const fn window_days(&self) -> usize {
        WINDOW_DAYS
    }

    pub const fn upcoming_limit(&self) -> usize {
        UPCOMING_LIMIT
    }

    pub const fn visible_days(&self) -> usize {
        match self.view {
            CalendarViewMode::Day => 1,
            CalendarViewMode::Week => 7,
            CalendarViewMode::Month => 42,
        }
    }

    pub const fn day_cell_limit(&self) -> usize {
        match self.view {
            CalendarViewMode::Week => 4,
            CalendarViewMode::Month => 3,
            CalendarViewMode::Day => 10,
        }
    }

    pub fn parsed_anchor(&self) -> NaiveDate {
        NaiveDate::parse_from_str(self.anchor_date.trim(), "%Y-%m-%d")
            .unwrap_or_else(|_| NaiveDate::from_ymd_opt(2026, 3, 29).expect("valid fallback date"))
    }

    /// Detects whether `date` undergoes a DST clock change (23h or 25h local day) in `timezone`.
    pub fn is_dst_clock_change_day(date: NaiveDate, timezone: &str) -> bool {
        let Some(next) = date.checked_add_days(Days::new(1)) else {
            return false;
        };
        let d0 = date.format("%Y-%m-%d").to_string();
        let d1 = next.format("%Y-%m-%d").to_string();
        match (
            routine_once_instant(&d0, "00:00", timezone),
            routine_once_instant(&d1, "00:00", timezone),
        ) {
            (Ok(t0), Ok(t1)) => (t1 - t0) != 86_400_000,
            _ => false,
        }
    }

    /// Generates the exact DST-safe 44-day calendar prefetch window using `NaiveDate` arithmetic.
    pub fn build_window_dates(&self) -> Vec<String> {
        let anchor = self.parsed_anchor();
        let start = anchor.checked_sub_days(Days::new(7)).unwrap_or(anchor);
        (0..WINDOW_DAYS as u64)
            .filter_map(|offset| start.checked_add_days(Days::new(offset)))
            .map(|d| d.format("%Y-%m-%d").to_string())
            .collect()
    }

    /// Generates the DST-safe visible grid (`Day => 1`, `Week => 7`, `Month => 42` cells).
    pub fn build_grid(&self) -> Vec<RoutineCalendarDayCell> {
        let anchor = self.parsed_anchor();
        let anchor_ymd = anchor.format("%Y-%m-%d").to_string();
        let grid_start = match self.view {
            CalendarViewMode::Day => anchor,
            CalendarViewMode::Week => {
                let back = u64::from(anchor.weekday().num_days_from_monday());
                anchor.checked_sub_days(Days::new(back)).unwrap_or(anchor)
            }
            CalendarViewMode::Month => {
                let first = NaiveDate::from_ymd_opt(anchor.year(), anchor.month(), 1)
                    .unwrap_or(anchor);
                let back = u64::from(first.weekday().num_days_from_monday());
                first.checked_sub_days(Days::new(back)).unwrap_or(first)
            }
        };
        let cell_cap = self.day_cell_limit();
        let count = self.visible_days();
        let mut cells = Vec::with_capacity(count);
        for offset in 0..count as u64 {
            let date = grid_start.checked_add_days(Days::new(offset)).unwrap_or(anchor);
            let date_ymd = date.format("%Y-%m-%d").to_string();
            let matching: Vec<RoutineCalendarItem> = self
                .items
                .iter()
                .filter(|it| it.date_ymd == date_ymd)
                .cloned()
                .collect();
            let overflow_count = matching.len().saturating_sub(cell_cap);
            let visible_items = matching.into_iter().take(cell_cap).collect();
            cells.push(RoutineCalendarDayCell {
                is_anchor_day: date_ymd == anchor_ymd,
                date_ymd,
                day_of_month: date.day(),
                weekday_short: weekday_short_name(date.weekday()),
                in_current_month: date.month() == anchor.month(),
                is_dst_clock_change: Self::is_dst_clock_change_day(date, &self.timezone),
                items: visible_items,
                overflow_count,
            });
        }
        cells
    }

    pub fn upcoming_items(&self) -> Vec<&RoutineCalendarItem> {
        let mut sorted: Vec<&RoutineCalendarItem> = self
            .items
            .iter()
            .filter(|it| it.date_ymd.as_str() >= self.anchor_date.as_str())
            .collect();
        sorted.sort_by(|a, b| a.date_ymd.cmp(&b.date_ymd).then_with(|| a.time_hhmm.cmp(&b.time_hhmm)));
        sorted.truncate(UPCOMING_LIMIT);
        sorted
    }

    pub fn probe_summary(&self) -> serde_json::Value {
        let window = self.build_window_dates();
        let grid = self.build_grid();
        let dst_days: Vec<String> = grid
            .iter()
            .filter(|c| c.is_dst_clock_change)
            .map(|c| c.date_ymd.clone())
            .collect();
        serde_json::json!({
            "window_days": window.len(),
            "view": self.view.as_str(),
            "visible_days": grid.len(),
            "day_cell_limit": self.day_cell_limit(),
            "upcoming_limit": UPCOMING_LIMIT,
            "anchor_date": self.anchor_date,
            "timezone": self.timezone,
            "dst_clock_change_days": dst_days,
        })
    }
}

fn weekday_short_name(w: Weekday) -> &'static str {
    match w {
        Weekday::Mon => "Mon",
        Weekday::Tue => "Tue",
        Weekday::Wed => "Wed",
        Weekday::Thu => "Thu",
        Weekday::Fri => "Fri",
        Weekday::Sat => "Sat",
        Weekday::Sun => "Sun",
    }
}

fn routine_pill_color(status: RoutineStatusPill, palette: &OpenBotPalette) -> Rgba {
    match status {
        RoutineStatusPill::Active => pal_rgba(palette, "--openbot-accent", 0x007cf7),
        RoutineStatusPill::Paused => pal_rgba(palette, "--openbot-warning", 0xff9412),
        RoutineStatusPill::Failed => pal_rgba(palette, "--openbot-danger", 0xfd2f3b),
        RoutineStatusPill::Completed => pal_rgba(palette, "--openbot-success", 0x31cf76),
    }
}

/// Renders the `RoutineCalendar` surface with view switcher, DST clock-change markers,
/// capped day cells, upcoming rail, and inline `RoutineCalendarCreateCard`.
pub fn render_routine_calendar(
    state: &RoutineCalendarState,
    palette: &OpenBotPalette,
    _now_sec: f64,
) -> Div {
    let bg_canvas = pal_rgba(palette, "--openbot-bg-canvas", 0x1a1a1a);
    let bg_surface = pal_rgba(palette, "--openbot-bg-surface", 0x212121);
    let bg_control = pal_rgba(palette, "--openbot-bg-control", 0x212121);
    let border = pal_rgba(palette, "--openbot-border-grouped", 0x333335);
    let text_primary = pal_rgba(palette, "--openbot-text-primary", 0xffffff);
    let text_muted = pal_rgba(palette, "--openbot-text-muted", 0x979797);
    let accent = pal_rgba(palette, "--openbot-accent", 0x007cf7);
    let warning = pal_rgba(palette, "--openbot-warning", 0xff9412);

    let cells = state.build_grid();
    let upcoming = state.upcoming_items();

    let mut mode_tabs = div().flex().items_center().gap(px(4.0)).p(px(3.0)).rounded(px(10.0)).bg(bg_control);
    for mode in CalendarViewMode::ALL {
        let active = mode == state.view;
        mode_tabs = mode_tabs.child(
            div()
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(8.0))
                .bg(if active { accent } else { bg_control })
                .text_size(px(12.0))
                .text_color(if active {
                    pal_rgba(palette, "--openbot-text-on-accent", 0xffffff)
                } else {
                    text_muted
                })
                .child(mode.label()),
        );
    }

    let mut grid_el = div().flex_1().flex().flex_wrap().gap(px(8.0)).p(px(12.0));
    for cell in &cells {
        let mut cell_box = div()
            .w(px(if state.view == CalendarViewMode::Day { 480.0 } else { 142.0 }))
            .min_h(px(if state.view == CalendarViewMode::Month { 86.0 } else { 126.0 }))
            .p(px(8.0))
            .rounded(px(12.0))
            .bg(bg_surface)
            .border_1()
            .border_color(if cell.is_anchor_day { accent } else { border })
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if cell.in_current_month { text_primary } else { text_muted })
                            .child(format!("{} {}", cell.weekday_short, cell.day_of_month)),
                    )
                    .when(cell.is_dst_clock_change, |el| {
                        el.child(
                            div()
                                .px(px(4.0))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(pal_rgba(palette, "--openbot-warning-soft", 0x3a280a))
                                .text_size(px(9.0))
                                .text_color(warning)
                                .child("DST"),
                        )
                    }),
            );
        for item in &cell.items {
            let pill_c = routine_pill_color(item.status, palette);
            cell_box = cell_box.child(
                div()
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(pill_c)
                    .text_size(px(10.0))
                    .text_color(text_primary)
                    .child(format!("{} · {}", item.time_hhmm, item.name)),
            );
        }
        if cell.overflow_count > 0 {
            cell_box = cell_box.child(
                div()
                    .text_size(px(10.0))
                    .text_color(text_muted)
                    .child(format!("+{} more", cell.overflow_count)),
            );
        }
        grid_el = grid_el.child(cell_box);
    }

    let mut upcoming_rail = div()
        .w(px(260.0))
        .p(px(12.0))
        .border_l_1()
        .border_color(border)
        .bg(bg_surface)
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(text_primary)
                .child(format!("Upcoming (max {UPCOMING_LIMIT})")),
        );
    for it in upcoming {
        let c = routine_pill_color(it.status, palette);
        upcoming_rail = upcoming_rail.child(
            div()
                .p(px(8.0))
                .rounded(px(10.0))
                .bg(bg_control)
                .border_1()
                .border_color(border)
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(div().text_size(px(12.0)).text_color(text_primary).child(it.name.clone()))
                .child(
                    div()
                        .text_size(px(10.0))
                        .text_color(c)
                        .child(format!("{} {} · {}", it.date_ymd, it.time_hhmm, it.status.as_str())),
                ),
        );
    }
    if state.create_card.open {
        upcoming_rail = upcoming_rail.child(
            div()
                .p(px(10.0))
                .rounded(px(12.0))
                .bg(bg_canvas)
                .border_1()
                .border_color(accent)
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(div().text_size(px(12.0)).font_weight(FontWeight::SEMIBOLD).text_color(text_primary).child("New Routine"))
                .child(div().text_size(px(11.0)).text_color(text_muted).child(if state.create_card.is_webhook {
                    "Trigger: Signed HMAC Webhook".to_string()
                } else {
                    format!("Cadence: every {}m (min {}m)", state.create_card.interval_minutes, ROUTINE_MIN_INTERVAL_MINUTES)
                })),
        );
    }

    div()
        .size_full()
        .flex()
        .flex_col()
        .bg(bg_canvas)
        .child(
            div()
                .h(px(48.0))
                .px(px(16.0))
                .border_b_1()
                .border_color(border)
                .bg(bg_surface)
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(tg_icon_rgba(IconName::ClockSending, 16.0, accent))
                        .child(div().text_size(px(15.0)).font_weight(FontWeight::SEMIBOLD).text_color(text_primary).child("Schedule"))
                        .child(div().text_size(px(11.0)).text_color(text_muted).child(format!("{} · {}d window", state.timezone, WINDOW_DAYS))),
                )
                .child(mode_tabs),
        )
        .child(div().flex_1().min_h(px(0.0)).flex().child(grid_el).child(upcoming_rail))
}

// ============================================================================
// 2. TasksPanel (`TasksView` / `MAX_TASKS_PER_AGENT = 50`)
// ============================================================================

/// Hard per-agent concurrent/open side-task limit (`INPUT_LIMITS.agent_tasks`).
pub const MAX_TASKS_PER_AGENT: usize = 50;
pub const TASK_PANEL_DEFAULT_WIDTH_PX: f32 = 340.0;
pub const TASK_PANEL_MIN_WIDTH_PX: f32 = 240.0;
pub const TASK_PANEL_MAX_WIDTH_PX: f32 = 640.0;

/// Validates an agent's side-task count against the hard `50`-task per-agent maximum.
pub fn validate_task_count(count: usize) -> Result<usize, String> {
    if count > MAX_TASKS_PER_AGENT {
        return Err(format!(
            "agent task count {count} exceeds maximum limit of {MAX_TASKS_PER_AGENT} tasks per agent"
        ));
    }
    Ok(count)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskPanelRow {
    pub id: String,
    pub agent_id: String,
    pub agent_name: String,
    pub title: String,
    pub state: AgentTaskState,
    pub outcome: Option<AgentTaskOutcome>,
    pub progress: Option<String>,
    pub error: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TasksPanelState {
    pub rows: Vec<TaskPanelRow>,
    pub selected_task_id: Option<String>,
    pub filter_agent_id: Option<String>,
    pub split_width_px: f32,
    pub reduced_motion: bool,
}

impl Default for TasksPanelState {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            selected_task_id: None,
            filter_agent_id: None,
            split_width_px: TASK_PANEL_DEFAULT_WIDTH_PX,
            reduced_motion: false,
        }
    }
}

impl TasksPanelState {
    pub fn set_split_width(&mut self, width_px: f32) {
        if width_px.is_finite() {
            self.split_width_px = width_px.clamp(TASK_PANEL_MIN_WIDTH_PX, TASK_PANEL_MAX_WIDTH_PX);
        }
    }

    pub fn count_for_agent(&self, agent_id: &str) -> usize {
        self.rows.iter().filter(|r| r.agent_id == agent_id).count()
    }

    pub fn add_task_row(&mut self, row: TaskPanelRow) -> Result<(), String> {
        let next = self.count_for_agent(&row.agent_id) + 1;
        validate_task_count(next)?;
        self.rows.push(row);
        Ok(())
    }

    pub fn visible_rows(&self) -> Vec<&TaskPanelRow> {
        self.rows
            .iter()
            .filter(|r| {
                self.filter_agent_id
                    .as_deref()
                    .is_none_or(|aid| r.agent_id == aid)
            })
            .collect()
    }

    pub fn probe_summary(&self, count_override: Option<usize>) -> Result<serde_json::Value, String> {
        let count = count_override.unwrap_or(self.rows.len());
        validate_task_count(count)?;
        Ok(serde_json::json!({
            "max_per_agent": MAX_TASKS_PER_AGENT,
            "count": count,
            "split_width_px": self.split_width_px,
        }))
    }
}

/// Renders the cross-agent `TasksPanel` with resizable split inspection drawer.
pub fn render_tasks_panel(
    state: &TasksPanelState,
    palette: &OpenBotPalette,
    now_sec: f64,
) -> Div {
    let bg_canvas = pal_rgba(palette, "--openbot-bg-canvas", 0x1a1a1a);
    let bg_surface = pal_rgba(palette, "--openbot-bg-surface", 0x212121);
    let border = pal_rgba(palette, "--openbot-border-grouped", 0x333335);
    let text_primary = pal_rgba(palette, "--openbot-text-primary", 0xffffff);
    let text_muted = pal_rgba(palette, "--openbot-text-muted", 0x979797);
    let accent = pal_rgba(palette, "--openbot-accent", 0x007cf7);
    let success = pal_rgba(palette, "--openbot-success", 0x31cf76);
    let danger = pal_rgba(palette, "--openbot-danger", 0xfd2f3b);
    let is_dark = palette.scheme == OpenBotColorScheme::Dark;

    let visible = state.visible_rows();
    let mut list_col = div().flex_1().p(px(12.0)).flex().flex_col().gap(px(8.0));
    for row in &visible {
        let selected = state.selected_task_id.as_deref() == Some(row.id.as_str());
        let mut av = AgentAvatarProps::new(row.agent_id.as_str()).with_size(24.0);
        av.dark_scheme = is_dark;
        av.reduced_motion = state.reduced_motion;
        av.mood = match (row.state, row.outcome) {
            (AgentTaskState::Running, _) => AvatarMood::Working,
            (_, Some(AgentTaskOutcome::Failed)) => AvatarMood::Failed,
            (_, Some(AgentTaskOutcome::Completed)) => AvatarMood::Responded,
            _ => AvatarMood::Idle,
        };
        let badge_c = match (row.state, row.outcome) {
            (AgentTaskState::Running, _) => accent,
            (_, Some(AgentTaskOutcome::Failed)) => danger,
            (_, Some(AgentTaskOutcome::Completed)) => success,
            _ => text_muted,
        };
        list_col = list_col.child(
            div()
                .p(px(10.0))
                .rounded(px(12.0))
                .bg(bg_surface)
                .border_1()
                .border_color(if selected { accent } else { border })
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(render_agent_avatar(&av, None, now_sec))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .child(div().text_size(px(13.0)).font_weight(FontWeight::MEDIUM).text_color(text_primary).child(row.title.clone()))
                                .child(div().text_size(px(11.0)).text_color(text_muted).child(format!("{} · {}", row.agent_name, row.updated_at))),
                        ),
                )
                .child(
                    div()
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(999.0))
                        .border_1()
                        .border_color(badge_c)
                        .text_size(px(10.0))
                        .text_color(badge_c)
                        .child(format!("{:?}", row.state)),
                ),
        );
    }

    let selected_row = state
        .selected_task_id
        .as_deref()
        .and_then(|id| state.rows.iter().find(|r| r.id == id));

    let detail_col = div()
        .w(px(state.split_width_px))
        .p(px(14.0))
        .border_l_1()
        .border_color(border)
        .bg(bg_surface)
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(div().text_size(px(13.0)).font_weight(FontWeight::SEMIBOLD).text_color(text_primary).child("Task Details"))
        .when_some(selected_row, |el, row| {
            el.child(div().text_size(px(12.0)).text_color(text_primary).child(row.title.clone()))
                .when_some(row.progress.as_ref(), |el2, p| {
                    el2.child(div().text_size(px(11.0)).text_color(text_muted).child(p.clone()))
                })
                .when_some(row.error.as_ref(), |el2, err| {
                    el2.child(div().text_size(px(11.0)).text_color(danger).child(err.clone()))
                })
        });

    div()
        .size_full()
        .flex()
        .flex_col()
        .bg(bg_canvas)
        .child(
            div()
                .h(px(48.0))
                .px(px(16.0))
                .border_b_1()
                .border_color(border)
                .bg(bg_surface)
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(tg_icon_rgba(IconName::BotRobot, 16.0, accent))
                        .child(div().text_size(px(15.0)).font_weight(FontWeight::SEMIBOLD).text_color(text_primary).child("Tasks")),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(text_muted)
                        .child(format!("{} tasks · cap {}/agent", visible.len(), MAX_TASKS_PER_AGENT)),
                ),
        )
        .child(div().flex_1().min_h(px(0.0)).flex().child(list_col).child(detail_col))
}

// ============================================================================
// 3. LibraryPanel (`ServerLibrary.tsx`)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LibraryViewMode {
    #[default]
    Mosaic,
    List,
}

impl LibraryViewMode {
    pub const ALL: [Self; 2] = [Self::Mosaic, Self::List];
    pub const ALL_STRS: [&'static str; 2] = ["mosaic", "list"];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mosaic => "mosaic",
            Self::List => "list",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryFolderNode {
    pub id: String,
    pub name: String,
    pub parent_id: Option<String>,
    pub item_count: usize,
    pub expanded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryFileItem {
    pub id: String,
    pub name: String,
    pub folder_id: Option<String>,
    pub mime_type: String,
    pub size_bytes: u64,
    pub modified_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageUsageMetrics {
    pub used_bytes: u64,
    pub quota_bytes: u64,
    pub agents_bytes: u64,
    pub media_bytes: u64,
    pub database_bytes: u64,
}

impl StorageUsageMetrics {
    pub fn used_ratio(&self) -> f32 {
        if self.quota_bytes == 0 {
            0.0
        } else {
            ((self.used_bytes as f64) / (self.quota_bytes as f64)).clamp(0.0, 1.0) as f32
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineResourcesMetrics {
    #[serde(default)]
    pub cpu_percent: Option<f32>,
    #[serde(default)]
    pub cpu_cores: u32,
    #[serde(default)]
    pub memory_used_bytes: u64,
    #[serde(default)]
    pub memory_total_bytes: u64,
    #[serde(default)]
    pub disk_used_bytes: u64,
    #[serde(default)]
    pub disk_total_bytes: u64,
    #[serde(default)]
    pub sampled: bool,
}

impl MachineResourcesMetrics {
    pub fn cpu_percent_or_zero(&self) -> f32 {
        self.cpu_percent.unwrap_or(0.0).clamp(0.0, 100.0)
    }

    pub fn memory_percent(&self) -> Option<f32> {
        if self.memory_total_bytes == 0 {
            None
        } else {
            Some(
                ((self.memory_used_bytes as f64 / self.memory_total_bytes as f64) * 100.0)
                    .clamp(0.0, 100.0) as f32,
            )
        }
    }

    pub fn disk_percent(&self) -> Option<f32> {
        if self.disk_total_bytes == 0 {
            None
        } else {
            Some(
                ((self.disk_used_bytes as f64 / self.disk_total_bytes as f64) * 100.0)
                    .clamp(0.0, 100.0) as f32,
            )
        }
    }

    pub fn disk_free_bytes(&self) -> u64 {
        self.disk_total_bytes.saturating_sub(self.disk_used_bytes)
    }

    pub fn format_bytes_gb(bytes: u64) -> String {
        const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
        const MIB: f64 = 1024.0 * 1024.0;
        if bytes as f64 >= GIB {
            format!("{:.1} GB", bytes as f64 / GIB)
        } else if bytes as f64 >= MIB {
            format!("{:.0} MB", bytes as f64 / MIB)
        } else {
            format!("{bytes} B")
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryMarqueeRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryPanelState {
    pub view_mode: LibraryViewMode,
    pub marquee_selection: bool,
    pub active_marquee: Option<LibraryMarqueeRect>,
    pub folders: Vec<LibraryFolderNode>,
    pub active_folder_id: Option<String>,
    pub files: Vec<LibraryFileItem>,
    pub selected_file_ids: Vec<String>,
    pub search_query: String,
    pub storage: StorageUsageMetrics,
    pub resources: MachineResourcesMetrics,
}

impl Default for LibraryPanelState {
    fn default() -> Self {
        Self {
            view_mode: LibraryViewMode::Mosaic,
            marquee_selection: true,
            active_marquee: None,
            folders: Vec::new(),
            active_folder_id: None,
            files: Vec::new(),
            selected_file_ids: Vec::new(),
            search_query: String::new(),
            storage: StorageUsageMetrics::default(),
            resources: MachineResourcesMetrics::default(),
        }
    }
}

impl LibraryPanelState {
    pub fn filtered_files(&self) -> Vec<&LibraryFileItem> {
        let q = self.search_query.trim().to_ascii_lowercase();
        self.files
            .iter()
            .filter(|f| {
                self.active_folder_id
                    .as_deref()
                    .is_none_or(|fid| f.folder_id.as_deref() == Some(fid))
                    && (q.is_empty() || f.name.to_ascii_lowercase().contains(&q))
            })
            .collect()
    }

    pub fn probe_summary(&self) -> serde_json::Value {
        serde_json::json!({
            "views": LibraryViewMode::ALL_STRS,
            "active_view": self.view_mode.as_str(),
            "marquee_selection": self.marquee_selection,
            "storage_used_ratio": self.storage.used_ratio(),
            "folder_count": self.folders.len(),
            "file_count": self.files.len(),
        })
    }
}

/// Renders the `LibraryPanel` with folder tree, `StorageUsageBar`, `MachineResources`, and `Mosaic`/`List` view.
pub fn render_library_panel(state: &LibraryPanelState, palette: &OpenBotPalette) -> Div {
    let bg_canvas = pal_rgba(palette, "--openbot-bg-canvas", 0x1a1a1a);
    let bg_surface = pal_rgba(palette, "--openbot-bg-surface", 0x212121);
    let bg_control = pal_rgba(palette, "--openbot-bg-control", 0x212121);
    let border = pal_rgba(palette, "--openbot-border-grouped", 0x333335);
    let text_primary = pal_rgba(palette, "--openbot-text-primary", 0xffffff);
    let text_muted = pal_rgba(palette, "--openbot-text-muted", 0x979797);
    let accent = pal_rgba(palette, "--openbot-accent", 0x007cf7);
    let success = pal_rgba(palette, "--openbot-success", 0x31cf76);

    let mut folder_rail = div()
        .w(px(236.0))
        .p(px(12.0))
        .border_r_1()
        .border_color(border)
        .bg(bg_surface)
        .flex()
        .flex_col()
        .justify_between()
        .gap(px(12.0));

    let mut folder_list = div().flex().flex_col().gap(px(4.0)).child(
        div()
            .text_size(px(11.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(text_muted)
            .child("FOLDERS"),
    );
    for folder in &state.folders {
        let active = state.active_folder_id.as_deref() == Some(folder.id.as_str());
        let indent = if folder.parent_id.is_some() { 14.0 } else { 0.0 };
        folder_list = folder_list.child(
            div()
                .pl(px(8.0 + indent))
                .pr(px(8.0))
                .py(px(6.0))
                .rounded(px(8.0))
                .bg(if active { accent } else { bg_control })
                .flex()
                .items_center()
                .justify_between()
                .child(div().text_size(px(12.0)).text_color(text_primary).child(folder.name.clone()))
                .child(div().text_size(px(10.0)).text_color(text_muted).child(format!("{}", folder.item_count))),
        );
    }

    let storage_pct = (state.storage.used_ratio() * 100.0).round() as u32;
    let cpu_pct = state.resources.cpu_percent_or_zero();
    let ram_pct = state.resources.memory_percent().unwrap_or(0.0);
    let disk_pct = state.resources.disk_percent().unwrap_or(0.0);

    let meters = div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .p(px(10.0))
                .rounded(px(10.0))
                .bg(bg_canvas)
                .border_1()
                .border_color(border)
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(div().text_size(px(11.0)).font_weight(FontWeight::SEMIBOLD).text_color(text_primary).child(format!("Storage · {storage_pct}%")))
                .child(
                    div()
                        .h(px(6.0))
                        .rounded(px(999.0))
                        .bg(bg_control)
                        .child(div().h_full().w(px(1.8 * (storage_pct as f32))).rounded(px(999.0)).bg(accent)),
                ),
        )
        .child(
            div()
                .p(px(10.0))
                .rounded(px(10.0))
                .bg(bg_canvas)
                .border_1()
                .border_color(border)
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(div().text_size(px(11.0)).font_weight(FontWeight::SEMIBOLD).text_color(text_primary).child("Machine Resources"))
                .child(div().text_size(px(10.0)).text_color(text_muted).child(if state.resources.sampled {
                    format!("CPU {:.0}% · RAM {:.0}% · Disk {:.0}%", cpu_pct, ram_pct, disk_pct)
                } else {
                    "Sampling host metrics…".to_string()
                }))
                .child(div().h(px(4.0)).rounded(px(999.0)).bg(bg_control).child(div().h_full().w(px(1.8 * cpu_pct)).rounded(px(999.0)).bg(success))),
        );
    folder_rail = folder_rail.child(folder_list).child(meters);

    let files = state.filtered_files();
    let mut files_area = div().relative().flex_1().p(px(14.0)).flex().gap(px(10.0));
    files_area = if state.view_mode == LibraryViewMode::Mosaic {
        files_area.flex_wrap()
    } else {
        files_area.flex_col()
    };
    for file in files {
        let selected = state.selected_file_ids.iter().any(|id| id == &file.id);
        let tone = file_reference_tone(&file.name);
        let (fg_hex, _) = tone.colors(palette.scheme);
        let tone_rgba = parse_css_color_to_rgba(fg_hex).unwrap_or(accent);
        let badge = file_reference_badge(&file.name).unwrap_or_else(|| "FILE".to_string());
        files_area = files_area.child(
            div()
                .when(state.view_mode == LibraryViewMode::Mosaic, |el| el.w(px(164.0)).h(px(110.0)).flex_col().justify_between())
                .when(state.view_mode == LibraryViewMode::List, |el| el.w_full().items_center().justify_between())
                .p(px(10.0))
                .rounded(px(12.0))
                .bg(bg_surface)
                .border_1()
                .border_color(if selected { accent } else { border })
                .flex()
                .gap(px(6.0))
                .child(div().px(px(6.0)).py(px(2.0)).rounded(px(6.0)).border_1().border_color(tone_rgba).text_size(px(10.0)).text_color(tone_rgba).child(badge))
                .child(div().text_size(px(12.0)).text_color(text_primary).child(file.name.clone()))
                .child(div().text_size(px(10.0)).text_color(text_muted).child(format!("{} B", file.size_bytes))),
        );
    }
    if let Some(m) = state.active_marquee {
        files_area = files_area.child(
            div()
                .absolute()
                .left(px(m.x))
                .top(px(m.y))
                .w(px(m.width))
                .h(px(m.height))
                .rounded(px(6.0))
                .border_1()
                .border_color(accent)
                .bg(pal_rgba(palette, "--openbot-accent-soft", 0x102a46)),
        );
    }

    div()
        .size_full()
        .flex()
        .flex_col()
        .bg(bg_canvas)
        .child(
            div()
                .h(px(48.0))
                .px(px(16.0))
                .border_b_1()
                .border_color(border)
                .bg(bg_surface)
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(tg_icon_rgba(IconName::FolderAll, 16.0, accent))
                        .child(div().text_size(px(15.0)).font_weight(FontWeight::SEMIBOLD).text_color(text_primary).child("Library")),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(div().text_size(px(11.0)).text_color(text_muted).child(format!("View: {}", state.view_mode.as_str()))),
                ),
        )
        .child(div().flex_1().min_h(px(0.0)).flex().child(folder_rail).child(files_area))
}

// ============================================================================
// 4. MarketplacePage & `fishing` Alpha Fallback (`Marketplace.tsx`)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MarketplaceTab {
    #[default]
    Apps,
    Agents,
    Skills,
}

impl MarketplaceTab {
    pub const ALL: [Self; 3] = [Self::Apps, Self::Agents, Self::Skills];
    pub const ALL_STRS: [&'static str; 3] = ["apps", "agents", "skills"];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Apps => "apps",
            Self::Agents => "agents",
            Self::Skills => "skills",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Apps => "Apps",
            Self::Agents => "Agents",
            Self::Skills => "Skills",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "apps" => Ok(Self::Apps),
            "agents" => Ok(Self::Agents),
            "skills" => Ok(Self::Skills),
            other => Err(format!(
                "invalid marketplace tab '{other}': expected 'apps', 'agents', or 'skills'"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MarketplaceSourceFilter {
    #[default]
    All,
    Verified,
    Public,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketplaceBreadcrumb {
    pub kind: String,
    pub id: String,
    pub label: String,
    pub scroll_offset_px: f32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketplaceCatalogItem {
    pub id: String,
    pub tab: MarketplaceTab,
    pub name: String,
    pub author: String,
    pub summary: String,
    pub category: String,
    pub verified: bool,
    pub installs: u64,
    pub gradient_hex: u32,
}

/// Resolves the `fishing` empty-state plush asset via M2 `MarketplaceNoMatchPlushState`:
/// returns `"fishing-still.webp"` when `reduced_motion || video_alpha_pixel >= 128`,
/// otherwise `"fishing.webm"`.
pub fn resolve_no_match_asset(video_alpha_pixel: u8, reduced_motion: bool) -> &'static str {
    let mut plush = MarketplaceNoMatchPlushState::new(reduced_motion);
    plush.on_loaded_top_left_alpha(video_alpha_pixel);
    plush.active_asset_name()
}

#[derive(Debug, Clone, PartialEq)]
pub struct MarketplacePageState {
    pub active_tab: MarketplaceTab,
    pub breadcrumbs: Vec<MarketplaceBreadcrumb>,
    pub search_query: String,
    pub source_filter: MarketplaceSourceFilter,
    pub items: Vec<MarketplaceCatalogItem>,
    pub no_match_plush: MarketplaceNoMatchPlushState,
}

impl Default for MarketplacePageState {
    fn default() -> Self {
        Self::new(false)
    }
}

impl MarketplacePageState {
    pub fn new(reduced_motion: bool) -> Self {
        let catalog = openbot_runtime::platform::marketplace::openbot_marketplace_catalog();
        let mut items = Vec::with_capacity(
            catalog.connectors.len()
                + catalog.plugins.len()
                + catalog.agents.len()
                + catalog.skills.len(),
        );
        let parse_hex = |raw: &str, fallback: u32| -> u32 {
            u32::from_str_radix(raw.trim().trim_start_matches('#'), 16).unwrap_or(fallback)
        };
        for conn in &catalog.connectors {
            items.push(MarketplaceCatalogItem {
                id: format!("connector:{}", conn.connector_id),
                tab: MarketplaceTab::Apps,
                name: conn.name.clone(),
                author: "OpenBot".into(),
                summary: conn.tagline.clone(),
                category: conn.category.clone(),
                verified: true,
                installs: conn.installs,
                gradient_hex: parse_hex(&conn.brand_hex, 0x007cf7),
            });
        }
        for plug in &catalog.plugins {
            items.push(MarketplaceCatalogItem {
                id: format!("plugin:{}", plug.slug),
                tab: MarketplaceTab::Apps,
                name: plug.name.clone(),
                author: if plug.creator_name.is_empty() {
                    "OpenBot".into()
                } else {
                    plug.creator_name.clone()
                },
                summary: plug.tagline.clone(),
                category: plug.category.clone(),
                verified: true,
                installs: plug.installs,
                gradient_hex: parse_hex(&plug.brand_hex, 0x007cf7),
            });
        }
        for agent in &catalog.agents {
            items.push(MarketplaceCatalogItem {
                id: format!("agent:{}", agent.slug),
                tab: MarketplaceTab::Agents,
                name: agent.name.clone(),
                author: if agent.creator_name.is_empty() {
                    "OpenBot".into()
                } else {
                    agent.creator_name.clone()
                },
                summary: agent.title.clone(),
                category: agent.category.clone(),
                verified: agent.verified,
                installs: agent.installs,
                gradient_hex: 0xd6adf2,
            });
        }
        for skill in &catalog.skills {
            items.push(MarketplaceCatalogItem {
                id: format!("skill:{}", skill.slug),
                tab: MarketplaceTab::Skills,
                name: skill.name.clone(),
                author: if skill.creator_name.is_empty() {
                    "OpenBot".into()
                } else {
                    skill.creator_name.clone()
                },
                summary: skill.description.clone(),
                category: skill.category.clone(),
                verified: skill.verified,
                installs: skill.installs,
                gradient_hex: 0x31cf76,
            });
        }
        Self {
            active_tab: MarketplaceTab::Apps,
            breadcrumbs: vec![MarketplaceBreadcrumb {
                kind: "browse".to_string(),
                id: "root".to_string(),
                label: "Marketplace".to_string(),
                scroll_offset_px: 0.0,
            }],
            search_query: String::new(),
            source_filter: MarketplaceSourceFilter::All,
            items,
            no_match_plush: MarketplaceNoMatchPlushState::new(reduced_motion),
        }
    }

    pub fn push_breadcrumb(&mut self, kind: &str, id: &str, label: &str, scroll_offset_px: f32) {
        self.breadcrumbs.push(MarketplaceBreadcrumb {
            kind: kind.to_string(),
            id: id.to_string(),
            label: label.to_string(),
            scroll_offset_px,
        });
    }

    pub fn pop_breadcrumb(&mut self) -> Option<MarketplaceBreadcrumb> {
        if self.breadcrumbs.len() > 1 {
            self.breadcrumbs.pop()
        } else {
            None
        }
    }

    pub fn apply_alpha_probe(&mut self, video_alpha_pixel: u8, reduced_motion: bool) -> &'static str {
        self.no_match_plush.set_reduced_motion(reduced_motion);
        self.no_match_plush.on_loaded_top_left_alpha(video_alpha_pixel);
        self.no_match_plush.active_asset_name()
    }

    pub fn filtered_items(&self) -> Vec<&MarketplaceCatalogItem> {
        let q = self.search_query.trim().to_ascii_lowercase();
        self.items
            .iter()
            .filter(|item| {
                item.tab == self.active_tab
                    && match self.source_filter {
                        MarketplaceSourceFilter::All => true,
                        MarketplaceSourceFilter::Verified => item.verified,
                        MarketplaceSourceFilter::Public => !item.verified,
                    }
                    && (q.is_empty()
                        || item.name.to_ascii_lowercase().contains(&q)
                        || item.summary.to_ascii_lowercase().contains(&q)
                        || item.category.to_ascii_lowercase().contains(&q))
            })
            .collect()
    }

    pub fn probe_summary(&self, video_alpha_pixel: u8, reduced_motion: bool) -> serde_json::Value {
        let no_match_asset = resolve_no_match_asset(video_alpha_pixel, reduced_motion);
        serde_json::json!({
            "tabs": MarketplaceTab::ALL_STRS,
            "active_tab": self.active_tab.as_str(),
            "query": self.search_query,
            "match_count": self.filtered_items().len(),
            "no_match_asset": no_match_asset,
        })
    }
}

/// Renders the 3-tab `MarketplacePage` with breadcrumbs, verified/public filters, and M2 `fishing` no-match plush.
pub fn render_marketplace_page(state: &MarketplacePageState, palette: &OpenBotPalette) -> Div {
    let bg_canvas = pal_rgba(palette, "--openbot-bg-canvas", 0x1a1a1a);
    let bg_surface = pal_rgba(palette, "--openbot-bg-surface", 0x212121);
    let bg_control = pal_rgba(palette, "--openbot-bg-control", 0x212121);
    let border = pal_rgba(palette, "--openbot-border-grouped", 0x333335);
    let text_primary = pal_rgba(palette, "--openbot-text-primary", 0xffffff);
    let text_muted = pal_rgba(palette, "--openbot-text-muted", 0x979797);
    let accent = pal_rgba(palette, "--openbot-accent", 0x007cf7);

    let mut tabs_row = div().flex().items_center().gap(px(4.0)).p(px(3.0)).rounded(px(10.0)).bg(bg_control);
    for tab in MarketplaceTab::ALL {
        let active = tab == state.active_tab;
        tabs_row = tabs_row.child(
            div()
                .px(px(12.0))
                .py(px(4.0))
                .rounded(px(8.0))
                .bg(if active { accent } else { bg_control })
                .text_size(px(12.0))
                .text_color(if active {
                    pal_rgba(palette, "--openbot-text-on-accent", 0xffffff)
                } else {
                    text_muted
                })
                .child(tab.label()),
        );
    }

    let crumb_text = state
        .breadcrumbs
        .iter()
        .map(|b| b.label.as_str())
        .collect::<Vec<_>>()
        .join(" / ");

    let matches = state.filtered_items();
    let body = if matches.is_empty() {
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.0))
            .child(state.no_match_plush.render_element(160.0))
            .child(div().text_size(px(14.0)).font_weight(FontWeight::SEMIBOLD).text_color(text_primary).child("No matches found"))
            .child(div().text_size(px(11.0)).text_color(text_muted).child(format!("Asset: {}", state.no_match_plush.active_asset_name())))
    } else {
        let mut grid = div().flex_1().p(px(16.0)).flex().flex_wrap().gap(px(12.0));
        for item in matches {
            grid = grid.child(
                div()
                    .w(px(240.0))
                    .rounded(px(14.0))
                    .bg(bg_surface)
                    .border_1()
                    .border_color(border)
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(div().h(px(6.0)).w_full().bg(rgb(item.gradient_hex)))
                    .child(
                        div()
                            .p(px(12.0))
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(div().text_size(px(13.0)).font_weight(FontWeight::SEMIBOLD).text_color(text_primary).child(item.name.clone()))
                                    .when(item.verified, |el| el.child(tg_icon_rgba(IconName::Verified, 14.0, accent))),
                            )
                            .child(div().text_size(px(11.0)).text_color(text_muted).child(item.summary.clone()))
                            .child(div().text_size(px(10.0)).text_color(text_muted).child(format!("{} · {} installs", item.author, item.installs))),
                    ),
            );
        }
        grid
    };

    div()
        .size_full()
        .flex()
        .flex_col()
        .bg(bg_canvas)
        .child(
            div()
                .h(px(48.0))
                .px(px(16.0))
                .border_b_1()
                .border_color(border)
                .bg(bg_surface)
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(tg_icon_rgba(IconName::PremiumStar, 16.0, accent))
                        .child(div().text_size(px(14.0)).font_weight(FontWeight::SEMIBOLD).text_color(text_primary).child(crumb_text)),
                )
                .child(tabs_row),
        )
        .child(body)
}

// ============================================================================
// 5. CrmPage (13 SQLite Tables + `crm_propose` ReviewPanel) (`CrmView.tsx`)
// ============================================================================

/// Exact number of backing SQLite CRM tables.
pub const CRM_TABLES_COUNT: usize = 13;

/// All 13 canonical SQLite CRM tables (`features_and_data_spec.md §6.2`).
pub const CRM_SQLITE_TABLES: [&str; CRM_TABLES_COUNT] = [
    "crm_customers",
    "crm_statuses",
    "crm_tags",
    "crm_customer_tags",
    "crm_plans",
    "crm_payments",
    "crm_activity",
    "crm_proposals",
    "crm_sources",
    "crm_source_ignored",
    "crm_private_fields",
    "crm_agent_access",
    "crm_counters",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CrmPageTab {
    #[default]
    Customers,
    Payments,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CrmDrawerMode {
    #[default]
    Closed,
    CustomerDetail(String),
    ReviewQueue,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrmPageState {
    pub active_tab: CrmPageTab,
    pub drawer: CrmDrawerMode,
    pub search_query: String,
    pub connectors_modal_open: bool,
    pub today_ymd: String,
    pub overview: CrmOverview,
    pub customers: Vec<CrmCustomer>,
    pub payments: Vec<CrmPayment>,
    pub activities: Vec<CrmActivity>,
}

impl Default for CrmPageState {
    fn default() -> Self {
        Self {
            active_tab: CrmPageTab::Customers,
            drawer: CrmDrawerMode::Closed,
            search_query: String::new(),
            connectors_modal_open: false,
            today_ymd: Utc::now().format("%Y-%m-%d").to_string(),
            overview: CrmOverview {
                statuses: Vec::new(),
                tags: Vec::new(),
                private_fields: Vec::new(),
                agent_ids: Vec::new(),
                proposals: Vec::new(),
                sources: Vec::new(),
            },
            customers: Vec::new(),
            payments: Vec::new(),
            activities: Vec::new(),
        }
    }
}

impl CrmPageState {
    pub fn overdue_payments_count(&self) -> usize {
        self.payments
            .iter()
            .filter(|p| p.paid_at.is_none() && p.due_on.as_str() < self.today_ymd.as_str())
            .count()
    }

    pub fn pending_proposals_count(&self) -> usize {
        self.overview.proposals.len()
    }

    pub fn is_field_private(&self, field: CrmPrivateField) -> bool {
        self.overview.private_fields.contains(&field)
    }

    pub fn redacted_field_display(&self, field: CrmPrivateField, raw: &str) -> String {
        if self.is_field_private(field) && !raw.is_empty() {
            "•••••• (private)".to_string()
        } else {
            raw.to_string()
        }
    }

    pub fn approve_proposal(&mut self, proposal_id: &str) -> Option<CrmProposal> {
        let idx = self.overview.proposals.iter().position(|p| p.id == proposal_id)?;
        Some(self.overview.proposals.remove(idx))
    }

    pub fn reject_proposal(&mut self, proposal_id: &str) -> Option<CrmProposal> {
        let idx = self.overview.proposals.iter().position(|p| p.id == proposal_id)?;
        Some(self.overview.proposals.remove(idx))
    }

    pub fn open_customer_drawer(&mut self, customer_id: impl Into<String>) {
        self.drawer = CrmDrawerMode::CustomerDetail(customer_id.into());
    }

    pub fn open_review_drawer(&mut self) {
        self.drawer = CrmDrawerMode::ReviewQueue;
    }

    pub fn close_drawer(&mut self) {
        self.drawer = CrmDrawerMode::Closed;
    }

    pub fn probe_summary(&self) -> serde_json::Value {
        serde_json::json!({
            "tables_count": CRM_TABLES_COUNT,
            "tables": CRM_SQLITE_TABLES,
            "overdue_payments": self.overdue_payments_count(),
            "pending_proposals": self.pending_proposals_count(),
            "connectors_modal_open": self.connectors_modal_open,
        })
    }
}

/// Renders `CrmPage` with `Customers`/`Payments` SlidingTabs (`data-late` overdue badge),
/// Stripe Connectors dialog, `CrmCustomerPanel` (with private-field redaction), and `ReviewPanel`.
pub fn render_crm_page(state: &CrmPageState, palette: &OpenBotPalette) -> Div {
    let bg_canvas = pal_rgba(palette, "--openbot-bg-canvas", 0x1a1a1a);
    let bg_surface = pal_rgba(palette, "--openbot-bg-surface", 0x212121);
    let bg_control = pal_rgba(palette, "--openbot-bg-control", 0x212121);
    let border = pal_rgba(palette, "--openbot-border-grouped", 0x333335);
    let text_primary = pal_rgba(palette, "--openbot-text-primary", 0xffffff);
    let text_muted = pal_rgba(palette, "--openbot-text-muted", 0x979797);
    let accent = pal_rgba(palette, "--openbot-accent", 0x007cf7);
    let danger = pal_rgba(palette, "--openbot-danger", 0xfd2f3b);
    let success = pal_rgba(palette, "--openbot-success", 0x31cf76);

    let overdue = state.overdue_payments_count();
    let pending = state.pending_proposals_count();

    let tabs = div()
        .flex()
        .items_center()
        .gap(px(4.0))
        .p(px(3.0))
        .rounded(px(10.0))
        .bg(bg_control)
        .child(
            div()
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(8.0))
                .bg(if state.active_tab == CrmPageTab::Customers { accent } else { bg_control })
                .text_size(px(12.0))
                .text_color(text_primary)
                .child(format!("Customers ({})", state.customers.len())),
        )
        .child(
            div()
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(8.0))
                .bg(if state.active_tab == CrmPageTab::Payments { accent } else { bg_control })
                .flex()
                .items_center()
                .gap(px(5.0))
                .child(div().text_size(px(12.0)).text_color(text_primary).child("Payments"))
                .when(overdue > 0, |el| {
                    el.child(
                        div()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(999.0))
                            .bg(danger)
                            .text_size(px(10.0))
                            .text_color(rgb(0xffffff))
                            .child(format!("{overdue} late")),
                    )
                }),
        );

    let mut table_body = div().flex_1().p(px(14.0)).flex().flex_col().gap(px(8.0));
    match state.active_tab {
        CrmPageTab::Customers => {
            for cust in &state.customers {
                let email = state.redacted_field_display(CrmPrivateField::ContactEmail, &cust.contact_email);
                table_body = table_body.child(
                    div()
                        .p(px(10.0))
                        .rounded(px(12.0))
                        .bg(bg_surface)
                        .border_1()
                        .border_color(border)
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .child(div().text_size(px(13.0)).font_weight(FontWeight::MEDIUM).text_color(text_primary).child(cust.name.clone()))
                                .child(div().text_size(px(11.0)).text_color(text_muted).child(format!("{email} · {}", cust.status_id))),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(if cust.late_minor > 0 { danger } else { success })
                                .child(format!("{} {:.2} paid", cust.currency, (cust.paid_minor as f64) / 100.0)),
                        ),
                );
            }
        }
        CrmPageTab::Payments => {
            for pay in &state.payments {
                let is_late = pay.paid_at.is_none() && pay.due_on.as_str() < state.today_ymd.as_str();
                table_body = table_body.child(
                    div()
                        .p(px(10.0))
                        .rounded(px(12.0))
                        .bg(bg_surface)
                        .border_1()
                        .border_color(if is_late { danger } else { border })
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .child(div().text_size(px(13.0)).text_color(text_primary).child(pay.label.clone()))
                                .child(div().text_size(px(11.0)).text_color(text_muted).child(format!("Due {}", pay.due_on))),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if is_late { danger } else { text_primary })
                                .child(format!("{} {:.2}", pay.currency, (pay.amount_minor as f64) / 100.0)),
                        ),
                );
            }
        }
    }

    let drawer_el = match &state.drawer {
        CrmDrawerMode::Closed => None,
        CrmDrawerMode::CustomerDetail(cid) => {
            let customer = state.customers.iter().find(|c| &c.id == cid);
            let mut panel = div()
                .w(px(320.0))
                .p(px(14.0))
                .border_l_1()
                .border_color(border)
                .bg(bg_surface)
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(div().text_size(px(14.0)).font_weight(FontWeight::SEMIBOLD).text_color(text_primary).child("Customer Profile"));
            if let Some(c) = customer {
                panel = panel
                    .child(div().text_size(px(13.0)).text_color(text_primary).child(c.name.clone()))
                    .child(div().text_size(px(11.0)).text_color(text_muted).child(format!("Email: {}", state.redacted_field_display(CrmPrivateField::ContactEmail, &c.contact_email))))
                    .child(div().text_size(px(11.0)).text_color(text_muted).child(format!("Phone: {}", state.redacted_field_display(CrmPrivateField::Phone, &c.phone))))
                    .child(div().text_size(px(11.0)).text_color(text_muted).child(format!("Private fields locked: {}", state.overview.private_fields.len())));
            }
            Some(panel)
        }
        CrmDrawerMode::ReviewQueue => {
            let mut panel = div()
                .w(px(340.0))
                .p(px(14.0))
                .border_l_1()
                .border_color(border)
                .bg(bg_surface)
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(div().text_size(px(14.0)).font_weight(FontWeight::SEMIBOLD).text_color(text_primary).child(format!("Review Queue (crm_propose · {pending})")));
            for prop in &state.overview.proposals {
                panel = panel.child(
                    div()
                        .p(px(10.0))
                        .rounded(px(10.0))
                        .bg(bg_control)
                        .border_1()
                        .border_color(border)
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(div().text_size(px(12.0)).text_color(text_primary).child(prop.reason.clone()))
                        .child(div().text_size(px(10.0)).text_color(text_muted).child(format!("Proposed by {} · {}", prop.agent_id, prop.created_at)))
                        .child(
                            div()
                                .flex()
                                .gap(px(6.0))
                                .child(div().px(px(8.0)).py(px(3.0)).rounded(px(6.0)).bg(success).text_size(px(11.0)).text_color(rgb(0x141414)).child("Approve"))
                                .child(div().px(px(8.0)).py(px(3.0)).rounded(px(6.0)).bg(danger).text_size(px(11.0)).text_color(rgb(0xffffff)).child("Reject")),
                        ),
                );
            }
            Some(panel)
        }
    };

    div()
        .relative()
        .size_full()
        .flex()
        .flex_col()
        .bg(bg_canvas)
        .child(
            div()
                .h(px(48.0))
                .px(px(16.0))
                .border_b_1()
                .border_color(border)
                .bg(bg_surface)
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .child(tg_icon_rgba(IconName::ContactsUsers, 16.0, accent))
                        .child(div().text_size(px(15.0)).font_weight(FontWeight::SEMIBOLD).text_color(text_primary).child(format!("CRM · {CRM_TABLES_COUNT} tables")))
                        .child(tabs),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(div().px(px(8.0)).py(px(4.0)).rounded(px(8.0)).bg(bg_control).border_1().border_color(border).text_size(px(11.0)).text_color(text_primary).child(format!("Connectors ({})", state.overview.sources.len())))
                        .child(div().px(px(8.0)).py(px(4.0)).rounded(px(8.0)).bg(if pending > 0 { accent } else { bg_control }).text_size(px(11.0)).text_color(text_primary).child(format!("Review ({pending})"))),
                ),
        )
        .child(div().flex_1().min_h(px(0.0)).flex().child(table_body).when_some(drawer_el, |el, d| el.child(d)))
        .when(state.connectors_modal_open, |el| {
            el.child(
                div()
                    .absolute()
                    .right(px(20.0))
                    .top(px(58.0))
                    .w(px(300.0))
                    .p(px(14.0))
                    .rounded(px(16.0))
                    .bg(bg_surface)
                    .border_1()
                    .border_color(accent)
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(div().text_size(px(13.0)).font_weight(FontWeight::SEMIBOLD).text_color(text_primary).child("Stripe Connectors"))
                    .child(div().text_size(px(11.0)).text_color(text_muted).child("Restricted read-only rk_* API keys only (sk_* rejected).")),
            )
        })
}

// ============================================================================
// 6. Usage & Credits (`Usage` / `Credits` / `rolling-price.tsx`)
// ============================================================================

/// Provider chart accent colors (`packages/brand/src/tokens*.css`).
pub const PROVIDER_COLOR_CODEX: u32 = 0xd6adf2;
pub const PROVIDER_COLOR_CLAUDE: u32 = 0xd97757;
pub const PROVIDER_COLOR_GROK: u32 = 0x6bc7d9;

/// Resolves a deterministic visual accent color for any real AI provider ID.
#[allow(dead_code)]
pub fn provider_usage_accent_hex(provider_id: &str) -> u32 {
    match provider_id.trim().to_ascii_lowercase().as_str() {
        "codex" | "openai" | "openai_responses" => PROVIDER_COLOR_CODEX,
        "claude" | "anthropic" => PROVIDER_COLOR_CLAUDE,
        "grok" | "xai" => PROVIDER_COLOR_GROK,
        "gemini" | "google" | "antigravity" => 0x42a0ff,
        "deepseek" => 0x4f7bff,
        "openrouter" => 0x7c6ff7,
        "qwen" | "dashscope" => 0x7259f0,
        "kimi" | "moonshot" => 0x31cf76,
        "glm" | "zhipu" => 0x3ba6ff,
        "minimax" => 0xf06b8e,
        "mistral" => 0xf08a24,
        "local" | "local_hermes" | "ollama" | "lmstudio" => 0x8c96a4,
        other => {
            const FALLBACKS: [u32; 6] = [
                0x42a0ff, 0x31cf76, 0xf08a24, 0xd6adf2, 0x6bc7d9, 0xd97757,
            ];
            let hash = other
                .bytes()
                .fold(0usize, |acc, b| acc.wrapping_mul(31).wrapping_add(b as usize));
            FALLBACKS[hash % FALLBACKS.len()]
        }
    }
}

fn canonicalize_openbot_provider(raw: &str) -> (String, String) {
    let p = raw.trim().to_ascii_lowercase();
    let base = p.split(':').next().unwrap_or(p.as_str());
    match base {
        "codex" | "magpie_codex" | "openai" | "openai_responses" | "chatgpt" => {
            ("codex".into(), "ChatGPT".into())
        }
        "claude" | "claude_code" | "anthropic" => ("claude".into(), "Claude".into()),
        "grok" | "xai" => ("grok".into(), "Grok".into()),
        "gemini" | "magpie_gemini" | "google" | "google_vertex" | "antigravity" => {
            ("antigravity".into(), "Gemini".into())
        }
        "opencode" => ("opencode".into(), "OpenCode".into()),
        "cursor" => ("cursor".into(), "Cursor".into()),
        "cline" => ("cline".into(), "Cline".into()),
        "deepseek" => ("deepseek".into(), "DeepSeek".into()),
        "openrouter" => ("openrouter".into(), "OpenRouter".into()),
        "qwen" | "dashscope" => ("qwen".into(), "Qwen".into()),
        "kimi" | "moonshot" => ("kimi".into(), "Kimi".into()),
        "glm" | "zhipu" => ("glm".into(), "GLM".into()),
        "minimax" => ("minimax".into(), "MiniMax".into()),
        "mistral" => ("mistral".into(), "Mistral".into()),
        "copilot" | "github_copilot" => ("copilot".into(), "GitHub Copilot".into()),
        "devin" => ("devin".into(), "Devin".into()),
        "pi" => ("pi".into(), "Pi".into()),
        "muse" => ("muse".into(), "Muse".into()),
        "hermes" => ("hermes".into(), "Hermes".into()),
        "local" | "local_hermes" | "ollama" | "lmstudio" => ("local".into(), "Local".into()),
        "" => ("other".into(), "Other".into()),
        other => {
            let mut chars = other.chars();
            let display = match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => "Other".into(),
            };
            (other.to_string(), display)
        }
    }
}

fn openbot_series_color_hex(provider_id: &str, dark_scheme: bool, extra_idx: usize) -> u32 {
    match provider_id {
        "codex" => if dark_scheme { 0xD6ADF2 } else { 0x8E4FC0 },
        "claude" => 0xD97757,
        "grok" => if dark_scheme { 0x6BC7D9 } else { 0x16849B },
        _ => {
            const EXTRAS: [u32; 4] = [0xD55181, 0x199E70, 0xC98500, 0x3987E5];
            EXTRAS[extra_idx % EXTRAS.len()]
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UsageMetricMode {
    #[default]
    Cost,
    Tokens,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UsageBreakdownTab {
    Models,
    #[default]
    Agents,
    Dates,
    Skills,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageModelRow {
    pub provider_id: String,
    pub display_provider: String,
    pub model: String,
    pub cost_usd: f64,
    pub analytics_tokens: u64,
    pub processed_tokens: u64,
    pub cached_tokens: u64,
    pub uncached_input_tokens: u64,
    pub cache_creation_tokens: u64,
    pub output_tokens: u64,
    pub turns: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAgentRow {
    pub agent_id: String,
    pub agent_name: String,
    pub sessions_count: u64,
    pub cost_usd: f64,
    pub analytics_tokens: u64,
    pub processed_tokens: u64,
    pub turns: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageDailyRow {
    pub date: String,
    pub cost_usd: f64,
    pub analytics_tokens: u64,
    pub processed_tokens: u64,
    pub cached_tokens: u64,
    pub uncached_input_tokens: u64,
    pub cache_creation_tokens: u64,
    pub output_tokens: u64,
    pub turns: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageSkillRow {
    pub skill_name: String,
    pub loads: u64,
    pub cost_usd: f64,
    pub analytics_tokens: u64,
    pub agents_count: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderUsageSeries {
    pub provider_id: String,
    pub display_name: String,
    pub accent_hex: u32,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub cost_usd: f64,
    pub quota_used_ratio: f32,
    pub daily_bars: Vec<f32>,
    #[serde(default)]
    pub turns: u64,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub has_explicit_quota: bool,
    #[serde(default)]
    pub cache_creation_tokens: u64,
    #[serde(default)]
    pub analytics_tokens: u64,
    #[serde(default)]
    pub daily_cost_usd: Vec<f64>,
    #[serde(default)]
    pub daily_analytics_tokens: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreditLedgerEntry {
    pub id: String,
    pub label: String,
    pub delta_credits: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsageAndCreditsUiAction {
    SelectRangeDays(u32),
    SelectMetricMode(UsageMetricMode),
    SelectAgentFilter(Option<String>),
    SelectBreakdownTab(UsageBreakdownTab),
    ToggleMachinePopover,
    ToggleAboutEstimates,
    Refresh,
    BuyCredits,
    MoveCredits,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAndCreditsState {
    pub series: Vec<ProviderUsageSeries>,
    pub wallet_balance_credits: i64,
    pub pending_hold_credits: i64,
    pub selected_range_days: u32,
    pub ledger: Vec<CreditLedgerEntry>,
    #[serde(default)]
    pub date_labels: Vec<String>,
    #[serde(default)]
    pub wallet_ton_balance: f64,
    #[serde(default)]
    pub total_turns: u64,
    #[serde(default)]
    pub is_loading: bool,
    #[serde(default)]
    pub has_synced: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_error: Option<String>,
    // 1:1 OpenBot Usage fields
    #[serde(default)]
    pub metric_mode: UsageMetricMode,
    #[serde(default)]
    pub breakdown_tab: UsageBreakdownTab,
    #[serde(default)]
    pub selected_agent_id: Option<String>,
    #[serde(default)]
    pub sessions_count: u64,
    #[serde(default)]
    pub user_messages: u64,
    #[serde(default)]
    pub assistant_messages: u64,
    #[serde(default)]
    pub cache_creation_tokens: u64,
    #[serde(default)]
    pub by_model: Vec<UsageModelRow>,
    #[serde(default)]
    pub by_agent: Vec<UsageAgentRow>,
    #[serde(default)]
    pub daily_rows: Vec<UsageDailyRow>,
    #[serde(default)]
    pub by_skill: Vec<UsageSkillRow>,
    #[serde(default)]
    pub collection_started_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub machine: MachineResourcesMetrics,
    #[serde(default)]
    pub machine_popover_open: bool,
    #[serde(default)]
    pub about_estimates_open: bool,
}

impl Default for UsageAndCreditsState {
    fn default() -> Self {
        Self {
            series: Vec::new(),
            wallet_balance_credits: 0,
            pending_hold_credits: 0,
            selected_range_days: 30,
            ledger: Vec::new(),
            date_labels: Self::utc_date_window(30),
            wallet_ton_balance: 0.0,
            total_turns: 0,
            is_loading: false,
            has_synced: false,
            sync_error: None,
            metric_mode: UsageMetricMode::Cost,
            breakdown_tab: UsageBreakdownTab::Agents,
            selected_agent_id: None,
            sessions_count: 0,
            user_messages: 0,
            assistant_messages: 0,
            cache_creation_tokens: 0,
            by_model: Vec::new(),
            by_agent: Vec::new(),
            daily_rows: Vec::new(),
            by_skill: Vec::new(),
            collection_started_at: None,
            updated_at: None,
            machine: MachineResourcesMetrics::default(),
            machine_popover_open: false,
            about_estimates_open: false,
        }
    }
}

impl UsageAndCreditsState {
    /// Returns the last `range_days` UTC calendar dates (`YYYY-MM-DD`) ending today inclusive.
    pub fn utc_date_window(range_days: u32) -> Vec<String> {
        let days = range_days.clamp(1, 365);
        let today = Utc::now().date_naive();
        (0..days)
            .rev()
            .map(|offset| {
                (today - ChronoDuration::days(i64::from(offset)))
                    .format("%Y-%m-%d")
                    .to_string()
            })
            .collect()
    }

    /// Total processed tokens including cache reads (`input + output`).
    pub fn total_tokens(&self) -> u64 {
        self.series
            .iter()
            .map(|s| s.input_tokens.saturating_add(s.output_tokens))
            .fold(0u64, u64::saturating_add)
    }

    /// OpenBot's headline `analyticsTokens` (`max(0, processedTokens - cachedInput)` — excludes cache reads).
    pub fn total_analytics_tokens(&self) -> u64 {
        self.total_tokens().saturating_sub(self.total_cached_tokens())
    }

    pub fn total_cached_tokens(&self) -> u64 {
        self.series
            .iter()
            .map(|s| s.cached_tokens)
            .fold(0u64, u64::saturating_add)
    }

    pub fn total_cache_creation_tokens(&self) -> u64 {
        let from_series: u64 = self
            .series
            .iter()
            .map(|s| s.cache_creation_tokens)
            .fold(0u64, u64::saturating_add);
        from_series.max(self.cache_creation_tokens)
    }

    pub fn total_output_tokens(&self) -> u64 {
        self.series
            .iter()
            .map(|s| s.output_tokens)
            .fold(0u64, u64::saturating_add)
    }

    pub fn total_uncached_input_tokens(&self) -> u64 {
        let total_in: u64 = self
            .series
            .iter()
            .map(|s| s.input_tokens)
            .fold(0u64, u64::saturating_add);
        total_in
            .saturating_sub(self.total_cached_tokens())
            .saturating_sub(self.total_cache_creation_tokens())
    }

    pub fn total_cost_usd(&self) -> f64 {
        self.series
            .iter()
            .map(|s| {
                if s.cost_usd.is_finite() {
                    s.cost_usd.max(0.0)
                } else {
                    0.0
                }
            })
            .sum()
    }

    /// Formats a USD figure into individual rolling-drum characters (kept for backward compatibility).
    pub fn format_rolling_price_digits(usd: f64) -> Vec<char> {
        let safe = if usd.is_finite() { usd.max(0.0) } else { 0.0 };
        format!("${:.2}", safe).chars().collect()
    }

    /// Formats a real USD cost without hiding small positive sub-cent API spend.
    pub fn format_cost_usd(usd: f64) -> String {
        let safe = if usd.is_finite() { usd.max(0.0) } else { 0.0 };
        if safe > 0.0 && safe < 0.01 {
            format!("${:.4}", safe)
        } else {
            format!("${:.2}", safe)
        }
    }

    /// OpenBot localized USD formatting (`US$0.43` in zh-CN, `$0.43` in en).
    pub fn format_usd_openbot(usd: f64, is_zh: bool) -> String {
        let safe = if usd.is_finite() { usd.max(0.0) } else { 0.0 };
        let prefix = if is_zh { "US$" } else { "$" };
        if safe > 0.0 && safe < 0.01 {
            format!("{prefix}{:.4}", safe)
        } else {
            format!("{prefix}{:.2}", safe)
        }
    }

    /// Formats a token count with thousands separators for exact table display.
    pub fn format_token_count(tokens: u64) -> String {
        let s = tokens.to_string();
        let bytes = s.as_bytes();
        let mut out = String::with_capacity(s.len() + s.len() / 3);
        for (idx, &b) in bytes.iter().enumerate() {
            if idx > 0 && (bytes.len() - idx) % 3 == 0 {
                out.push(',');
            }
            out.push(b as char);
        }
        out
    }

    /// OpenBot compact localized token count (`20.83万`, `253.88万` in zh; `208.3K`, `2.54M` in en).
    pub fn format_compact_tokens(tokens: u64, is_zh: bool) -> String {
        if is_zh {
            if tokens >= 100_000_000 {
                format!("{:.2}亿", tokens as f64 / 100_000_000.0)
            } else if tokens >= 10_000 {
                format!("{:.2}万", tokens as f64 / 10_000.0)
            } else {
                Self::format_token_count(tokens)
            }
        } else if tokens >= 1_000_000_000 {
            format!("{:.2}B", tokens as f64 / 1_000_000_000.0)
        } else if tokens >= 1_000_000 {
            format!("{:.2}M", tokens as f64 / 1_000_000.0)
        } else if tokens >= 1_000 {
            format!("{:.1}K", tokens as f64 / 1_000.0)
        } else {
            Self::format_token_count(tokens)
        }
    }

    /// Resets usage and credits state back to clean empty zero values (used on logout / account switch).
    pub fn reset(&mut self) {
        let range = self.selected_range_days.clamp(1, 365);
        let machine = self.machine;
        *self = Self {
            selected_range_days: range,
            date_labels: Self::utc_date_window(range),
            machine,
            ..Self::default()
        };
    }

    /// Updates live host CPU, memory, and disk telemetry sampled from the OS.
    pub fn apply_machine_metrics(&mut self, metrics: MachineResourcesMetrics) {
        self.machine = metrics;
    }

    /// Applies real server wallet balance and transaction ledger entries.
    pub fn apply_wallet(
        &mut self,
        stars_balance: i64,
        ton_balance: f64,
        pending_hold: i64,
        ledger: Vec<CreditLedgerEntry>,
    ) {
        self.wallet_balance_credits = stars_balance.max(0);
        self.wallet_ton_balance = if ton_balance.is_finite() {
            ton_balance.max(0.0)
        } else {
            0.0
        };
        self.pending_hold_credits = pending_hold.max(0);
        self.ledger = ledger;
    }

    /// Recomputes usage analytics strictly from real Hermes server telemetry and/or real local
    /// OpenBot SQLite `AgentUsageStore` host analytics.
    pub fn apply_live_sources(
        &mut self,
        hermes: Option<&HermesUsageSummaryDto>,
        openbot: Option<&HostAnalytics>,
        range_days: u32,
    ) {
        self.apply_live_sources_with_local_fabushi(hermes, None, openbot, range_days);
    }

    /// Recomputes full 1:1 OpenBot usage report from all real telemetry sources:
    /// 1) Remote/local Hermes server `GET /api/v1/hermes/usage`
    /// 2) Local in-process `FabushiBotHost` SQLite `usage_events`
    /// 3) Local `openbot.db` `AgentUsageStore` host analytics
    pub fn apply_live_sources_with_local_fabushi(
        &mut self,
        server_hermes: Option<&HermesUsageSummaryDto>,
        local_fabushi_hermes: Option<&HermesUsageSummaryDto>,
        openbot: Option<&HostAnalytics>,
        range_days: u32,
    ) {
        let clamped_days = range_days.clamp(1, 365);
        self.selected_range_days = clamped_days;

        let dates: Vec<String> = Self::utc_date_window(clamped_days);
        let date_index: HashMap<&str, usize> = dates
            .iter()
            .enumerate()
            .map(|(i, d)| (d.as_str(), i))
            .collect();

        struct Acc {
            provider_id: String,
            display_name: String,
            input_tokens: u64,
            output_tokens: u64,
            cached_tokens: u64,
            cache_creation_tokens: u64,
            cost_usd: f64,
            turns: u64,
            daily_cost: Vec<f64>,
            daily_tokens: Vec<u64>,
            daily_cached: Vec<u64>,
            models: BTreeSet<String>,
        }

        let mut merged: BTreeMap<String, Acc> = BTreeMap::new();
        let mut model_map: BTreeMap<(String, String), UsageModelRow> = BTreeMap::new();
        let mut agent_map: BTreeMap<String, UsageAgentRow> = BTreeMap::new();
        let mut daily_map: BTreeMap<String, UsageDailyRow> = BTreeMap::new();
        let mut skill_map: BTreeMap<String, UsageSkillRow> = BTreeMap::new();

        let mut total_turns: u64 = 0;
        let mut sessions_count: u64 = 0;
        let mut user_messages: u64 = 0;
        let mut assistant_messages: u64 = 0;
        let mut total_cache_creation: u64 = 0;
        let mut earliest_start: Option<String> = None;

        let mut absorb_hermes = |h: &HermesUsageSummaryDto| {
            total_turns = total_turns.saturating_add(h.total_turns);
            sessions_count = sessions_count.saturating_add(h.sessions_count);
            user_messages = user_messages.saturating_add(if h.user_messages > 0 {
                h.user_messages
            } else {
                h.total_turns
            });
            assistant_messages = assistant_messages.saturating_add(if h.assistant_messages > 0 {
                h.assistant_messages
            } else {
                h.total_turns
            });
            total_cache_creation = total_cache_creation.saturating_add(h.cache_creation_tokens);
            if let Some(ref s) = h.collection_started_at {
                if !s.trim().is_empty()
                    && earliest_start
                        .as_deref()
                        .is_none_or(|prev| s.as_str() < prev)
                {
                    earliest_start = Some(s.clone());
                }
            }

            if !h.by_provider.is_empty() {
                for p in &h.by_provider {
                    let (pid, default_name) = canonicalize_openbot_provider(&p.provider_id);
                    let display_name = if pid == "codex" {
                        "ChatGPT".to_string()
                    } else if p.display_name.trim().is_empty() {
                        default_name
                    } else {
                        p.display_name.clone()
                    };
                    let entry = merged.entry(pid.clone()).or_insert_with(|| Acc {
                        provider_id: pid,
                        display_name,
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_tokens: 0,
                        cache_creation_tokens: 0,
                        cost_usd: 0.0,
                        turns: 0,
                        daily_cost: vec![0.0; dates.len()],
                        daily_tokens: vec![0; dates.len()],
                        daily_cached: vec![0; dates.len()],
                        models: BTreeSet::new(),
                    });
                    entry.input_tokens = entry.input_tokens.saturating_add(p.input_tokens);
                    entry.output_tokens = entry.output_tokens.saturating_add(p.output_tokens);
                    entry.cached_tokens = entry.cached_tokens.saturating_add(p.cached_tokens);
                    entry.cache_creation_tokens = entry
                        .cache_creation_tokens
                        .saturating_add(p.cache_creation_tokens);
                    if p.cost_usd.is_finite() && p.cost_usd > 0.0 {
                        entry.cost_usd += p.cost_usd;
                    }
                    entry.turns = entry.turns.saturating_add(p.turns);
                    for m in &p.models {
                        if !m.trim().is_empty() {
                            entry.models.insert(m.trim().to_string());
                        }
                    }
                    for (src_idx, d_str) in h.dates.iter().enumerate() {
                        if let Some(&dst_idx) = date_index.get(d_str.as_str()) {
                            let c = p.daily_cost_usd.get(src_idx).copied().unwrap_or(0.0);
                            let t = p.daily_tokens.get(src_idx).copied().unwrap_or(0);
                            let cache_d = p.daily_cached_tokens.get(src_idx).copied().unwrap_or(0);
                            if c.is_finite() && c > 0.0 {
                                entry.daily_cost[dst_idx] += c;
                            }
                            entry.daily_tokens[dst_idx] =
                                entry.daily_tokens[dst_idx].saturating_add(t);
                            entry.daily_cached[dst_idx] =
                                entry.daily_cached[dst_idx].saturating_add(cache_d);
                        }
                    }
                }
            } else if h.prompt_tokens > 0 || h.completion_tokens > 0 || h.estimated_cost_usd > 0.0 {
                if !h.by_model.is_empty() {
                    for row in &h.by_model {
                        let model = row.get("model").and_then(|v| v.as_str()).unwrap_or("unknown");
                        let in_t = row.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                        let out_t = row.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                        let cache_t = row.get("cached_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                        let cache_cr = row
                            .get("cache_creation_tokens")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0);
                        let cost = row.get("total_cost_usd").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        let turns = row.get("message_count").and_then(|v| v.as_u64()).unwrap_or(0);
                        let raw_p = row
                            .get("provider_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or_else(|| infer_provider_from_model(model));
                        let (pid, display_name) = canonicalize_openbot_provider(raw_p);
                        let entry = merged.entry(pid.clone()).or_insert_with(|| Acc {
                            provider_id: pid,
                            display_name,
                            input_tokens: 0,
                            output_tokens: 0,
                            cached_tokens: 0,
                            cache_creation_tokens: 0,
                            cost_usd: 0.0,
                            turns: 0,
                            daily_cost: vec![0.0; dates.len()],
                            daily_tokens: vec![0; dates.len()],
                            daily_cached: vec![0; dates.len()],
                            models: BTreeSet::new(),
                        });
                        entry.input_tokens = entry.input_tokens.saturating_add(in_t);
                        entry.output_tokens = entry.output_tokens.saturating_add(out_t);
                        entry.cached_tokens = entry.cached_tokens.saturating_add(cache_t);
                        entry.cache_creation_tokens =
                            entry.cache_creation_tokens.saturating_add(cache_cr);
                        if cost.is_finite() && cost > 0.0 {
                            entry.cost_usd += cost;
                        }
                        entry.turns = entry.turns.saturating_add(turns);
                        entry.models.insert(model.to_string());
                        if let Some(last) = entry.daily_cost.last_mut() {
                            if cost.is_finite() && cost > 0.0 {
                                *last += cost;
                            }
                        }
                        if let Some(last) = entry.daily_tokens.last_mut() {
                            *last = last.saturating_add(in_t.saturating_add(out_t));
                        }
                        if let Some(last) = entry.daily_cached.last_mut() {
                            *last = last.saturating_add(cache_t);
                        }
                    }
                } else {
                    let entry = merged.entry("other".to_string()).or_insert_with(|| Acc {
                        provider_id: "other".to_string(),
                        display_name: "AI Usage".to_string(),
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_tokens: 0,
                        cache_creation_tokens: 0,
                        cost_usd: 0.0,
                        turns: 0,
                        daily_cost: vec![0.0; dates.len()],
                        daily_tokens: vec![0; dates.len()],
                        daily_cached: vec![0; dates.len()],
                        models: BTreeSet::new(),
                    });
                    entry.input_tokens = entry.input_tokens.saturating_add(h.prompt_tokens);
                    entry.output_tokens = entry.output_tokens.saturating_add(h.completion_tokens);
                    entry.cached_tokens = entry.cached_tokens.saturating_add(h.cached_tokens);
                    if h.estimated_cost_usd.is_finite() && h.estimated_cost_usd > 0.0 {
                        entry.cost_usd += h.estimated_cost_usd;
                    }
                    entry.turns = entry.turns.saturating_add(h.total_turns);
                    if let Some(last) = entry.daily_cost.last_mut() {
                        if h.estimated_cost_usd.is_finite() && h.estimated_cost_usd > 0.0 {
                            *last += h.estimated_cost_usd;
                        }
                    }
                    if let Some(last) = entry.daily_tokens.last_mut() {
                        *last = last.saturating_add(h.prompt_tokens.saturating_add(h.completion_tokens));
                    }
                    if let Some(last) = entry.daily_cached.last_mut() {
                        *last = last.saturating_add(h.cached_tokens);
                    }
                }
            }

            // Breakdown: Models
            for row in &h.by_model {
                let model = row
                    .get("model")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .trim();
                if model.is_empty() {
                    continue;
                }
                let raw_p = row
                    .get("provider_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or_else(|| infer_provider_from_model(model));
                let (pid, display_provider) = canonicalize_openbot_provider(raw_p);
                let in_t = row.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                let out_t = row.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                let cache_t = row.get("cached_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                let cache_cr = row
                    .get("cache_creation_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let cost = row.get("total_cost_usd").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let turns = row.get("message_count").and_then(|v| v.as_u64()).unwrap_or(0);
                let proc_t = in_t.saturating_add(out_t);
                let ana_t = proc_t.saturating_sub(cache_t);
                let uncached_in = in_t.saturating_sub(cache_t).saturating_sub(cache_cr);

                let m_entry = model_map
                    .entry((pid.clone(), model.to_string()))
                    .or_insert_with(|| UsageModelRow {
                        provider_id: pid,
                        display_provider,
                        model: model.to_string(),
                        cost_usd: 0.0,
                        analytics_tokens: 0,
                        processed_tokens: 0,
                        cached_tokens: 0,
                        uncached_input_tokens: 0,
                        cache_creation_tokens: 0,
                        output_tokens: 0,
                        turns: 0,
                    });
                if cost.is_finite() && cost > 0.0 {
                    m_entry.cost_usd += cost;
                }
                m_entry.analytics_tokens = m_entry.analytics_tokens.saturating_add(ana_t);
                m_entry.processed_tokens = m_entry.processed_tokens.saturating_add(proc_t);
                m_entry.cached_tokens = m_entry.cached_tokens.saturating_add(cache_t);
                m_entry.uncached_input_tokens =
                    m_entry.uncached_input_tokens.saturating_add(uncached_in);
                m_entry.cache_creation_tokens =
                    m_entry.cache_creation_tokens.saturating_add(cache_cr);
                m_entry.output_tokens = m_entry.output_tokens.saturating_add(out_t);
                m_entry.turns = m_entry.turns.saturating_add(turns);
            }

            // Breakdown: Agents
            for a in &h.by_agent {
                let proc_t = a.input_tokens.saturating_add(a.output_tokens);
                let ana_t = proc_t.saturating_sub(a.cached_tokens);
                let entry = agent_map
                    .entry(a.agent_id.clone())
                    .or_insert_with(|| UsageAgentRow {
                        agent_id: a.agent_id.clone(),
                        agent_name: a.agent_name.clone(),
                        sessions_count: 0,
                        cost_usd: 0.0,
                        analytics_tokens: 0,
                        processed_tokens: 0,
                        turns: 0,
                    });
                entry.sessions_count = entry.sessions_count.saturating_add(a.sessions);
                if a.cost_usd.is_finite() && a.cost_usd > 0.0 {
                    entry.cost_usd += a.cost_usd;
                }
                entry.analytics_tokens = entry.analytics_tokens.saturating_add(ana_t);
                entry.processed_tokens = entry.processed_tokens.saturating_add(proc_t);
                entry.turns = entry.turns.saturating_add(a.turns);
            }

            // Breakdown: Daily
            for d in &h.daily {
                let proc_t = if d.processed_tokens > 0 {
                    d.processed_tokens
                } else {
                    d.uncached_input
                        .saturating_add(d.cached_input)
                        .saturating_add(d.cache_creation)
                        .saturating_add(d.output)
                };
                let ana_t = proc_t.saturating_sub(d.cached_input);
                let entry = daily_map
                    .entry(d.date.clone())
                    .or_insert_with(|| UsageDailyRow {
                        date: d.date.clone(),
                        cost_usd: 0.0,
                        analytics_tokens: 0,
                        processed_tokens: 0,
                        cached_tokens: 0,
                        uncached_input_tokens: 0,
                        cache_creation_tokens: 0,
                        output_tokens: 0,
                        turns: 0,
                    });
                if d.cost_usd.is_finite() && d.cost_usd > 0.0 {
                    entry.cost_usd += d.cost_usd;
                }
                entry.analytics_tokens = entry.analytics_tokens.saturating_add(ana_t);
                entry.processed_tokens = entry.processed_tokens.saturating_add(proc_t);
                entry.cached_tokens = entry.cached_tokens.saturating_add(d.cached_input);
                entry.uncached_input_tokens =
                    entry.uncached_input_tokens.saturating_add(d.uncached_input);
                entry.cache_creation_tokens = entry
                    .cache_creation_tokens
                    .saturating_add(d.cache_creation);
                entry.output_tokens = entry.output_tokens.saturating_add(d.output);
                entry.turns = entry.turns.saturating_add(d.turns);
            }

            // Breakdown: Skills
            for sk in &h.by_skill {
                let row = skill_map
                    .entry(sk.skill.clone())
                    .or_insert_with(|| UsageSkillRow {
                        skill_name: sk.skill.clone(),
                        loads: 0,
                        cost_usd: 0.0,
                        analytics_tokens: 0,
                        agents_count: 0,
                    });
                row.loads = row.loads.saturating_add(sk.loads);
                if sk.cost_usd.is_finite() && sk.cost_usd > 0.0 {
                    row.cost_usd += sk.cost_usd;
                }
                row.analytics_tokens = row.analytics_tokens.saturating_add(sk.tokens);
                row.agents_count = row.agents_count.max(sk.agents);
            }
        };

        if let Some(h) = server_hermes {
            absorb_hermes(h);
        }
        if let Some(lf) = local_fabushi_hermes {
            absorb_hermes(lf);
        }

        if let Some(ob) = openbot {
            total_turns = total_turns.saturating_add(ob.totals.turns as u64);
            sessions_count = sessions_count.saturating_add(ob.totals.sessions as u64);
            user_messages = user_messages.saturating_add(ob.totals.user_messages as u64);
            assistant_messages = assistant_messages.saturating_add(ob.totals.turns as u64);
            total_cache_creation =
                total_cache_creation.saturating_add(ob.totals.cache_creation.unwrap_or(0));
            if !ob.collection_started_at.trim().is_empty()
                && earliest_start
                    .as_deref()
                    .is_none_or(|prev| ob.collection_started_at.as_str() < prev)
            {
                earliest_start = Some(ob.collection_started_at.clone());
            }

            for m in &ob.models {
                let (pid, display_name) = canonicalize_openbot_provider(&m.provider);
                let entry = merged.entry(pid.clone()).or_insert_with(|| Acc {
                    provider_id: pid.clone(),
                    display_name: display_name.clone(),
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_tokens: 0,
                    cache_creation_tokens: 0,
                    cost_usd: 0.0,
                    turns: 0,
                    daily_cost: vec![0.0; dates.len()],
                    daily_tokens: vec![0; dates.len()],
                    daily_cached: vec![0; dates.len()],
                    models: BTreeSet::new(),
                });
                let uncached = m.totals.uncached_input.unwrap_or(0);
                let cached = m.totals.cached_input.unwrap_or(0);
                let cache_cr = m.totals.cache_creation.unwrap_or(0);
                let in_t = uncached.saturating_add(cached).saturating_add(cache_cr);
                let out_t = m.totals.output.unwrap_or(0);
                let cost = m.totals.estimated_cost_usd.unwrap_or(0.0);
                entry.input_tokens = entry.input_tokens.saturating_add(in_t);
                entry.output_tokens = entry.output_tokens.saturating_add(out_t);
                entry.cached_tokens = entry.cached_tokens.saturating_add(cached);
                entry.cache_creation_tokens = entry.cache_creation_tokens.saturating_add(cache_cr);
                if cost.is_finite() && cost > 0.0 {
                    entry.cost_usd += cost;
                }
                entry.turns = entry.turns.saturating_add(m.totals.turns as u64);
                if !m.model.trim().is_empty() {
                    entry.models.insert(m.model.trim().to_string());
                    let proc_t = in_t.saturating_add(out_t);
                    let ana_t = proc_t.saturating_sub(cached);
                    let m_row = model_map
                        .entry((pid.clone(), m.model.trim().to_string()))
                        .or_insert_with(|| UsageModelRow {
                            provider_id: pid,
                            display_provider: display_name,
                            model: m.model.trim().to_string(),
                            cost_usd: 0.0,
                            analytics_tokens: 0,
                            processed_tokens: 0,
                            cached_tokens: 0,
                            uncached_input_tokens: 0,
                            cache_creation_tokens: 0,
                            output_tokens: 0,
                            turns: 0,
                        });
                    if cost.is_finite() && cost > 0.0 {
                        m_row.cost_usd += cost;
                    }
                    m_row.analytics_tokens = m_row.analytics_tokens.saturating_add(ana_t);
                    m_row.processed_tokens = m_row.processed_tokens.saturating_add(proc_t);
                    m_row.cached_tokens = m_row.cached_tokens.saturating_add(cached);
                    m_row.uncached_input_tokens =
                        m_row.uncached_input_tokens.saturating_add(uncached);
                    m_row.cache_creation_tokens =
                        m_row.cache_creation_tokens.saturating_add(cache_cr);
                    m_row.output_tokens = m_row.output_tokens.saturating_add(out_t);
                    m_row.turns = m_row.turns.saturating_add(m.totals.turns as u64);
                }
            }
            for pd in &ob.provider_daily {
                let (pid, display_name) = canonicalize_openbot_provider(&pd.provider);
                let entry = merged.entry(pid.clone()).or_insert_with(|| Acc {
                    provider_id: pid,
                    display_name,
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_tokens: 0,
                    cache_creation_tokens: 0,
                    cost_usd: 0.0,
                    turns: 0,
                    daily_cost: vec![0.0; dates.len()],
                    daily_tokens: vec![0; dates.len()],
                    daily_cached: vec![0; dates.len()],
                    models: BTreeSet::new(),
                });
                if let Some(&idx) = date_index.get(pd.date.as_str()) {
                    if let Some(c) = pd.estimated_cost_usd {
                        if c.is_finite() && c > 0.0 {
                            entry.daily_cost[idx] += c;
                        }
                    }
                    entry.daily_tokens[idx] =
                        entry.daily_tokens[idx].saturating_add(pd.processed_tokens);
                    entry.daily_cached[idx] = entry.daily_cached[idx]
                        .saturating_add(pd.cached_input.unwrap_or(0));
                }
            }
            for a in &ob.agents {
                let proc_t = a.totals.processed_tokens;
                let cached = a.totals.cached_input.unwrap_or(0);
                let ana_t = proc_t.saturating_sub(cached);
                let entry = agent_map
                    .entry(a.agent_id.clone())
                    .or_insert_with(|| UsageAgentRow {
                        agent_id: a.agent_id.clone(),
                        agent_name: a.agent_id.clone(),
                        sessions_count: 0,
                        cost_usd: 0.0,
                        analytics_tokens: 0,
                        processed_tokens: 0,
                        turns: 0,
                    });
                entry.sessions_count = entry.sessions_count.saturating_add(a.totals.sessions as u64);
                if let Some(c) = a.totals.estimated_cost_usd {
                    if c.is_finite() && c > 0.0 {
                        entry.cost_usd += c;
                    }
                }
                entry.analytics_tokens = entry.analytics_tokens.saturating_add(ana_t);
                entry.processed_tokens = entry.processed_tokens.saturating_add(proc_t);
                entry.turns = entry.turns.saturating_add(a.totals.turns as u64);
            }
            for d in &ob.daily {
                let proc_t = d.totals.processed_tokens;
                let cached = d.totals.cached_input.unwrap_or(0);
                let cache_cr = d.totals.cache_creation.unwrap_or(0);
                let uncached = d.totals.uncached_input.unwrap_or(0);
                let out_t = d.totals.output.unwrap_or(0);
                let ana_t = proc_t.saturating_sub(cached);
                let entry = daily_map
                    .entry(d.date.clone())
                    .or_insert_with(|| UsageDailyRow {
                        date: d.date.clone(),
                        cost_usd: 0.0,
                        analytics_tokens: 0,
                        processed_tokens: 0,
                        cached_tokens: 0,
                        uncached_input_tokens: 0,
                        cache_creation_tokens: 0,
                        output_tokens: 0,
                        turns: 0,
                    });
                if let Some(c) = d.totals.estimated_cost_usd {
                    if c.is_finite() && c > 0.0 {
                        entry.cost_usd += c;
                    }
                }
                entry.analytics_tokens = entry.analytics_tokens.saturating_add(ana_t);
                entry.processed_tokens = entry.processed_tokens.saturating_add(proc_t);
                entry.cached_tokens = entry.cached_tokens.saturating_add(cached);
                entry.uncached_input_tokens = entry.uncached_input_tokens.saturating_add(uncached);
                entry.cache_creation_tokens = entry.cache_creation_tokens.saturating_add(cache_cr);
                entry.output_tokens = entry.output_tokens.saturating_add(out_t);
                entry.turns = entry.turns.saturating_add(d.totals.turns as u64);
            }
            for sk in &ob.skills {
                let row = skill_map
                    .entry(sk.skill.clone())
                    .or_insert_with(|| UsageSkillRow {
                        skill_name: sk.skill.clone(),
                        loads: 0,
                        cost_usd: 0.0,
                        analytics_tokens: 0,
                        agents_count: 0,
                    });
                row.loads = row.loads.saturating_add(sk.loads as u64);
                if let Some(c) = sk.estimated_cost_usd {
                    if c.is_finite() && c > 0.0 {
                        row.cost_usd += c;
                    }
                }
                row.analytics_tokens = row.analytics_tokens.saturating_add(sk.tokens);
                row.agents_count = row.agents_count.max(sk.agents as u64);
            }
        }

        let mut accs: Vec<Acc> = merged
            .into_values()
            .filter(|a| a.input_tokens > 0 || a.output_tokens > 0 || a.cost_usd > 0.0)
            .collect();
        accs.sort_by(|a, b| {
            b.cost_usd
                .partial_cmp(&a.cost_usd)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    (b.input_tokens + b.output_tokens).cmp(&(a.input_tokens + a.output_tokens))
                })
                .then_with(|| a.provider_id.cmp(&b.provider_id))
        });

        let total_cost: f64 = accs.iter().map(|a| a.cost_usd).sum();
        let total_ana_tok: u64 = accs
            .iter()
            .map(|a| a.input_tokens.saturating_add(a.output_tokens).saturating_sub(a.cached_tokens))
            .sum();

        let max_daily_cost = accs
            .iter()
            .flat_map(|a| a.daily_cost.iter().copied())
            .fold(0.0_f64, f64::max);
        let max_daily_ana = accs
            .iter()
            .flat_map(|a| {
                a.daily_tokens
                    .iter()
                    .zip(a.daily_cached.iter())
                    .map(|(&t, &c)| t.saturating_sub(c))
            })
            .max()
            .unwrap_or(0);

        // Synthesize daily rows from merged series if sources didn't populate daily_map directly.
        if daily_map.is_empty() && !accs.is_empty() {
            for (d_idx, d_str) in dates.iter().enumerate() {
                let mut d_cost = 0.0;
                let mut d_proc = 0u64;
                let mut d_cached = 0u64;
                for a in &accs {
                    d_cost += a.daily_cost.get(d_idx).copied().unwrap_or(0.0);
                    d_proc = d_proc.saturating_add(a.daily_tokens.get(d_idx).copied().unwrap_or(0));
                    d_cached = d_cached.saturating_add(a.daily_cached.get(d_idx).copied().unwrap_or(0));
                }
                if d_cost > 0.0 || d_proc > 0 {
                    daily_map.insert(
                        d_str.clone(),
                        UsageDailyRow {
                            date: d_str.clone(),
                            cost_usd: d_cost,
                            analytics_tokens: d_proc.saturating_sub(d_cached),
                            processed_tokens: d_proc,
                            cached_tokens: d_cached,
                            uncached_input_tokens: 0,
                            cache_creation_tokens: 0,
                            output_tokens: 0,
                            turns: 0,
                        },
                    );
                }
            }
        }

        let mut extra_color_idx = 0usize;
        self.series = accs
            .into_iter()
            .map(|a| {
                let prov_proc = a.input_tokens.saturating_add(a.output_tokens);
                let prov_ana = prov_proc.saturating_sub(a.cached_tokens);
                let share = if total_cost > 0.0 {
                    (a.cost_usd / total_cost) as f32
                } else if total_ana_tok > 0 {
                    (prov_ana as f64 / total_ana_tok as f64) as f32
                } else {
                    0.0
                };
                let daily_analytics: Vec<u64> = a
                    .daily_tokens
                    .iter()
                    .zip(a.daily_cached.iter())
                    .map(|(&t, &c)| t.saturating_sub(c))
                    .collect();
                let daily_bars: Vec<f32> = if max_daily_cost > 0.0 {
                    a.daily_cost
                        .iter()
                        .map(|&c| {
                            if c > 0.0 {
                                (c / max_daily_cost).clamp(0.0, 1.0) as f32
                            } else {
                                0.0
                            }
                        })
                        .collect()
                } else if max_daily_ana > 0 {
                    daily_analytics
                        .iter()
                        .map(|&t| {
                            if t > 0 {
                                (t as f64 / max_daily_ana as f64).clamp(0.0, 1.0) as f32
                            } else {
                                0.0
                            }
                        })
                        .collect()
                } else {
                    vec![0.0; dates.len()]
                };
                let accent_hex = openbot_series_color_hex(&a.provider_id, true, extra_color_idx);
                if !matches!(a.provider_id.as_str(), "codex" | "claude" | "grok") {
                    extra_color_idx += 1;
                }
                ProviderUsageSeries {
                    accent_hex,
                    provider_id: a.provider_id,
                    display_name: a.display_name,
                    input_tokens: a.input_tokens,
                    output_tokens: a.output_tokens,
                    cached_tokens: a.cached_tokens,
                    cost_usd: a.cost_usd,
                    quota_used_ratio: share.clamp(0.0, 1.0),
                    daily_bars,
                    turns: a.turns,
                    models: a.models.into_iter().collect(),
                    has_explicit_quota: false,
                    cache_creation_tokens: a.cache_creation_tokens,
                    analytics_tokens: prov_ana,
                    daily_cost_usd: a.daily_cost,
                    daily_analytics_tokens: daily_analytics,
                }
            })
            .collect();

        let mut models_vec: Vec<UsageModelRow> = model_map.into_values().collect();
        models_vec.sort_by(|a, b| {
            b.cost_usd
                .partial_cmp(&a.cost_usd)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.analytics_tokens.cmp(&a.analytics_tokens))
        });

        let mut agents_vec: Vec<UsageAgentRow> = agent_map.into_values().collect();
        agents_vec.sort_by(|a, b| {
            b.cost_usd
                .partial_cmp(&a.cost_usd)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.analytics_tokens.cmp(&a.analytics_tokens))
        });

        let mut daily_vec: Vec<UsageDailyRow> = daily_map.into_values().collect();
        daily_vec.sort_by(|a, b| b.date.cmp(&a.date));

        let mut skills_vec: Vec<UsageSkillRow> = skill_map.into_values().collect();
        skills_vec.sort_by(|a, b| b.loads.cmp(&a.loads).then_with(|| a.skill_name.cmp(&b.skill_name)));

        self.by_model = models_vec;
        self.by_agent = agents_vec;
        self.daily_rows = daily_vec;
        self.by_skill = skills_vec;
        self.date_labels = dates;
        self.total_turns = total_turns;
        self.sessions_count = sessions_count.max(if total_turns > 0 { 1 } else { 0 });
        self.user_messages = user_messages;
        self.assistant_messages = assistant_messages;
        self.cache_creation_tokens = total_cache_creation;
        self.collection_started_at = earliest_start;
        self.updated_at = Some(Utc::now().format("%Y-%m-%d %H:%M:%S").to_string());
        self.is_loading = false;
        self.has_synced = true;
        self.sync_error = None;
    }
}

fn infer_provider_from_model(model: &str) -> &'static str {
    let m = model.trim().to_ascii_lowercase();
    if m == "hermes-local-v1" {
        "local"
    } else if m.contains("claude") {
        "claude"
    } else if m.contains("gpt-")
        || m.contains("codex")
        || m.starts_with("o1")
        || m.starts_with("o3")
        || m.starts_with("o4")
    {
        "codex"
    } else if m.contains("grok") {
        "grok"
    } else if m.contains("gemini") {
        "antigravity"
    } else if m.contains("deepseek") {
        "deepseek"
    } else if m.contains("qwen") {
        "qwen"
    } else if m.contains("kimi") || m.contains("moonshot") {
        "kimi"
    } else if m.contains("glm") {
        "glm"
    } else if m.contains("minimax") {
        "minimax"
    } else if m.contains("mistral") || m.contains("codestral") {
        "mistral"
    } else {
        "other"
    }
}

#[derive(Clone)]
struct ChartBucket {
    label: String,
    segments: Vec<(u32, f64)>,
    total: f64,
}

fn build_openbot_chart_buckets(
    state: &UsageAndCreditsState,
    dark_scheme: bool,
    is_zh: bool,
) -> (Vec<ChartBucket>, f64) {
    let day_count = state.date_labels.len();
    if day_count == 0 {
        return (Vec::new(), 1.0);
    }
    let use_tokens = state.metric_mode == UsageMetricMode::Tokens;

    // Group into daily (<=31d), weekly (90d -> ~13 buckets), or monthly (365d -> 12 buckets)
    let bucket_size: usize = if state.selected_range_days >= 180 {
        30
    } else if state.selected_range_days >= 60 {
        7
    } else {
        1
    };

    let mut buckets = Vec::new();
    let mut i = 0;
    while i < day_count {
        let end = (i + bucket_size).min(day_count);
        let label = format_short_date_openbot(&state.date_labels[i], is_zh);
        let mut segments = Vec::new();
        let mut total = 0.0_f64;
        let mut extra_idx = 0usize;
        for s in &state.series {
            let color = openbot_series_color_hex(&s.provider_id, dark_scheme, extra_idx);
            if !matches!(s.provider_id.as_str(), "codex" | "claude" | "grok") {
                extra_idx += 1;
            }
            let mut val = 0.0_f64;
            for d in i..end {
                if use_tokens {
                    val += s.daily_analytics_tokens.get(d).copied().unwrap_or(0) as f64;
                } else {
                    val += s.daily_cost_usd.get(d).copied().unwrap_or(0.0);
                }
            }
            if val > 0.0 {
                segments.push((color, val));
                total += val;
            }
        }
        buckets.push(ChartBucket {
            label,
            segments,
            total,
        });
        i = end;
    }

    let raw_max = buckets.iter().map(|b| b.total).fold(0.0_f64, f64::max);
    let nice_max = compute_nice_axis_max(raw_max, use_tokens);
    (buckets, nice_max)
}

fn compute_nice_axis_max(raw_max: f64, is_tokens: bool) -> f64 {
    if !raw_max.is_finite() || raw_max <= 0.0 {
        return if is_tokens { 1000.0 } else { 1.0 };
    }
    let exp = raw_max.log10().floor();
    let mag = 10.0_f64.powf(exp);
    let norm = raw_max / mag;
    let step = if norm <= 1.0 {
        1.0
    } else if norm <= 2.0 {
        2.0
    } else if norm <= 2.5 {
        2.5
    } else if norm <= 5.0 {
        5.0
    } else {
        10.0
    };
    (step * mag).max(raw_max)
}

fn format_short_date_openbot(iso_date: &str, is_zh: bool) -> String {
    if let Ok(d) = NaiveDate::parse_from_str(iso_date.trim(), "%Y-%m-%d") {
        if is_zh {
            format!("{}月{}日", d.month(), d.day())
        } else {
            let m = match d.month() {
                1 => "Jan",
                2 => "Feb",
                3 => "Mar",
                4 => "Apr",
                5 => "May",
                6 => "Jun",
                7 => "Jul",
                8 => "Aug",
                9 => "Sep",
                10 => "Oct",
                11 => "Nov",
                _ => "Dec",
            };
            format!("{m} {}", d.day())
        }
    } else if iso_date.len() >= 10 {
        iso_date[5..10].to_string()
    } else {
        iso_date.to_string()
    }
}

fn paint_openbot_stacked_chart(
    bounds: Bounds<Pixels>,
    buckets: &[ChartBucket],
    max_val: f64,
    grid_color: Rgba,
    window: &mut Window,
) {
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let bw = f32::from(bounds.size.width).max(1.0);
    let bh = f32::from(bounds.size.height).max(1.0);

    // 5 horizontal gridlines (0%, 25%, 50%, 75%, 100%)
    for step in 0..=4 {
        let frac = (step as f32) / 4.0;
        let y = oy + bh - frac * (bh - 8.0) - 2.0;
        let mut line = PathBuilder::stroke(px(1.0));
        line.move_to(point(px(ox), px(y)));
        line.line_to(point(px(ox + bw), px(y)));
        if let Ok(path) = line.build() {
            window.paint_path(path, grid_color);
        }
    }

    if buckets.is_empty() || max_val <= 0.0 {
        return;
    }

    let n = buckets.len() as f32;
    let slot_w = bw / n;
    let bar_w = (slot_w * 0.62).clamp(4.0, 26.0);
    let usable_h = (bh - 10.0).max(4.0);

    for (b_idx, bucket) in buckets.iter().enumerate() {
        if bucket.total <= 0.0 {
            continue;
        }
        let x0 = ox + (b_idx as f32) * slot_w + (slot_w - bar_w) * 0.5;
        let mut cursor_y = oy + bh - 2.0;
        for &(color_hex, seg_val) in &bucket.segments {
            if seg_val <= 0.0 {
                continue;
            }
            let h = (((seg_val / max_val) as f32) * usable_h).clamp(2.0, usable_h);
            let y0 = (cursor_y - h).max(oy + 2.0);
            let mut pb = PathBuilder::fill();
            pb.move_to(point(px(x0), px(y0)));
            pb.line_to(point(px(x0 + bar_w), px(y0)));
            pb.line_to(point(px(x0 + bar_w), px(cursor_y)));
            pb.line_to(point(px(x0), px(cursor_y)));
            pb.close();
            if let Ok(path) = pb.build() {
                window.paint_path(path, rgb(color_hex));
            }
            cursor_y = y0;
        }
    }
}

fn paint_mini_radial_ring(
    bounds: Bounds<Pixels>,
    ratio: f32,
    track: Rgba,
    fill: Rgba,
    window: &mut Window,
) {
    let bw = f32::from(bounds.size.width).max(1.0);
    let bh = f32::from(bounds.size.height).max(1.0);
    let r = (bw.min(bh) * 0.5 - 1.5).max(2.0);
    let cx_p = f32::from(bounds.origin.x) + bw * 0.5;
    let cy_p = f32::from(bounds.origin.y) + bh * 0.5;
    let draw_arc = |win: &mut Window, sweep: f32, col: Rgba| {
        if sweep <= 0.01 {
            return;
        }
        let steps = ((sweep / TAU) * 28.0).ceil().clamp(4.0, 32.0) as usize;
        let mut pb = PathBuilder::stroke(px(2.0));
        for i in 0..=steps {
            let theta = -FRAC_PI_2 + sweep * (i as f32 / steps as f32);
            let pt = point(px(cx_p + r * theta.cos()), px(cy_p + r * theta.sin()));
            if i == 0 {
                pb.move_to(pt);
            } else {
                pb.line_to(pt);
            }
        }
        if let Ok(path) = pb.build() {
            win.paint_path(path, col);
        }
    };
    draw_arc(window, TAU, track);
    draw_arc(window, TAU * ratio.clamp(0.0, 1.0), fill);
}

fn machine_meter_tone_rgba(pct: f32, dark: bool) -> Rgba {
    if pct >= 85.0 {
        rgb(if dark { 0xFD2F3B } else { 0xE8222D })
    } else if pct >= 65.0 {
        rgb(if dark { 0xFF9412 } else { 0xF08A00 })
    } else {
        rgb(if dark { 0x31CF76 } else { 0x1FA85A })
    }
}

/// Renders the `Usage` dashboard (non-interactive snapshot variant).
pub fn render_usage_and_credits(state: &UsageAndCreditsState, palette: &OpenBotPalette) -> Div {
    build_openbot_usage_view(state, palette, "en", None, None, None, None, None, None, None)
}

/// Renders the 1:1 OpenBot `Usage` (`用量`) dashboard wired to live machine meter, agent filter,
/// Cost/Tokens toggle, 7d/30d/90d/1y period selector, stacked chart, 8-KPI Totals grid, and
/// Models/Agents/Dates/Skills breakdown tabs.
pub fn render_usage_and_credits_interactive<V: 'static>(
    state: &UsageAndCreditsState,
    palette: &OpenBotPalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: fn(&mut V, UsageAndCreditsUiAction, &mut Context<V>),
) -> Div {
    let is_zh = lang_id.starts_with("zh");
    let dark = palette.scheme.is_dark();
    let bg_control = pal_rgba(palette, "--openbot-bg-control", if dark { 0x242426 } else { 0xF2F2F7 });
    let bg_hover = pal_rgba(palette, "--openbot-bg-control-hover", if dark { 0x2E2E30 } else { 0xE5E5EA });
    let border = pal_rgba(palette, "--openbot-border-grouped", if dark { 0x333335 } else { 0xE2E2E4 });
    let text_pri = pal_rgba(palette, "--openbot-text-primary", if dark { 0xFFFFFF } else { 0x111111 });
    let text_muted = pal_rgba(palette, "--openbot-text-muted", if dark { 0x979797 } else { 0x6E6E73 });

    // 1. Real UsageMachineMeter (top-right CPU % & Memory % radial mini-rings)
    let machine_meter = {
        let cpu_pct = state.machine.cpu_percent_or_zero();
        let mem_pct = state.machine.memory_percent().unwrap_or(0.0);
        let cpu_label = if state.machine.sampled {
            format!("{}%", cpu_pct.round() as u32)
        } else {
            "—".to_string()
        };
        let mem_label = if state.machine.memory_total_bytes > 0 {
            format!("{}%", mem_pct.round() as u32)
        } else {
            "—".to_string()
        };
        let cpu_color = machine_meter_tone_rgba(cpu_pct, dark);
        let mem_color = machine_meter_tone_rgba(mem_pct, dark);
        let track = pal_rgba(palette, "--openbot-border-strong", if dark { 0x3A3A3C } else { 0xD8D8DC });
        div()
            .id("openbot-usage-machine-meter")
            .relative()
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(8.0))
            .bg(bg_control)
            .border_1()
            .border_color(border)
            .cursor_pointer()
            .hover(move |s| s.bg(bg_hover))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    on_action(this, UsageAndCreditsUiAction::ToggleMachinePopover, cx);
                }),
            )
            .flex()
            .items_center()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        canvas(
                            |bounds, _, _| bounds,
                            move |bounds, _, win, _| {
                                paint_mini_radial_ring(bounds, cpu_pct / 100.0, track, cpu_color, win);
                            },
                        )
                        .w(px(15.0))
                        .h(px(15.0)),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(text_pri)
                            .child(cpu_label),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        canvas(
                            |bounds, _, _| bounds,
                            move |bounds, _, win, _| {
                                paint_mini_radial_ring(bounds, mem_pct / 100.0, track, mem_color, win);
                            },
                        )
                        .w(px(15.0))
                        .h(px(15.0)),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(text_pri)
                            .child(mem_label),
                    ),
            )
            .into_any_element()
    };

    // 2. Agent filter pill (cycles All Agents -> each real agent)
    let agent_filter_el = {
        let current_label = state
            .selected_agent_id
            .as_deref()
            .and_then(|aid| state.by_agent.iter().find(|a| a.agent_id == aid))
            .map(|a| a.agent_name.clone())
            .unwrap_or_else(|| tr_str(lang_id, "全部助手", "All agents").to_string());
        let next_agent = if state.by_agent.is_empty() {
            None
        } else {
            match state.selected_agent_id.as_deref() {
                None => state.by_agent.first().map(|a| a.agent_id.clone()),
                Some(cur) => {
                    let pos = state.by_agent.iter().position(|a| a.agent_id == cur);
                    pos.and_then(|i| state.by_agent.get(i + 1).map(|a| a.agent_id.clone()))
                }
            }
        };
        div()
            .id("openbot-usage-agent-filter")
            .px(px(10.0))
            .py(px(5.0))
            .rounded(px(8.0))
            .bg(bg_control)
            .border_1()
            .border_color(border)
            .cursor_pointer()
            .hover(move |s| s.bg(bg_hover))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    on_action(
                        this,
                        UsageAndCreditsUiAction::SelectAgentFilter(next_agent.clone()),
                        cx,
                    );
                }),
            )
            .flex()
            .items_center()
            .gap(px(5.0))
            .text_size(px(12.0))
            .text_color(text_pri)
            .child(current_label)
            .child(div().text_size(px(10.0)).text_color(text_muted).child("▾"))
            .into_any_element()
    };

    // 3. Metric toggle (`费用` | `Token`)
    let metric_toggle_el = {
        let active_bg = pal_rgba(palette, "--openbot-bg-surface", if dark { 0x363638 } else { 0xFFFFFF });
        let mut seg = div()
            .p(px(2.0))
            .rounded(px(8.0))
            .bg(bg_control)
            .border_1()
            .border_color(border)
            .flex()
            .items_center()
            .gap(px(2.0));
        for (mode, zh, en) in [
            (UsageMetricMode::Cost, "费用", "Cost"),
            (UsageMetricMode::Tokens, "Token", "Tokens"),
        ] {
            let active = state.metric_mode == mode;
            seg = seg.child(
                div()
                    .id(SharedString::from(format!("openbot-usage-metric-{en}")))
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .when(active, |el| el.bg(active_bg))
                    .text_size(px(12.0))
                    .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                    .text_color(if active { text_pri } else { text_muted })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            on_action(this, UsageAndCreditsUiAction::SelectMetricMode(mode), cx);
                        }),
                    )
                    .child(if is_zh { zh } else { en }),
            );
        }
        seg.into_any_element()
    };

    // 4. Period selector (`7 天` | `30 天` | `90 天` | `1 年`)
    let period_el = {
        let active_bg = pal_rgba(palette, "--openbot-bg-surface", if dark { 0x363638 } else { 0xFFFFFF });
        let mut seg = div()
            .p(px(2.0))
            .rounded(px(8.0))
            .bg(bg_control)
            .border_1()
            .border_color(border)
            .flex()
            .items_center()
            .gap(px(2.0));
        for (days, zh, en) in [
            (7u32, "7 天", "7d"),
            (30, "30 天", "30d"),
            (90, "90 天", "90d"),
            (365, "1 年", "1y"),
        ] {
            let active = state.selected_range_days == days;
            seg = seg.child(
                div()
                    .id(SharedString::from(format!("openbot-usage-range-{days}d")))
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .when(active, |el| el.bg(active_bg))
                    .text_size(px(12.0))
                    .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                    .text_color(if active { text_pri } else { text_muted })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            on_action(this, UsageAndCreditsUiAction::SelectRangeDays(days), cx);
                        }),
                    )
                    .child(if is_zh { zh } else { en }),
            );
        }
        seg.into_any_element()
    };

    // 5. Refresh icon button
    let refresh_btn = div()
        .id("openbot-usage-refresh-btn")
        .w(px(28.0))
        .h(px(28.0))
        .rounded(px(8.0))
        .bg(bg_control)
        .border_1()
        .border_color(border)
        .cursor_pointer()
        .hover(move |s| s.bg(bg_hover))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                on_action(this, UsageAndCreditsUiAction::Refresh, cx);
            }),
        )
        .child(tg_icon_rgba(IconName::Repost, 14.0, text_pri))
        .into_any_element();

    // 6. `查看每日数据` button inside chart header
    let view_daily_btn = div()
        .id("openbot-usage-view-daily-btn")
        .px(px(9.0))
        .py(px(4.0))
        .rounded(px(7.0))
        .bg(bg_control)
        .border_1()
        .border_color(border)
        .cursor_pointer()
        .hover(move |s| s.bg(bg_hover))
        .text_size(px(11.5))
        .text_color(text_pri)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                on_action(
                    this,
                    UsageAndCreditsUiAction::SelectBreakdownTab(UsageBreakdownTab::Dates),
                    cx,
                );
            }),
        )
        .child(tr_str(lang_id, "查看每日数据", "View daily"))
        .into_any_element();

    // 7. Breakdown segmented tabs (`模型 | 助手 | 日期 | 技能`)
    let breakdown_tabs = {
        let active_bg = pal_rgba(palette, "--openbot-bg-surface", if dark { 0x363638 } else { 0xFFFFFF });
        let mut seg = div()
            .p(px(2.0))
            .rounded(px(8.0))
            .bg(bg_control)
            .border_1()
            .border_color(border)
            .flex()
            .items_center()
            .gap(px(2.0));
        for (tab, zh, en) in [
            (UsageBreakdownTab::Models, "模型", "Models"),
            (UsageBreakdownTab::Agents, "助手", "Agents"),
            (UsageBreakdownTab::Dates, "日期", "Dates"),
            (UsageBreakdownTab::Skills, "技能", "Skills"),
        ] {
            let active = state.breakdown_tab == tab;
            seg = seg.child(
                div()
                    .id(SharedString::from(format!("openbot-usage-tab-{en}")))
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .when(active, |el| el.bg(active_bg))
                    .text_size(px(12.0))
                    .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                    .text_color(if active { text_pri } else { text_muted })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            on_action(this, UsageAndCreditsUiAction::SelectBreakdownTab(tab), cx);
                        }),
                    )
                    .child(if is_zh { zh } else { en }),
            );
        }
        seg.into_any_element()
    };

    // 8. Footer `关于这些估算` toggle
    let about_toggle = div()
        .id("openbot-usage-about-toggle")
        .cursor_pointer()
        .text_size(px(11.5))
        .text_color(text_muted)
        .hover(move |s| s.text_color(text_pri))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                on_action(this, UsageAndCreditsUiAction::ToggleAboutEstimates, cx);
            }),
        )
        .child(if state.about_estimates_open {
            tr_str(lang_id, "▾ 关于这些估算", "▾ About these estimates")
        } else {
            tr_str(lang_id, "▸ 关于这些估算", "▸ About these estimates")
        })
        .into_any_element();

    build_openbot_usage_view(
        state,
        palette,
        lang_id,
        Some(machine_meter),
        Some(agent_filter_el),
        Some(metric_toggle_el),
        Some(period_el),
        Some(refresh_btn),
        Some(view_daily_btn),
        Some((breakdown_tabs, about_toggle)),
    )
}

#[allow(clippy::too_many_arguments)]
fn build_openbot_usage_view(
    state: &UsageAndCreditsState,
    palette: &OpenBotPalette,
    lang_id: &str,
    machine_meter: Option<AnyElement>,
    agent_filter: Option<AnyElement>,
    metric_toggle: Option<AnyElement>,
    period_ctrl: Option<AnyElement>,
    refresh_btn: Option<AnyElement>,
    view_daily_btn: Option<AnyElement>,
    breakdown_and_about: Option<(AnyElement, AnyElement)>,
) -> Div {
    let is_zh = lang_id.starts_with("zh");
    let dark = palette.scheme.is_dark();
    let bg_canvas = pal_rgba(palette, "--openbot-bg-canvas", if dark { 0x161618 } else { 0xF7F7F8 });
    let bg_surface = pal_rgba(palette, "--openbot-bg-surface", if dark { 0x1F1F21 } else { 0xFFFFFF });
    let bg_tile = pal_rgba(palette, "--openbot-bg-control", if dark { 0x242426 } else { 0xF5F5F7 });
    let border = pal_rgba(palette, "--openbot-border-grouped", if dark { 0x2F2F32 } else { 0xE5E5EA });
    let grid_line = Rgba { a: if dark { 0.35 } else { 0.55 }, ..border };
    let text_pri = pal_rgba(palette, "--openbot-text-primary", if dark { 0xFFFFFF } else { 0x111111 });
    let text_muted = pal_rgba(palette, "--openbot-text-muted", if dark { 0x979797 } else { 0x6E6E73 });
    let danger = pal_rgba(palette, "--openbot-danger", 0xFD2F3B);

    let use_tokens = state.metric_mode == UsageMetricMode::Tokens;
    let total_cost = state.total_cost_usd();
    let total_proc = state.total_tokens();
    let total_ana = state.total_analytics_tokens();
    let total_cached = state.total_cached_tokens();
    let total_uncached = state.total_uncached_input_tokens();
    let total_cache_cr = state.total_cache_creation_tokens();
    let total_out = state.total_output_tokens();

    let hero_value = if use_tokens {
        UsageAndCreditsState::format_compact_tokens(total_ana, is_zh)
    } else {
        UsageAndCreditsState::format_usd_openbot(total_cost, is_zh)
    };
    let hero_subtitle = if is_zh {
        if use_tokens {
            format!("{} 个会话 · 不含缓存读取的 token", state.sessions_count)
        } else {
            format!("{} 个会话 · API 估算 · USD", state.sessions_count)
        }
    } else if use_tokens {
        format!("{} sessions · Tokens excl. cache reads", state.sessions_count)
    } else {
        format!("{} sessions · API estimate · USD", state.sessions_count)
    };

    // Left overview column: Hero + Provider share rows
    let mut left_col = div()
        .w(px(270.0))
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(14.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(30.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(text_pri)
                        .child(hero_value),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(text_muted)
                        .child(hero_subtitle),
                ),
        );

    let mut provider_list = div().flex().flex_col().gap(px(10.0));
    let mut extra_idx = 0usize;
    for s in &state.series {
        let dot_hex = openbot_series_color_hex(&s.provider_id, dark, extra_idx);
        if !matches!(s.provider_id.as_str(), "codex" | "claude" | "grok") {
            extra_idx += 1;
        }
        let share_pct = if use_tokens {
            if total_ana > 0 {
                (s.analytics_tokens as f64 / total_ana as f64) * 100.0
            } else {
                0.0
            }
        } else if total_cost > 0.0 {
            (s.cost_usd / total_cost) * 100.0
        } else {
            0.0
        };
        let right_val = if use_tokens {
            UsageAndCreditsState::format_compact_tokens(s.analytics_tokens, is_zh)
        } else {
            UsageAndCreditsState::format_usd_openbot(s.cost_usd, is_zh)
        };
        let sub_line = if is_zh {
            format!(
                "占已知费用的 {:.1}% · {} 个 token",
                share_pct,
                UsageAndCreditsState::format_compact_tokens(s.analytics_tokens, true)
            )
        } else {
            format!(
                "{:.1}% of known cost · {} tokens",
                share_pct,
                UsageAndCreditsState::format_compact_tokens(s.analytics_tokens, false)
            )
        };
        provider_list = provider_list.child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(7.0))
                                .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(rgb(dot_hex)))
                                .child(render_provider_icon(&s.provider_id, 14.0, text_pri, false))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(text_pri)
                                        .child(s.display_name.clone()),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(text_pri)
                                .child(right_val),
                        ),
                )
                .child(
                    div()
                        .pl(px(14.0))
                        .text_size(px(11.0))
                        .text_color(text_muted)
                        .child(sub_line),
                ),
        );
    }
    if state.series.is_empty() {
        provider_list = provider_list.child(
            div()
                .text_size(px(12.0))
                .text_color(text_muted)
                .child(if state.is_loading {
                    tr_str(lang_id, "正在读取真实用量记录…", "Loading live usage records…")
                } else {
                    tr_str(lang_id, "此时间范围内暂无模型用量。", "No model usage in this period.")
                }),
        );
    }
    left_col = left_col.child(provider_list);

    // Right overview column: Stacked Bar Chart with Y-axis & X-axis
    let chart_heading = match (state.selected_range_days, use_tokens, is_zh) {
        (d, false, true) if d >= 180 => "每月费用",
        (d, true, true) if d >= 180 => "每月 token",
        (d, false, true) if d >= 60 => "每周费用",
        (d, true, true) if d >= 60 => "每周 token",
        (_, false, true) => "每日费用",
        (_, true, true) => "每日 token",
        (d, false, false) if d >= 180 => "Monthly cost",
        (d, true, false) if d >= 180 => "Monthly tokens",
        (d, false, false) if d >= 60 => "Weekly cost",
        (d, true, false) if d >= 60 => "Weekly tokens",
        (_, false, false) => "Daily cost",
        (_, true, false) => "Daily tokens",
    };

    let (buckets, nice_max) = build_openbot_chart_buckets(state, dark, is_zh);
    let mut y_axis = div()
        .w(px(58.0))
        .h(px(176.0))
        .flex_shrink_0()
        .flex()
        .flex_col()
        .justify_between()
        .pr(px(6.0));
    for step in (0..=4).rev() {
        let v = nice_max * (step as f64 / 4.0);
        let tick_lbl = if use_tokens {
            UsageAndCreditsState::format_compact_tokens(v.round() as u64, is_zh)
        } else {
            UsageAndCreditsState::format_usd_openbot(v, is_zh)
        };
        y_axis = y_axis.child(
            div()
                .text_right()
                .text_size(px(10.0))
                .text_color(text_muted)
                .child(tick_lbl),
        );
    }

    let buckets_for_paint = buckets.clone();
    let label_step = if buckets.len() > 20 {
        6
    } else if buckets.len() > 10 {
        3
    } else {
        1
    };
    let mut x_axis = div()
        .pl(px(58.0))
        .pt(px(5.0))
        .w_full()
        .flex()
        .items_center()
        .justify_between();
    for (idx, b) in buckets.iter().enumerate() {
        let show = idx == 0 || idx + 1 == buckets.len() || idx % label_step == 0;
        x_axis = x_axis.child(
            div()
                .flex_1()
                .text_size(px(10.0))
                .text_color(text_muted)
                .child(if show { b.label.clone() } else { String::new() }),
        );
    }

    let right_col = div()
        .flex_1()
        .min_w(px(280.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(text_muted)
                        .child(chart_heading),
                )
                .when_some(view_daily_btn, |el, btn| el.child(btn)),
        )
        .child(
            div()
                .flex()
                .child(y_axis)
                .child(
                    div().flex_1().h(px(176.0)).child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, win, _| {
                                paint_openbot_stacked_chart(
                                    bounds,
                                    &buckets_for_paint,
                                    nice_max,
                                    grid_line,
                                    win,
                                );
                            },
                        )
                        .size_full(),
                    ),
                ),
        )
        .child(x_axis);

    let overview_card = div()
        .p(px(18.0))
        .rounded(px(14.0))
        .bg(bg_surface)
        .border_1()
        .border_color(border)
        .flex()
        .gap(px(22.0))
        .child(left_col)
        .child(div().w(px(1.0)).bg(border))
        .child(right_col);

    // 8-tile `合计` KPI Grid (4 columns × 2 rows, exact OpenBot order!)
    let kpis: [(&str, &str, String); 8] = [
        (
            "不含缓存读取的 token",
            "Tokens excl. cache reads",
            UsageAndCreditsState::format_compact_tokens(total_ana, is_zh),
        ),
        (
            "含缓存读取的 token",
            "Tokens incl. cache reads",
            UsageAndCreditsState::format_compact_tokens(total_proc, is_zh),
        ),
        (
            "缓存输入",
            "Cached input",
            UsageAndCreditsState::format_compact_tokens(total_cached, is_zh),
        ),
        (
            "未缓存输入",
            "Uncached input",
            UsageAndCreditsState::format_compact_tokens(total_uncached, is_zh),
        ),
        (
            "缓存写入",
            "Cache write",
            UsageAndCreditsState::format_compact_tokens(total_cache_cr, is_zh),
        ),
        (
            "输出",
            "Output",
            UsageAndCreditsState::format_compact_tokens(total_out, is_zh),
        ),
        (
            "用户消息",
            "User messages",
            UsageAndCreditsState::format_token_count(state.user_messages),
        ),
        (
            "已完成的助手消息",
            "Completed assistant messages",
            UsageAndCreditsState::format_token_count(state.assistant_messages),
        ),
    ];

    let build_kpi_row = |slice: &[(&'static str, &'static str, String)]| {
        let mut row = div().w_full().flex().gap(px(10.0));
        for (zh, en, val) in slice {
            row = row.child(
                div()
                    .flex_1()
                    .p(px(12.0))
                    .rounded(px(10.0))
                    .bg(bg_tile)
                    .border_1()
                    .border_color(border)
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(text_muted)
                            .child(if is_zh { *zh } else { *en }),
                    )
                    .child(
                        div()
                            .text_size(px(18.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(text_pri)
                            .child(val.clone()),
                    ),
            );
        }
        row
    };

    let totals_section = div()
        .p(px(16.0))
        .rounded(px(14.0))
        .bg(bg_surface)
        .border_1()
        .border_color(border)
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(text_pri)
                .child(tr_str(lang_id, "合计", "Totals")),
        )
        .child(build_kpi_row(&kpis[0..4]))
        .child(build_kpi_row(&kpis[4..8]));

    // Bottom `明细` Breakdown table
    let (breakdown_tabs_el, about_toggle_el) = match breakdown_and_about {
        Some((tabs, about)) => (Some(tabs), Some(about)),
        None => (None, None),
    };

    let mut breakdown_body = div().flex().flex_col().gap(px(2.0));
    match state.breakdown_tab {
        UsageBreakdownTab::Models => {
            breakdown_body = breakdown_body.child(
                div()
                    .px(px(8.0))
                    .py(px(6.0))
                    .border_b_1()
                    .border_color(border)
                    .flex()
                    .items_center()
                    .text_size(px(11.5))
                    .text_color(text_muted)
                    .child(div().flex_1().child(tr_str(lang_id, "模型", "Model")))
                    .child(div().w(px(96.0)).text_right().child(tr_str(lang_id, "费用", "Cost")))
                    .child(div().w(px(76.0)).text_right().child(tr_str(lang_id, "占比", "Share")))
                    .child(div().w(px(110.0)).text_right().child("Token")),
            );
            if state.by_model.is_empty() {
                breakdown_body = breakdown_body.child(
                    div()
                        .py(px(18.0))
                        .text_center()
                        .text_size(px(12.0))
                        .text_color(text_muted)
                        .child(tr_str(lang_id, "此期间暂无模型用量记录。", "No model usage in this period.")),
                );
            } else {
                for m in &state.by_model {
                    let share = if total_cost > 0.0 {
                        (m.cost_usd / total_cost) * 100.0
                    } else if total_ana > 0 {
                        (m.analytics_tokens as f64 / total_ana as f64) * 100.0
                    } else {
                        0.0
                    };
                    breakdown_body = breakdown_body.child(
                        div()
                            .px(px(8.0))
                            .py(px(8.0))
                            .border_b_1()
                            .border_color(grid_line)
                            .flex()
                            .items_center()
                            .text_size(px(12.5))
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(render_provider_icon(&m.provider_id, 14.0, text_pri, false))
                                    .child(div().text_color(text_pri).font_weight(FontWeight::MEDIUM).child(m.model.clone()))
                                    .child(div().text_size(px(11.0)).text_color(text_muted).child(m.display_provider.clone())),
                            )
                            .child(
                                div()
                                    .w(px(96.0))
                                    .text_right()
                                    .text_color(text_pri)
                                    .child(UsageAndCreditsState::format_usd_openbot(m.cost_usd, is_zh)),
                            )
                            .child(
                                div()
                                    .w(px(76.0))
                                    .text_right()
                                    .text_color(text_muted)
                                    .child(format!("{:.1}%", share)),
                            )
                            .child(
                                div()
                                    .w(px(110.0))
                                    .text_right()
                                    .text_color(text_pri)
                                    .child(UsageAndCreditsState::format_compact_tokens(m.analytics_tokens, is_zh)),
                            ),
                    );
                }
            }
        }
        UsageBreakdownTab::Agents => {
            breakdown_body = breakdown_body.child(
                div()
                    .px(px(8.0))
                    .py(px(6.0))
                    .border_b_1()
                    .border_color(border)
                    .flex()
                    .items_center()
                    .text_size(px(11.5))
                    .text_color(text_muted)
                    .child(div().flex_1().child(tr_str(lang_id, "助手", "Agent")))
                    .child(div().w(px(96.0)).text_right().child(tr_str(lang_id, "费用", "Cost")))
                    .child(div().w(px(76.0)).text_right().child(tr_str(lang_id, "占比", "Share")))
                    .child(div().w(px(110.0)).text_right().child("Token")),
            );
            if state.by_agent.is_empty() {
                breakdown_body = breakdown_body.child(
                    div()
                        .py(px(18.0))
                        .text_center()
                        .text_size(px(12.0))
                        .text_color(text_muted)
                        .child(tr_str(lang_id, "此期间暂无助手用量记录。", "No agent usage in this period.")),
                );
            } else {
                for a in &state.by_agent {
                    let share = if total_cost > 0.0 {
                        (a.cost_usd / total_cost) * 100.0
                    } else if total_ana > 0 {
                        (a.analytics_tokens as f64 / total_ana as f64) * 100.0
                    } else {
                        0.0
                    };
                    breakdown_body = breakdown_body.child(
                        div()
                            .px(px(8.0))
                            .py(px(8.0))
                            .border_b_1()
                            .border_color(grid_line)
                            .flex()
                            .items_center()
                            .text_size(px(12.5))
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(tg_icon_rgba(IconName::BotRobot, 14.0, text_muted))
                                    .child(div().text_color(text_pri).font_weight(FontWeight::MEDIUM).child(a.agent_name.clone())),
                            )
                            .child(
                                div()
                                    .w(px(96.0))
                                    .text_right()
                                    .text_color(text_pri)
                                    .child(UsageAndCreditsState::format_usd_openbot(a.cost_usd, is_zh)),
                            )
                            .child(
                                div()
                                    .w(px(76.0))
                                    .text_right()
                                    .text_color(text_muted)
                                    .child(format!("{:.1}%", share)),
                            )
                            .child(
                                div()
                                    .w(px(110.0))
                                    .text_right()
                                    .text_color(text_pri)
                                    .child(UsageAndCreditsState::format_compact_tokens(a.analytics_tokens, is_zh)),
                            ),
                    );
                }
            }
        }
        UsageBreakdownTab::Dates => {
            breakdown_body = breakdown_body.child(
                div()
                    .px(px(8.0))
                    .py(px(6.0))
                    .border_b_1()
                    .border_color(border)
                    .flex()
                    .items_center()
                    .text_size(px(11.5))
                    .text_color(text_muted)
                    .child(div().flex_1().child(tr_str(lang_id, "日期", "Date")))
                    .child(div().w(px(120.0)).text_right().child(tr_str(lang_id, "费用 · USD", "Cost · USD")))
                    .child(div().w(px(130.0)).text_right().child("Token")),
            );
            if state.daily_rows.is_empty() {
                breakdown_body = breakdown_body.child(
                    div()
                        .py(px(18.0))
                        .text_center()
                        .text_size(px(12.0))
                        .text_color(text_muted)
                        .child(tr_str(lang_id, "此期间暂无每日记录。", "No daily records in this period.")),
                );
            } else {
                for d in &state.daily_rows {
                    breakdown_body = breakdown_body.child(
                        div()
                            .px(px(8.0))
                            .py(px(8.0))
                            .border_b_1()
                            .border_color(grid_line)
                            .flex()
                            .items_center()
                            .text_size(px(12.5))
                            .child(div().flex_1().text_color(text_pri).child(d.date.clone()))
                            .child(
                                div()
                                    .w(px(120.0))
                                    .text_right()
                                    .text_color(text_pri)
                                    .child(UsageAndCreditsState::format_usd_openbot(d.cost_usd, is_zh)),
                            )
                            .child(
                                div()
                                    .w(px(130.0))
                                    .text_right()
                                    .text_color(text_pri)
                                    .child(UsageAndCreditsState::format_token_count(d.analytics_tokens)),
                            ),
                    );
                }
            }
        }
        UsageBreakdownTab::Skills => {
            breakdown_body = breakdown_body.child(
                div()
                    .px(px(8.0))
                    .py(px(6.0))
                    .border_b_1()
                    .border_color(border)
                    .flex()
                    .items_center()
                    .text_size(px(11.5))
                    .text_color(text_muted)
                    .child(div().flex_1().child(tr_str(lang_id, "技能", "Skill")))
                    .child(div().w(px(72.0)).text_right().child(tr_str(lang_id, "加载次数", "Loads")))
                    .child(div().w(px(84.0)).text_right().child(tr_str(lang_id, "费用", "Cost")))
                    .child(div().w(px(96.0)).text_right().child("Token"))
                    .child(div().w(px(110.0)).text_right().child(tr_str(lang_id, "助手", "Agents"))),
            );
            if state.by_skill.is_empty() {
                breakdown_body = breakdown_body.child(
                    div()
                        .py(px(18.0))
                        .text_center()
                        .text_size(px(12.0))
                        .text_color(text_muted)
                        .child(tr_str(lang_id, "此期间没有加载技能。", "No skills loaded in this period.")),
                );
            } else {
                for sk in &state.by_skill {
                    breakdown_body = breakdown_body.child(
                        div()
                            .px(px(8.0))
                            .py(px(8.0))
                            .border_b_1()
                            .border_color(grid_line)
                            .flex()
                            .items_center()
                            .text_size(px(12.5))
                            .child(div().flex_1().text_color(text_pri).child(sk.skill_name.clone()))
                            .child(div().w(px(72.0)).text_right().text_color(text_pri).child(format!("{}", sk.loads)))
                            .child(
                                div()
                                    .w(px(84.0))
                                    .text_right()
                                    .text_color(text_pri)
                                    .child(UsageAndCreditsState::format_usd_openbot(sk.cost_usd, is_zh)),
                            )
                            .child(
                                div()
                                    .w(px(96.0))
                                    .text_right()
                                    .text_color(text_pri)
                                    .child(UsageAndCreditsState::format_compact_tokens(sk.analytics_tokens, is_zh)),
                            )
                            .child(
                                div()
                                    .w(px(110.0))
                                    .text_right()
                                    .text_color(text_muted)
                                    .child(format!("{}", sk.agents_count)),
                            ),
                    );
                }
            }
        }
    }

    let breakdown_card = div()
        .p(px(16.0))
        .rounded(px(14.0))
        .bg(bg_surface)
        .border_1()
        .border_color(border)
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(text_pri)
                        .child(tr_str(lang_id, "明细", "Breakdown")),
                )
                .when_some(breakdown_tabs_el, |el, tabs| el.child(tabs)),
        )
        .child(breakdown_body);

    // Machine details popover banner when user clicks top-right CPU/RAM mini-rings
    let machine_detail_banner = state.machine_popover_open.then(|| {
        let cpu_str = state
            .machine
            .cpu_percent
            .map(|p| format!("{:.0}% · {} {}", p, state.machine.cpu_cores, tr_str(lang_id, "核", "cores")))
            .unwrap_or_else(|| "—".to_string());
        let mem_str = if state.machine.memory_total_bytes > 0 {
            format!(
                "{} / {} ({:.0}%)",
                MachineResourcesMetrics::format_bytes_gb(state.machine.memory_used_bytes),
                MachineResourcesMetrics::format_bytes_gb(state.machine.memory_total_bytes),
                state.machine.memory_percent().unwrap_or(0.0),
            )
        } else {
            "—".to_string()
        };
        let disk_str = if state.machine.disk_total_bytes > 0 {
            format!(
                "{} / {} · {} {}",
                MachineResourcesMetrics::format_bytes_gb(state.machine.disk_used_bytes),
                MachineResourcesMetrics::format_bytes_gb(state.machine.disk_total_bytes),
                tr_str(lang_id, "可用", "free"),
                MachineResourcesMetrics::format_bytes_gb(state.machine.disk_free_bytes()),
            )
        } else {
            "—".to_string()
        };
        div()
            .p(px(12.0))
            .rounded(px(12.0))
            .bg(bg_surface)
            .border_1()
            .border_color(border)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(16.0))
            .text_size(px(12.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(div().text_color(text_muted).child("CPU"))
                    .child(div().text_color(text_pri).font_weight(FontWeight::MEDIUM).child(cpu_str)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(div().text_color(text_muted).child(tr_str(lang_id, "内存", "Memory")))
                    .child(div().text_color(text_pri).font_weight(FontWeight::MEDIUM).child(mem_str)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(div().text_color(text_muted).child(tr_str(lang_id, "磁盘", "Disk")))
                    .child(div().text_color(text_pri).font_weight(FontWeight::MEDIUM).child(disk_str)),
            )
    });

    let footer_meta = {
        let start = state
            .collection_started_at
            .as_deref()
            .map(|s| s.get(..10).unwrap_or(s))
            .unwrap_or("—");
        let upd = state.updated_at.as_deref().unwrap_or("—");
        if is_zh {
            format!("采集开始于 {start} · 更新于 {upd}")
        } else {
            format!("Collection started {start} · Updated {upd}")
        }
    };

    div()
        .size_full()
        .flex()
        .flex_col()
        .bg(bg_canvas)
        .child(
            div()
                .id("openbot-usage-credits-scroll")
                .flex_1()
                .min_h(px(0.0))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(16.0))
                .p(px(20.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .text_size(px(20.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(text_pri)
                                .child(tr_str(lang_id, "用量", "Usage")),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .when_some(machine_meter, |el, m| el.child(m))
                                .when_some(agent_filter, |el, a| el.child(a))
                                .when_some(metric_toggle, |el, m| el.child(m))
                                .when_some(period_ctrl, |el, p| el.child(p))
                                .when_some(refresh_btn, |el, r| el.child(r)),
                        ),
                )
                .when_some(machine_detail_banner, |el, banner| el.child(banner))
                .when_some(state.sync_error.clone(), |el, err| {
                    el.child(
                        div()
                            .px(px(12.0))
                            .py(px(8.0))
                            .rounded(px(10.0))
                            .bg(bg_surface)
                            .border_1()
                            .border_color(danger)
                            .text_size(px(11.5))
                            .text_color(danger)
                            .child(err),
                    )
                })
                .child(overview_card)
                .child(totals_section)
                .child(breakdown_card)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .pt(px(2.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(text_muted)
                                        .child(footer_meta),
                                )
                                .when_some(about_toggle_el, |el, toggle| el.child(toggle)),
                        )
                        .when(state.about_estimates_open, |el| {
                            el.child(
                                div()
                                    .p(px(12.0))
                                    .rounded(px(10.0))
                                    .bg(bg_surface)
                                    .border_1()
                                    .border_color(border)
                                    .text_size(px(11.5))
                                    .text_color(text_muted)
                                    .child(tr_str(
                                        lang_id,
                                        "费用根据各模型公开 API 标价（USD）与真实记录的输入/输出/缓存 Token 估算；若您使用 ChatGPT Plus/Pro、Claude Max 等订阅计划，此数值表示等效 API 成本而非额外扣费。总览与图表默认扣除缓存命中读取，便于准确衡量真实增量消耗。",
                                        "Costs are estimated from published API list prices (USD) applied to recorded input, output, and cache tokens. If you use a flat-rate subscription plan (e.g. ChatGPT Plus/Pro or Claude Max), this reflects equivalent API value rather than extra billing. Overview and charts exclude cached reads by default.",
                                    )),
                            )
                        }),
                ),
        )
}

/// Dedicated `Credits` wallet page renderer (`OpenBotPage::Credits`), cleanly separated from `Usage`.
pub fn render_credits_wallet_interactive<V: 'static>(
    state: &UsageAndCreditsState,
    palette: &OpenBotPalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: fn(&mut V, UsageAndCreditsUiAction, &mut Context<V>),
) -> Div {
    let dark = palette.scheme.is_dark();
    let bg_canvas = pal_rgba(palette, "--openbot-bg-canvas", if dark { 0x161618 } else { 0xF7F7F8 });
    let bg_surface = pal_rgba(palette, "--openbot-bg-surface", if dark { 0x1F1F21 } else { 0xFFFFFF });
    let bg_control = pal_rgba(palette, "--openbot-bg-control", if dark { 0x242426 } else { 0xF2F2F7 });
    let border = pal_rgba(palette, "--openbot-border-grouped", if dark { 0x2F2F32 } else { 0xE5E5EA });
    let text_pri = pal_rgba(palette, "--openbot-text-primary", if dark { 0xFFFFFF } else { 0x111111 });
    let text_muted = pal_rgba(palette, "--openbot-text-muted", if dark { 0x979797 } else { 0x6E6E73 });
    let accent = pal_rgba(palette, "--openbot-accent", 0x007CF7);
    let danger = pal_rgba(palette, "--openbot-danger", 0xFD2F3B);

    let wallet_subline = if state.pending_hold_credits > 0 {
        if lang_id.starts_with("zh") {
            format!("待结算冻结: {} 积分", state.pending_hold_credits)
        } else {
            format!("Pending hold: {} credits", state.pending_hold_credits)
        }
    } else if state.wallet_ton_balance > 0.0 {
        format!("{:.2} TON", state.wallet_ton_balance)
    } else {
        tr_str(
            lang_id,
            "余额与交易实时同步自账户钱包",
            "Live balance synced from account wallet",
        )
        .to_string()
    };

    let mut page = div()
        .size_full()
        .p(px(20.0))
        .bg(bg_canvas)
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(
            div()
                .text_size(px(20.0))
                .font_weight(FontWeight::BOLD)
                .text_color(text_pri)
                .child(tr_str(lang_id, "积分与钱包", "Credits")),
        )
        .child(
            div()
                .p(px(16.0))
                .rounded(px(14.0))
                .bg(bg_surface)
                .border_1()
                .border_color(border)
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(text_muted)
                                .child(tr_str(lang_id, "当前余额", "Balance")),
                        )
                        .child(
                            div()
                                .text_size(px(24.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(text_pri)
                                .child(if lang_id.starts_with("zh") {
                                    format!("{} 积分", state.wallet_balance_credits)
                                } else {
                                    format!("{} credits", state.wallet_balance_credits)
                                }),
                        )
                        .child(div().text_size(px(11.5)).text_color(text_muted).child(wallet_subline)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("openbot-credits-buy-btn")
                                .px(px(12.0))
                                .py(px(7.0))
                                .rounded(px(9.0))
                                .bg(accent)
                                .cursor_pointer()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xFFFFFF))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        on_action(this, UsageAndCreditsUiAction::BuyCredits, cx);
                                    }),
                                )
                                .child(tr_str(lang_id, "购买积分", "Buy Credits")),
                        )
                        .child(
                            div()
                                .id("openbot-credits-manage-btn")
                                .px(px(12.0))
                                .py(px(7.0))
                                .rounded(px(9.0))
                                .bg(bg_control)
                                .border_1()
                                .border_color(border)
                                .cursor_pointer()
                                .text_size(px(12.0))
                                .text_color(text_pri)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        on_action(this, UsageAndCreditsUiAction::MoveCredits, cx);
                                    }),
                                )
                                .child(tr_str(lang_id, "管理钱包", "Manage Wallet")),
                        ),
                ),
        );

    if !state.ledger.is_empty() {
        let mut ledger_card = div()
            .p(px(16.0))
            .rounded(px(14.0))
            .bg(bg_surface)
            .border_1()
            .border_color(border)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(text_pri)
                    .child(tr_str(lang_id, "最近变动", "Recent Activity")),
            );
        for entry in state.ledger.iter().take(25) {
            let delta_color = if entry.delta_credits >= 0 {
                pal_rgba(palette, "--openbot-success", 0x31CF76)
            } else {
                danger
            };
            ledger_card = ledger_card.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(px(12.0))
                    .child(div().text_color(text_pri).child(entry.label.clone()))
                    .child(
                        div()
                            .text_color(delta_color)
                            .child(format!("{:+} cr · {}", entry.delta_credits, entry.created_at)),
                    ),
            );
        }
        page = page.child(ledger_card);
    }

    page
}

#[cfg(test)]
mod usage_credits_tests {
    use super::*;
    use gpui_telegram_client::net::hermes_client::{
        HermesAgentUsageDto, HermesDailyUsageDto, HermesProviderUsageDto, HermesSkillUsageDto,
        HermesUsageSummaryDto,
    };

    #[std::prelude::v1::test]
    fn usage_and_credits_default_has_zero_fake_data() {
        let state = UsageAndCreditsState::default();
        assert_eq!(state.selected_range_days, 30);
        assert_eq!(state.metric_mode, UsageMetricMode::Cost);
        assert_eq!(state.breakdown_tab, UsageBreakdownTab::Agents);
        assert_eq!(state.total_cost_usd(), 0.0);
        assert_eq!(state.total_tokens(), 0);
        assert_eq!(state.total_analytics_tokens(), 0);
        assert!(state.series.is_empty());
        assert!(state.by_model.is_empty());
        assert!(state.by_agent.is_empty());
        assert!(state.daily_rows.is_empty());
        assert!(state.by_skill.is_empty());
        assert!(!state.machine.sampled);
        assert_eq!(state.machine.memory_total_bytes, 0);
        assert_eq!(state.machine.disk_total_bytes, 0);
        assert_eq!(UsageAndCreditsState::format_usd_openbot(12.345, true), "US$12.35");
        assert_eq!(UsageAndCreditsState::format_usd_openbot(12.345, false), "$12.35");
    }

    #[std::prelude::v1::test]
    fn usage_and_credits_computes_non_cached_analytics_tokens_and_breakdowns() {
        let mut state = UsageAndCreditsState::default();
        let dates = UsageAndCreditsState::utc_date_window(7);
        let today = dates.last().cloned().unwrap_or_else(|| "2026-11-28".to_string());
        let mut daily_cost = vec![0.0; dates.len()];
        let mut daily_tokens = vec![0u64; dates.len()];
        let mut daily_cached = vec![0u64; dates.len()];
        if let Some(last) = daily_cost.last_mut() {
            *last = 1.75;
        }
        if let Some(last) = daily_tokens.last_mut() {
            *last = 100_000;
        }
        if let Some(last) = daily_cached.last_mut() {
            *last = 60_000;
        }

        let summary = HermesUsageSummaryDto {
            total_turns: 12,
            sessions_count: 3,
            user_messages: 12,
            assistant_messages: 12,
            prompt_tokens: 80_000,
            completion_tokens: 20_000,
            cached_tokens: 60_000,
            cache_creation_tokens: 5_000,
            total_tokens: 100_000,
            estimated_cost_usd: 1.75,
            tool_calls: 4,
            range_days: 7,
            dates: dates.clone(),
            by_provider: vec![HermesProviderUsageDto {
                provider_id: "codex:alice@example.com".to_string(),
                display_name: "ChatGPT".to_string(),
                input_tokens: 80_000,
                output_tokens: 20_000,
                cached_tokens: 60_000,
                cache_creation_tokens: 5_000,
                total_tokens: 100_000,
                cost_usd: 1.75,
                turns: 12,
                daily_cost_usd: daily_cost,
                daily_tokens,
                daily_cached_tokens: daily_cached,
                models: vec!["gpt-5.4".to_string()],
            }],
            by_model: vec![serde_json::json!({
                "provider_id": "codex:alice@example.com",
                "model": "gpt-5.4",
                "input_tokens": 80_000,
                "output_tokens": 20_000,
                "cached_tokens": 60_000,
                "cache_creation_tokens": 5_000,
                "total_cost_usd": 1.75,
                "message_count": 12
            })],
            by_agent: vec![HermesAgentUsageDto {
                agent_id: "agent-alpha".to_string(),
                agent_name: "Alpha".to_string(),
                provider_id: "codex".to_string(),
                sessions: 3,
                turns: 12,
                input_tokens: 80_000,
                output_tokens: 20_000,
                cached_tokens: 60_000,
                cache_creation_tokens: 5_000,
                cost_usd: 1.75,
            }],
            daily: vec![HermesDailyUsageDto {
                date: today.clone(),
                uncached_input: 15_000,
                cached_input: 60_000,
                cache_creation: 5_000,
                output: 20_000,
                processed_tokens: 100_000,
                cost_usd: 1.75,
                turns: 12,
            }],
            by_skill: vec![HermesSkillUsageDto {
                skill: "code-review".to_string(),
                loads: 5,
                tokens: 12_000,
                cost_usd: 0.40,
                agents: 2,
            }],
            collection_started_at: Some(today.clone()),
            updated_at: Some(today),
        };

        state.apply_live_sources_with_local_fabushi(Some(&summary), None, None, 7);
        assert!(state.has_synced);
        assert!((state.total_cost_usd() - 1.75).abs() < 1e-6);
        assert_eq!(state.total_tokens(), 100_000);
        assert_eq!(state.total_cached_tokens(), 60_000);
        assert_eq!(
            state.total_analytics_tokens(),
            40_000,
            "analytics tokens must exclude cached_tokens"
        );
        assert_eq!(state.sessions_count, 3);
        assert_eq!(state.total_cache_creation_tokens(), 5_000);
        assert_eq!(state.series.len(), 1);
        assert_eq!(state.series[0].provider_id, "codex");
        assert_eq!(state.by_model.len(), 1);
        assert_eq!(state.by_agent.len(), 1);
        assert_eq!(state.daily_rows.len(), 1);
        assert_eq!(state.by_skill.len(), 1);
        assert_eq!(state.by_skill[0].skill_name, "code-review");
        assert_eq!(state.by_skill[0].agents_count, 2);
    }
}
