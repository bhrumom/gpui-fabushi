//! Headless `workflow-canvas-pages` probe evaluator (`OB-F18`).

use std::collections::{BTreeMap, HashMap};

use chrono::{Datelike, Days, NaiveDate};
use openbot_contracts::routines::routine_once_instant;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::UiProbeError;
use super::workflow::HeadlessWorkflowCanvas;

pub const WINDOW_DAYS: usize = 44;
pub const UPCOMING_LIMIT: usize = 6;
pub const MAX_TASKS_PER_AGENT: usize = 50;
pub const TASK_PANEL_DEFAULT_WIDTH_PX: f32 = 340.0;
pub const CRM_TABLES_COUNT: usize = 13;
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
pub const LEGACY_HOSTED_SERVERS_TAB: &str = "hosted-servers";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CalendarViewMode {
    Month,
    #[default]
    Week,
    Day,
}

impl CalendarViewMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Month => "month",
            Self::Week => "week",
            Self::Day => "day",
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

    const fn visible_days(self) -> usize {
        match self {
            Self::Day => 1,
            Self::Week => 7,
            Self::Month => 42,
        }
    }

    const fn day_cell_limit(self) -> usize {
        match self {
            Self::Week => 4,
            Self::Month => 3,
            Self::Day => 10,
        }
    }
}

fn is_dst_clock_change_day(date: NaiveDate, timezone: &str) -> bool {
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

fn eval_routine_calendar(view: CalendarViewMode, anchor_date: &str, timezone: &str) -> Value {
    let anchor = NaiveDate::parse_from_str(anchor_date.trim(), "%Y-%m-%d")
        .unwrap_or_else(|_| NaiveDate::from_ymd_opt(2026, 3, 29).expect("valid fallback date"));
    let grid_start = match view {
        CalendarViewMode::Day => anchor,
        CalendarViewMode::Week => {
            let back = u64::from(anchor.weekday().num_days_from_monday());
            anchor.checked_sub_days(Days::new(back)).unwrap_or(anchor)
        }
        CalendarViewMode::Month => {
            let first = NaiveDate::from_ymd_opt(anchor.year(), anchor.month(), 1).unwrap_or(anchor);
            let back = u64::from(first.weekday().num_days_from_monday());
            first.checked_sub_days(Days::new(back)).unwrap_or(first)
        }
    };
    let count = view.visible_days();
    let mut dst_days = Vec::new();
    for offset in 0..count as u64 {
        let date = grid_start.checked_add_days(Days::new(offset)).unwrap_or(anchor);
        if is_dst_clock_change_day(date, timezone) {
            dst_days.push(date.format("%Y-%m-%d").to_string());
        }
    }
    json!({
        "window_days": WINDOW_DAYS,
        "view": view.as_str(),
        "visible_days": count,
        "day_cell_limit": view.day_cell_limit(),
        "upcoming_limit": UPCOMING_LIMIT,
        "anchor_date": anchor_date,
        "timezone": timezone,
        "dst_clock_change_days": dst_days,
    })
}

fn validate_task_count(count: usize) -> Result<usize, String> {
    if count > MAX_TASKS_PER_AGENT {
        return Err(format!(
            "agent task count {count} exceeds maximum limit of {MAX_TASKS_PER_AGENT} tasks per agent"
        ));
    }
    Ok(count)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MarketplaceTab {
    #[default]
    Apps,
    Agents,
    Skills,
}

impl MarketplaceTab {
    pub const ALL_STRS: [&'static str; 3] = ["apps", "agents", "skills"];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Apps => "apps",
            Self::Agents => "agents",
            Self::Skills => "skills",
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

struct BuiltinMarketplaceEntry {
    tab: MarketplaceTab,
    name: &'static str,
    summary: &'static str,
    category: &'static str,
}

const BUILTIN_MARKETPLACE_ITEMS: &[BuiltinMarketplaceEntry] = &[
    BuiltinMarketplaceEntry {
        tab: MarketplaceTab::Apps,
        name: "GitHub",
        summary: "Issues, pull requests, and repository workflows",
        category: "coding",
    },
    BuiltinMarketplaceEntry {
        tab: MarketplaceTab::Apps,
        name: "Linear",
        summary: "Issue tracking and sprint cycles",
        category: "productivity",
    },
    BuiltinMarketplaceEntry {
        tab: MarketplaceTab::Apps,
        name: "Notion",
        summary: "Workspace pages and knowledge bases",
        category: "documents",
    },
    BuiltinMarketplaceEntry {
        tab: MarketplaceTab::Agents,
        name: "Code Reviewer",
        summary: "Automated diff audit and security checks",
        category: "coding",
    },
    BuiltinMarketplaceEntry {
        tab: MarketplaceTab::Agents,
        name: "Inbox Helper",
        summary: "Triage incoming threads and draft replies",
        category: "productivity",
    },
    BuiltinMarketplaceEntry {
        tab: MarketplaceTab::Skills,
        name: "Web Research",
        summary: "Structured synthesis across web sources",
        category: "research",
    },
    BuiltinMarketplaceEntry {
        tab: MarketplaceTab::Skills,
        name: "PDF Reader",
        summary: "Extract tables and summaries from PDFs",
        category: "documents",
    },
];

fn resolve_no_match_asset(video_alpha_pixel: u8, reduced_motion: bool) -> &'static str {
    if reduced_motion || video_alpha_pixel >= 128 {
        "fishing-still.webp"
    } else {
        "fishing.webm"
    }
}

const APP_SETTINGS_TABS: [&str; 14] = [
    "general",
    "appearance",
    "notifications",
    "voice",
    "keyboard",
    "profile",
    "billing",
    "referral",
    "mobile-connect",
    "app-behavior",
    "dynamic-island",
    "agent-dock",
    "computer-use",
    "updates",
];

pub fn visible_app_settings_tabs(chat_window: bool) -> Vec<&'static str> {
    APP_SETTINGS_TABS
        .iter()
        .copied()
        .filter(|&id| !chat_window || (id != "dynamic-island" && id != "agent-dock"))
        .collect()
}

pub fn resolve_app_settings_tab(raw: &str) -> Result<&'static str, String> {
    let trimmed = raw.trim();
    if trimmed == LEGACY_HOSTED_SERVERS_TAB {
        return Ok("billing");
    }
    APP_SETTINGS_TABS
        .iter()
        .copied()
        .find(|&id| id == trimmed)
        .ok_or_else(|| {
            format!("unknown app settings tab '{trimmed}': unrecognized settings destination")
        })
}

const SERVER_SETTINGS_SECTIONS: [&str; 18] = [
    "general",
    "providers",
    "personality",
    "agents",
    "memory",
    "vault",
    "browser-profiles",
    "routines",
    "sites",
    "members",
    "roles",
    "audit",
    "storage",
    "updates",
    "desktop",
    "import",
    "transfer",
    "experimental",
];

const CONFIGURABLE_SHORTCUT_IDS: [&str; 11] = [
    "newThread",
    "previousThread",
    "nextThread",
    "newAgent",
    "globalSearch",
    "searchChat",
    "focusComposer",
    "back",
    "forward",
    "toggleSidebar",
    "showShortcuts",
];

const FIXED_SHORTCUT_IDS: [&str; 4] = [
    "openSettings",
    "stopAllAgents",
    "switchServer",
    "zoom",
];

fn is_darwin(platform: &str) -> bool {
    matches!(
        platform.trim().to_ascii_lowercase().as_str(),
        "darwin" | "macos" | "mac"
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShortcutChord {
    #[serde(default)]
    pub ctrl: bool,
    #[serde(default)]
    pub alt: bool,
    #[serde(default)]
    pub shift: bool,
    #[serde(default)]
    pub meta: bool,
    pub code: String,
}

impl ShortcutChord {
    fn new(ctrl: bool, alt: bool, shift: bool, meta: bool, code: &str) -> Self {
        Self {
            ctrl,
            alt,
            shift,
            meta,
            code: code.to_string(),
        }
    }

    fn normalized_key(&self) -> (bool, bool, bool, bool, String) {
        (
            self.ctrl,
            self.alt,
            self.shift,
            self.meta,
            self.code.trim().to_ascii_lowercase(),
        )
    }
}

fn platform_default_shortcuts(platform: &str) -> BTreeMap<String, ShortcutChord> {
    let mac = is_darwin(platform);
    let primary = |shift: bool, code: &str| ShortcutChord::new(!mac, false, shift, mac, code);
    let mut map = BTreeMap::new();
    map.insert("newThread".to_string(), primary(true, "KeyO"));
    map.insert(
        "previousThread".to_string(),
        ShortcutChord::new(false, true, true, false, "ArrowUp"),
    );
    map.insert(
        "nextThread".to_string(),
        ShortcutChord::new(false, true, true, false, "ArrowDown"),
    );
    map.insert("newAgent".to_string(), primary(true, "KeyE"));
    map.insert("globalSearch".to_string(), primary(false, "KeyK"));
    map.insert("searchChat".to_string(), primary(false, "KeyF"));
    map.insert(
        "focusComposer".to_string(),
        ShortcutChord::new(false, false, true, false, "Escape"),
    );
    if mac {
        map.insert("back".to_string(), primary(false, "BracketLeft"));
        map.insert("forward".to_string(), primary(false, "BracketRight"));
    } else {
        map.insert(
            "back".to_string(),
            ShortcutChord::new(false, true, false, false, "ArrowLeft"),
        );
        map.insert(
            "forward".to_string(),
            ShortcutChord::new(false, true, false, false, "ArrowRight"),
        );
    }
    map.insert("toggleSidebar".to_string(), primary(false, "KeyB"));
    map.insert("showShortcuts".to_string(), primary(false, "Slash"));
    map
}

fn validate_shortcut_chord(platform: &str, chord: &ShortcutChord) -> Result<(), String> {
    let code = chord.code.trim();
    if code.is_empty() {
        return Err("invalid shortcut chord: key code must not be empty".to_string());
    }
    let has_modifier = chord.ctrl || chord.alt || chord.shift || chord.meta;
    if !has_modifier {
        return Err(format!(
            "invalid bare shortcut chord '{code}': at least one modifier key is required"
        ));
    }
    if matches!(code, "Space" | "Enter" | "Tab") && !chord.ctrl && !chord.alt && !chord.meta {
        return Err(format!(
            "invalid shortcut chord '{code}': Space/Enter/Tab cannot be bound without Ctrl/Alt/Cmd"
        ));
    }
    let mac = is_darwin(platform);
    let primary_only = if mac {
        chord.meta && !chord.ctrl && !chord.alt && !chord.shift
    } else {
        chord.ctrl && !chord.meta && !chord.alt && !chord.shift
    };
    let primary_shift_only = if mac {
        chord.meta && !chord.ctrl && !chord.alt && chord.shift
    } else {
        chord.ctrl && !chord.meta && !chord.alt && chord.shift
    };
    const RESERVED_PRIMARY: [&str; 27] = [
        "KeyA", "KeyC", "KeyG", "KeyH", "KeyL", "KeyM", "KeyQ", "KeyR", "KeyT", "KeyV", "KeyW",
        "KeyX", "KeyZ", "Comma", "Period", "Equal", "Minus", "Digit0", "Digit1", "Digit2",
        "Digit3", "Digit4", "Digit5", "Digit6", "Digit7", "Digit8", "Digit9",
    ];
    if primary_only && RESERVED_PRIMARY.iter().any(|r| r.eq_ignore_ascii_case(code)) {
        return Err(format!(
            "reserved OS/built-in shortcut chord '{code}' cannot be bound"
        ));
    }
    if primary_shift_only
        && (code.eq_ignore_ascii_case("KeyZ") || code.eq_ignore_ascii_case("KeyG"))
    {
        return Err(format!(
            "reserved OS shortcut chord 'Shift+{code}' cannot be bound"
        ));
    }
    Ok(())
}

fn eval_shortcuts(
    platform: &str,
    overrides: &BTreeMap<String, ShortcutChord>,
) -> Result<Value, String> {
    let mut resolved = platform_default_shortcuts(platform);
    for (cmd_id, chord) in overrides {
        if FIXED_SHORTCUT_IDS.contains(&cmd_id.trim()) {
            return Err(format!(
                "cannot override fixed built-in shortcut '{cmd_id}': fixed shortcut groups are immutable"
            ));
        }
        if !CONFIGURABLE_SHORTCUT_IDS.contains(&cmd_id.trim()) {
            return Err(format!(
                "unknown shortcut command '{cmd_id}': expected one of the 11 configurable commands"
            ));
        }
        validate_shortcut_chord(platform, chord)?;
        resolved.insert(cmd_id.clone(), chord.clone());
    }
    let mut seen: HashMap<(bool, bool, bool, bool, String), String> = HashMap::new();
    for (cmd_id, chord) in &resolved {
        let key = chord.normalized_key();
        if let Some(existing) = seen.insert(key, cmd_id.clone()) {
            return Err(format!(
                "duplicate shortcut chord collision (conflict): '{existing}' and '{cmd_id}' are already bound to the same chord"
            ));
        }
    }
    Ok(json!({
        "configurable_count": CONFIGURABLE_SHORTCUT_IDS.len(),
        "fixed_count": FIXED_SHORTCUT_IDS.len(),
        "platform": platform,
        "configurable_commands": CONFIGURABLE_SHORTCUT_IDS,
        "fixed_groups": FIXED_SHORTCUT_IDS,
        "resolved": resolved,
    }))
}

pub(crate) fn eval_workflow_canvas_pages(params: &Value) -> Result<Value, UiProbeError> {
    let mut canvas = HeadlessWorkflowCanvas::with_sample_pipeline();
    if let Some(graph_val) = params.get("workflow_graph").filter(|v| !v.is_null()) {
        canvas
            .load_graph_json(graph_val)
            .map_err(UiProbeError::Validation)?;
    }
    if let Some(import_val) = params.get("import_workflow").filter(|v| !v.is_null()) {
        canvas
            .import_portable_json(import_val)
            .map_err(UiProbeError::Validation)?;
    }
    if params
        .get("tidy_layout")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        canvas.apply_tidy_layout();
    }
    let export_workflow = params
        .get("export_workflow")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let workflow_canvas_json = canvas.probe_summary(export_workflow);

    let cal_view_raw = params
        .get("calendar_view")
        .and_then(Value::as_str)
        .unwrap_or("week");
    let cal_view = CalendarViewMode::parse(cal_view_raw).map_err(UiProbeError::Validation)?;
    let cal_date = params
        .get("calendar_date")
        .and_then(Value::as_str)
        .unwrap_or("2026-03-29");
    let timezone = params
        .get("timezone")
        .and_then(Value::as_str)
        .unwrap_or("UTC");
    let calendar_json = eval_routine_calendar(cal_view, cal_date, timezone);

    let tasks_count = params
        .get("agent_tasks_count")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(0);
    validate_task_count(tasks_count).map_err(UiProbeError::Validation)?;
    let tasks_json = json!({
        "max_per_agent": MAX_TASKS_PER_AGENT,
        "count": tasks_count,
        "split_width_px": TASK_PANEL_DEFAULT_WIDTH_PX,
    });

    let library_json = json!({
        "views": ["mosaic", "list"],
        "active_view": "mosaic",
        "marquee_selection": true,
        "storage_used_ratio": 0.0_f32,
        "folder_count": 0,
        "file_count": 0,
    });

    let reduced_motion = params
        .get("reduced_motion")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let active_tab = if let Some(tab_raw) = params.get("marketplace_tab").and_then(Value::as_str) {
        MarketplaceTab::parse(tab_raw).map_err(UiProbeError::Validation)?
    } else {
        MarketplaceTab::Apps
    };
    let search_query = params
        .get("marketplace_query")
        .and_then(Value::as_str)
        .unwrap_or("");
    let q_lower = search_query.trim().to_ascii_lowercase();
    let match_count = BUILTIN_MARKETPLACE_ITEMS
        .iter()
        .filter(|item| {
            item.tab == active_tab
                && (q_lower.is_empty()
                    || item.name.to_ascii_lowercase().contains(&q_lower)
                    || item.summary.to_ascii_lowercase().contains(&q_lower)
                    || item.category.to_ascii_lowercase().contains(&q_lower))
        })
        .count();
    let video_alpha_pixel = params
        .get("video_alpha_pixel")
        .and_then(Value::as_u64)
        .map(|v| v.min(255) as u8)
        .unwrap_or(0);
    let marketplace_json = json!({
        "tabs": MarketplaceTab::ALL_STRS,
        "active_tab": active_tab.as_str(),
        "query": search_query,
        "match_count": match_count,
        "no_match_asset": resolve_no_match_asset(video_alpha_pixel, reduced_motion),
    });

    let crm_json = json!({
        "tables_count": CRM_TABLES_COUNT,
        "tables": CRM_SQLITE_TABLES,
        "overdue_payments": 0,
        "pending_proposals": 0,
        "connectors_modal_open": false,
    });

    let chat_window = params
        .get("chat_window")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let app_settings_tabs = visible_app_settings_tabs(chat_window);
    let resolved_settings_tab =
        if let Some(tab_raw) = params.get("settings_tab").and_then(Value::as_str) {
            resolve_app_settings_tab(tab_raw).map_err(UiProbeError::Validation)?
        } else {
            "general"
        };

    let platform = params
        .get("platform")
        .and_then(Value::as_str)
        .unwrap_or("linux");
    let mut shortcut_overrides: BTreeMap<String, ShortcutChord> = BTreeMap::new();
    if let Some(ov_val) = params.get("shortcut_overrides").filter(|v| !v.is_null()) {
        shortcut_overrides = serde_json::from_value(ov_val.clone()).map_err(|err| {
            UiProbeError::Validation(format!("invalid shortcut_overrides payload: {err}"))
        })?;
    }
    let shortcuts_json =
        eval_shortcuts(platform, &shortcut_overrides).map_err(UiProbeError::Validation)?;

    Ok(json!({
        "pages_probe": {
            "workflow_canvas": workflow_canvas_json,
            "routine_calendar": calendar_json,
            "tasks_panel": tasks_json,
            "library_panel": library_json,
            "marketplace": marketplace_json,
            "crm_page": crm_json,
            "app_settings_tabs": app_settings_tabs,
            "resolved_settings_tab": resolved_settings_tab,
            "server_settings_sections": SERVER_SETTINGS_SECTIONS,
            "shortcuts": shortcuts_json,
        }
    }))
}
