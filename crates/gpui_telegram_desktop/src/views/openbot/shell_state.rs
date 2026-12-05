//! Unified Fabushi workspace page navigation, usage rings, and atomic JSON persistence.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use fabushi_ui_specs::contracts::providers::AgentProviderId;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub const PAGE_RAIL_WIDTH_PX: f32 = 52.0;
pub const AGENT_SETTINGS_MIN_PX: f32 = 360.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OpenBotPage {
    #[default]
    Agents,
    Workflows,
    Tasks,
    Schedule,
    Usage,
    Library,
    Providers,
    Crm,
    Marketplace,
    Credits,
    Settings,
}

impl OpenBotPage {
    pub const ALL: [Self; 11] = [
        Self::Agents,
        Self::Workflows,
        Self::Tasks,
        Self::Schedule,
        Self::Usage,
        Self::Library,
        Self::Providers,
        Self::Crm,
        Self::Marketplace,
        Self::Credits,
        Self::Settings,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Agents => "agents",
            Self::Workflows => "workflows",
            Self::Tasks => "tasks",
            Self::Schedule => "schedule",
            Self::Usage => "usage",
            Self::Library => "library",
            Self::Providers => "providers",
            Self::Crm => "crm",
            Self::Marketplace => "marketplace",
            Self::Credits => "credits",
            Self::Settings => "settings",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Agents => "Agents",
            Self::Workflows => "Workflows",
            Self::Tasks => "Tasks",
            Self::Schedule => "Schedule",
            Self::Usage => "Usage",
            Self::Library => "Library",
            Self::Providers => "Providers",
            Self::Crm => "CRM",
            Self::Marketplace => "Marketplace",
            Self::Credits => "Credits",
            Self::Settings => "Settings",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let lower = raw.trim().to_ascii_lowercase();
        Self::ALL.into_iter().find(|p| p.as_str() == lower)
    }

    pub fn is_pinnable(self) -> bool {
        PAGE_RAIL_PINNABLE_PAGES.contains(&self)
    }
}

/// Exact 7 pinnable pages in `PageRail` (`PageRail.tsx:L454-L462`).
pub const PAGE_RAIL_PINNABLE_PAGES: [OpenBotPage; 7] = [
    OpenBotPage::Workflows,
    OpenBotPage::Tasks,
    OpenBotPage::Schedule,
    OpenBotPage::Usage,
    OpenBotPage::Library,
    OpenBotPage::Providers,
    OpenBotPage::Crm,
];

/// Default 5 pinned pages on initial workspace load (`TEST-T1-OB-F14-01`).
pub const PAGE_RAIL_DEFAULT_PINNED_PAGES: [OpenBotPage; 5] = [
    OpenBotPage::Tasks,
    OpenBotPage::Workflows,
    OpenBotPage::Usage,
    OpenBotPage::Library,
    OpenBotPage::Crm,
];

/// Exact 3 hideable bottom `PageRail` items (`PageRail.tsx:L465`).
pub const PAGE_RAIL_HIDEABLE_ITEMS: [&str; 3] = ["credits", "marketplace", "help"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PageRailHideableItem {
    Credits,
    Marketplace,
    Help,
}

impl PageRailHideableItem {
    pub const ALL: [Self; 3] = [Self::Credits, Self::Marketplace, Self::Help];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Credits => "credits",
            Self::Marketplace => "marketplace",
            Self::Help => "help",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Credits => "Credits",
            Self::Marketplace => "Marketplace",
            Self::Help => "Help",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let lower = raw.trim().to_ascii_lowercase();
        Self::ALL.into_iter().find(|item| item.as_str() == lower)
    }
}

/// Dual concentric provider quota ring dimensions (`PageRail.tsx:L160-L237`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct UsageRingSpec {
    pub size_px: f32,
    pub stroke_px: f32,
    pub spacing_px: f32,
}

impl UsageRingSpec {
    pub const DEFAULT: Self = Self {
        size_px: 34.0,
        stroke_px: 2.25,
        spacing_px: 4.5,
    };
}

impl Default for UsageRingSpec {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// OpenBot-aligned remaining-quota visual severity (`plan-limits.ts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UsageTone {
    /// >= 30% remaining (green on ring, neutral secondary on popover bar).
    Neutral,
    /// 10%..29% remaining (amber warning).
    Warning,
    /// < 10% remaining (red critical).
    Critical,
}

impl UsageTone {
    pub fn from_remaining_percent(remaining_pct: Option<f32>) -> Self {
        match remaining_pct {
            Some(rem) if rem < 10.0 => Self::Critical,
            Some(rem) if rem < 30.0 => Self::Warning,
            _ => Self::Neutral,
        }
    }
}

/// A single live rate-limit window (e.g., 5-hour or Weekly) matching OpenBot's `UsageWindow`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageRingWindow {
    pub label_zh: String,
    pub label_en: String,
    /// Used percentage in `0.0..=100.0` returned by provider endpoint.
    pub used_percent: f32,
    /// Remaining percentage in `0.0..=100.0` (`max(0, round(100 - used_percent))`).
    pub remaining_percent: f32,
    /// Window duration in minutes (`300` for 5-hour, `10080` for weekly).
    pub duration_mins: Option<u32>,
    /// Unix epoch seconds when this rate-limit window resets.
    pub resets_at_unix_sec: Option<i64>,
}

impl UsageRingWindow {
    pub fn new(
        label_zh: impl Into<String>,
        label_en: impl Into<String>,
        used_percent: f32,
        duration_mins: Option<u32>,
        resets_at_unix_sec: Option<i64>,
    ) -> Self {
        let clamped_used = used_percent.clamp(0.0, 100.0);
        let remaining_percent = (100.0 - clamped_used).clamp(0.0, 100.0).round();
        Self {
            label_zh: label_zh.into(),
            label_en: label_en.into(),
            used_percent: clamped_used,
            remaining_percent,
            duration_mins,
            resets_at_unix_sec,
        }
    }

    pub fn remaining_ratio(&self) -> f32 {
        (self.remaining_percent / 100.0).clamp(0.0, 1.0)
    }

    pub fn tone(&self) -> UsageTone {
        UsageTone::from_remaining_percent(Some(self.remaining_percent))
    }

    /// Computes OpenBot's radial/bar pace tick position (`0.0..=1.0`, representing the remaining
    /// fraction of time left in the reset window).
    pub fn pace_remaining_ratio(&self, now_unix_sec: i64) -> Option<f32> {
        let dur_mins = self.duration_mins.filter(|&m| m > 0)? as f64;
        let reset = self.resets_at_unix_sec?;
        let left_mins = (reset - now_unix_sec) as f64 / 60.0;
        if left_mins > 0.0 && left_mins <= dur_mins * 1.05 {
            Some((left_mins / dur_mins).clamp(0.0, 1.0) as f32)
        } else {
            None
        }
    }

    pub fn format_reset_countdown(&self, now_unix_sec: i64, is_zh: bool) -> Option<String> {
        let reset = self.resets_at_unix_sec?;
        format_usage_reset_in(reset, now_unix_sec, is_zh)
    }
}

/// Formats remaining time until `resets_at_unix_sec` matching OpenBot (`5 小时 0 分`, `5 天 15 小时`).
pub fn format_usage_reset_in(
    resets_at_unix_sec: i64,
    now_unix_sec: i64,
    is_zh: bool,
) -> Option<String> {
    let diff = resets_at_unix_sec - now_unix_sec;
    if diff <= 0 {
        return None;
    }
    let total_mins = ((diff as f64) / 60.0).ceil().max(1.0) as i64;
    let days = total_mins / (24 * 60);
    let rem_hours = (total_mins % (24 * 60)) / 60;
    let rem_mins = total_mins % 60;
    if days >= 1 {
        if is_zh {
            Some(format!("{days} 天 {rem_hours} 小时"))
        } else {
            Some(format!("{days}d {rem_hours}h"))
        }
    } else if rem_hours >= 1 {
        if is_zh {
            Some(format!("{rem_hours} 小时 {rem_mins} 分"))
        } else {
            Some(format!("{rem_hours}h {rem_mins}m"))
        }
    } else if is_zh {
        Some(format!("{rem_mins} 分钟"))
    } else {
        Some(format!("{rem_mins}m"))
    }
}

/// Live quota sample rendered inside a `PageRail` `UsageRings` button and hover `UsageCard`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageRingMetric {
    pub provider: AgentProviderId,
    pub label: String,
    /// Outer arc remaining fraction in `0.0..=1.0` (e.g. weekly remaining quota).
    pub primary_ratio: Option<f32>,
    /// Inner arc remaining fraction in `0.0..=1.0` (e.g. 5-hour remaining quota).
    pub secondary_ratio: Option<f32>,
    /// When `true`, renders single outer dashed `4 6` ring when `windows` is empty.
    pub unavailable: bool,
    pub reset_label: Option<String>,
    pub detail_summary: Option<String>,
    /// Ordered shortest-window-first (`[5h, weekly]`) live quota windows from provider endpoint.
    #[serde(default)]
    pub windows: Vec<UsageRingWindow>,
    /// Canonical provider logo key passed to `render_provider_icon` (e.g. `"codex"`, `"claude"`).
    #[serde(default)]
    pub provider_icon_key: String,
    /// Optional account email / plan label for multi-account differentiation.
    #[serde(default)]
    pub account_label: Option<String>,
    /// Additional connected accounts of the same provider family rendered inside the single
    /// provider ring's hover card (1:1 OpenBot `PageRail` `providerRings` grouping).
    #[serde(default)]
    pub sibling_accounts: Vec<UsageRingMetric>,
}

impl UsageRingMetric {
    pub fn new(
        provider: AgentProviderId,
        primary_ratio: Option<f32>,
        secondary_ratio: Option<f32>,
        unavailable: bool,
    ) -> Self {
        Self {
            provider,
            label: provider.as_str().to_string(),
            primary_ratio: primary_ratio.map(|v| v.clamp(0.0, 1.0)),
            secondary_ratio: secondary_ratio.map(|v| v.clamp(0.0, 1.0)),
            unavailable,
            reset_label: None,
            detail_summary: None,
            windows: Vec::new(),
            provider_icon_key: provider.as_str().to_string(),
            account_label: None,
            sibling_accounts: Vec::new(),
        }
    }

    /// Builds a live `UsageRingMetric` from shortest-first `windows` (e.g. `[5-hour, Weekly]`).
    /// Outer ring = longest window (Weekly), inner ring = shortest window (5-hour), matching OpenBot.
    pub fn from_live_windows(
        provider: AgentProviderId,
        label: impl Into<String>,
        icon_key: impl Into<String>,
        account_label: Option<String>,
        mut windows: Vec<UsageRingWindow>,
        read_failed: bool,
    ) -> Self {
        windows.sort_by_key(|w| w.duration_mins.unwrap_or(u32::MAX));
        // Ring order is reversed (longest/weekly outer, shortest/5-hour inner).
        let outer = windows.last().map(|w| w.remaining_ratio());
        let inner = if windows.len() >= 2 {
            windows.first().map(|w| w.remaining_ratio())
        } else {
            None
        };
        Self {
            provider,
            label: label.into(),
            primary_ratio: outer,
            secondary_ratio: inner,
            unavailable: read_failed && windows.is_empty(),
            reset_label: None,
            detail_summary: None,
            windows,
            provider_icon_key: icon_key.into(),
            account_label,
            sibling_accounts: Vec::new(),
        }
    }

    /// Returns up to 2 ring layers in OpenBot order: `[outer (longest/weekly), inner (shortest/5h)]`.
    pub fn ring_windows_outer_first(&self) -> Vec<&UsageRingWindow> {
        self.windows.iter().rev().take(2).collect()
    }

    /// Returns this account followed by any sibling accounts of the same provider family.
    pub fn flattened_accounts(&self) -> Vec<&UsageRingMetric> {
        let mut out = Vec::with_capacity(1 + self.sibling_accounts.len());
        out.push(self);
        for s in &self.sibling_accounts {
            out.push(s);
        }
        out
    }
}

/// State model for the far-left `PageRail` (`PageRail.tsx:L160-L868`).
#[derive(Debug, Clone, PartialEq)]
pub struct PageRailState {
    pub active_page: OpenBotPage,
    pub pinned_pages: Vec<OpenBotPage>,
    pub hidden_items: Vec<PageRailHideableItem>,
    pub more_menu_open: bool,
    pub help_menu_open: bool,
    pub context_menu_open: bool,
    pub active_usage_hover_provider: Option<AgentProviderId>,
    pub usage_ring_spec: UsageRingSpec,
    pub update_notice: bool,
    pub credits_balance_label: Option<String>,
    pub media_credits_label: Option<String>,
    pub show_server_slot: bool,
    pub show_app_logo: bool,
    pub preloaded_workflows: bool,
}

impl Default for PageRailState {
    fn default() -> Self {
        Self::new()
    }
}

impl PageRailState {
    pub fn new() -> Self {
        Self {
            active_page: OpenBotPage::Agents,
            pinned_pages: PAGE_RAIL_DEFAULT_PINNED_PAGES.to_vec(),
            hidden_items: Vec::new(),
            more_menu_open: false,
            help_menu_open: false,
            context_menu_open: false,
            active_usage_hover_provider: None,
            usage_ring_spec: UsageRingSpec::DEFAULT,
            update_notice: false,
            credits_balance_label: None,
            media_credits_label: None,
            show_server_slot: false,
            show_app_logo: true,
            preloaded_workflows: false,
        }
    }

    pub fn is_pinned(&self, page: OpenBotPage) -> bool {
        self.pinned_pages.contains(&page)
    }

    pub fn toggle_pin(&mut self, page: OpenBotPage) -> bool {
        if !page.is_pinnable() {
            return false;
        }
        if let Some(pos) = self.pinned_pages.iter().position(|p| *p == page) {
            self.pinned_pages.remove(pos);
            false
        } else {
            self.pinned_pages.push(page);
            true
        }
    }

    pub fn set_pinned_pages(&mut self, pages: Vec<OpenBotPage>) {
        let mut unique = Vec::new();
        for page in pages {
            if page.is_pinnable() && !unique.contains(&page) {
                unique.push(page);
            }
        }
        self.pinned_pages = unique;
    }

    pub fn unpinned_pinnable_pages(&self) -> Vec<OpenBotPage> {
        PAGE_RAIL_PINNABLE_PAGES
            .into_iter()
            .filter(|page| !self.pinned_pages.contains(page))
            .collect()
    }

    pub fn is_hidden(&self, item: PageRailHideableItem) -> bool {
        self.hidden_items.contains(&item)
    }

    pub fn hide_item(&mut self, item: PageRailHideableItem) {
        if !self.hidden_items.contains(&item) {
            self.hidden_items.push(item);
        }
    }

    pub fn show_item(&mut self, item: PageRailHideableItem) {
        self.hidden_items.retain(|existing| *existing != item);
    }

    pub fn set_hidden_items(&mut self, items: Vec<PageRailHideableItem>) {
        let mut unique = Vec::new();
        for item in items {
            if !unique.contains(&item) {
                unique.push(item);
            }
        }
        self.hidden_items = unique;
    }

    pub fn hover_workflows(&mut self) {
        self.preloaded_workflows = true;
    }

    /// Splits provider `UsageRings` into directly visible rings and overflow rings based on vertical budget.
    pub fn partition_usage_rings<'a>(
        &self,
        rings: &'a [UsageRingMetric],
        available_height_px: f32,
    ) -> (&'a [UsageRingMetric], &'a [UsageRingMetric]) {
        let base_sz =
            if self.usage_ring_spec.size_px.is_finite() && self.usage_ring_spec.size_px > 0.0 {
                self.usage_ring_spec.size_px
            } else {
                28.0
            };
        let slot_h = base_sz + 6.0;
        let safe_avail = if available_height_px.is_finite() {
            available_height_px.max(slot_h)
        } else {
            slot_h
        };
        let max_slots = ((safe_avail / slot_h).floor() as usize).max(1);
        if rings.len() <= max_slots {
            (rings, &[])
        } else {
            let visible_count = max_slots.saturating_sub(1).max(1).min(rings.len());
            rings.split_at(visible_count)
        }
    }
}

/// Live connection state of a local or remote OpenBot server.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServerPlatform {
    #[serde(rename = "darwin")]
    MacOs,
    #[default]
    #[serde(rename = "linux")]
    Linux,
    #[serde(rename = "win32")]
    Windows,
}

impl ServerPlatform {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MacOs => "darwin",
            Self::Linux => "linux",
            Self::Windows => "win32",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "darwin" | "macos" | "mac" => Some(Self::MacOs),
            "linux" => Some(Self::Linux),
            "win32" | "windows" | "win" => Some(Self::Windows),
            _ => None,
        }
    }

    pub const fn current() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::MacOs
        }
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            Self::Linux
        }
    }
}

static ATOMIC_WRITE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Atomically persists JSON by writing to a unique sibling `.tmp` file and renaming into place.
/// Cleans up the `.tmp` file on failure so zero `.tmp` leftovers remain.
pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let payload = serde_json::to_vec_pretty(value)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    let seq = ATOMIC_WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("openbot-pref.json");
    let tmp_path = path.with_file_name(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        fs::write(&tmp_path, &payload)?;
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

/// Loads a JSON preference file, silently falling back to `T::default()` if missing or corrupt.
pub fn load_json_or_default<T: DeserializeOwned + Default>(path: &Path) -> T {
    let Ok(bytes) = fs::read(path) else {
        return T::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

#[derive(Debug, Clone)]
pub struct OpenBotShellState {
    pub platform: ServerPlatform,
    pub window_width_px: u32,
    pub reduced_motion: bool,
    pub page_rail: PageRailState,
}

impl Default for OpenBotShellState {
    fn default() -> Self {
        Self::new(ServerPlatform::current(), 1280, false)
    }
}

impl OpenBotShellState {
    pub fn new(platform: ServerPlatform, window_width_px: u32, reduced_motion: bool) -> Self {
        let mut page_rail = PageRailState::new();
        page_rail.show_app_logo = platform != ServerPlatform::MacOs;
        Self {
            platform,
            window_width_px,
            reduced_motion,
            page_rail,
        }
    }
}
