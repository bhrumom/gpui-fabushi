//! Pure-Rust dual-surface fusion snapshot and routing invariants (zero GPUI dependency).

use crate::contracts::avatar::bloub_avatar_profile;
use serde::{Deserialize, Serialize};

pub const TELEGRAM_CMD_1_TO_9_DESTINATIONS: [&str; 9] = [
    "Chats",
    "Folders",
    "Calls",
    "TaskCenter",
    "McpTools",
    "TalkMode",
    "SavedMessages",
    "Settings",
    "Browser",
];

pub const TELEGRAM_TDESKTOP_THEME_CYCLE: [&str; 4] = ["Night", "Tinted", "Day", "Classic"];

pub const LEGACY_GROK_AVATAR_SHAPES: [&str; 8] = [
    "blob", "pebble", "squircle", "tablet", "wedge", "hex", "cloud", "teardrop",
];

pub const OPENBOT_PAGE_NAMES: [&str; 11] = [
    "agents",
    "workflows",
    "skills",
    "library",
    "marketplace",
    "tasks",
    "routines",
    "crm",
    "usage",
    "providers",
    "settings",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramBaselineInvariants {
    pub nav_rail_px: u32,
    pub chat_sidebar_px: u32,
    pub sidebar_row_px: u32,
    pub bubble_min_max_px: [u32; 2],
    pub inspector_px: u32,
    pub composer_min_max_px: [u32; 2],
    pub shortcuts_preserved: bool,
    pub palette_untouched: bool,
    pub cmd_1_to_9: Vec<String>,
    pub tdesktop_cycle: Vec<String>,
}

impl Default for TelegramBaselineInvariants {
    fn default() -> Self {
        Self {
            nav_rail_px: 52,
            chat_sidebar_px: 288,
            sidebar_row_px: 62,
            bubble_min_max_px: [160, 430],
            inspector_px: 320,
            composer_min_max_px: [44, 192],
            shortcuts_preserved: true,
            palette_untouched: true,
            cmd_1_to_9: TELEGRAM_CMD_1_TO_9_DESTINATIONS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            tdesktop_cycle: TELEGRAM_TDESKTOP_THEME_CYCLE
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenBotShellSummarySnapshot {
    pub page_rail_count: usize,
    pub page_rail_pages: Vec<String>,
    pub server_rail_px: u32,
    pub sidebar_width_px: u32,
    pub sidebar_compact_px: u32,
    pub sidebar_clamp_px: [u32; 2],
    pub side_panel_splits: Vec<String>,
}

impl Default for OpenBotShellSummarySnapshot {
    fn default() -> Self {
        Self {
            page_rail_count: OPENBOT_PAGE_NAMES.len(),
            page_rail_pages: OPENBOT_PAGE_NAMES
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            server_rail_px: 64,
            sidebar_width_px: 280,
            sidebar_compact_px: 88,
            sidebar_clamp_px: [128, 400],
            side_panel_splits: vec!["browser".to_string(), "files".to_string()],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DualSurfaceFusionSnapshot {
    pub active_panel: String,
    pub nav_destination: String,
    pub tdesktop_mode: String,
    pub openbot_shell: OpenBotShellSummarySnapshot,
    pub telegram_baseline: TelegramBaselineInvariants,
}

impl Default for DualSurfaceFusionSnapshot {
    fn default() -> Self {
        Self {
            active_panel: "OpenBot".to_string(),
            nav_destination: "OpenBot".to_string(),
            tdesktop_mode: "Night".to_string(),
            openbot_shell: OpenBotShellSummarySnapshot::default(),
            telegram_baseline: TelegramBaselineInvariants::default(),
        }
    }
}

pub fn resolve_workspace_shortcut(shortcut: &str) -> Option<(&'static str, &'static str)> {
    let norm = shortcut.trim().to_ascii_lowercase().replace(' ', "");
    match norm.as_str() {
        "cmd+0" | "ctrl+0" | "meta+0" | "cmd+shift+o" | "ctrl+shift+o" | "meta+shift+o" => {
            Some(("OpenBot", "OpenBot"))
        }
        "cmd+1" | "ctrl+1" | "meta+1" => Some(("Chats", TELEGRAM_CMD_1_TO_9_DESTINATIONS[0])),
        "cmd+2" | "ctrl+2" | "meta+2" => Some(("Chats", TELEGRAM_CMD_1_TO_9_DESTINATIONS[1])),
        "cmd+3" | "ctrl+3" | "meta+3" => Some(("Calls", TELEGRAM_CMD_1_TO_9_DESTINATIONS[2])),
        "cmd+4" | "ctrl+4" | "meta+4" => Some(("TaskCenter", TELEGRAM_CMD_1_TO_9_DESTINATIONS[3])),
        "cmd+5" | "ctrl+5" | "meta+5" => Some(("McpTools", TELEGRAM_CMD_1_TO_9_DESTINATIONS[4])),
        "cmd+6" | "ctrl+6" | "meta+6" => Some(("TalkMode", TELEGRAM_CMD_1_TO_9_DESTINATIONS[5])),
        "cmd+7" | "ctrl+7" | "meta+7" => Some(("Chats", TELEGRAM_CMD_1_TO_9_DESTINATIONS[6])),
        "cmd+8" | "ctrl+8" | "meta+8" => Some(("Settings", TELEGRAM_CMD_1_TO_9_DESTINATIONS[7])),
        "cmd+9" | "ctrl+9" | "meta+9" => Some(("Browser", TELEGRAM_CMD_1_TO_9_DESTINATIONS[8])),
        _ => None,
    }
}

pub fn classify_unified_avatar_spec(raw_spec: &str) -> &'static str {
    let lower = raw_spec.trim().to_ascii_lowercase();
    if lower == "classic" || lower.is_empty() {
        return "initials";
    }
    if lower == "bloub" || lower.starts_with("bloub:") {
        return "bloub_flat";
    }
    if lower == "plush" || lower.starts_with("plush:") {
        return "bloub_plush";
    }
    if lower == "prism" || lower.starts_with("prism:") {
        return "prism_3d";
    }
    if lower == "candy" || lower.starts_with("candy:") {
        return "candy_3d";
    }
    if lower == "headcase"
        || lower.starts_with("headcase:")
        || lower == "sutra"
        || lower.starts_with("sutra:")
    {
        return "head_case";
    }
    if LEGACY_GROK_AVATAR_SHAPES.contains(&lower.as_str()) {
        return "grok_bot";
    }
    "initials"
}

pub fn resolve_goutte_fallback_shape() -> &'static str {
    bloub_avatar_profile("goutte", None, None).shape.as_str()
}

impl DualSurfaceFusionSnapshot {
    pub fn evaluate(
        shortcut: Option<&str>,
        switch_sequence: Option<&[String]>,
        tdesktop_mode: Option<&str>,
    ) -> Self {
        let mut snap = Self::default();
        if let Some(mode) = tdesktop_mode.map(str::trim).filter(|m| !m.is_empty()) {
            snap.tdesktop_mode = mode.to_string();
        }
        if let Some(sc) = shortcut
            && let Some((panel, dest)) = resolve_workspace_shortcut(sc)
        {
            snap.active_panel = panel.to_string();
            snap.nav_destination = dest.to_string();
        }
        if let Some(seq) = switch_sequence {
            for target in seq {
                let trimmed = target.trim();
                if trimmed.is_empty() {
                    continue;
                }
                snap.active_panel = trimmed.to_string();
                snap.nav_destination = trimmed.to_string();
            }
        }
        snap
    }
}
