//! OpenBot Vertically-Splittable Right `SidePanel` (`OB-F16`).
//!
//! Mirrors `SidePanel.tsx`, `SettingsPanel.tsx`, `side-split-layout.ts`, and `panels-store.ts`:
//! - Exact geometry: `SETTINGS_PANEL_DEFAULT = 360.0`, `SETTINGS_PANEL_MAX = 1600.0`,
//!   `CONVERSATION_PANEL_MIN = 96.0`, `MAX_SIDE_SPLITS = 2`, `SIDE_SPLIT_MIN = 120.0`,
//!   `SIDE_MAIN_GROUP_MIN = 160.0`, `DRAG_START_PX = 4.0`
//! - Exact 6 dockable `SidePanelPaneKind`s: `Browser`, `Files`, `Threads`, `Settings`,
//!   `Question` (ephemeral <=20-turn tangent), `Subagent`
//! - Strict split bounds validation (`validate_split_config`), split/reorder/maximize/resize actions,
//!   and GPUI `0.2.2` `render_side_panel(state, palette, now_sec) -> Div`.

use fabushi_ui_specs::contracts::limits::INPUT_LIMITS;
use serde::{Deserialize, Serialize};

use crate::theme::IconName;

/// Default and minimum right side panel width in logical pixels (`360px`).
pub const SETTINGS_PANEL_DEFAULT: f32 = 360.0;
/// Comfortable default width when the embedded Browser pane opens (`440px`), matching Codex so
/// standard desktop pages with `min-width: 400px` (like `google.com`) fit edge-to-edge without clipping.
pub const BROWSER_SIDE_PANEL_DEFAULT: f32 = 440.0;
/// Comfortable default width when the docked Editorial Feed (`动态`) pane opens (`460px`).
pub const FEED_SIDE_PANEL_DEFAULT: f32 = 460.0;
/// Maximum right side panel width in logical pixels (`1600px`).
pub const SETTINGS_PANEL_MAX: f32 = 1600.0;
/// Minimum width reserved for the conversation pane when expanding the side panel (`96px`).
pub const CONVERSATION_PANEL_MIN: f32 = 96.0;
/// Maximum vertically stacked side-panel split areas (`2`).
pub const MAX_SIDE_SPLITS: usize = 2;
/// Minimum height in pixels for the lower split group (`120px`).
pub const SIDE_SPLIT_MIN: f32 = 120.0;
/// Minimum height in pixels for the upper main split group (`160px`).
pub const SIDE_MAIN_GROUP_MIN: f32 = 160.0;
/// Pointer drag distance threshold in pixels before initiating tab/pane drag (`4px`).
pub const DRAG_START_PX: f32 = 4.0;
/// Maximum embedded browser tabs inside the `Browser` side pane (`25`).
pub const SIDE_BROWSER_MAX_TABS: usize = INPUT_LIMITS.browser_tabs;
/// Maximum ephemeral turns inside the `Question` side pane (`20`).
pub const SIDE_QUESTION_MAX_TURNS: usize = INPUT_LIMITS.side_question_turns;
/// Maximum answer length for an ephemeral side question (`32_000`).
pub const SIDE_QUESTION_MAX_ANSWER: usize = INPUT_LIMITS.side_question_answer;
/// OpenBot right side-panel header height in logical pixels (`38px`).
pub const OPENBOT_SIDE_PANEL_HEADER_HEIGHT: f32 = 38.0;

/// Context-aware target kind for the 4th OpenBot launcher button & `Settings` pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SidePanelSettingsTarget {
    #[default]
    Assistant,
    Channel,
    Contact,
}

impl SidePanelSettingsTarget {
    pub const fn launcher_label(self, is_zh: bool) -> &'static str {
        match (self, is_zh) {
            (Self::Assistant, true) => "打开 助手设置",
            (Self::Assistant, false) => "Open Agent settings",
            (Self::Channel, true) => "打开 群聊设置",
            (Self::Channel, false) => "Open Channel settings",
            (Self::Contact, true) => "打开 联系人资料",
            (Self::Contact, false) => "Open Contact profile",
        }
    }

    pub const fn tab_label(self, is_zh: bool) -> &'static str {
        match (self, is_zh) {
            (Self::Assistant, true) => "助手设置",
            (Self::Assistant, false) => "Agent settings",
            (Self::Channel, true) => "群聊设置",
            (Self::Channel, false) => "Channel settings",
            (Self::Contact, true) => "联系人资料",
            (Self::Contact, false) => "Contact",
        }
    }
}

/// Canonical 4-button OpenBot `SidePanelLauncher` pane list (`image_2.png` 1:1).
pub const LAUNCHER_PRIMARY_PANES: [SidePanelPaneKind; 4] = [
    SidePanelPaneKind::Browser,
    SidePanelPaneKind::Files,
    SidePanelPaneKind::Threads,
    SidePanelPaneKind::Settings,
];

/// All dockable OpenBot right side-panel panes (`SidePanel.tsx` + Editorial `Feed` + `MiniApps` + `Plugins` + `Tasks` + `Review`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SidePanelPaneKind {
    Feed,
    Browser,
    MiniApps,
    Plugins,
    Files,
    Threads,
    Settings,
    Question,
    Subagent,
    Tasks,
    Review,
}

impl SidePanelPaneKind {
    pub const ALL: [Self; 11] = [
        Self::Feed,
        Self::Browser,
        Self::MiniApps,
        Self::Plugins,
        Self::Files,
        Self::Threads,
        Self::Settings,
        Self::Question,
        Self::Subagent,
        Self::Tasks,
        Self::Review,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Feed => "feed",
            Self::Browser => "browser",
            Self::MiniApps => "miniapps",
            Self::Plugins => "plugins",
            Self::Files => "files",
            Self::Threads => "threads",
            Self::Settings => "settings",
            Self::Question => "question",
            Self::Subagent => "subagent",
            Self::Tasks => "tasks",
            Self::Review => "review",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Feed => "Feed",
            Self::Browser => "Browser",
            Self::MiniApps => "Mini Apps",
            Self::Plugins => "Plugins",
            Self::Files => "Files",
            Self::Threads => "Threads",
            Self::Settings => "Settings",
            Self::Question => "Question",
            Self::Subagent => "Subagent",
            Self::Tasks => "Tasks",
            Self::Review => "Review / Changes",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "feed" | "moments" | "editorial" | "community" | "动态" | "信息流" | "社区" => {
                Some(Self::Feed)
            }
            "browser" => Some(Self::Browser),
            "miniapps" | "miniapp" | "mini_apps" | "mini-apps" | "小程序" => Some(Self::MiniApps),
            "plugins" | "plugin" | "fapp" | ".fapp" | "offline_plugins" | "插件" | "离线插件"
            | "打开插件" => Some(Self::Plugins),
            "files" => Some(Self::Files),
            "threads" => Some(Self::Threads),
            "settings" => Some(Self::Settings),
            "question" => Some(Self::Question),
            "subagent" => Some(Self::Subagent),
            "tasks" => Some(Self::Tasks),
            "review" | "changes" | "diff" => Some(Self::Review),
            _ => None,
        }
    }

    pub const fn icon(self) -> IconName {
        match self {
            Self::Feed => IconName::CommunityGlobe,
            Self::Browser => IconName::ComputerDesktop,
            Self::MiniApps => IconName::HubAppStore,
            Self::Plugins => IconName::MarketplacePlug,
            Self::Files => IconName::FileDoc,
            Self::Threads => IconName::Reply,
            Self::Settings => IconName::SettingsGear,
            Self::Question => IconName::Search,
            Self::Subagent => IconName::BotRobot,
            Self::Tasks => IconName::TerminalMcp,
            Self::Review => IconName::Edit,
        }
    }

    pub const fn launcher_label(
        self,
        target: SidePanelSettingsTarget,
        is_zh: bool,
    ) -> &'static str {
        match (self, is_zh) {
            (Self::Feed, true) => "打开 动态",
            (Self::Feed, false) => "Open Feed",
            (Self::Browser, true) => "打开 浏览器",
            (Self::Browser, false) => "Open Browser",
            (Self::MiniApps, true) => "打开 小程序",
            (Self::MiniApps, false) => "Open Mini Apps",
            (Self::Plugins, true) => "打开 插件",
            (Self::Plugins, false) => "Open Plugins",
            (Self::Files, true) => "打开 文件",
            (Self::Files, false) => "Open Files",
            (Self::Threads, true) => "打开 话题",
            (Self::Threads, false) => "Open Threads",
            (Self::Settings, _) => target.launcher_label(is_zh),
            (Self::Question, true) => "打开 旁问",
            (Self::Question, false) => "Open Side question",
            (Self::Subagent, true) => "打开 子助手",
            (Self::Subagent, false) => "Open Subagent",
            (Self::Tasks, true) => "打开 后台任务",
            (Self::Tasks, false) => "Open Tasks",
            (Self::Review, true) => "打开 变更审阅",
            (Self::Review, false) => "Open Review / Changes",
        }
    }

    pub const fn localized_tab_label(
        self,
        target: SidePanelSettingsTarget,
        is_zh: bool,
    ) -> &'static str {
        match (self, is_zh) {
            (Self::Feed, true) => "动态",
            (Self::Feed, false) => "Feed",
            (Self::Browser, true) => "浏览器",
            (Self::Browser, false) => "Browser",
            (Self::MiniApps, true) => "小程序",
            (Self::MiniApps, false) => "Mini Apps",
            (Self::Plugins, true) => "插件",
            (Self::Plugins, false) => "Plugins",
            (Self::Files, true) => "文件",
            (Self::Files, false) => "Files",
            (Self::Threads, true) => "话题",
            (Self::Threads, false) => "Threads",
            (Self::Settings, _) => target.tab_label(is_zh),
            (Self::Question, true) => "旁问",
            (Self::Question, false) => "Side question",
            (Self::Subagent, true) => "子助手",
            (Self::Subagent, false) => "Subagent",
            (Self::Tasks, true) => "后台任务",
            (Self::Tasks, false) => "Tasks",
            (Self::Review, true) => "变更审阅",
            (Self::Review, false) => "Review / Changes",
        }
    }
}


/// Strictly validates vertical split count (`<= 2`), lower split height (`>= 120px`),
/// and split share ratio (`0.0 < split_share < 1.0`).
pub fn validate_split_config(
    splits: &[SidePanelPaneKind],
    split_share: f64,
    split_height_px: Option<u32>,
) -> Result<(), String> {
    if splits.len() > MAX_SIDE_SPLITS {
        return Err(format!(
            "Side panel vertical split count {} exceeds maximum limit of {} splits.",
            splits.len(),
            MAX_SIDE_SPLITS
        ));
    }
    if let Some(height_px) = split_height_px
        && (height_px as f32) < SIDE_SPLIT_MIN
    {
        return Err(format!(
            "Side panel split height {}px is below minimum bounds of {}px.",
            height_px, SIDE_SPLIT_MIN as u32
        ));
    }
    if !split_share.is_finite() || split_share <= 0.0 || split_share >= 1.0 {
        return Err(format!(
            "Side panel split_share ({split_share}) is out of range: ratio must lie strictly within bounds (0.0, 1.0)."
        ));
    }
    Ok(())
}

/// Embedded browser tab inside the `Browser` side pane (`<= 25` tabs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideBrowserTab {
    pub id: String,
    pub title: String,
    pub url: String,
    pub group_label: Option<String>,
    pub loading: bool,
}

/// Summary banner shown at the top of the right-side Browser pane for a pending domain approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideBrowserDomainApprovalBanner {
    pub approval_id: String,
    pub origin: String,
    pub host: String,
    #[serde(default)]
    pub is_loopback: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_warning: Option<String>,
    #[serde(default)]
    pub armed_unlocked: bool,
}

/// Multi-tab browser state (`BrowserAddressRow`, `BrowserProfileSelect`, detach).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideBrowserPaneState {
    pub tabs: Vec<SideBrowserTab>,
    pub active_tab_id: Option<String>,
    pub address_input: String,
    pub profile_name: String,
    pub available_profiles: Vec<String>,
    pub detached: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_domain_approval: Option<SideBrowserDomainApprovalBanner>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_takeover_reason: Option<bot_browser::TakeoverReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_step_summary: Option<String>,
}

impl Default for SideBrowserPaneState {
    fn default() -> Self {
        let initial = SideBrowserTab {
            id: "tab-1".to_string(),
            title: "Fabushi Browser".to_string(),
            url: "https://fabushi.local".to_string(),
            group_label: None,
            loading: false,
        };
        Self {
            active_tab_id: Some(initial.id.clone()),
            address_input: initial.url.clone(),
            tabs: vec![initial],
            profile_name: "Default".to_string(),
            available_profiles: vec!["Default".to_string(), "Work".to_string()],
            detached: false,
            pending_domain_approval: None,
            active_takeover_reason: None,
            subagent_step_summary: None,
        }
    }
}

impl SideBrowserPaneState {
    pub fn open_tab(&mut self, tab: SideBrowserTab) -> Result<(), String> {
        if self.tabs.len() >= SIDE_BROWSER_MAX_TABS {
            return Err(format!(
                "Browser tab count exceeds maximum limit of {SIDE_BROWSER_MAX_TABS} tabs."
            ));
        }
        self.active_tab_id = Some(tab.id.clone());
        self.address_input = tab.url.clone();
        self.tabs.push(tab);
        Ok(())
    }

    pub fn close_tab(&mut self, tab_id: &str) -> bool {
        let before = self.tabs.len();
        self.tabs.retain(|t| t.id != tab_id);
        if self.tabs.len() == before {
            return false;
        }
        if self.active_tab_id.as_deref() == Some(tab_id) {
            self.active_tab_id = self.tabs.last().map(|t| t.id.clone());
            self.address_input = self.tabs.last().map(|t| t.url.clone()).unwrap_or_default();
        }
        true
    }
}

/// Preview renderer mode for an open file tab inside the `Files` side pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SideFilePreviewKind {
    Code,
    Markdown,
    Spreadsheet,
    Document,
    Media,
    Folder,
}

/// Open file preview tab inside the `Files` side pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideFileTab {
    pub id: String,
    pub name: String,
    pub path: String,
    pub kind: SideFilePreviewKind,
    pub preview_lines: Vec<String>,
}

/// Multi-tab file preview state for the `Files` side pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideFilesPaneState {
    pub tabs: Vec<SideFileTab>,
    pub active_tab_id: Option<String>,
    pub current_folder: String,
}

impl Default for SideFilesPaneState {
    fn default() -> Self {
        let initial = SideFileTab {
            id: "file-readme".to_string(),
            name: "README.md".to_string(),
            path: "workspace/README.md".to_string(),
            kind: SideFilePreviewKind::Markdown,
            preview_lines: vec![
                "# Workspace Overview".to_string(),
                "Preview code, Markdown, XLSX/CSV, DOCX, and media tabs.".to_string(),
            ],
        };
        Self {
            active_tab_id: Some(initial.id.clone()),
            tabs: vec![initial],
            current_folder: "workspace".to_string(),
        }
    }
}

/// Side-thread summary entry displayed in the `Threads` pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideThreadItem {
    pub id: String,
    pub title: String,
    pub preview: String,
    pub message_count: usize,
    pub unread: bool,
}

/// Draggable side-threads list state for the `Threads` pane.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideThreadsPaneState {
    pub threads: Vec<SideThreadItem>,
    pub active_thread_id: Option<String>,
}

/// Inspector summary for the `Settings` pane (`AgentSettingsPanel` / `ChannelSettingsPane`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideSettingsPaneState {
    pub target_name: String,
    pub is_channel: bool,
    pub active_section: String,
    pub read_only: bool,
    pub isolated_context: bool,
}

impl Default for SideSettingsPaneState {
    fn default() -> Self {
        Self {
            target_name: "Agent Settings".to_string(),
            is_channel: false,
            active_section: "General".to_string(),
            read_only: false,
            isolated_context: false,
        }
    }
}

/// Single ephemeral Q&A turn in the `Question` side pane (`<= 20` turns, read-only tangent).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideQuestionTurn {
    pub question: String,
    pub answer: String,
}

/// Ephemeral `<= 20`-turn tangent state for the `Question` side pane.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideQuestionPaneState {
    pub turns: Vec<SideQuestionTurn>,
    pub draft_question: String,
}

impl SideQuestionPaneState {
    pub fn append_turn(
        &mut self,
        question: impl Into<String>,
        answer: impl Into<String>,
    ) -> Result<(), String> {
        if self.turns.len() >= SIDE_QUESTION_MAX_TURNS {
            return Err(format!(
                "Side question thread reached maximum limit of {SIDE_QUESTION_MAX_TURNS} turns."
            ));
        }
        let q = question.into();
        let a = answer.into();
        if q.trim().is_empty() {
            return Err("Side question cannot be blank.".to_string());
        }
        if a.chars().count() > SIDE_QUESTION_MAX_ANSWER {
            return Err(format!(
                "Side question answer exceeds maximum limit of {SIDE_QUESTION_MAX_ANSWER} characters."
            ));
        }
        self.turns.push(SideQuestionTurn {
            question: q,
            answer: a,
        });
        self.draft_question.clear();
        Ok(())
    }
}

/// Execution step row inside the `Subagent` inspector pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideSubagentStep {
    pub label: String,
    pub status: String,
    pub elapsed_ms: u64,
}

/// Live subagent step-by-step inspector state for the `Subagent` pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideSubagentPaneState {
    pub subagent_id: String,
    pub title: String,
    pub status: String,
    pub elapsed_sec: u64,
    pub steps: Vec<SideSubagentStep>,
}

impl Default for SideSubagentPaneState {
    fn default() -> Self {
        Self {
            subagent_id: "subagent-research".to_string(),
            title: "Subagent Inspector".to_string(),
            status: "idle".to_string(),
            elapsed_sec: 0,
            steps: Vec::new(),
        }
    }
}

/// Complete state for the vertically-splittable right `SidePanel` (`openbot:side-split-layout`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SidePanelState {
    pub open: bool,
    pub width_px: f32,
    pub active_splits: Vec<SidePanelPaneKind>,
    pub lower_share: f64,
    pub maximized: bool,
    pub browser: SideBrowserPaneState,
    pub files: SideFilesPaneState,
    pub threads: SideThreadsPaneState,
    pub settings: SideSettingsPaneState,
    pub question: SideQuestionPaneState,
    pub subagent: SideSubagentPaneState,
    #[serde(default)]
    pub review: super::diff_panel::DiffPanelState,
}

impl Default for SidePanelState {
    fn default() -> Self {
        Self {
            open: true,
            width_px: SETTINGS_PANEL_DEFAULT,
            active_splits: vec![SidePanelPaneKind::Browser],
            lower_share: 0.5,
            maximized: false,
            browser: SideBrowserPaneState::default(),
            files: SideFilesPaneState::default(),
            threads: SideThreadsPaneState::default(),
            settings: SideSettingsPaneState::default(),
            question: SideQuestionPaneState::default(),
            subagent: SideSubagentPaneState::default(),
            review: super::diff_panel::DiffPanelState::default(),
        }
    }
}

impl SidePanelState {
    pub fn new(active_splits: Vec<SidePanelPaneKind>) -> Result<Self, String> {
        validate_split_config(&active_splits, 0.5, None)?;
        Ok(Self {
            open: !active_splits.is_empty(),
            active_splits,
            ..Self::default()
        })
    }


    pub fn active_split_ids(&self) -> Vec<&'static str> {
        self.active_splits.iter().map(|p| p.as_str()).collect()
    }


    /// Opens or focuses `pane` in the upper main group.
    pub fn open_pane(&mut self, pane: SidePanelPaneKind) {
        self.open = true;
        if self.active_splits.is_empty() {
            self.active_splits.push(pane);
        } else if !self.active_splits.contains(&pane) {
            self.active_splits[0] = pane;
        }
    }

    /// Splits `pane` into the lower vertical group (`<= MAX_SIDE_SPLITS = 2`).
    pub fn split_down(&mut self, pane: SidePanelPaneKind) -> Result<(), String> {
        self.open = true;
        if let Some(pos) = self.active_splits.iter().position(|&p| p == pane) {
            if self.active_splits.len() == 2 && pos == 0 {
                self.active_splits.swap(0, 1);
            }
            return Ok(());
        }
        let mut next = self.active_splits.clone();
        next.push(pane);
        validate_split_config(&next, self.lower_share, None)?;
        self.active_splits = next;
        Ok(())
    }

    /// Moves `pane` up into the primary (upper) split slot.
    pub fn move_up(&mut self, pane: SidePanelPaneKind) -> bool {
        if let Some(pos) = self.active_splits.iter().position(|&p| p == pane)
            && pos > 0
        {
            self.active_splits.swap(pos - 1, pos);
            return true;
        }
        false
    }

    /// Moves `pane` down into the secondary (lower) split slot.
    pub fn move_down(&mut self, pane: SidePanelPaneKind) -> bool {
        if let Some(pos) = self.active_splits.iter().position(|&p| p == pane)
            && pos + 1 < self.active_splits.len()
        {
            self.active_splits.swap(pos, pos + 1);
            return true;
        }
        false
    }




    /// Toggles maximized mode and returns the new maximized state.
    pub fn toggle_maximize(&mut self) -> bool {
        self.maximized = !self.maximized;
        self.maximized
    }



}
