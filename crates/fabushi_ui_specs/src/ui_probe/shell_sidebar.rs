//! Headless sidebar layout, folder nesting, pin validation, and atomic JSON persistence (`OB-F14`).

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use openbot_contracts::limits::INPUT_LIMITS;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::theme::BEAM_MS;

pub const LEFT_PANEL_DEFAULT: f32 = 280.0;
pub const LEFT_PANEL_MIN: f32 = 128.0;
pub const LEFT_PANEL_MAX: f32 = 400.0;
pub const LEFT_PANEL_COMPACT: f32 = 88.0;
pub const LEFT_PANEL_COLLAPSE_THRESHOLD: f32 = 110.0;
pub const CONVERSATION_MIN_WIDTH: f32 = 424.0;
pub const MAC_SERVER_RAIL_WIDTH: f32 = 72.0;
pub const SERVER_RAIL_WIDTH: f32 = 64.0;
pub const NARROW_SERVER_RAIL_WIDTH: f32 = 56.0;
pub const NARROW_WINDOW_BREAKPOINT_PX: u32 = 800;
pub const SIDEBAR_PEOPLE_SECTION_ID: &str = "people";
pub const SIDEBAR_UNASSIGNED_SECTION_ID: &str = "unassigned";
pub const SIDEBAR_FOLDER_LEVELS: usize = 3;
pub const SIDEBAR_MAX_SECTIONS: usize = INPUT_LIMITS.sidebar_sections;
pub const SIDEBAR_MAX_SECTION_NAME: usize = INPUT_LIMITS.sidebar_section_name;
pub const SIDEBAR_MAX_PINS: usize = 1_000;
pub const HIDDEN_FOLDER_PREVIEW_COUNT: usize = 4;
pub const AGENT_SETTINGS_MIN_PX: f32 = 360.0;
pub const SERVER_BEAM_DURATION_MS: u32 = BEAM_MS;
pub const SIDEBAR_PREF_FILE: &str = "openbot-sidebar-v1.json";
pub const RAIL_PREF_FILE: &str = "openbot-rail-v1.json";

pub const SIDEBAR_GROUP_ORDER: [&str; 6] = [
    "pinned", "waiting", "unread", "sections", "hidden", "archived",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellValidationError {
    pub code: &'static str,
    pub message: String,
}

impl ShellValidationError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for ShellValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ShellValidationError {}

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

    pub fn parse(raw: &str) -> Option<Self> {
        let lower = raw.trim().to_ascii_lowercase();
        Self::ALL.into_iter().find(|p| p.as_str() == lower)
    }

    pub fn is_pinnable(self) -> bool {
        PAGE_RAIL_PINNABLE_PAGES.contains(&self)
    }
}

pub const PAGE_RAIL_PINNABLE_PAGES: [OpenBotPage; 7] = [
    OpenBotPage::Workflows,
    OpenBotPage::Tasks,
    OpenBotPage::Schedule,
    OpenBotPage::Usage,
    OpenBotPage::Library,
    OpenBotPage::Providers,
    OpenBotPage::Crm,
];

pub const PAGE_RAIL_DEFAULT_PINNED_PAGES: [OpenBotPage; 5] = [
    OpenBotPage::Tasks,
    OpenBotPage::Workflows,
    OpenBotPage::Usage,
    OpenBotPage::Library,
    OpenBotPage::Crm,
];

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

    pub fn parse(raw: &str) -> Option<Self> {
        let lower = raw.trim().to_ascii_lowercase();
        Self::ALL.into_iter().find(|item| item.as_str() == lower)
    }
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServerViewMode {
    #[default]
    Rail,
    Menu,
}

impl ServerViewMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "rail" => Some(Self::Rail),
            "menu" | "dropdown" => Some(Self::Menu),
            _ => None,
        }
    }
}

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
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "darwin" | "macos" | "mac" => Some(Self::MacOs),
            "linux" => Some(Self::Linux),
            "win32" | "windows" | "win" => Some(Self::Windows),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarSection {
    pub id: String,
    pub name: String,
    #[serde(
        rename = "parentId",
        alias = "parent_id",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub collapsed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarLayoutSnapshot {
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub sections: Vec<SidebarSection>,
    pub order: Vec<String>,
    #[serde(rename = "agentAssignments", alias = "agent_assignments", default)]
    pub agent_assignments: BTreeMap<String, String>,
    #[serde(rename = "agentOrder", alias = "agent_order", default)]
    pub agent_order: Vec<String>,
}

impl Default for SidebarLayoutSnapshot {
    fn default() -> Self {
        Self {
            revision: 0,
            sections: Vec::new(),
            order: vec![
                SIDEBAR_UNASSIGNED_SECTION_ID.to_string(),
                SIDEBAR_PEOPLE_SECTION_ID.to_string(),
            ],
            agent_assignments: BTreeMap::new(),
            agent_order: Vec::new(),
        }
    }
}

pub fn validate_sidebar_layout(layout: &SidebarLayoutSnapshot) -> Result<(), ShellValidationError> {
    if layout.sections.len() > SIDEBAR_MAX_SECTIONS {
        return Err(ShellValidationError::new(
            "sidebar_sections_limit",
            format!(
                "sidebar layout has too many sections ({}): maximum limit is {}",
                layout.sections.len(),
                SIDEBAR_MAX_SECTIONS
            ),
        ));
    }

    let mut section_ids: HashSet<&str> = HashSet::with_capacity(layout.sections.len());
    for section in &layout.sections {
        let id = section.id.trim();
        if id.is_empty()
            || id == SIDEBAR_PEOPLE_SECTION_ID
            || id == SIDEBAR_UNASSIGNED_SECTION_ID
        {
            return Err(ShellValidationError::new(
                "invalid_section_id",
                format!("invalid sidebar section id '{}'", section.id),
            ));
        }
        if !section_ids.insert(section.id.as_str()) {
            return Err(ShellValidationError::new(
                "duplicate_section_id",
                format!("duplicate sidebar section id '{}'", section.id),
            ));
        }
        let name_len = section.name.trim().chars().count();
        if name_len == 0 {
            return Err(ShellValidationError::new(
                "empty_section_name",
                format!("sidebar section '{}' name cannot be empty", section.id),
            ));
        }
        if section.name.chars().count() > SIDEBAR_MAX_SECTION_NAME {
            return Err(ShellValidationError::new(
                "section_name_too_long",
                format!(
                    "sidebar section '{}' name length ({}) exceeds limit of {} characters",
                    section.id,
                    section.name.chars().count(),
                    SIDEBAR_MAX_SECTION_NAME
                ),
            ));
        }
    }

    let mut seen_order: HashSet<&str> = HashSet::with_capacity(layout.order.len());
    for entry in &layout.order {
        if !seen_order.insert(entry.as_str()) {
            return Err(ShellValidationError::new(
                "duplicate_order_entry",
                format!("sidebar layout order contains duplicate entry '{entry}'"),
            ));
        }
        if entry != SIDEBAR_PEOPLE_SECTION_ID
            && entry != SIDEBAR_UNASSIGNED_SECTION_ID
            && !section_ids.contains(entry.as_str())
        {
            return Err(ShellValidationError::new(
                "unknown_order_entry",
                format!("sidebar layout order references non-existent section '{entry}'"),
            ));
        }
    }

    if !seen_order.contains(SIDEBAR_UNASSIGNED_SECTION_ID) {
        return Err(ShellValidationError::new(
            "missing_unassigned_section",
            "sidebar layout order is incomplete: missing required 'unassigned' section",
        ));
    }
    if !seen_order.contains(SIDEBAR_PEOPLE_SECTION_ID) {
        return Err(ShellValidationError::new(
            "missing_people_section",
            "sidebar layout order is incomplete: missing required 'people' section",
        ));
    }
    for sec_id in &section_ids {
        if !seen_order.contains(sec_id) {
            return Err(ShellValidationError::new(
                "missing_section_in_order",
                format!("sidebar layout order is incomplete: missing section '{sec_id}'"),
            ));
        }
    }

    let mut seen_agents: HashSet<&str> = HashSet::with_capacity(layout.agent_order.len());
    for agent_id in &layout.agent_order {
        if !seen_agents.insert(agent_id.as_str()) {
            return Err(ShellValidationError::new(
                "duplicate_agent_order",
                format!("sidebar layout agentOrder contains duplicate agent '{agent_id}'"),
            ));
        }
    }

    Ok(())
}

pub fn validate_sidebar_folder_nesting(
    sections: &[SidebarSection],
) -> Result<(), ShellValidationError> {
    let parent_by_id: BTreeMap<&str, Option<&str>> = sections
        .iter()
        .map(|s| (s.id.as_str(), s.parent_id.as_deref()))
        .collect();
    for section in sections {
        let mut depth = 0usize;
        let mut visited: HashSet<&str> = HashSet::new();
        visited.insert(section.id.as_str());
        let mut cur = section.parent_id.as_deref();
        while let Some(pid) = cur {
            if !parent_by_id.contains_key(pid) {
                break;
            }
            if !visited.insert(pid) {
                return Err(ShellValidationError::new(
                    "folder_cycle",
                    format!("sidebar folder '{}' forms a parent cycle", section.id),
                ));
            }
            depth += 1;
            if depth >= SIDEBAR_FOLDER_LEVELS {
                return Err(ShellValidationError::new(
                    "folder_depth_exceeded",
                    format!(
                        "sidebar folder '{}' nesting depth ({depth}) exceeds max depth {}",
                        section.id,
                        SIDEBAR_FOLDER_LEVELS.saturating_sub(1)
                    ),
                ));
            }
            cur = parent_by_id.get(pid).copied().flatten();
        }
    }
    Ok(())
}

pub fn validate_sidebar_layout_strict(
    layout: &SidebarLayoutSnapshot,
) -> Result<(), ShellValidationError> {
    validate_sidebar_layout(layout)?;
    validate_sidebar_folder_nesting(&layout.sections)
}

pub fn resolve_folder_depths(sections: &[SidebarSection]) -> BTreeMap<String, usize> {
    let max_depth = SIDEBAR_FOLDER_LEVELS.saturating_sub(1);
    let parent_by_id: BTreeMap<&str, Option<&str>> = sections
        .iter()
        .map(|s| (s.id.as_str(), s.parent_id.as_deref()))
        .collect();

    let mut depths = BTreeMap::new();
    for section in sections {
        let mut depth = 0usize;
        let mut visited: HashSet<&str> = HashSet::new();
        visited.insert(section.id.as_str());
        let mut current = section.parent_id.as_deref();
        let mut broke_cycle = false;

        while let Some(parent_id) = current {
            if !parent_by_id.contains_key(parent_id) {
                break;
            }
            if !visited.insert(parent_id) {
                broke_cycle = true;
                break;
            }
            depth += 1;
            current = parent_by_id.get(parent_id).copied().flatten();
        }

        let resolved = if broke_cycle { 0 } else { depth.min(max_depth) };
        depths.insert(section.id.clone(), resolved);
    }
    depths
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SidebarPinKind {
    Agent,
    Channel,
    Dm,
}

impl SidebarPinKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Channel => "channel",
            Self::Dm => "dm",
        }
    }

    pub fn parse_strict(raw: &str) -> Result<Self, ShellValidationError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "agent" => Ok(Self::Agent),
            "channel" => Ok(Self::Channel),
            "dm" => Ok(Self::Dm),
            other => Err(ShellValidationError::new(
                "invalid_kind",
                format!("unsupported sidebar pin kind '{other}': expected agent, channel, or dm"),
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SidebarPinEntry {
    pub kind: SidebarPinKind,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawSidebarPinEntry {
    pub kind: String,
    pub id: String,
}

pub fn validate_sidebar_pins(pins: &[SidebarPinEntry]) -> Result<(), ShellValidationError> {
    if pins.len() > SIDEBAR_MAX_PINS {
        return Err(ShellValidationError::new(
            "sidebar_pins_limit",
            format!(
                "sidebar pins count ({}) exceeds maximum limit of {}",
                pins.len(),
                SIDEBAR_MAX_PINS
            ),
        ));
    }
    let mut seen: HashSet<(SidebarPinKind, &str)> = HashSet::with_capacity(pins.len());
    for pin in pins {
        if pin.id.trim().is_empty() {
            return Err(ShellValidationError::new(
                "empty_pin_id",
                "sidebar pin id must not be empty",
            ));
        }
        if !seen.insert((pin.kind, pin.id.as_str())) {
            return Err(ShellValidationError::new(
                "duplicate_sidebar_pin",
                format!(
                    "duplicate sidebar pin ({}, '{}'): entries must be unique",
                    pin.kind.as_str(),
                    pin.id
                ),
            ));
        }
    }
    Ok(())
}

pub fn validate_raw_sidebar_pins(
    raw_pins: &[RawSidebarPinEntry],
) -> Result<Vec<SidebarPinEntry>, ShellValidationError> {
    if raw_pins.len() > SIDEBAR_MAX_PINS {
        return Err(ShellValidationError::new(
            "sidebar_pins_limit",
            format!(
                "sidebar pins count ({}) exceeds maximum limit of {}",
                raw_pins.len(),
                SIDEBAR_MAX_PINS
            ),
        ));
    }
    let mut parsed = Vec::with_capacity(raw_pins.len());
    for raw in raw_pins {
        let kind = SidebarPinKind::parse_strict(&raw.kind)?;
        parsed.push(SidebarPinEntry {
            kind,
            id: raw.id.clone(),
        });
    }
    validate_sidebar_pins(&parsed)?;
    Ok(parsed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SidebarBottomCardKind {
    UpdateIsland,
    StorageCard,
    MachineCard,
    MobileAppCard,
    CommunityCard,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SidebarPersistedState {
    pub version: u32,
    pub width_px: f32,
    pub compact: bool,
    pub closed: bool,
    pub layout: SidebarLayoutSnapshot,
    pub pins: Vec<SidebarPinEntry>,
    #[serde(default)]
    pub dismissed_bottom_cards: Vec<SidebarBottomCardKind>,
}

impl Default for SidebarPersistedState {
    fn default() -> Self {
        Self {
            version: 1,
            width_px: LEFT_PANEL_DEFAULT,
            compact: false,
            closed: false,
            layout: SidebarLayoutSnapshot::default(),
            pins: Vec::new(),
            dismissed_bottom_cards: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RailPersistedState {
    pub version: u32,
    pub active_page: OpenBotPage,
    pub pinned_pages: Vec<OpenBotPage>,
    pub hidden_items: Vec<PageRailHideableItem>,
    pub server_view_mode: ServerViewMode,
    pub active_server_id: String,
}

impl Default for RailPersistedState {
    fn default() -> Self {
        Self {
            version: 1,
            active_page: OpenBotPage::Agents,
            pinned_pages: PAGE_RAIL_DEFAULT_PINNED_PAGES.to_vec(),
            hidden_items: Vec::new(),
            server_view_mode: ServerViewMode::Menu,
            active_server_id: "local".to_string(),
        }
    }
}

static ATOMIC_WRITE_SEQ: AtomicU64 = AtomicU64::new(1);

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

pub fn load_json_or_default<T: DeserializeOwned + Default>(path: &Path) -> T {
    let Ok(bytes) = fs::read(path) else {
        return T::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}
