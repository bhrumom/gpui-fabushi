//! Secondary OpenBot workspace pages (`OB-F18`):
//! - `RoutineCalendarState` & `render_routine_calendar` (`44`-day DST-safe window, `week/month/day`, `UPCOMING_LIMIT = 6`, inline create card)
//! - `TasksPanelState` & `render_tasks_panel` (`MAX_TASKS_PER_AGENT = 50`, resizable split)
//! - `LibraryPanelState` & `render_library_panel` (`Mosaic`/`List`, `marquee_selection = true`, `StorageUsageBar`, `MachineResources`)
//! - `MarketplacePageState` & `render_marketplace_page` (3 tabs `apps/agents/skills`, breadcrumbs, `fishing` alpha fallback via M2 `MarketplaceNoMatchPlushState`)
//! - `CrmPageState` & `render_crm_page` (13 SQLite tables, `customers`/`payments` with overdue `data-late` badge, Stripe Connectors, `CrmCustomerPanel` redaction, `ReviewPanel` `crm_propose`)
//! - `UsageAndCreditsState` & `render_usage_and_credits` (provider token/cost charts, quota bars, rolling metallic price display, credits wallet)

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::f32::consts::{FRAC_PI_2, TAU};

use chrono::{Datelike, Days, Duration as ChronoDuration, Local, NaiveDate, Utc, Weekday};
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_free_bytes_opt: Option<u64>,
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
            return None;
        }
        let free = self.disk_free_bytes();
        let denom = self.disk_used_bytes.saturating_add(free);
        let ratio = if denom > 0 {
            self.disk_used_bytes as f64 / denom as f64
        } else {
            self.disk_used_bytes as f64 / self.disk_total_bytes as f64
        };
        Some((ratio * 100.0).clamp(0.0, 100.0) as f32)
    }

    pub fn disk_free_bytes(&self) -> u64 {
        self.disk_free_bytes_opt
            .unwrap_or_else(|| self.disk_total_bytes.saturating_sub(self.disk_used_bytes))
    }

    /// Binary GiB/MiB formatter (OpenBot `format.fileSize`, used for Memory: `6.7 GB / 8.0 GB`).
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

    /// Decimal GB/MB formatter (OpenBot `format.diskSize` & macOS Finder, used for Disk: `234.7 GB / 245.1 GB`).
    pub fn format_disk_bytes_gb(bytes: u64) -> String {
        const GB: f64 = 1_000_000_000.0;
        const MB: f64 = 1_000_000.0;
        if bytes as f64 >= GB {
            format!("{:.1} GB", bytes as f64 / GB)
        } else if bytes as f64 >= MB {
            format!("{:.0} MB", bytes as f64 / MB)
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
                author: "Fabushi".into(),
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
                    "Fabushi".into()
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
                    "Fabushi".into()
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
                    "Fabushi".into()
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

fn is_synthetic_local_usage(provider_id: &str, model: &str) -> bool {
    let p = provider_id.trim().to_ascii_lowercase();
    let m = model.trim().to_ascii_lowercase();
    let tail = m.rsplit_once('/').map(|(_, t)| t).unwrap_or(&m);
    p == "local_hermes" || tail == "hermes-local-v1"
}

fn is_synthetic_local_provider_entry(provider_id: &str, models: &[String], cost_usd: f64) -> bool {
    let p = provider_id.trim().to_ascii_lowercase();
    if p == "local_hermes" {
        return true;
    }
    if p == "local" && (!cost_usd.is_finite() || cost_usd <= 0.0) {
        return models.is_empty()
            || models.iter().all(|m| {
                let t = m.trim().to_ascii_lowercase();
                let tail = t.rsplit_once('/').map(|(_, s)| s).unwrap_or(&t);
                tail.is_empty() || tail == "hermes-local-v1" || tail == "unknown"
            });
    }
    false
}

pub(crate) fn canonicalize_openbot_provider_with_model(raw: &str, model: &str) -> (String, String) {
    let p = raw.trim().to_ascii_lowercase();
    if let Some(rest) = p
        .strip_prefix("magpie_provider:")
        .or_else(|| p.strip_prefix("magpie:"))
    {
        return canonicalize_openbot_provider_with_model(rest, model);
    }
    let base = p.split(':').next().unwrap_or(p.as_str()).trim();
    if base.is_empty()
        || base == "other"
        || base == "unknown"
        || base == "chat_completions"
        || base == "responses"
        || base == "openai_compatible"
    {
        let inferred = infer_provider_from_model(model);
        if inferred != "other" {
            return canonicalize_openbot_provider(inferred);
        }
    }
    canonicalize_openbot_provider(&p)
}

fn canonicalize_openbot_provider(raw: &str) -> (String, String) {
    let p = raw.trim().to_ascii_lowercase();
    if let Some(rest) = p
        .strip_prefix("magpie_provider:")
        .or_else(|| p.strip_prefix("magpie:"))
    {
        return canonicalize_openbot_provider(rest);
    }
    let base = p.split(':').next().unwrap_or(p.as_str());
    match base {
        "codex"
        | "codex_acct"
        | "codex_chatgpt"
        | "codex_oauth"
        | "codex_responses"
        | "magpie_codex"
        | "openai"
        | "openai_responses"
        | "chatgpt" => ("codex".into(), "ChatGPT".into()),
        "claude"
        | "claude_acct"
        | "claude_code"
        | "claude_oauth"
        | "anthropic"
        | "anthropic_messages" => ("claude".into(), "Claude".into()),
        "grok" | "grok_acct" | "grok_supergrok" | "xai" => ("grok".into(), "Grok".into()),
        "gemini"
        | "gemini_acct"
        | "gemini_code_assist"
        | "gemini_generate_content"
        | "magpie_gemini"
        | "google"
        | "google_vertex"
        | "google-vertex"
        | "antigravity"
        | "antigravity_acct" => ("antigravity".into(), "Gemini".into()),
        "opencode" => ("opencode".into(), "OpenCode".into()),
        "cursor" | "cursor_cli" => ("cursor".into(), "Cursor".into()),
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
        "hermes" | "fabushi" => ("fabushi".into(), "Fabushi".into()),
        "local" | "local_hermes" | "ollama" | "lmstudio" | "vllm" => ("local".into(), "Local".into()),
        "" => ("other".into(), "Other".into()),
        other if other.starts_with("codex_") || other.starts_with("openai_") => {
            ("codex".into(), "ChatGPT".into())
        }
        other if other.starts_with("claude_") || other.starts_with("anthropic_") => {
            ("claude".into(), "Claude".into())
        }
        other
            if other.starts_with("gemini_")
                || other.starts_with("google_")
                || other.starts_with("antigravity_") =>
        {
            ("antigravity".into(), "Gemini".into())
        }
        other if other.starts_with("grok_") || other.starts_with("xai_") => {
            ("grok".into(), "Grok".into())
        }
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

fn reestimate_missing_cost_usd(
    provider_id: &str,
    model: &str,
    input_tokens: u64,
    output_tokens: u64,
    cached_tokens: u64,
    cache_creation_tokens: u64,
    existing_cost: f64,
) -> f64 {
    if existing_cost.is_finite() && existing_cost > 0.0 {
        return existing_cost;
    }
    if input_tokens == 0 && output_tokens == 0 && cached_tokens == 0 && cache_creation_tokens == 0 {
        return 0.0;
    }
    gpui_telegram_agent::hermes::providers::estimate_token_cost_usd(
        provider_id,
        model,
        gpui_telegram_agent::hermes::providers::ApiMode::ChatCompletions,
        &gpui_telegram_agent::hermes::providers::TokenUsage {
            input_tokens,
            output_tokens,
            cache_read_tokens: cached_tokens,
            cache_creation_tokens,
            total_tokens: input_tokens.saturating_add(output_tokens),
            estimated_cost_usd: 0.0,
        },
    )
}

fn openbot_series_color_hex(provider_id: &str, dark_scheme: bool, extra_idx: usize) -> u32 {
    match provider_id {
        "codex" => if dark_scheme { 0xD6ADF2 } else { 0x8E4FC0 },
        "claude" => 0xD97757,
        "grok" => if dark_scheme { 0x6BC7D9 } else { 0x16849B },
        _ => {
            const EXTRAS_DARK: [u32; 4] = [0xD55181, 0x199E70, 0xC98500, 0x3987E5];
            const EXTRAS_LIGHT: [u32; 4] = [0xC4336B, 0x148A61, 0xA86F00, 0x2F74C9];
            if dark_scheme {
                EXTRAS_DARK[extra_idx % EXTRAS_DARK.len()]
            } else {
                EXTRAS_LIGHT[extra_idx % EXTRAS_LIGHT.len()]
            }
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

/// Active header popover / dropdown inside the 1:1 OpenBot `Usage` view (mutually exclusive).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UsageOpenPopover {
    #[default]
    None,
    Machine,
    AgentFilter,
    Metric,
    Period,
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
    #[serde(default)]
    pub provider_id: String,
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
    TogglePopover(UsageOpenPopover),
    ClosePopovers,
    HoverChartBucket(Option<usize>),
    HoverMachineMeter(bool),
    OpenStorage,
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
    pub open_popover: UsageOpenPopover,
    #[serde(default)]
    pub hovered_chart_bucket: Option<usize>,
    #[serde(skip)]
    pub machine_meter_hovered: bool,
    /// Persistent directory of `(agent_id, display_name, provider_id)` so the `All agents` dropdown
    /// stays populated even when filtered to a single assistant.
    #[serde(default)]
    pub available_agents: Vec<(String, String, String)>,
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
            date_labels: Self::local_date_window(30),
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
            open_popover: UsageOpenPopover::None,
            hovered_chart_bucket: None,
            machine_meter_hovered: false,
            available_agents: Vec::new(),
            about_estimates_open: false,
        }
    }
}

impl UsageAndCreditsState {
    /// Returns the last `range_days` UTC calendar dates (`YYYY-MM-DD`) ending today inclusive.
    pub fn utc_date_window(range_days: u32) -> Vec<String> {
        let days = range_days.clamp(1, 365);
        let today = Utc::now().date_naive();
        Self::date_window_ending(today, days)
    }

    /// Returns the last `range_days` local OS calendar dates (`YYYY-MM-DD`) ending today inclusive.
    pub fn local_date_window(range_days: u32) -> Vec<String> {
        let days = range_days.clamp(1, 365);
        let today = Local::now().date_naive();
        Self::date_window_ending(today, days)
    }

    fn date_window_ending(end_date: NaiveDate, range_days: u32) -> Vec<String> {
        let days = range_days.clamp(1, 365);
        (0..days)
            .rev()
            .map(|offset| {
                (end_date - ChronoDuration::days(i64::from(offset)))
                    .format("%Y-%m-%d")
                    .to_string()
            })
            .collect()
    }

    /// Updates the directory of known real assistants (`(id, display_name, provider_id)`) so the
    /// agent filter dropdown & breakdown table show crisp real names and provider icons.
    pub fn sync_known_agents(&mut self, agents: Vec<(String, String, String)>) {
        let mut by_id: BTreeMap<String, (String, String)> = BTreeMap::new();
        for (id, name, prov) in &self.available_agents {
            let trimmed = id.trim();
            if !trimmed.is_empty() {
                by_id.insert(trimmed.to_string(), (name.clone(), prov.clone()));
            }
        }
        let is_fallback_name = |id: &str, name: &str| -> bool {
            let n = name.trim();
            n.is_empty()
                || n == id
                || n.starts_with("Bot #")
                || n == "New agent"
                || n == "Default Assistant"
        };
        for (id, name, prov) in agents {
            let trimmed = id.trim();
            if trimmed.is_empty() {
                continue;
            }
            let existing = by_id.get(trimmed).cloned();
            let clean_name = if let Some((ref prev_name, _)) = existing {
                if !is_fallback_name(trimmed, prev_name) && is_fallback_name(trimmed, &name) {
                    prev_name.clone()
                } else if name.trim().is_empty() {
                    trimmed.to_string()
                } else {
                    name.trim().to_string()
                }
            } else if name.trim().is_empty() {
                trimmed.to_string()
            } else {
                name.trim().to_string()
            };
            let clean_prov = if prov.trim().is_empty() {
                existing.map(|(_, p)| p).unwrap_or_default()
            } else {
                canonicalize_openbot_provider(&prov).0
            };
            by_id.insert(trimmed.to_string(), (clean_name, clean_prov));
        }
        self.available_agents = by_id
            .into_iter()
            .map(|(id, (name, prov))| (id, name, prov))
            .collect();
        self.enrich_agent_rows_from_directory();
    }

    fn enrich_agent_rows_from_directory(&mut self) {
        if self.available_agents.is_empty() || self.by_agent.is_empty() {
            return;
        }
        let lookup: HashMap<&str, (&str, &str)> = self
            .available_agents
            .iter()
            .map(|(id, name, prov)| (id.as_str(), (name.as_str(), prov.as_str())))
            .collect();
        for row in &mut self.by_agent {
            if let Some(&(known_name, known_prov)) = lookup.get(row.agent_id.as_str()) {
                if !known_name.is_empty()
                    && (row.agent_name == row.agent_id
                        || row.agent_name.starts_with("Bot #")
                        || row.agent_name == "New agent"
                        || row.agent_name == "Default Assistant")
                {
                    row.agent_name = known_name.to_string();
                }
                if row.provider_id.is_empty() && !known_prov.is_empty() {
                    row.provider_id = known_prov.to_string();
                }
            }
        }
    }

    /// Returns `true` when at least one real turn, message, or token exists in the selected period.
    pub fn has_real_usage(&self) -> bool {
        self.total_turns > 0
            || self.user_messages > 0
            || self.assistant_messages > 0
            || self.total_tokens() > 0
            || self.total_cost_usd() > 0.0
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

    /// OpenBot localized USD formatting (`US$0.43`, `US$0.0039` in zh-CN; `$0.43`, `$0.0039` in en).
    pub fn format_usd_openbot(usd: f64, is_zh: bool) -> String {
        let safe = if usd.is_finite() { usd.max(0.0) } else { 0.0 };
        let prefix = if is_zh { "US$" } else { "$" };
        if safe > 0.0 && safe < 0.01 {
            let digits = ((-safe.log10().floor() as isize) + 1).clamp(2, 6) as usize;
            let raw = format!("{safe:.digits$}");
            let trimmed = raw.trim_end_matches('0').trim_end_matches('.');
            format!("{prefix}{trimmed}")
        } else {
            format!("{prefix}{:.2}", safe)
        }
    }

    /// OpenBot axis USD formatting (compact above $1,000, matching `usageAxisCost`).
    pub fn format_axis_usd_openbot(usd: f64, is_zh: bool) -> String {
        let safe = if usd.is_finite() { usd.max(0.0) } else { 0.0 };
        let prefix = if is_zh { "US$" } else { "$" };
        if safe >= 1_000.0 {
            if is_zh && safe >= 10_000.0 {
                format!("{prefix}{:.1}万", safe / 10_000.0)
            } else {
                format!("{prefix}{:.1}K", safe / 1_000.0)
            }
        } else {
            Self::format_usd_openbot(safe, is_zh)
        }
    }

    /// OpenBot exact USD table cell (`0.4215 USD`, matching `usageExactCost`).
    pub fn format_exact_usd_openbot(usd: f64, is_zh: bool) -> String {
        if !usd.is_finite() || usd < 0.0 {
            return if is_zh { "无费用估算" } else { "No cost estimate" }.to_string();
        }
        if usd == 0.0 {
            return "0 USD".to_string();
        }
        let raw = format!("{usd:.6}");
        let trimmed = raw.trim_end_matches('0').trim_end_matches('.');
        format!("{trimmed} USD")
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

    /// OpenBot compact localized token count (`20.83万`, `1866` in zh; `208.3K`, `1.87K` in en).
    pub fn format_compact_tokens(tokens: u64, is_zh: bool) -> String {
        let trim_2dp = |v: f64| -> String {
            let s = format!("{v:.2}");
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        };
        if is_zh {
            if tokens >= 100_000_000 {
                format!("{}亿", trim_2dp(tokens as f64 / 100_000_000.0))
            } else if tokens >= 10_000 {
                format!("{:.2}万", tokens as f64 / 10_000.0)
            } else {
                tokens.to_string()
            }
        } else if tokens >= 1_000_000_000 {
            format!("{}B", trim_2dp(tokens as f64 / 1_000_000_000.0))
        } else if tokens >= 1_000_000 {
            format!("{}M", trim_2dp(tokens as f64 / 1_000_000.0))
        } else if tokens >= 1_000 {
            format!("{:.1}K", tokens as f64 / 1_000.0)
        } else {
            tokens.to_string()
        }
    }

    /// Resets usage and credits state back to clean empty zero values (used on logout / account switch).
    pub fn reset(&mut self) {
        let range = self.selected_range_days.clamp(1, 365);
        let machine = self.machine;
        *self = Self {
            selected_range_days: range,
            date_labels: Self::local_date_window(range),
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
    /// 2) Local in-process `FabushiBotHost` SQLite `usage_events` (across ALL bot DBs)
    /// 3) Local `openbot.db` `AgentUsageStore` host analytics
    ///
    /// Strictly strips synthetic offline rule-bot (`local_hermes` / `hermes-local-v1`) artifacts
    /// even when connected to an older backend build.
    pub fn apply_live_sources_with_local_fabushi(
        &mut self,
        server_hermes: Option<&HermesUsageSummaryDto>,
        local_fabushi_hermes: Option<&HermesUsageSummaryDto>,
        openbot: Option<&HostAnalytics>,
        range_days: u32,
    ) {
        let clamped_days = range_days.clamp(1, 365);
        self.selected_range_days = clamped_days;

        // Anchor the date window to the latest calendar date across real local/remote inputs so
        // both local-timezone hosts (e.g. UTC+8) and UTC test fixtures align cleanly without drift.
        let mut end_date = Local::now().date_naive();
        for src in [server_hermes, local_fabushi_hermes].into_iter().flatten() {
            if let Some(last) = src.dates.last() {
                if let Ok(d) = NaiveDate::parse_from_str(last.trim(), "%Y-%m-%d") {
                    if d > end_date {
                        end_date = d;
                    }
                }
            }
            for day in &src.daily {
                if let Ok(d) = NaiveDate::parse_from_str(day.date.trim(), "%Y-%m-%d") {
                    if d > end_date {
                        end_date = d;
                    }
                }
            }
        }
        if let Some(ob) = openbot {
            if let Ok(d) = NaiveDate::parse_from_str(ob.end_date.trim(), "%Y-%m-%d") {
                if d > end_date {
                    end_date = d;
                }
            }
        }

        let dates: Vec<String> = Self::date_window_ending(end_date, clamped_days);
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
            let mut source_had_real_usage = false;
            let mut source_real_turns: u64 = 0;
            let mut source_synthetic_only = false;

            if !h.by_provider.is_empty() {
                let mut kept_any = false;
                for p in &h.by_provider {
                    if is_synthetic_local_provider_entry(&p.provider_id, &p.models, p.cost_usd) {
                        continue;
                    }
                    kept_any = true;
                    source_had_real_usage = true;
                    source_real_turns = source_real_turns.saturating_add(p.turns);

                    let first_model = p.models.first().map(String::as_str).unwrap_or("");
                    let (pid, default_name) =
                        canonicalize_openbot_provider_with_model(&p.provider_id, first_model);
                    let raw_disp = p.display_name.trim();
                    let raw_disp_is_internal = raw_disp.is_empty()
                        || raw_disp.contains(':')
                        || raw_disp.contains('@')
                        || raw_disp == "OpenAI / Codex"
                        || raw_disp.eq_ignore_ascii_case("google_vertex")
                        || raw_disp.eq_ignore_ascii_case("google-vertex")
                        || raw_disp.eq_ignore_ascii_case("codex")
                        || raw_disp.starts_with("magpie_");
                    let is_known_canonical = matches!(
                        pid.as_str(),
                        "codex"
                            | "claude"
                            | "grok"
                            | "antigravity"
                            | "opencode"
                            | "cursor"
                            | "cline"
                            | "deepseek"
                            | "openrouter"
                            | "qwen"
                            | "kimi"
                            | "glm"
                            | "minimax"
                            | "mistral"
                            | "copilot"
                            | "devin"
                            | "pi"
                            | "muse"
                            | "hermes"
                            | "local"
                    );
                    let display_name = if is_known_canonical || raw_disp_is_internal {
                        default_name
                    } else {
                        raw_disp.to_string()
                    };
                    let effective_cost = reestimate_missing_cost_usd(
                        &pid,
                        first_model,
                        p.input_tokens,
                        p.output_tokens,
                        p.cached_tokens,
                        p.cache_creation_tokens,
                        p.cost_usd,
                    );
                    let entry = merged.entry(pid.clone()).or_insert_with(|| Acc {
                        provider_id: pid.clone(),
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
                    if effective_cost.is_finite() && effective_cost > 0.0 {
                        entry.cost_usd += effective_cost;
                    }
                    entry.turns = entry.turns.saturating_add(p.turns);
                    for m in &p.models {
                        if !m.trim().is_empty() && !is_synthetic_local_usage(&pid, m) {
                            entry.models.insert(m.trim().to_string());
                        }
                    }
                    let mut daily_cost_sum = 0.0_f64;
                    let mut daily_tok_sum = 0u64;
                    for (src_idx, d_str) in h.dates.iter().enumerate() {
                        if let Some(&dst_idx) = date_index.get(d_str.as_str()) {
                            let c = p.daily_cost_usd.get(src_idx).copied().unwrap_or(0.0);
                            let t = p.daily_tokens.get(src_idx).copied().unwrap_or(0);
                            let cache_d = p.daily_cached_tokens.get(src_idx).copied().unwrap_or(0);
                            if c.is_finite() && c > 0.0 {
                                entry.daily_cost[dst_idx] += c;
                                daily_cost_sum += c;
                            }
                            entry.daily_tokens[dst_idx] =
                                entry.daily_tokens[dst_idx].saturating_add(t);
                            entry.daily_cached[dst_idx] =
                                entry.daily_cached[dst_idx].saturating_add(cache_d);
                            daily_tok_sum = daily_tok_sum.saturating_add(t);
                        }
                    }
                    // If server reported daily tokens but zero daily cost for a newly priced model,
                    // distribute the re-estimated cost proportionally across days with token activity.
                    if daily_cost_sum <= 0.0 && effective_cost > 0.0 && daily_tok_sum > 0 {
                        for (src_idx, d_str) in h.dates.iter().enumerate() {
                            if let Some(&dst_idx) = date_index.get(d_str.as_str()) {
                                let t = p.daily_tokens.get(src_idx).copied().unwrap_or(0);
                                if t > 0 {
                                    entry.daily_cost[dst_idx] +=
                                        effective_cost * (t as f64 / daily_tok_sum as f64);
                                }
                            }
                        }
                    }
                }
                if !kept_any {
                    source_synthetic_only = true;
                }
            } else if h.prompt_tokens > 0 || h.completion_tokens > 0 || h.estimated_cost_usd > 0.0 {
                if !h.by_model.is_empty() {
                    let mut kept_any = false;
                    for row in &h.by_model {
                        let model = row.get("model").and_then(|v| v.as_str()).unwrap_or("unknown");
                        let raw_p = row
                            .get("provider_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or_else(|| infer_provider_from_model(model));
                        if is_synthetic_local_usage(raw_p, model) {
                            continue;
                        }
                        let in_t = row.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                        let out_t = row.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                        let cache_t = row.get("cached_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                        let cache_cr = row
                            .get("cache_creation_tokens")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0);
                        let raw_cost = row.get("total_cost_usd").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        if is_synthetic_local_provider_entry(raw_p, &[model.to_string()], raw_cost) {
                            continue;
                        }
                        kept_any = true;
                        source_had_real_usage = true;
                        let cost = reestimate_missing_cost_usd(
                            raw_p, model, in_t, out_t, cache_t, cache_cr, raw_cost,
                        );
                        let turns = row.get("message_count").and_then(|v| v.as_u64()).unwrap_or(0);
                        source_real_turns = source_real_turns.saturating_add(turns);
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
                    if !kept_any {
                        source_synthetic_only = true;
                    }
                } else if h.estimated_cost_usd > 0.0 {
                    source_had_real_usage = true;
                    source_real_turns = h.total_turns;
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
                    entry.cost_usd += h.estimated_cost_usd;
                    entry.turns = entry.turns.saturating_add(h.total_turns);
                    if let Some(last) = entry.daily_cost.last_mut() {
                        *last += h.estimated_cost_usd;
                    }
                    if let Some(last) = entry.daily_tokens.last_mut() {
                        *last = last.saturating_add(h.prompt_tokens.saturating_add(h.completion_tokens));
                    }
                    if let Some(last) = entry.daily_cached.last_mut() {
                        *last = last.saturating_add(h.cached_tokens);
                    }
                } else {
                    source_synthetic_only = true;
                }
            }

            if source_synthetic_only || !source_had_real_usage {
                return;
            }

            let effective_turns = if source_real_turns > 0 {
                source_real_turns
            } else {
                h.total_turns
            };
            total_turns = total_turns.saturating_add(effective_turns);
            sessions_count = sessions_count.saturating_add(h.sessions_count);
            user_messages = user_messages.saturating_add(if h.user_messages > 0 {
                h.user_messages
            } else {
                effective_turns
            });
            assistant_messages = assistant_messages.saturating_add(if h.assistant_messages > 0 {
                h.assistant_messages
            } else {
                effective_turns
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
                if is_synthetic_local_usage(raw_p, model) {
                    continue;
                }
                let in_t = row.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                let out_t = row.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                let cache_t = row.get("cached_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                let cache_cr = row
                    .get("cache_creation_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let raw_cost = row.get("total_cost_usd").and_then(|v| v.as_f64()).unwrap_or(0.0);
                if is_synthetic_local_provider_entry(raw_p, &[model.to_string()], raw_cost) {
                    continue;
                }
                let cost = reestimate_missing_cost_usd(
                    raw_p, model, in_t, out_t, cache_t, cache_cr, raw_cost,
                );
                let (pid, display_provider) =
                    canonicalize_openbot_provider_with_model(raw_p, model);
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
                if is_synthetic_local_provider_entry(&a.provider_id, &[], a.cost_usd) {
                    continue;
                }
                let proc_t = a.input_tokens.saturating_add(a.output_tokens);
                let ana_t = proc_t.saturating_sub(a.cached_tokens);
                let canonical_pid = if a.provider_id.trim().is_empty() {
                    String::new()
                } else {
                    canonicalize_openbot_provider(&a.provider_id).0
                };
                let entry = agent_map
                    .entry(a.agent_id.clone())
                    .or_insert_with(|| UsageAgentRow {
                        agent_id: a.agent_id.clone(),
                        agent_name: a.agent_name.clone(),
                        provider_id: canonical_pid.clone(),
                        sessions_count: 0,
                        cost_usd: 0.0,
                        analytics_tokens: 0,
                        processed_tokens: 0,
                        turns: 0,
                    });
                if entry.provider_id.is_empty() && !canonical_pid.is_empty() {
                    entry.provider_id = canonical_pid;
                }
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
                if proc_t == 0 && d.cost_usd <= 0.0 && d.turns == 0 {
                    continue;
                }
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
            let ob_has_activity = ob.totals.turns > 0
                || ob.totals.user_messages > 0
                || ob.totals.processed_tokens > 0
                || ob.totals.estimated_cost_usd.unwrap_or(0.0) > 0.0;
            if ob_has_activity {
                total_turns = total_turns.saturating_add(ob.totals.turns as u64);
                sessions_count = sessions_count.saturating_add(ob.totals.sessions as u64);
                user_messages = user_messages.saturating_add(ob.totals.user_messages as u64);
                assistant_messages = assistant_messages.saturating_add(if ob.totals.assistant_messages > 0 {
                    ob.totals.assistant_messages as u64
                } else {
                    ob.totals.turns as u64
                });
                total_cache_creation =
                    total_cache_creation.saturating_add(ob.totals.cache_creation.unwrap_or(0));
            }
            if !ob.collection_started_at.trim().is_empty()
                && earliest_start
                    .as_deref()
                    .is_none_or(|prev| ob.collection_started_at.as_str() < prev)
            {
                earliest_start = Some(ob.collection_started_at.clone());
            }

            for m in &ob.models {
                if is_synthetic_local_usage(&m.provider, &m.model) {
                    continue;
                }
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
                let cost = reestimate_missing_cost_usd(
                    &pid,
                    &m.model,
                    in_t,
                    out_t,
                    cached,
                    cache_cr,
                    m.totals.estimated_cost_usd.unwrap_or(0.0),
                );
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
                if is_synthetic_local_usage(&pd.provider, "") {
                    continue;
                }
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
                        agent_name: if a.agent_id == openbot_storage::WORKFLOWS_USAGE_ID {
                            "Workflows".to_string()
                        } else {
                            a.agent_id.clone()
                        },
                        provider_id: String::new(),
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
                if proc_t == 0 && d.totals.estimated_cost_usd.unwrap_or(0.0) <= 0.0 && d.totals.turns == 0 {
                    continue;
                }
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
        skills_vec.sort_by(|a, b| b.analytics_tokens.cmp(&a.analytics_tokens).then_with(|| b.loads.cmp(&a.loads)).then_with(|| a.skill_name.cmp(&b.skill_name)));

        // Merge newly observed agents into persistent `available_agents` directory.
        let discovered: Vec<(String, String, String)> = agents_vec
            .iter()
            .map(|a| (a.agent_id.clone(), a.agent_name.clone(), a.provider_id.clone()))
            .collect();

        self.by_model = models_vec;
        self.by_agent = agents_vec;
        self.daily_rows = daily_vec;
        self.by_skill = skills_vec;
        self.date_labels = dates;
        self.total_turns = if self.series.is_empty() { 0 } else { total_turns };
        self.sessions_count = if self.series.is_empty() {
            0
        } else {
            sessions_count.max(if total_turns > 0 { 1 } else { 0 })
        };
        self.user_messages = if self.series.is_empty() { 0 } else { user_messages };
        self.assistant_messages = if self.series.is_empty() { 0 } else { assistant_messages };
        self.cache_creation_tokens = if self.series.is_empty() { 0 } else { total_cache_creation };
        self.collection_started_at = earliest_start;
        self.updated_at = Some(Local::now().format("%Y/%-m/%-d %H:%M:%S").to_string());
        self.is_loading = false;
        self.has_synced = true;
        self.sync_error = None;
        self.hovered_chart_bucket = None;

        if !discovered.is_empty() {
            self.sync_known_agents(discovered);
        } else {
            self.enrich_agent_rows_from_directory();
        }
    }
}

fn infer_provider_from_model(model: &str) -> &'static str {
    let m = model.trim().to_ascii_lowercase();
    let tail = m.rsplit_once('/').map(|(_, t)| t).unwrap_or(&m);
    if tail == "hermes-local-v1" {
        "local_hermes"
    } else if tail.contains("claude") {
        "claude"
    } else if tail.contains("gpt-")
        || tail.contains("codex")
        || tail.starts_with("o1")
        || tail.starts_with("o3")
        || tail.starts_with("o4")
    {
        "codex"
    } else if tail.contains("grok") {
        "grok"
    } else if tail.contains("gemini") {
        "antigravity"
    } else if tail.contains("deepseek") {
        "deepseek"
    } else if tail.contains("qwen") {
        "qwen"
    } else if tail.contains("kimi") || tail.contains("moonshot") {
        "kimi"
    } else if tail.contains("glm") {
        "glm"
    } else if tail.contains("minimax") {
        "minimax"
    } else if tail.contains("mistral") || tail.contains("codestral") {
        "mistral"
    } else {
        "other"
    }
}

#[derive(Clone)]
struct ChartSegment {
    provider_id: String,
    display_name: String,
    color_hex: u32,
    value: f64,
}

#[derive(Clone)]
struct ChartBucket {
    label: String,
    full_date_label: String,
    segments: Vec<ChartSegment>,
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

    // Group into daily (<=31d), weekly (90d -> ~13 buckets), or monthly (365d -> ~12 buckets)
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
        let start_iso = &state.date_labels[i];
        let end_iso = &state.date_labels[end - 1];
        let label = if bucket_size >= 30 {
            format_month_date_openbot(start_iso, is_zh)
        } else {
            format_short_date_openbot(start_iso, is_zh)
        };
        let full_date_label = if end > i + 1 {
            format!(
                "{} – {}",
                format_short_date_openbot(start_iso, is_zh),
                format_short_date_openbot(end_iso, is_zh)
            )
        } else {
            format_full_date_openbot(start_iso, is_zh)
        };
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
                segments.push(ChartSegment {
                    provider_id: s.provider_id.clone(),
                    display_name: s.display_name.clone(),
                    color_hex: color,
                    value: val,
                });
                total += val;
            }
        }
        buckets.push(ChartBucket {
            label,
            full_date_label,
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
    } else if norm <= 1.2 {
        1.2
    } else if norm <= 1.6 {
        1.6
    } else if norm <= 2.0 {
        2.0
    } else if norm <= 2.4 {
        2.4
    } else if norm <= 3.2 {
        3.2
    } else if norm <= 3.6 {
        3.6
    } else if norm <= 4.0 {
        4.0
    } else if norm <= 5.0 {
        5.0
    } else if norm <= 6.0 {
        6.0
    } else if norm <= 8.0 {
        8.0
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

fn format_month_date_openbot(iso_date: &str, is_zh: bool) -> String {
    if let Ok(d) = NaiveDate::parse_from_str(iso_date.trim(), "%Y-%m-%d") {
        if is_zh {
            format!("{}月", d.month())
        } else {
            match d.month() {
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
            }
            .to_string()
        }
    } else {
        format_short_date_openbot(iso_date, is_zh)
    }
}

fn format_full_date_openbot(iso_date: &str, is_zh: bool) -> String {
    if let Ok(d) = NaiveDate::parse_from_str(iso_date.trim(), "%Y-%m-%d") {
        if is_zh {
            format!("{}年{}月{}日", d.year(), d.month(), d.day())
        } else {
            format!("{}, {}", format_short_date_openbot(iso_date, false), d.year())
        }
    } else {
        iso_date.to_string()
    }
}

fn paint_openbot_stacked_chart(
    bounds: Bounds<Pixels>,
    buckets: &[ChartBucket],
    max_val: f64,
    hovered_idx: Option<usize>,
    grid_color: Rgba,
    hover_band_color: Rgba,
    window: &mut Window,
) {
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let bw = f32::from(bounds.size.width).max(1.0);
    let bh = f32::from(bounds.size.height).max(1.0);
    let top_pad = 6.0_f32;
    let bottom_pad = 2.0_f32;
    let usable_h = (bh - top_pad - bottom_pad).max(4.0);
    let base_y = oy + bh - bottom_pad;

    // 5 subtle horizontal gridlines (0%, 25%, 50%, 75%, 100%)
    for step in 0..=4 {
        let frac = (step as f32) / 4.0;
        let y = base_y - frac * usable_h;
        window.paint_quad(gpui::fill(
            Bounds::new(point(px(ox), px(y)), size(px(bw), px(1.0))),
            grid_color,
        ));
    }

    if buckets.is_empty() || max_val <= 0.0 {
        return;
    }

    let n = buckets.len() as f32;
    let slot_w = bw / n;
    let bar_w = (slot_w * 0.68).clamp(5.0, 28.0);

    // Subtle vertical cursor band behind the hovered bucket (matches Recharts Tooltip cursor).
    if let Some(h_idx) = hovered_idx {
        if h_idx < buckets.len() {
            let hx = ox + (h_idx as f32) * slot_w;
            window.paint_quad(
                gpui::fill(
                    Bounds::new(point(px(hx), px(oy + top_pad)), size(px(slot_w), px(usable_h))),
                    hover_band_color,
                )
                .corner_radii(px(4.0)),
            );
        }
    }

    for (b_idx, bucket) in buckets.iter().enumerate() {
        if bucket.total <= 0.0 {
            continue;
        }
        let x0 = ox + (b_idx as f32) * slot_w + (slot_w - bar_w) * 0.5;
        let active_segs: Vec<&ChartSegment> =
            bucket.segments.iter().filter(|s| s.value > 0.0).collect();
        let seg_count = active_segs.len();
        let mut cursor_y = base_y;
        for (s_idx, seg) in active_segs.into_iter().enumerate() {
            let h = (((seg.value / max_val) as f32) * usable_h).clamp(3.0, usable_h);
            let y0 = (cursor_y - h).max(oy + top_pad);
            let actual_h = (cursor_y - y0).max(1.0);
            let is_top = s_idx + 1 == seg_count;
            let bar_bounds = Bounds::new(point(px(x0), px(y0)), size(px(bar_w), px(actual_h)));
            let mut quad = gpui::fill(bar_bounds, rgb(seg.color_hex));
            if is_top {
                let r = (bar_w * 0.28).min(4.0).min(actual_h * 0.5);
                quad = quad.corner_radii(Corners {
                    top_left: px(r),
                    top_right: px(r),
                    bottom_right: px(0.0),
                    bottom_left: px(0.0),
                });
            }
            window.paint_quad(quad);
            cursor_y = y0;
        }
    }
}

fn paint_mini_radial_ring(
    bounds: Bounds<Pixels>,
    ratio: f32,
    track: Rgba,
    fill_col: Rgba,
    window: &mut Window,
) {
    let bw = f32::from(bounds.size.width).max(1.0);
    let bh = f32::from(bounds.size.height).max(1.0);
    let stroke = 2.1_f32;
    let r = (bw.min(bh) * 0.5 - stroke * 0.5 - 0.5).max(2.5);
    let cx_p = f32::from(bounds.origin.x) + bw * 0.5;
    let cy_p = f32::from(bounds.origin.y) + bh * 0.5;
    let draw_arc = |win: &mut Window, sweep: f32, col: Rgba| {
        if sweep <= 0.01 {
            return;
        }
        let steps = ((sweep / TAU) * 32.0).ceil().clamp(4.0, 36.0) as usize;
        let mut pb = PathBuilder::stroke(px(stroke));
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
    draw_arc(window, TAU * ratio.clamp(0.0, 1.0), fill_col);
}

fn paint_stroke_segments(
    ox: f32,
    oy: f32,
    scale: f32,
    stroke_px: f32,
    pts: &[(f32, f32)],
    color: Rgba,
    window: &mut Window,
) {
    if pts.len() < 2 {
        return;
    }
    let mut pb = PathBuilder::stroke(px(stroke_px));
    for (idx, &(x, y)) in pts.iter().enumerate() {
        let p = point(px(ox + x * scale), px(oy + y * scale));
        if idx == 0 {
            pb.move_to(p);
        } else {
            pb.line_to(p);
        }
    }
    if let Ok(path) = pb.build() {
        window.paint_path(path, color);
    }
}

/// Crisp Lucide-style CPU microchip icon (`16×16` viewBox).
fn paint_cpu_chip_icon(bounds: Bounds<Pixels>, color: Rgba, window: &mut Window) {
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let s = f32::from(bounds.size.width).min(f32::from(bounds.size.height)) / 16.0;
    let sw = (1.3 * s).max(1.1);
    // Outer IC package square (3.5..12.5)
    paint_stroke_segments(
        ox,
        oy,
        s,
        sw,
        &[(3.5, 3.5), (12.5, 3.5), (12.5, 12.5), (3.5, 12.5), (3.5, 3.5)],
        color,
        window,
    );
    // Solid inner silicon die square (6.2..9.8)
    window.paint_quad(
        gpui::fill(
            Bounds::new(
                point(px(ox + 6.2 * s), px(oy + 6.2 * s)),
                size(px(3.6 * s), px(3.6 * s)),
            ),
            color,
        )
        .corner_radii(px(0.8 * s)),
    );
    // Crisp cardinal pins (2 per side)
    for pin in [
        [(6.0, 1.4), (6.0, 3.5)],
        [(10.0, 1.4), (10.0, 3.5)],
        [(6.0, 12.5), (6.0, 14.6)],
        [(10.0, 12.5), (10.0, 14.6)],
        [(1.4, 6.0), (3.5, 6.0)],
        [(1.4, 10.0), (3.5, 10.0)],
        [(12.5, 6.0), (14.6, 6.0)],
        [(12.5, 10.0), (14.6, 10.0)],
    ] {
        paint_stroke_segments(ox, oy, s, sw, &pin, color, window);
    }
}

/// Crisp Lucide-style RAM module icon (`16×16` viewBox).
fn paint_ram_stick_icon(bounds: Bounds<Pixels>, color: Rgba, window: &mut Window) {
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let s = f32::from(bounds.size.width).min(f32::from(bounds.size.height)) / 16.0;
    let sw = (1.35 * s).max(1.1);
    // Board outline
    paint_stroke_segments(
        ox,
        oy,
        s,
        sw,
        &[(2.0, 4.0), (14.0, 4.0), (14.0, 10.5), (2.0, 10.5), (2.0, 4.0)],
        color,
        window,
    );
    // Memory chips & contact teeth
    for seg in [
        [(5.0, 6.2), (5.0, 8.3)],
        [(8.0, 6.2), (8.0, 8.3)],
        [(11.0, 6.2), (11.0, 8.3)],
        [(4.5, 10.5), (4.5, 13.0)],
        [(8.0, 10.5), (8.0, 13.0)],
        [(11.5, 10.5), (11.5, 13.0)],
    ] {
        paint_stroke_segments(ox, oy, s, sw, &seg, color, window);
    }
}

/// Crisp Lucide-style HardDrive / Disk icon (`16×16` viewBox).
fn paint_disk_drive_icon(bounds: Bounds<Pixels>, color: Rgba, window: &mut Window) {
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let s = f32::from(bounds.size.width).min(f32::from(bounds.size.height)) / 16.0;
    let sw = (1.35 * s).max(1.1);
    paint_stroke_segments(
        ox,
        oy,
        s,
        sw,
        &[(2.0, 9.0), (4.0, 3.5), (12.0, 3.5), (14.0, 9.0)],
        color,
        window,
    );
    paint_stroke_segments(
        ox,
        oy,
        s,
        sw,
        &[(2.0, 9.0), (14.0, 9.0), (14.0, 13.0), (2.0, 13.0), (2.0, 9.0)],
        color,
        window,
    );
    paint_stroke_segments(ox, oy, s, sw, &[(4.5, 11.0), (5.5, 11.0)], color, window);
    paint_stroke_segments(ox, oy, s, sw, &[(7.5, 11.0), (8.5, 11.0)], color, window);
}

/// Crisp Lucide-style `RotateCw` refresh icon (`16×16` viewBox).
fn paint_refresh_cw_icon(bounds: Bounds<Pixels>, color: Rgba, window: &mut Window) {
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let s = f32::from(bounds.size.width).min(f32::from(bounds.size.height)) / 16.0;
    let sw = (1.45 * s).max(1.2);
    let cx = ox + 8.0 * s;
    let cy = oy + 8.0 * s;
    let r = 5.0 * s;
    let start = -0.55_f32; // upper-right
    let sweep = -TAU * 0.78;
    let steps = 24usize;
    let mut pb = PathBuilder::stroke(px(sw));
    for i in 0..=steps {
        let theta = start + sweep * (i as f32 / steps as f32);
        let p = point(px(cx + r * theta.cos()), px(cy + r * theta.sin()));
        if i == 0 {
            pb.move_to(p);
        } else {
            pb.line_to(p);
        }
    }
    if let Ok(path) = pb.build() {
        window.paint_path(path, color);
    }
    // Arrowhead at upper-right
    paint_stroke_segments(
        ox,
        oy,
        s,
        sw,
        &[(13.2, 2.8), (12.8, 6.2), (9.5, 5.9)],
        color,
        window,
    );
}

/// Crisp chevron-down icon (`12×12` viewBox) for OpenBot dropdown triggers.
fn paint_chevron_down_icon(bounds: Bounds<Pixels>, color: Rgba, window: &mut Window) {
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let s = f32::from(bounds.size.width).min(f32::from(bounds.size.height)) / 12.0;
    let sw = (1.35 * s).max(1.1);
    paint_stroke_segments(
        ox,
        oy,
        s,
        sw,
        &[(2.8, 4.5), (6.0, 7.8), (9.2, 4.5)],
        color,
        window,
    );
}

/// Crisp chevron-right icon (`12×12` viewBox) for clickable Disk row in Machine popover.
fn paint_chevron_right_icon(bounds: Bounds<Pixels>, color: Rgba, window: &mut Window) {
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let s = f32::from(bounds.size.width).min(f32::from(bounds.size.height)) / 12.0;
    let sw = (1.35 * s).max(1.1);
    paint_stroke_segments(
        ox,
        oy,
        s,
        sw,
        &[(4.5, 2.8), (7.8, 6.0), (4.5, 9.2)],
        color,
        window,
    );
}

/// OpenBot machine-resource alert thresholds (`packages/contracts/src/ipc-machine-resources.ts`):
/// `cpuPercent: 95`, `memoryPercent: 90`, `diskPercent: 90`.
/// Normal stays calm monochrome secondary ink; Warning is amber; Danger (`>= max(95, level + 10)`) is red.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MachineAlertLevel {
    Normal,
    Warning,
    Danger,
}

fn machine_alert_level(pct: f32, warn_threshold: f32) -> MachineAlertLevel {
    let danger_threshold = 95.0_f32.max(warn_threshold + 10.0).min(99.0);
    if pct >= danger_threshold && pct >= warn_threshold + 5.0 {
        MachineAlertLevel::Danger
    } else if pct >= warn_threshold {
        MachineAlertLevel::Warning
    } else {
        MachineAlertLevel::Normal
    }
}

fn machine_tone_colors(
    level: MachineAlertLevel,
    dark: bool,
    neutral_fill: Rgba,
    neutral_text: Rgba,
) -> (Rgba, Rgba) {
    match level {
        MachineAlertLevel::Normal => (neutral_fill, neutral_text),
        MachineAlertLevel::Warning => (
            rgb(if dark { 0xFF9412 } else { 0xF08A00 }),
            rgb(if dark { 0xFF9412 } else { 0x9C5200 }),
        ),
        MachineAlertLevel::Danger => {
            let c = rgb(if dark { 0xFD2F3B } else { 0xE8222D });
            (c, c)
        }
    }
}

/// Renders the `Usage` dashboard (non-interactive snapshot variant).
pub fn render_usage_and_credits(state: &UsageAndCreditsState, palette: &OpenBotPalette) -> Div {
    build_openbot_usage_view(
        state,
        palette,
        "en",
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
}

/// Renders the 1:1 OpenBot `Usage` (`用量`) dashboard aligned with `nightly-labs/openbot`:
/// flat breathable canvas layout, `UsageMachineMeter` + floating `机器` popover, 3 compact
/// dropdown selects (`全部助手 ⌄`, `费用 ⌄`, `30 天 ⌄`), crisp refresh button, 2-column Overview
/// with rounded-top stacked chart + hover tooltip, 5-column × 2-row borderless `合计` grid,
/// and flat `明细` breakdown table (`模型 | 助手 | 日期 | 技能`).
pub fn render_usage_and_credits_interactive<V: 'static>(
    state: &UsageAndCreditsState,
    palette: &OpenBotPalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: fn(&mut V, UsageAndCreditsUiAction, &mut Context<V>),
) -> Div {
    let is_zh = lang_id.starts_with("zh");
    let dark = palette.scheme.is_dark();
    let bg_control = pal_rgba(palette, "--openbot-bg-control", if dark { 0x222224 } else { 0xFFFFFF });
    let bg_popover = rgb(if dark { 0x212123 } else { 0xFFFFFF });
    let bg_hover = pal_rgba(palette, "--openbot-bg-control-hover", if dark { 0x2C2C2F } else { 0xF0F0F2 });
    let border_subtle = if dark {
        Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.08 }
    } else {
        Rgba { r: 0.08, g: 0.08, b: 0.08, a: 0.10 }
    };
    let border_pop = if dark {
        Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.12 }
    } else {
        Rgba { r: 0.08, g: 0.08, b: 0.08, a: 0.12 }
    };
    let text_pri = pal_rgba(palette, "--openbot-text-primary", if dark { 0xF4F4F5 } else { 0x141416 });
    let text_sec = pal_rgba(palette, "--openbot-text-secondary", if dark { 0xB8B8BD } else { 0x4A4A4F });
    let text_muted = pal_rgba(palette, "--openbot-text-muted", if dark { 0x8E8E93 } else { 0x6E6E73 });
    let ring_track = if dark {
        Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.14 }
    } else {
        Rgba { r: 0.08, g: 0.08, b: 0.08, a: 0.14 }
    };
    let neutral_ring_fill = if dark { rgb(0x8E8E93) } else { rgb(0x6E6E73) };
    let bar_track = if dark {
        Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.10 }
    } else {
        Rgba { r: 0.08, g: 0.08, b: 0.08, a: 0.09 }
    };
    let popover_shadow = vec![BoxShadow {
        color: hsla(0.0, 0.0, 0.0, if dark { 0.45 } else { 0.12 }),
        offset: point(px(0.0), px(8.0)),
        blur_radius: px(24.0),
        spread_radius: px(0.0),
    }];

    // 1. OpenBot UsageMachineMeter + floating `机器` popover
    let machine_meter = {
        let cpu_pct = state.machine.cpu_percent_or_zero();
        let mem_pct = state.machine.memory_percent().unwrap_or(0.0);
        let disk_pct = state.machine.disk_percent().unwrap_or(0.0);

        let cpu_lvl = machine_alert_level(cpu_pct, 95.0);
        let mem_lvl = machine_alert_level(mem_pct, 90.0);
        let disk_lvl = machine_alert_level(disk_pct, 90.0);

        let (cpu_ring_col, cpu_val_col) = machine_tone_colors(cpu_lvl, dark, neutral_ring_fill, text_pri);
        let (mem_ring_col, mem_val_col) = machine_tone_colors(mem_lvl, dark, neutral_ring_fill, text_pri);
        let (disk_bar_col, disk_val_col) = machine_tone_colors(disk_lvl, dark, neutral_ring_fill, text_pri);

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
        let disk_label = if state.machine.disk_total_bytes > 0 {
            format!("{}%", disk_pct.round() as u32)
        } else {
            "—".to_string()
        };

        let is_open = state.open_popover == UsageOpenPopover::Machine || state.machine_popover_open;

        let machine_popover = is_open.then(|| {
            let cpu_sub = if state.machine.cpu_cores > 0 {
                if is_zh {
                    format!("{} 核", state.machine.cpu_cores)
                } else {
                    format!("{} cores", state.machine.cpu_cores)
                }
            } else {
                "—".to_string()
            };
            let mem_sub = if state.machine.memory_total_bytes > 0 {
                format!(
                    "{} / {}",
                    MachineResourcesMetrics::format_bytes_gb(state.machine.memory_used_bytes),
                    MachineResourcesMetrics::format_bytes_gb(state.machine.memory_total_bytes),
                )
            } else {
                "—".to_string()
            };
            let disk_sub = if state.machine.disk_total_bytes > 0 {
                let free_lbl = tr_str(lang_id, "剩余", "free");
                format!(
                    "{} / {} · {} {}",
                    MachineResourcesMetrics::format_disk_bytes_gb(state.machine.disk_used_bytes),
                    MachineResourcesMetrics::format_disk_bytes_gb(state.machine.disk_total_bytes),
                    free_lbl,
                    MachineResourcesMetrics::format_disk_bytes_gb(state.machine.disk_free_bytes()),
                )
            } else {
                "—".to_string()
            };

            let card = div()
                .id("openbot-usage-machine-popover")
                .w(px(292.0))
                .p(px(14.0))
                .rounded(px(14.0))
                .bg(bg_popover)
                .border_1()
                .border_color(border_pop)
                .shadow(popover_shadow.clone())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, _, _, cx| {
                        cx.stop_propagation();
                    }),
                )
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(text_pri)
                        .child(tr_str(lang_id, "机器", "Machine")),
                )
                // CPU metric block
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(7.0))
                                        .child(
                                            canvas(
                                                |_, _, _| {},
                                                move |b, _, w, _| paint_cpu_chip_icon(b, text_muted, w),
                                            )
                                            .w(px(14.0))
                                            .h(px(14.0)),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .text_color(text_sec)
                                                .child("CPU"),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(cpu_val_col)
                                        .child(cpu_label.clone()),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(6.0))
                                .rounded_full()
                                .bg(bar_track)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .w(relative((cpu_pct / 100.0).clamp(0.0, 1.0)))
                                        .rounded_full()
                                        .bg(cpu_ring_col),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(text_muted)
                                .child(cpu_sub),
                        ),
                )
                // Memory metric block
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(7.0))
                                        .child(
                                            canvas(
                                                |_, _, _| {},
                                                move |b, _, w, _| paint_ram_stick_icon(b, text_muted, w),
                                            )
                                            .w(px(14.0))
                                            .h(px(14.0)),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .text_color(text_sec)
                                                .child(tr_str(lang_id, "内存", "Memory")),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(mem_val_col)
                                        .child(mem_label.clone()),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(6.0))
                                .rounded_full()
                                .bg(bar_track)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .w(relative((mem_pct / 100.0).clamp(0.0, 1.0)))
                                        .rounded_full()
                                        .bg(mem_ring_col),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(text_muted)
                                .child(mem_sub),
                        ),
                )
                .child(div().w_full().h(px(1.0)).bg(border_subtle))
                // Clickable Disk row -> opens Library / Storage view (matches OpenBot)
                .child(
                    div()
                        .id("openbot-usage-machine-disk-btn")
                        .mx(px(-6.0))
                        .px(px(6.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .cursor_pointer()
                        .hover(move |s| s.bg(bg_hover))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                on_action(this, UsageAndCreditsUiAction::OpenStorage, cx);
                            }),
                        )
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(7.0))
                                        .child(
                                            canvas(
                                                |_, _, _| {},
                                                move |b, _, w, _| paint_disk_drive_icon(b, text_muted, w),
                                            )
                                            .w(px(14.0))
                                            .h(px(14.0)),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .text_color(text_sec)
                                                .child(tr_str(lang_id, "磁盘", "Disk")),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(3.0))
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(disk_val_col)
                                                .child(disk_label),
                                        )
                                        .child(
                                            canvas(
                                                |_, _, _| {},
                                                move |b, _, w, _| {
                                                    paint_chevron_right_icon(b, text_muted, w)
                                                },
                                            )
                                            .w(px(11.0))
                                            .h(px(11.0)),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(6.0))
                                .rounded_full()
                                .bg(bar_track)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .w(relative((disk_pct / 100.0).clamp(0.0, 1.0)))
                                        .rounded_full()
                                        .bg(disk_bar_col),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(text_muted)
                                .child(disk_sub),
                        ),
                );

            deferred(
                div()
                    .absolute()
                    .top(px(36.0))
                    .right_0()
                    .occlude()
                    .child(card),
            )
            .with_priority(52)
        });

        let machine_hover_tip = (!is_open && state.machine_meter_hovered).then(|| {
            let tip_text = if is_zh {
                format!("机器使用情况 · CPU {} · 内存 {}", cpu_label, mem_label)
            } else {
                format!("Machine usage · CPU {} · Memory {}", cpu_label, mem_label)
            };
            deferred(
                div()
                    .absolute()
                    .top(px(36.0))
                    .right_0()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(bg_popover)
                    .border_1()
                    .border_color(border_pop)
                    .shadow(popover_shadow.clone())
                    .text_size(px(12.0))
                    .text_color(text_sec)
                    .whitespace_nowrap()
                    .child(tip_text),
            )
            .with_priority(51)
        });

        div()
            .relative()
            .child(
                div()
                    .id("openbot-usage-machine-meter")
                    .h(px(30.0))
                    .px(px(9.0))
                    .rounded(px(8.0))
                    .when(is_open, |el| el.bg(bg_hover))
                    .cursor_pointer()
                    .hover(move |s| s.bg(bg_hover))
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        on_action(
                            this,
                            UsageAndCreditsUiAction::HoverMachineMeter(*hovered),
                            cx,
                        );
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            on_action(
                                this,
                                UsageAndCreditsUiAction::TogglePopover(UsageOpenPopover::Machine),
                                cx,
                            );
                        }),
                    )
                    .flex()
                    .items_center()
                    .gap(px(11.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(
                                canvas(
                                    |_, _, _| {},
                                    move |b, _, w, _| paint_cpu_chip_icon(b, text_muted, w),
                                )
                                .w(px(15.0))
                                .h(px(15.0)),
                            )
                            .child(
                                canvas(
                                    |bounds, _, _| bounds,
                                    move |bounds, _, win, _| {
                                        paint_mini_radial_ring(
                                            bounds,
                                            cpu_pct / 100.0,
                                            ring_track,
                                            cpu_ring_col,
                                            win,
                                        );
                                    },
                                )
                                .w(px(15.0))
                                .h(px(15.0)),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(cpu_val_col)
                                    .whitespace_nowrap()
                                    .child(cpu_label),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(
                                canvas(
                                    |_, _, _| {},
                                    move |b, _, w, _| paint_ram_stick_icon(b, text_muted, w),
                                )
                                .w(px(15.0))
                                .h(px(15.0)),
                            )
                            .child(
                                canvas(
                                    |bounds, _, _| bounds,
                                    move |bounds, _, win, _| {
                                        paint_mini_radial_ring(
                                            bounds,
                                            mem_pct / 100.0,
                                            ring_track,
                                            mem_ring_col,
                                            win,
                                        );
                                    },
                                )
                                .w(px(15.0))
                                .h(px(15.0)),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(mem_val_col)
                                    .whitespace_nowrap()
                                    .child(mem_label),
                            ),
                    ),
            )
            .when_some(machine_hover_tip, |el, tip| el.child(tip))
            .when_some(machine_popover, |el, pop| el.child(pop))
            .into_any_element()
    };

    // 2. Agent filter dropdown (`全部助手 ⌄`)
    let agent_filter_el = {
        let mut options: Vec<(String, String, String)> = state.available_agents.clone();
        for row in &state.by_agent {
            if !options.iter().any(|(id, _, _)| id == &row.agent_id) {
                options.push((
                    row.agent_id.clone(),
                    row.agent_name.clone(),
                    row.provider_id.clone(),
                ));
            }
        }
        let current_label = state
            .selected_agent_id
            .as_deref()
            .and_then(|aid| {
                options
                    .iter()
                    .find(|(id, _, _)| id == aid)
                    .map(|(_, name, _)| name.clone())
            })
            .unwrap_or_else(|| tr_str(lang_id, "全部助手", "All agents").to_string());

        let is_open = state.open_popover == UsageOpenPopover::AgentFilter;
        let menu_pop = is_open.then(|| {
            let mut menu = div()
                .id("openbot-usage-agent-menu")
                .min_w(px(192.0))
                .max_w(px(260.0))
                .max_h(px(280.0))
                .overflow_y_scroll()
                .p(px(4.0))
                .rounded(px(11.0))
                .bg(bg_popover)
                .border_1()
                .border_color(border_pop)
                .shadow(popover_shadow.clone())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, _, _, cx| cx.stop_propagation()),
                )
                .flex()
                .flex_col()
                .gap(px(2.0));

            let all_selected = state.selected_agent_id.is_none();
            menu = menu.child(
                div()
                    .id("openbot-usage-agent-opt-all")
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(7.0))
                    .when(all_selected, |el| el.bg(bg_hover))
                    .cursor_pointer()
                    .hover(move |s| s.bg(bg_hover))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            on_action(this, UsageAndCreditsUiAction::SelectAgentFilter(None), cx);
                        }),
                    )
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .text_size(px(12.5))
                    .text_color(text_pri)
                    .child(tr_str(lang_id, "全部助手", "All agents"))
                    .child(
                        div()
                            .w(px(14.0))
                            .text_right()
                            .text_size(px(11.5))
                            .text_color(text_pri)
                            .child(if all_selected { "✓" } else { "" }),
                    ),
            );

            for (idx, (aid, aname, aprov)) in options.iter().enumerate() {
                let selected = state.selected_agent_id.as_deref() == Some(aid.as_str());
                let aid_clone = aid.clone();
                let icon_el: AnyElement = if !aprov.is_empty() {
                    render_provider_icon(aprov, 13.0, text_sec, false).into_any_element()
                } else {
                    tg_icon_rgba(IconName::BotRobot, 13.0, text_muted).into_any_element()
                };
                menu = menu.child(
                    div()
                        .id(SharedString::from(format!("openbot-usage-agent-opt-{idx}")))
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(7.0))
                        .when(selected, |el| el.bg(bg_hover))
                        .cursor_pointer()
                        .hover(move |s| s.bg(bg_hover))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                on_action(
                                    this,
                                    UsageAndCreditsUiAction::SelectAgentFilter(Some(
                                        aid_clone.clone(),
                                    )),
                                    cx,
                                );
                            }),
                        )
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .text_size(px(12.5))
                        .text_color(text_pri)
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .gap(px(7.0))
                                .child(icon_el)
                                .child(
                                    div()
                                        .min_w(px(0.0))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .child(aname.clone()),
                                ),
                        )
                        .child(
                            div()
                                .w(px(14.0))
                                .flex_shrink_0()
                                .text_right()
                                .text_size(px(11.5))
                                .text_color(text_pri)
                                .child(if selected { "✓" } else { "" }),
                        ),
                );
            }

            deferred(
                div()
                    .absolute()
                    .top(px(36.0))
                    .right_0()
                    .occlude()
                    .child(menu),
            )
            .with_priority(52)
        });

        div()
            .relative()
            .child(
                div()
                    .id("openbot-usage-agent-filter")
                    .h(px(30.0))
                    .px(px(10.0))
                    .rounded(px(8.0))
                    .bg(if is_open { bg_hover } else { bg_control })
                    .border_1()
                    .border_color(border_subtle)
                    .cursor_pointer()
                    .hover(move |s| s.bg(bg_hover))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            on_action(
                                this,
                                UsageAndCreditsUiAction::TogglePopover(
                                    UsageOpenPopover::AgentFilter,
                                ),
                                cx,
                            );
                        }),
                    )
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(12.5))
                    .text_color(text_pri)
                    .child(
                        div()
                            .max_w(px(140.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(current_label),
                    )
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |b, _, w, _| paint_chevron_down_icon(b, text_muted, w),
                        )
                        .w(px(11.0))
                        .h(px(11.0)),
                    ),
            )
            .when_some(menu_pop, |el, pop| el.child(pop))
            .into_any_element()
    };

    // 3. Metric dropdown (`费用 ⌄` / `Token ⌄`)
    let metric_toggle_el = {
        let current_label = match state.metric_mode {
            UsageMetricMode::Cost => tr_str(lang_id, "费用", "Cost"),
            UsageMetricMode::Tokens => tr_str(lang_id, "Token", "Tokens"),
        };
        let is_open = state.open_popover == UsageOpenPopover::Metric;
        let menu_pop = is_open.then(|| {
            let mut menu = div()
                .id("openbot-usage-metric-menu")
                .w(px(124.0))
                .p(px(4.0))
                .rounded(px(11.0))
                .bg(bg_popover)
                .border_1()
                .border_color(border_pop)
                .shadow(popover_shadow.clone())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, _, _, cx| cx.stop_propagation()),
                )
                .flex()
                .flex_col()
                .gap(px(2.0));
            for (mode, zh, en) in [
                (UsageMetricMode::Cost, "费用", "Cost"),
                (UsageMetricMode::Tokens, "Token", "Tokens"),
            ] {
                let selected = state.metric_mode == mode;
                menu = menu.child(
                    div()
                        .id(SharedString::from(format!("openbot-usage-metric-{en}")))
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(7.0))
                        .when(selected, |el| el.bg(bg_hover))
                        .cursor_pointer()
                        .hover(move |s| s.bg(bg_hover))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                on_action(this, UsageAndCreditsUiAction::SelectMetricMode(mode), cx);
                            }),
                        )
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(px(12.5))
                        .text_color(text_pri)
                        .child(if is_zh { zh } else { en })
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(text_pri)
                                .child(if selected { "✓" } else { "" }),
                        ),
                );
            }
            deferred(
                div()
                    .absolute()
                    .top(px(36.0))
                    .right_0()
                    .occlude()
                    .child(menu),
            )
            .with_priority(52)
        });

        div()
            .relative()
            .child(
                div()
                    .id("openbot-usage-metric-trigger")
                    .h(px(30.0))
                    .px(px(10.0))
                    .rounded(px(8.0))
                    .bg(if is_open { bg_hover } else { bg_control })
                    .border_1()
                    .border_color(border_subtle)
                    .cursor_pointer()
                    .hover(move |s| s.bg(bg_hover))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            on_action(
                                this,
                                UsageAndCreditsUiAction::TogglePopover(UsageOpenPopover::Metric),
                                cx,
                            );
                        }),
                    )
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(12.5))
                    .text_color(text_pri)
                    .child(current_label)
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |b, _, w, _| paint_chevron_down_icon(b, text_muted, w),
                        )
                        .w(px(11.0))
                        .h(px(11.0)),
                    ),
            )
            .when_some(menu_pop, |el, pop| el.child(pop))
            .into_any_element()
    };

    // 4. Period dropdown (`30 天 ⌄`)
    let period_el = {
        let current_label = match (state.selected_range_days, is_zh) {
            (7, true) => "7 天",
            (30, true) => "30 天",
            (90, true) => "90 天",
            (365, true) => "1 年",
            (7, false) => "7d",
            (30, false) => "30d",
            (90, false) => "90d",
            (365, false) => "1y",
            (d, true) => return_period_fallback_zh(d),
            (d, false) => return_period_fallback_en(d),
        };
        let is_open = state.open_popover == UsageOpenPopover::Period;
        let menu_pop = is_open.then(|| {
            let mut menu = div()
                .id("openbot-usage-period-menu")
                .w(px(116.0))
                .p(px(4.0))
                .rounded(px(11.0))
                .bg(bg_popover)
                .border_1()
                .border_color(border_pop)
                .shadow(popover_shadow.clone())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, _, _, cx| cx.stop_propagation()),
                )
                .flex()
                .flex_col()
                .gap(px(2.0));
            for (days, zh, en) in [
                (7u32, "7 天", "7d"),
                (30, "30 天", "30d"),
                (90, "90 天", "90d"),
                (365, "1 年", "1y"),
            ] {
                let selected = state.selected_range_days == days;
                menu = menu.child(
                    div()
                        .id(SharedString::from(format!("openbot-usage-range-{days}d")))
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(7.0))
                        .when(selected, |el| el.bg(bg_hover))
                        .cursor_pointer()
                        .hover(move |s| s.bg(bg_hover))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                on_action(this, UsageAndCreditsUiAction::SelectRangeDays(days), cx);
                            }),
                        )
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(px(12.5))
                        .text_color(text_pri)
                        .child(if is_zh { zh } else { en })
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(text_pri)
                                .child(if selected { "✓" } else { "" }),
                        ),
                );
            }
            deferred(
                div()
                    .absolute()
                    .top(px(36.0))
                    .right_0()
                    .occlude()
                    .child(menu),
            )
            .with_priority(52)
        });

        div()
            .relative()
            .child(
                div()
                    .id("openbot-usage-period-trigger")
                    .h(px(30.0))
                    .px(px(10.0))
                    .rounded(px(8.0))
                    .bg(if is_open { bg_hover } else { bg_control })
                    .border_1()
                    .border_color(border_subtle)
                    .cursor_pointer()
                    .hover(move |s| s.bg(bg_hover))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            on_action(
                                this,
                                UsageAndCreditsUiAction::TogglePopover(UsageOpenPopover::Period),
                                cx,
                            );
                        }),
                    )
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(12.5))
                    .text_color(text_pri)
                    .child(current_label)
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |b, _, w, _| paint_chevron_down_icon(b, text_muted, w),
                        )
                        .w(px(11.0))
                        .h(px(11.0)),
                    ),
            )
            .when_some(menu_pop, |el, pop| el.child(pop))
            .into_any_element()
    };

    // 5. Crisp circular/rounded Refresh button (`↻`)
    let refresh_btn = div()
        .id("openbot-usage-refresh-btn")
        .w(px(30.0))
        .h(px(30.0))
        .rounded(px(8.0))
        .bg(bg_control)
        .border_1()
        .border_color(border_subtle)
        .cursor_pointer()
        .hover(move |s| s.bg(bg_hover))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                on_action(this, UsageAndCreditsUiAction::Refresh, cx);
            }),
        )
        .child(
            canvas(
                |_, _, _| {},
                move |b, _, w, _| paint_refresh_cw_icon(b, text_sec, w),
            )
            .w(px(14.0))
            .h(px(14.0)),
        )
        .into_any_element();

    // 6. Borderless ghost `查看每日数据` button inside chart header (1:1 OpenBot `<Button variant="ghost" size="xs">`)
    let view_daily_btn = div()
        .id("openbot-usage-view-daily-btn")
        .px(px(10.0))
        .py(px(5.0))
        .rounded(px(7.0))
        .cursor_pointer()
        .hover(move |s| s.bg(bg_hover).text_color(text_pri))
        .text_size(px(12.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(text_muted)
        .flex_shrink_0()
        .whitespace_nowrap()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                on_action(
                    this,
                    UsageAndCreditsUiAction::SelectBreakdownTab(UsageBreakdownTab::Dates),
                    cx,
                );
            }),
        )
        .child(tr_str(lang_id, "查看每日数据", "View daily data"))
        .into_any_element();

    // 7. Interactive hover hit-strip for stacked chart buckets
    let (buckets_for_hover, _) = build_openbot_chart_buckets(state, dark, is_zh);
    let chart_hover_strip = (!buckets_for_hover.is_empty()).then(|| {
        let mut strip = div()
            .absolute()
            .inset_0()
            .flex();
        for idx in 0..buckets_for_hover.len() {
            strip = strip.child(
                div()
                    .id(SharedString::from(format!("openbot-usage-chart-slot-{idx}")))
                    .flex_1()
                    .h_full()
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        on_action(
                            this,
                            UsageAndCreditsUiAction::HoverChartBucket(if *hovered {
                                Some(idx)
                            } else {
                                None
                            }),
                            cx,
                        );
                    })),
            );
        }
        strip.into_any_element()
    });

    // 8. Breakdown segmented pill tabs (`模型 | 助手 | 日期 | 技能`, matching OpenBot `sliding-tabs.css`)
    let breakdown_tabs = {
        let active_bg = if dark { rgb(0x323236) } else { rgb(0xFFFFFF) };
        let track_bg = if dark { rgb(0x202023) } else { rgb(0xEAEAEF) };
        let active_shadow = vec![BoxShadow {
            color: hsla(0.0, 0.0, 0.0, if dark { 0.25 } else { 0.08 }),
            offset: point(px(0.0), px(1.0)),
            blur_radius: px(2.0),
            spread_radius: px(0.0),
        }];
        let mut seg = div()
            .p(px(3.0))
            .rounded(px(9.0))
            .bg(track_bg)
            .border_1()
            .border_color(border_subtle)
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
            let sh = active_shadow.clone();
            seg = seg.child(
                div()
                    .id(SharedString::from(format!("openbot-usage-tab-{en}")))
                    .px(px(12.0))
                    .py(px(4.5))
                    .rounded(px(6.5))
                    .cursor_pointer()
                    .when(active, |el| el.bg(active_bg).shadow(sh))
                    .text_size(px(12.5))
                    .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                    .text_color(if active { text_pri } else { text_muted })
                    .whitespace_nowrap()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            on_action(this, UsageAndCreditsUiAction::SelectBreakdownTab(tab), cx);
                        }),
                    )
                    .child(if is_zh { zh } else { en }),
            );
        }
        seg.into_any_element()
    };

    // 9. Footer `关于这些估算` toggle
    let about_toggle = div()
        .id("openbot-usage-about-toggle")
        .cursor_pointer()
        .text_size(px(12.5))
        .text_color(text_muted)
        .hover(move |s| s.text_color(text_pri))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                on_action(this, UsageAndCreditsUiAction::ToggleAboutEstimates, cx);
            }),
        )
        .child(if state.about_estimates_open {
            tr_str(lang_id, "▾ 关于这些估算", "▾ About these estimates")
        } else {
            tr_str(lang_id, "▸ 关于这些估算", "▸ About these estimates")
        })
        .into_any_element();

    // Optional click-away backdrop when any header popover is open
    let has_open_popover =
        state.open_popover != UsageOpenPopover::None || state.machine_popover_open;
    let dismiss_backdrop = has_open_popover.then(|| {
        deferred(
            div()
                .id("openbot-usage-popover-dismiss")
                .absolute()
                .inset_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        on_action(this, UsageAndCreditsUiAction::ClosePopovers, cx);
                    }),
                ),
        )
        .with_priority(50)
        .into_any_element()
    });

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
        chart_hover_strip,
        Some((breakdown_tabs, about_toggle)),
        dismiss_backdrop,
    )
}

fn return_period_fallback_zh(days: u32) -> &'static str {
    if days <= 7 {
        "7 天"
    } else if days <= 30 {
        "30 天"
    } else if days <= 90 {
        "90 天"
    } else {
        "1 年"
    }
}

fn return_period_fallback_en(days: u32) -> &'static str {
    if days <= 7 {
        "7d"
    } else if days <= 30 {
        "30d"
    } else if days <= 90 {
        "90d"
    } else {
        "1y"
    }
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
    chart_hover_strip: Option<AnyElement>,
    breakdown_and_about: Option<(AnyElement, AnyElement)>,
    dismiss_backdrop: Option<AnyElement>,
) -> Div {
    let is_zh = lang_id.starts_with("zh");
    let dark = palette.scheme.is_dark();
    let bg_canvas = pal_rgba(palette, "--openbot-bg-canvas", if dark { 0x1A1A1A } else { 0xF5F5F6 });
    let bg_surface = pal_rgba(palette, "--openbot-bg-surface", if dark { 0x222225 } else { 0xEBEBEF });
    let bg_popover = rgb(if dark { 0x222224 } else { 0xFFFFFF });
    let hairline = if dark {
        Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.08 }
    } else {
        Rgba { r: 0.08, g: 0.08, b: 0.08, a: 0.09 }
    };
    let grid_line = if dark {
        Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.06 }
    } else {
        Rgba { r: 0.08, g: 0.08, b: 0.08, a: 0.075 }
    };
    let hover_band = if dark {
        Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.045 }
    } else {
        Rgba { r: 0.08, g: 0.08, b: 0.08, a: 0.045 }
    };
    let text_pri = pal_rgba(palette, "--openbot-text-primary", if dark { 0xF4F4F5 } else { 0x141416 });
    let text_sec = pal_rgba(palette, "--openbot-text-secondary", if dark { 0xB8B8BD } else { 0x4A4A4F });
    let text_muted = pal_rgba(palette, "--openbot-text-muted", if dark { 0x8E8E93 } else { 0x6E6E73 });
    let danger = pal_rgba(palette, "--openbot-danger", if dark { 0xFD2F3B } else { 0xE8222D });

    let use_tokens = state.metric_mode == UsageMetricMode::Tokens;
    let total_cost = state.total_cost_usd();
    let total_proc = state.total_tokens();
    let total_ana = state.total_analytics_tokens();
    let total_cached = state.total_cached_tokens();
    let total_uncached = state.total_uncached_input_tokens();
    let total_cache_cr = state.total_cache_creation_tokens();
    let total_out = state.total_output_tokens();
    let has_usage = state.has_real_usage();

    let hero_value = if use_tokens {
        UsageAndCreditsState::format_compact_tokens(total_ana, is_zh)
    } else {
        UsageAndCreditsState::format_usd_openbot(total_cost, is_zh)
    };
    let hero_subtitle = if is_zh {
        if use_tokens {
            format!("{} 个会话 · 已知 token（不含缓存读取）", state.sessions_count)
        } else {
            format!("{} 个会话 · API 估算 · USD", state.sessions_count)
        }
    } else if use_tokens {
        format!("{} sessions · known tokens (excl. cache reads)", state.sessions_count)
    } else {
        format!("{} sessions · API estimate · USD", state.sessions_count)
    };

    // Sort providers dynamically by active metric mode (1:1 OpenBot `AgentUsageReport.tsx`)
    let mut sorted_series: Vec<&ProviderUsageSeries> = state.series.iter().collect();
    sorted_series.sort_by(|a, b| {
        if use_tokens {
            b.analytics_tokens
                .cmp(&a.analytics_tokens)
                .then_with(|| b.cost_usd.partial_cmp(&a.cost_usd).unwrap_or(std::cmp::Ordering::Equal))
        } else {
            b.cost_usd
                .partial_cmp(&a.cost_usd)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.analytics_tokens.cmp(&a.analytics_tokens))
        }
    });

    // Left Overview Column (flat on canvas, 268px wide, NO overflow collision into chart Y-axis)
    let mut left_col = div()
        .w(px(268.0))
        .flex_shrink_0()
        .overflow_hidden()
        .flex()
        .flex_col()
        .gap(px(28.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(38.0))
                        .line_height(px(42.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(text_pri)
                        .child(hero_value),
                )
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(text_muted)
                        .child(hero_subtitle),
                ),
        );

    let mut provider_list = div().flex().flex_col().gap(px(20.0));
    let mut extra_idx = 0usize;
    for s in &sorted_series {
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
        let sub_line = match (use_tokens, is_zh) {
            (false, true) => format!(
                "占已知费用的 {:.1}% · {} 个 token",
                share_pct,
                UsageAndCreditsState::format_compact_tokens(s.analytics_tokens, true)
            ),
            (false, false) => format!(
                "{:.1}% of known cost · {} tokens",
                share_pct,
                UsageAndCreditsState::format_compact_tokens(s.analytics_tokens, false)
            ),
            (true, true) => format!(
                "占已知 token 的 {:.1}% · {}",
                share_pct,
                UsageAndCreditsState::format_usd_openbot(s.cost_usd, true)
            ),
            (true, false) => format!(
                "{:.1}% of known tokens · {}",
                share_pct,
                UsageAndCreditsState::format_usd_openbot(s.cost_usd, false)
            ),
        };
        provider_list = provider_list.child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .min_w(px(0.0))
                                .flex_1()
                                .overflow_hidden()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .w(px(8.0))
                                        .h(px(8.0))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .bg(rgb(dot_hex)),
                                )
                                .child(render_provider_icon(&s.provider_id, 16.0, text_pri, false))
                                .child(
                                    div()
                                        .min_w(px(0.0))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_size(px(14.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(text_pri)
                                        .child(s.display_name.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .text_size(px(14.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(text_pri)
                                .child(right_val),
                        ),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(text_muted)
                        .child(sub_line),
                ),
        );
    }
    left_col = left_col.child(provider_list);

    // Right Overview Column: Flat 16px Chart Header + 252px Rounded-top Stacked Bar Chart + Zero-overflow X-axis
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
    let chart_has_data = buckets.iter().any(|b| b.total > 0.0);
    let plot_h = px(252.0);

    // 4 non-zero Y-axis ticks (100%, 75%, 50%, 25%) + empty baseline matching OpenBot
    let mut y_axis = div()
        .w(px(62.0))
        .h(plot_h)
        .flex_shrink_0()
        .flex()
        .flex_col()
        .justify_between()
        .pr(px(10.0));
    for step in (0..=4).rev() {
        let tick_lbl = if step == 0 || !chart_has_data {
            String::new()
        } else {
            let v = nice_max * (step as f64 / 4.0);
            if use_tokens {
                UsageAndCreditsState::format_compact_tokens(v.round() as u64, is_zh)
            } else {
                UsageAndCreditsState::format_axis_usd_openbot(v, is_zh)
            }
        };
        y_axis = y_axis.child(
            div()
                .text_right()
                .text_size(px(11.5))
                .text_color(text_muted)
                .whitespace_nowrap()
                .child(tick_lbl),
        );
    }

    let buckets_for_paint = buckets.clone();
    let hovered_idx = state.hovered_chart_bucket.filter(|&idx| idx < buckets.len());

    // Build floating chart tooltip when hovering a bucket (with provider icons matching OpenBot)
    let chart_tooltip = hovered_idx.and_then(|idx| {
        let bucket = buckets.get(idx)?;
        if !chart_has_data {
            return None;
        }
        let place_left = idx * 2 >= buckets.len();
        let mut tip = div()
            .p(px(10.0))
            .min_w(px(168.0))
            .rounded(px(10.0))
            .bg(bg_popover)
            .border_1()
            .border_color(hairline)
            .shadow(vec![BoxShadow {
                color: hsla(0.0, 0.0, 0.0, if dark { 0.4 } else { 0.12 }),
                offset: point(px(0.0), px(4.0)),
                blur_radius: px(14.0),
                spread_radius: px(0.0),
            }])
            .flex()
            .flex_col()
            .gap(px(5.0))
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(text_sec)
                    .child(bucket.full_date_label.clone()),
            );

        if bucket.segments.is_empty() {
            tip = tip.child(
                div()
                    .text_size(px(12.0))
                    .text_color(text_muted)
                    .child(if use_tokens {
                        "0".to_string()
                    } else {
                        UsageAndCreditsState::format_usd_openbot(0.0, is_zh)
                    }),
            );
        } else {
            for seg in &bucket.segments {
                let v_str = if use_tokens {
                    UsageAndCreditsState::format_compact_tokens(seg.value.round() as u64, is_zh)
                } else {
                    UsageAndCreditsState::format_usd_openbot(seg.value, is_zh)
                };
                tip = tip.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .text_size(px(12.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .w(px(7.0))
                                        .h(px(7.0))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .bg(rgb(seg.color_hex)),
                                )
                                .child(render_provider_icon(&seg.provider_id, 13.0, text_pri, false))
                                .child(div().text_color(text_sec).child(seg.display_name.clone())),
                        )
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(text_pri)
                                .whitespace_nowrap()
                                .child(v_str),
                        ),
                );
            }
            if bucket.segments.len() > 1 {
                let tot_str = if use_tokens {
                    UsageAndCreditsState::format_compact_tokens(bucket.total.round() as u64, is_zh)
                } else {
                    UsageAndCreditsState::format_usd_openbot(bucket.total, is_zh)
                };
                tip = tip.child(
                    div()
                        .pt(px(4.0))
                        .border_t_1()
                        .border_color(hairline)
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(px(12.0))
                        .child(div().text_color(text_muted).child(tr_str(lang_id, "合计", "Total")))
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(text_pri)
                                .whitespace_nowrap()
                                .child(tot_str),
                        ),
                );
            }
        }

        Some(
            div()
                .absolute()
                .top(px(8.0))
                .when(place_left, |el| el.left(px(10.0)))
                .when(!place_left, |el| el.right(px(10.0)))
                .child(tip),
        )
    });

    // Zero-overflow X-axis: emit ONLY the ~5–6 visible formatted tick labels distributed with
    // `justify_between` so 30 daily buckets NEVER stretch `right_col` past the viewport width.
    let visible_x_labels: Vec<String> = if buckets.len() <= 7 {
        buckets.iter().map(|b| b.label.clone()).collect()
    } else {
        let tick_count = 6usize;
        let last = buckets.len() - 1;
        let mut out = Vec::with_capacity(tick_count);
        for t in 0..tick_count {
            let idx = (t * last + (tick_count - 1) / 2) / (tick_count - 1);
            if let Some(b) = buckets.get(idx.min(last)) {
                out.push(b.label.clone());
            }
        }
        out
    };
    let mut x_axis = div()
        .pl(px(62.0))
        .pt(px(8.0))
        .w_full()
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0));
    for lbl in visible_x_labels {
        x_axis = x_axis.child(
            div()
                .text_size(px(11.5))
                .text_color(text_muted)
                .whitespace_nowrap()
                .child(lbl),
        );
    }

    let right_col = div()
        .flex_1()
        .min_w(px(0.0))
        .overflow_hidden()
        .flex()
        .flex_col()
        .gap(px(14.0))
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .text_size(px(16.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(text_pri)
                        .child(chart_heading),
                )
                .when_some(view_daily_btn, |el, btn| el.child(btn)),
        )
        .child(
            div()
                .w_full()
                .flex()
                .child(y_axis)
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_w(px(0.0))
                        .h(plot_h)
                        .child(
                            canvas(
                                |_, _, _| {},
                                move |bounds, _, win, _| {
                                    paint_openbot_stacked_chart(
                                        bounds,
                                        &buckets_for_paint,
                                        nice_max,
                                        hovered_idx,
                                        grid_line,
                                        hover_band,
                                        win,
                                    );
                                },
                            )
                            .size_full(),
                        )
                        .when(!chart_has_data && !state.is_loading, |el| {
                            el.child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(12.5))
                                    .text_color(text_muted)
                                    .child(if use_tokens {
                                        tr_str(lang_id, "此时间范围内暂无 token 数据。", "No token data in this period.")
                                    } else {
                                        tr_str(lang_id, "此时间范围内暂无费用数据。", "No cost data in this period.")
                                    }),
                            )
                        })
                        .when_some(chart_hover_strip, |el, strip| el.child(strip))
                        .when_some(chart_tooltip, |el, tip| el.child(tip)),
                ),
        )
        .child(x_axis);

    // Flat 2-column Overview (NO heavy outer card, NO vertical divider — matches OpenBot)
    let overview_section = div()
        .w_full()
        .flex()
        .items_start()
        .gap(px(48.0))
        .child(left_col)
        .child(right_col);

    // Section 2: `合计` (`Totals`) — Flat 4-column × 2-row borderless `<dl>` grid (matching OpenBot
    // `repeat(auto-fill, minmax(11rem, 1fr))` with zero CJK `.truncate()` collapse!)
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

    let build_dl_row = |slice: &[(&'static str, &'static str, String)], pad_to_cols: usize| {
        let mut row = div().w_full().flex().gap(px(24.0));
        for (zh, en, val) in slice {
            row = row.child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .line_height(px(18.0))
                            .text_color(text_muted)
                            .child(if is_zh { *zh } else { *en }),
                    )
                    .child(
                        div()
                            .text_size(px(19.0))
                            .line_height(px(26.0))
                            .font_weight(FontWeight::NORMAL)
                            .text_color(text_pri)
                            .whitespace_nowrap()
                            .child(val.clone()),
                    ),
            );
        }
        for _ in slice.len()..pad_to_cols {
            row = row.child(div().flex_1().min_w(px(0.0)));
        }
        row
    };

    let totals_section = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(20.0))
        .child(
            div()
                .text_size(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(text_pri)
                .child(tr_str(lang_id, "合计", "Totals")),
        )
        .child(build_dl_row(&kpis[0..4], 4))
        .child(build_dl_row(&kpis[4..8], 4));

    // Section 3: `明细` (`Breakdown`) — Flat 16px header + SlidingTabs + metric-aware table
    let (breakdown_tabs_el, about_toggle_el) = match breakdown_and_about {
        Some((tabs, about)) => (Some(tabs), Some(about)),
        None => (None, None),
    };

    let mut breakdown_body = div().w_full().flex().flex_col();
    match state.breakdown_tab {
        UsageBreakdownTab::Models => {
            breakdown_body = breakdown_body.child(
                div()
                    .py(px(10.0))
                    .border_b_1()
                    .border_color(hairline)
                    .flex()
                    .items_center()
                    .text_size(px(13.0))
                    .text_color(text_muted)
                    .child(div().flex_1().child(tr_str(lang_id, "模型", "Model")))
                    .child(div().w(px(116.0)).text_right().child(tr_str(lang_id, "费用", "Cost")))
                    .child(div().w(px(88.0)).text_right().child(tr_str(lang_id, "占比", "Share")))
                    .child(div().w(px(116.0)).text_right().child("Token")),
            );
            if state.by_model.is_empty() {
                breakdown_body = breakdown_body.child(
                    div()
                        .py(px(28.0))
                        .text_center()
                        .text_size(px(13.0))
                        .text_color(text_muted)
                        .child(tr_str(lang_id, "此期间暂无模型用量记录。", "No model usage in this period.")),
                );
            } else {
                let mut rows: Vec<&UsageModelRow> = state.by_model.iter().collect();
                rows.sort_by(|a, b| {
                    if use_tokens {
                        b.analytics_tokens
                            .cmp(&a.analytics_tokens)
                            .then_with(|| b.cost_usd.partial_cmp(&a.cost_usd).unwrap_or(std::cmp::Ordering::Equal))
                    } else {
                        b.cost_usd
                            .partial_cmp(&a.cost_usd)
                            .unwrap_or(std::cmp::Ordering::Equal)
                            .then_with(|| b.analytics_tokens.cmp(&a.analytics_tokens))
                    }
                });
                for m in rows {
                    let share = if use_tokens {
                        if total_ana > 0 {
                            (m.analytics_tokens as f64 / total_ana as f64) * 100.0
                        } else {
                            0.0
                        }
                    } else if total_cost > 0.0 {
                        (m.cost_usd / total_cost) * 100.0
                    } else if total_ana > 0 {
                        (m.analytics_tokens as f64 / total_ana as f64) * 100.0
                    } else {
                        0.0
                    };
                    breakdown_body = breakdown_body.child(
                        div()
                            .py(px(12.0))
                            .border_b_1()
                            .border_color(hairline)
                            .flex()
                            .items_center()
                            .text_size(px(14.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(render_provider_icon(&m.provider_id, 16.0, text_sec, false))
                                    .child(
                                        div()
                                            .min_w(px(0.0))
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_color(text_pri)
                                            .child(m.model.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .w(px(116.0))
                                    .flex_shrink_0()
                                    .text_right()
                                    .text_color(text_sec)
                                    .whitespace_nowrap()
                                    .child(UsageAndCreditsState::format_usd_openbot(m.cost_usd, is_zh)),
                            )
                            .child(
                                div()
                                    .w(px(88.0))
                                    .flex_shrink_0()
                                    .text_right()
                                    .text_color(text_sec)
                                    .whitespace_nowrap()
                                    .child(format!("{:.1}%", share)),
                            )
                            .child(
                                div()
                                    .w(px(116.0))
                                    .flex_shrink_0()
                                    .text_right()
                                    .text_color(text_sec)
                                    .whitespace_nowrap()
                                    .child(UsageAndCreditsState::format_compact_tokens(
                                        m.analytics_tokens,
                                        is_zh,
                                    )),
                            ),
                    );
                }
            }
        }
        UsageBreakdownTab::Agents => {
            breakdown_body = breakdown_body.child(
                div()
                    .py(px(10.0))
                    .border_b_1()
                    .border_color(hairline)
                    .flex()
                    .items_center()
                    .text_size(px(13.0))
                    .text_color(text_muted)
                    .child(div().flex_1().child(tr_str(lang_id, "助手", "Agent")))
                    .child(div().w(px(116.0)).text_right().child(tr_str(lang_id, "费用", "Cost")))
                    .child(div().w(px(88.0)).text_right().child(tr_str(lang_id, "占比", "Share")))
                    .child(div().w(px(116.0)).text_right().child("Token")),
            );
            if state.by_agent.is_empty() {
                breakdown_body = breakdown_body.child(
                    div()
                        .py(px(28.0))
                        .text_center()
                        .text_size(px(13.0))
                        .text_color(text_muted)
                        .child(tr_str(lang_id, "此期间暂无助手用量记录。", "No agent usage in this period.")),
                );
            } else {
                let mut rows: Vec<&UsageAgentRow> = state.by_agent.iter().collect();
                rows.sort_by(|a, b| {
                    if use_tokens {
                        b.analytics_tokens
                            .cmp(&a.analytics_tokens)
                            .then_with(|| b.cost_usd.partial_cmp(&a.cost_usd).unwrap_or(std::cmp::Ordering::Equal))
                    } else {
                        b.cost_usd
                            .partial_cmp(&a.cost_usd)
                            .unwrap_or(std::cmp::Ordering::Equal)
                            .then_with(|| b.analytics_tokens.cmp(&a.analytics_tokens))
                    }
                });
                for a in rows {
                    let share = if use_tokens {
                        if total_ana > 0 {
                            (a.analytics_tokens as f64 / total_ana as f64) * 100.0
                        } else {
                            0.0
                        }
                    } else if total_cost > 0.0 {
                        (a.cost_usd / total_cost) * 100.0
                    } else if total_ana > 0 {
                        (a.analytics_tokens as f64 / total_ana as f64) * 100.0
                    } else {
                        0.0
                    };
                    let icon_el: AnyElement = if !a.provider_id.is_empty() {
                        render_provider_icon(&a.provider_id, 16.0, text_sec, false).into_any_element()
                    } else {
                        tg_icon_rgba(IconName::BotRobot, 16.0, text_muted).into_any_element()
                    };
                    breakdown_body = breakdown_body.child(
                        div()
                            .py(px(12.0))
                            .border_b_1()
                            .border_color(hairline)
                            .flex()
                            .items_center()
                            .text_size(px(14.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(icon_el)
                                    .child(
                                        div()
                                            .min_w(px(0.0))
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_color(text_pri)
                                            .child(a.agent_name.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .w(px(116.0))
                                    .flex_shrink_0()
                                    .text_right()
                                    .text_color(text_sec)
                                    .whitespace_nowrap()
                                    .child(UsageAndCreditsState::format_usd_openbot(a.cost_usd, is_zh)),
                            )
                            .child(
                                div()
                                    .w(px(88.0))
                                    .flex_shrink_0()
                                    .text_right()
                                    .text_color(text_sec)
                                    .whitespace_nowrap()
                                    .child(format!("{:.1}%", share)),
                            )
                            .child(
                                div()
                                    .w(px(116.0))
                                    .flex_shrink_0()
                                    .text_right()
                                    .text_color(text_sec)
                                    .whitespace_nowrap()
                                    .child(UsageAndCreditsState::format_compact_tokens(
                                        a.analytics_tokens,
                                        is_zh,
                                    )),
                            ),
                    );
                }
            }
        }
        UsageBreakdownTab::Dates => {
            breakdown_body = breakdown_body.child(
                div()
                    .py(px(10.0))
                    .border_b_1()
                    .border_color(hairline)
                    .flex()
                    .items_center()
                    .text_size(px(13.0))
                    .text_color(text_muted)
                    .child(div().flex_1().child(tr_str(lang_id, "日期", "Date")))
                    .child(div().w(px(140.0)).text_right().child(tr_str(lang_id, "费用 · USD", "Cost · USD")))
                    .child(div().w(px(130.0)).text_right().child("Token")),
            );
            if state.daily_rows.is_empty() {
                breakdown_body = breakdown_body.child(
                    div()
                        .py(px(28.0))
                        .text_center()
                        .text_size(px(13.0))
                        .text_color(text_muted)
                        .child(tr_str(lang_id, "此期间暂无每日记录。", "No daily records in this period.")),
                );
            } else {
                for d in &state.daily_rows {
                    breakdown_body = breakdown_body.child(
                        div()
                            .py(px(12.0))
                            .border_b_1()
                            .border_color(hairline)
                            .flex()
                            .items_center()
                            .text_size(px(14.0))
                            .child(div().flex_1().text_color(text_pri).child(d.date.clone()))
                            .child(
                                div()
                                    .w(px(140.0))
                                    .flex_shrink_0()
                                    .text_right()
                                    .text_color(text_sec)
                                    .whitespace_nowrap()
                                    .child(UsageAndCreditsState::format_exact_usd_openbot(
                                        d.cost_usd,
                                        is_zh,
                                    )),
                            )
                            .child(
                                div()
                                    .w(px(130.0))
                                    .flex_shrink_0()
                                    .text_right()
                                    .text_color(text_sec)
                                    .whitespace_nowrap()
                                    .child(UsageAndCreditsState::format_token_count(
                                        d.analytics_tokens,
                                    )),
                            ),
                    );
                }
            }
        }
        UsageBreakdownTab::Skills => {
            let total_skill_cost: f64 = state.by_skill.iter().map(|s| s.cost_usd.max(0.0)).sum();
            let total_skill_tok: u64 = state.by_skill.iter().map(|s| s.analytics_tokens).sum();
            breakdown_body = breakdown_body.child(
                div()
                    .py(px(10.0))
                    .border_b_1()
                    .border_color(hairline)
                    .flex()
                    .items_center()
                    .text_size(px(13.0))
                    .text_color(text_muted)
                    .child(div().flex_1().child(tr_str(lang_id, "技能", "Skill")))
                    .child(div().w(px(76.0)).text_right().child(tr_str(lang_id, "加载次数", "Loads")))
                    .child(div().w(px(96.0)).text_right().child(tr_str(lang_id, "费用", "Cost")))
                    .child(div().w(px(74.0)).text_right().child(tr_str(lang_id, "占比", "Share")))
                    .child(div().w(px(96.0)).text_right().child("Token"))
                    .child(div().w(px(76.0)).text_right().child(tr_str(lang_id, "助手", "Agents"))),
            );
            if state.by_skill.is_empty() {
                breakdown_body = breakdown_body.child(
                    div()
                        .py(px(28.0))
                        .text_center()
                        .text_size(px(13.0))
                        .text_color(text_muted)
                        .child(tr_str(lang_id, "此期间没有加载技能。", "No skills loaded in this period.")),
                );
            } else {
                let mut rows: Vec<&UsageSkillRow> = state.by_skill.iter().collect();
                rows.sort_by(|a, b| {
                    if use_tokens {
                        b.analytics_tokens
                            .cmp(&a.analytics_tokens)
                            .then_with(|| b.cost_usd.partial_cmp(&a.cost_usd).unwrap_or(std::cmp::Ordering::Equal))
                    } else {
                        b.cost_usd
                            .partial_cmp(&a.cost_usd)
                            .unwrap_or(std::cmp::Ordering::Equal)
                            .then_with(|| b.analytics_tokens.cmp(&a.analytics_tokens))
                    }
                });
                for sk in rows {
                    let share = if use_tokens {
                        if total_skill_tok > 0 {
                            (sk.analytics_tokens as f64 / total_skill_tok as f64) * 100.0
                        } else {
                            0.0
                        }
                    } else if total_skill_cost > 0.0 {
                        (sk.cost_usd / total_skill_cost) * 100.0
                    } else if total_skill_tok > 0 {
                        (sk.analytics_tokens as f64 / total_skill_tok as f64) * 100.0
                    } else {
                        0.0
                    };
                    breakdown_body = breakdown_body.child(
                        div()
                            .py(px(12.0))
                            .border_b_1()
                            .border_color(hairline)
                            .flex()
                            .items_center()
                            .text_size(px(14.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_color(text_pri)
                                    .child(sk.skill_name.clone()),
                            )
                            .child(
                                div()
                                    .w(px(76.0))
                                    .flex_shrink_0()
                                    .text_right()
                                    .text_color(text_sec)
                                    .child(format!("{}", sk.loads)),
                            )
                            .child(
                                div()
                                    .w(px(96.0))
                                    .flex_shrink_0()
                                    .text_right()
                                    .text_color(text_sec)
                                    .whitespace_nowrap()
                                    .child(UsageAndCreditsState::format_usd_openbot(
                                        sk.cost_usd,
                                        is_zh,
                                    )),
                            )
                            .child(
                                div()
                                    .w(px(74.0))
                                    .flex_shrink_0()
                                    .text_right()
                                    .text_color(text_sec)
                                    .whitespace_nowrap()
                                    .child(format!("{:.1}%", share)),
                            )
                            .child(
                                div()
                                    .w(px(96.0))
                                    .flex_shrink_0()
                                    .text_right()
                                    .text_color(text_sec)
                                    .whitespace_nowrap()
                                    .child(UsageAndCreditsState::format_compact_tokens(
                                        sk.analytics_tokens,
                                        is_zh,
                                    )),
                            )
                            .child(
                                div()
                                    .w(px(76.0))
                                    .flex_shrink_0()
                                    .text_right()
                                    .text_color(text_muted)
                                    .child(format!("{}", sk.agents_count)),
                            ),
                    );
                }
            }
        }
    }

    let breakdown_section = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(14.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(16.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(text_pri)
                        .child(tr_str(lang_id, "明细", "Breakdown")),
                )
                .when_some(breakdown_tabs_el, |el, tabs| el.child(tabs)),
        )
        .child(breakdown_body);

    let footer_meta = {
        let start = state
            .collection_started_at
            .as_deref()
            .map(|s| s.get(..10).unwrap_or(s))
            .unwrap_or("—");
        let upd = state
            .updated_at
            .as_deref()
            .unwrap_or_else(|| if is_zh { "从未" } else { "Never" });
        if is_zh {
            format!("采集开始于 {start} · 更新于 {upd}")
        } else {
            format!("Collection started {start} · Updated {upd}")
        }
    };

    let footer_section = div()
        .w_full()
        .pt(px(16.0))
        .border_t_1()
        .border_color(hairline)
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
                        .text_color(text_muted)
                        .child(footer_meta),
                )
                .when_some(about_toggle_el, |el, toggle| el.child(toggle)),
        )
        .when(state.about_estimates_open, |el| {
            el.child(
                div()
                    .pt(px(4.0))
                    .max_w(px(680.0))
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .text_size(px(12.5))
                    .line_height(px(20.0))
                    .text_color(text_muted)
                    .child(tr_str(
                        lang_id,
                        "按 API 等价价格计算的 token 费用（USD），属于估算值，不是订阅扣费。工具和媒体的单独费用未计入。未知价格和缺失的用量会显示为不可用。占比只按已知金额计算，数据不完整时总额可能偏低。",
                        "Token costs (USD) are estimated at equivalent API list prices and are not subscription charges. Separate tool and media charges are excluded. Unknown prices and missing usage appear as unavailable. Shares are computed from known amounts only, so totals may be lower when data is incomplete.",
                    ))
                    .child(tr_str(
                        lang_id,
                        "token 数不含缓存读取。一轮中的每次模型请求都会重新读取已缓存的对话，因此缓存读取量可能是其他 token 的许多倍。合计中将其显示为“缓存输入”。",
                        "Token counts exclude cache reads. Each model request in a turn re-reads the cached conversation, so cache reads can be many times larger than other tokens. Totals show them as \"Cached input\".",
                    )),
            )
        });

    // Top Header Bar (flat on canvas with 1px hairline bottom border, matching OpenBot)
    let header_bar = div()
        .h(px(52.0))
        .px(px(24.0))
        .flex_shrink_0()
        .border_b_1()
        .border_color(hairline)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            div()
                .text_size(px(15.0))
                .font_weight(FontWeight::SEMIBOLD)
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
        );

    let mut content_col = div()
        .w_full()
        .max_w(px(1200.0))
        .mx_auto()
        .px(px(40.0))
        .py(px(30.0))
        .flex()
        .flex_col()
        .gap(px(44.0))
        .when_some(state.sync_error.clone(), |el, err| {
            el.child(
                div()
                    .px(px(14.0))
                    .py(px(10.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(danger)
                    .text_size(px(12.5))
                    .text_color(danger)
                    .child(err),
            )
        });

    if !has_usage && state.is_loading {
        content_col = content_col
            .child(
                div()
                    .text_size(px(14.0))
                    .text_color(text_muted)
                    .child(tr_str(lang_id, "正在加载用量…", "Loading usage…")),
            )
            .child(div().w_full().h(px(280.0)).rounded(px(10.0)).bg(bg_surface));
    } else if !has_usage {
        content_col = content_col
            .child(
                div()
                    .w_full()
                    .p(px(16.0))
                    .rounded(px(10.0))
                    .bg(bg_surface)
                    .text_size(px(14.0))
                    .text_color(text_sec)
                    .child(tr_str(
                        lang_id,
                        "该时间范围内没有用量记录。",
                        "No usage recorded in this period.",
                    )),
            )
            .child(footer_section);
    } else {
        content_col = content_col
            .child(overview_section)
            .child(totals_section)
            .child(breakdown_section)
            .child(footer_section);
    }

    div()
        .relative()
        .size_full()
        .flex()
        .flex_col()
        .bg(bg_canvas)
        .child(header_bar)
        .child(
            div()
                .id("openbot-usage-credits-scroll")
                .flex_1()
                .min_h(px(0.0))
                .overflow_y_scroll()
                .child(content_col),
        )
        .when_some(dismiss_backdrop, |el, bd| el.child(bd))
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
            format!("待结算冻结: {} 额度", state.pending_hold_credits)
        } else {
            format!("Pending hold: {} credits", state.pending_hold_credits)
        }
    } else {
        tr_str(
            lang_id,
            "余额与账单流水实时同步自 Fabushi 计费中心 (/api/v1/billing/summary)",
            "Live balance synced from Fabushi Billing Center (/api/v1/billing/summary)",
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
                .child(tr_str(lang_id, "Fabushi 额度与账单", "Fabushi Workspace Credits")),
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
                                .child(tr_str(lang_id, "工作区可用额度", "Available Credits")),
                        )
                        .child(
                            div()
                                .text_size(px(24.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(text_pri)
                                .child(if lang_id.starts_with("zh") {
                                    format!("{} 额度", state.wallet_balance_credits)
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
                                .child(tr_str(lang_id, "充值额度", "Top Up Credits")),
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
                                .child(tr_str(lang_id, "打开账单中心", "Open Billing Center")),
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

    #[std::prelude::v1::test]
    fn usage_strips_synthetic_local_rule_bot_and_legacy_zero_cost_local() {
        let mut state = UsageAndCreditsState::default();
        let dates = UsageAndCreditsState::utc_date_window(7);
        let today = dates.last().cloned().unwrap_or_else(|| "2026-11-28".to_string());

        // Simulates the exact bogus payload from older servers (`Local`, $0.00, 12.24万 tokens, 253 turns)
        let bogus_server = HermesUsageSummaryDto {
            total_turns: 253,
            sessions_count: 1,
            user_messages: 253,
            assistant_messages: 253,
            prompt_tokens: 121_400,
            completion_tokens: 1_054,
            cached_tokens: 0,
            cache_creation_tokens: 0,
            total_tokens: 122_454,
            estimated_cost_usd: 0.0,
            tool_calls: 0,
            range_days: 30,
            dates: dates.clone(),
            by_provider: vec![HermesProviderUsageDto {
                provider_id: "local".to_string(),
                display_name: "Local".to_string(),
                input_tokens: 121_400,
                output_tokens: 1_054,
                cached_tokens: 0,
                cache_creation_tokens: 0,
                total_tokens: 122_454,
                cost_usd: 0.0,
                turns: 253,
                daily_cost_usd: vec![0.0; dates.len()],
                daily_tokens: vec![0; dates.len()],
                daily_cached_tokens: vec![0; dates.len()],
                models: vec!["hermes-local-v1".to_string()],
            }],
            by_model: vec![serde_json::json!({
                "provider_id": "local_hermes",
                "model": "hermes-local-v1",
                "input_tokens": 121_400,
                "output_tokens": 1_054,
                "cached_tokens": 0,
                "cache_creation_tokens": 0,
                "total_cost_usd": 0.0,
                "message_count": 253
            })],
            by_agent: vec![HermesAgentUsageDto {
                agent_id: "default".to_string(),
                agent_name: "Default Assistant".to_string(),
                provider_id: "local_hermes".to_string(),
                sessions: 1,
                turns: 253,
                input_tokens: 121_400,
                output_tokens: 1_054,
                cached_tokens: 0,
                cache_creation_tokens: 0,
                cost_usd: 0.0,
            }],
            daily: vec![HermesDailyUsageDto {
                date: today,
                uncached_input: 121_400,
                cached_input: 0,
                cache_creation: 0,
                output: 1_054,
                processed_tokens: 122_454,
                cost_usd: 0.0,
                turns: 253,
            }],
            by_skill: Vec::new(),
            collection_started_at: None,
            updated_at: None,
        };

        state.apply_live_sources_with_local_fabushi(Some(&bogus_server), None, None, 30);
        assert!(state.series.is_empty(), "synthetic local rule-bot must be stripped");
        assert!(state.by_model.is_empty());
        assert!(state.by_agent.is_empty());
        assert!(!state.has_real_usage());
        assert_eq!(state.sessions_count, 0);
        assert_eq!(state.user_messages, 0);
        assert_eq!(state.assistant_messages, 0);
        assert_eq!(state.total_tokens(), 0);
        assert_eq!(state.total_cost_usd(), 0.0);
    }

    #[std::prelude::v1::test]
    fn usage_canonicalizes_codex_oauth_reestimates_cost_and_formats_openbot_metrics() {
        let mut state = UsageAndCreditsState::default();
        let dates = UsageAndCreditsState::local_date_window(7);
        let today = dates.last().cloned().unwrap_or_else(|| "2026-11-28".to_string());
        let mut daily_tokens = vec![0u64; dates.len()];
        let mut daily_cached = vec![0u64; dates.len()];
        if let Some(last) = daily_tokens.last_mut() {
            *last = 200_000;
        }
        if let Some(last) = daily_cached.last_mut() {
            *last = 100_000;
        }

        // Local Codex OAuth turn with missing cost_usd (0.0) must canonicalize to `ChatGPT` and re-estimate cost
        let local_codex = HermesUsageSummaryDto {
            total_turns: 4,
            sessions_count: 2,
            user_messages: 4,
            assistant_messages: 4,
            prompt_tokens: 180_000,
            completion_tokens: 20_000,
            cached_tokens: 100_000,
            cache_creation_tokens: 0,
            total_tokens: 200_000,
            estimated_cost_usd: 0.0,
            tool_calls: 0,
            range_days: 7,
            dates: dates.clone(),
            by_provider: vec![HermesProviderUsageDto {
                provider_id: "codex_oauth".to_string(),
                display_name: "codex_oauth".to_string(),
                input_tokens: 180_000,
                output_tokens: 20_000,
                cached_tokens: 100_000,
                cache_creation_tokens: 0,
                total_tokens: 200_000,
                cost_usd: 0.0,
                turns: 4,
                daily_cost_usd: vec![0.0; dates.len()],
                daily_tokens,
                daily_cached_tokens: daily_cached,
                models: vec!["gpt-6.1-sol".to_string()],
            }],
            by_model: vec![serde_json::json!({
                "provider_id": "codex_oauth",
                "model": "gpt-6.1-sol",
                "input_tokens": 180_000,
                "output_tokens": 20_000,
                "cached_tokens": 100_000,
                "cache_creation_tokens": 0,
                "total_cost_usd": 0.0,
                "message_count": 4
            })],
            by_agent: vec![HermesAgentUsageDto {
                agent_id: "777001".to_string(),
                agent_name: "777001".to_string(),
                provider_id: "codex_oauth".to_string(),
                sessions: 2,
                turns: 4,
                input_tokens: 180_000,
                output_tokens: 20_000,
                cached_tokens: 100_000,
                cache_creation_tokens: 0,
                cost_usd: 0.0,
            }],
            daily: vec![HermesDailyUsageDto {
                date: today,
                uncached_input: 80_000,
                cached_input: 100_000,
                cache_creation: 0,
                output: 20_000,
                processed_tokens: 200_000,
                cost_usd: 0.0,
                turns: 4,
            }],
            by_skill: Vec::new(),
            collection_started_at: None,
            updated_at: None,
        };

        state.sync_known_agents(vec![(
            "777001".to_string(),
            "Coding Assistant".to_string(),
            "codex_oauth".to_string(),
        )]);
        state.apply_live_sources_with_local_fabushi(None, Some(&local_codex), None, 7);

        assert!(state.has_real_usage());
        assert_eq!(state.series.len(), 1);
        assert_eq!(state.series[0].provider_id, "codex");
        assert_eq!(state.series[0].display_name, "ChatGPT");
        assert!(
            state.total_cost_usd() > 0.30,
            "missing gpt-6.1-sol cost must be re-estimated from OpenBot pricing, got {}",
            state.total_cost_usd()
        );
        assert!(
            state.series[0].daily_cost_usd.iter().copied().sum::<f64>() > 0.30,
            "daily cost must be backfilled for chart bars"
        );
        assert_eq!(state.by_agent.len(), 1);
        assert_eq!(state.by_agent[0].agent_name, "Coding Assistant");
        assert_eq!(state.by_agent[0].provider_id, "codex");

        // Sub-cent formatting & OpenBot disk size / percent parity
        assert_eq!(UsageAndCreditsState::format_usd_openbot(0.0039, true), "US$0.0039");
        assert_eq!(UsageAndCreditsState::format_usd_openbot(0.0039, false), "$0.0039");
        let m = MachineResourcesMetrics {
            cpu_percent: Some(26.0),
            cpu_cores: 8,
            memory_used_bytes: 7_194_070_220,
            memory_total_bytes: 8_589_934_592,
            disk_used_bytes: 234_700_000_000,
            disk_total_bytes: 245_100_000_000,
            disk_free_bytes_opt: Some(10_400_000_000),
            sampled: true,
        };
        assert!((m.disk_percent().unwrap() - 95.7568).abs() < 0.05);
        assert_eq!(MachineResourcesMetrics::format_disk_bytes_gb(234_700_000_000), "234.7 GB");
        assert_eq!(MachineResourcesMetrics::format_disk_bytes_gb(10_400_000_000), "10.4 GB");
    }

    #[std::prelude::v1::test]
    fn canonicalizes_raw_vertex_email_and_prevents_fake_empty_usage() {
        assert_eq!(
            canonicalize_openbot_provider_with_model(
                "google_vertex:bhrum21@gmail.com",
                "gemini-2.5-flash"
            ),
            ("antigravity".to_string(), "Gemini".to_string())
        );
        assert_eq!(
            canonicalize_openbot_provider_with_model(
                "codex:rickloveharry@gmail.com",
                "gpt-5.4"
            ),
            ("codex".to_string(), "ChatGPT".to_string())
        );
        assert_eq!(
            canonicalize_openbot_provider_with_model("chat_completions", "gpt-5.4"),
            ("codex".to_string(), "ChatGPT".to_string())
        );

        let mut state = UsageAndCreditsState::default();
        assert!(!state.has_real_usage());

        let dates = UsageAndCreditsState::local_date_window(7);
        let mut daily_cost = vec![0.0; dates.len()];
        let mut daily_tok = vec![0u64; dates.len()];
        *daily_cost.last_mut().unwrap() = 0.24;
        *daily_tok.last_mut().unwrap() = 100_000;

        let dto = HermesUsageSummaryDto {
            total_turns: 3,
            prompt_tokens: 90_000,
            completion_tokens: 10_000,
            cached_tokens: 0,
            total_tokens: 100_000,
            estimated_cost_usd: 0.24,
            tool_calls: 0,
            range_days: 7,
            dates: dates.clone(),
            sessions_count: 3,
            user_messages: 3,
            assistant_messages: 3,
            cache_creation_tokens: 0,
            by_provider: vec![HermesProviderUsageDto {
                provider_id: "google_vertex:bhrum21@gmail.com".to_string(),
                display_name: "google_vertex:bhrum21@gmail.com".to_string(),
                input_tokens: 90_000,
                output_tokens: 10_000,
                cached_tokens: 0,
                cache_creation_tokens: 0,
                total_tokens: 100_000,
                cost_usd: 0.24,
                turns: 3,
                daily_cost_usd: daily_cost,
                daily_tokens: daily_tok,
                daily_cached_tokens: vec![0; dates.len()],
                models: vec!["gemini-2.5-flash".to_string()],
            }],
            by_model: Vec::new(),
            by_agent: Vec::new(),
            daily: Vec::new(),
            by_skill: Vec::new(),
            collection_started_at: None,
            updated_at: None,
        };

        state.apply_live_sources_with_local_fabushi(None, Some(&dto), None, 7);
        assert_eq!(state.series.len(), 1);
        assert_eq!(state.series[0].provider_id, "antigravity");
        assert_eq!(
            state.series[0].display_name, "Gemini",
            "raw google_vertex:email must be stripped to clean canonical Gemini label"
        );
    }
}
