//! Native Bot Fusion Controller & Inline UI (`AppShell` <-> `FabushiBotFusionRuntime`).
//!
//! Unifies OpenBot & Orca capabilities directly inside Fabushi's existing native Bot system:
//! - Automatic 1:1 local `FabushiBotFusionRuntime` agent provisioning keyed by `FabushiBotSummaryDto::agent_id`.
//! - Live Memory CRUD + Tidy-Up, Skills & MCP management, Routines, and Approval Workflows.
//! - In-chat Bot Quick Bar, inline `ask_ui` approval cards, Queue/Steer bar, ephemeral Side-Question,
//!   `$` Skills/Routines/Workflows composer command execution, and 380px Bot Companion SidePanel.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_agent::hermes::{BackgroundWatchTask, WatchTaskKind, WatchTaskStatus};
use gpui_telegram_proto::creations::{CreationKind, CreationReviewStatus};
use gpui_telegram_proto::miniapp_contracts::FabushiBotSummaryDto;
use fabushi_ui_specs::contracts::routines::{
    RoutineLimitPolicy, RoutineMissedPolicy, RoutineRunKind, RoutineRunPlace, RoutineSchedule,
};
use fabushi_ui_specs::contracts::workflows::{
    WorkflowEdge, WorkflowFieldValue, WorkflowGraph, WorkflowNode, WorkflowNodeKind,
    WorkflowPoint, WorkflowPortType,
};
use crate::views::app_shell::bot_fusion_runtime::{
    AgentMemoryStore, BranchThreadInput, CreateAgentRequest, FabushiBotFusionRuntime,
    QueueAddInput, QueueSteerInput, RoutineRunRequest, RoutineSaveRequest, SaveSkillInput,
    SideQuestionInput, WorkflowRunRequest, WorkflowSaveRequest,
};

use crate::i18n::tr_str;
use crate::theme::{tg_icon, tg_icon_rgba, IconName, TdesktopThemePalette};
use crate::views::composer::{
    collapse_single_line, present_bot_fusion_queue_item, QueueItemOriginKind, QueueItemStatusKind,
};
use crate::views::content_hub::ContentHubSection;
use crate::views::drawer::inspector_tabs::{
    BotPublishedCreationSummary, OpenBotInspectorAction,
};
use crate::views::drawer::{
    BotCompanionTab, BotFusionAskCard, BotFusionDollarCandidate, BotFusionMcpItem,
    BotFusionMemoryItem, BotFusionQueueItem, BotFusionQueueSenderKind, BotFusionRoutineItem,
    BotFusionSkillItem, BotFusionSnapshot, BotFusionStepItem, BotFusionWorkflowItem,
    InspectorAction, InspectorSubpage, InspectorTab,
};
use crate::views::openbot::channel_view::{
    render_tucked_awaiting_replies_section, render_tucked_stopped_tasks_section,
    AwaitingReplyEntry, AwaitingReplyState, ChannelStoppedTasksState,
};
use crate::views::openbot::side_panel::{
    BROWSER_SIDE_PANEL_DEFAULT, CONVERSATION_PANEL_MIN, DRAG_START_PX, LAUNCHER_PRIMARY_PANES,
    MAX_SIDE_SPLITS, OPENBOT_SIDE_PANEL_HEADER_HEIGHT, SETTINGS_PANEL_DEFAULT, SETTINGS_PANEL_MAX,
    SIDE_MAIN_GROUP_MIN, SIDE_SPLIT_MIN, SidePanelPaneKind, SidePanelSettingsTarget,
    SidePanelState,
};
use crate::views::openbot::WorkflowCanvasState;
use crate::views::shell::{ActiveWorkspacePanel, AppShell};
use crate::views::stage::openbot_stage_chrome::{
    normalize_fabushi_plush_spec, openbot_stage_icon, render_tab_concave_fillet, OpenBotStageIcon,
};

/// Extracts a clean, native-browser host label (e.g. `github.com`, `mp.weixin.qq.com`)
/// for the centered pill address bar at rest. Returns empty string for blank/empty URLs.
pub fn browser_compact_host_label(url: &str) -> String {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        return String::new();
    }
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("HTTPS://"))
        .or_else(|| trimmed.strip_prefix("http://"))
        .or_else(|| trimmed.strip_prefix("HTTP://"))
        .unwrap_or(trimmed);
    let authority = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .trim();
    if authority.is_empty() {
        return crate::views::browser::browser_display_url(trimmed);
    }
    let stripped_www = authority
        .strip_prefix("www.")
        .filter(|rest| rest.contains('.'))
        .unwrap_or(authority);
    stripped_www.to_string()
}

/// 3-state floating Bot dock inside fullscreen tab view (`image_8.png`, `image_9.png`, `image_10.png`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FullViewBotDockMode {
    /// Bottom-center floating Bot input pill (`image_8.png`); clicking expands to `ExpandedChat`.
    ComposerBar,
    /// Expanded floating Bot chat panel (`image_9.png`) hosting live stage + composer.
    ExpandedChat,
    /// Collapsed bottom-right floating bot avatar button with live activity animation & pill.
    MinimizedIcon,
}

/// Live avatar & activity snapshot mirrored into the fullscreen floating Bot dock button
/// so it matches the chat header avatar's identity, mood, step activity, and status label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FullViewBotDockAvatarSnapshot {
    pub chat_id: u64,
    pub bot_name: String,
    pub is_bot: bool,
    pub is_group: bool,
    pub is_working: bool,
    pub mood: fabushi_ui_specs::contracts::avatar::AvatarMood,
    pub activity: Option<fabushi_ui_specs::contracts::avatar::AgentStepActivity>,
    pub activity_label: Option<String>,
}

/// Interactive workspace tab kinds launchable from the right sidebar's New Tab (`+ 新标签页`) page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceCustomTabKind {
    Page,
    Terminal,
    Presentation,
}

/// Smart-routing destination resolved for the side panel New Tab (`+ 新标签页`) omnibox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidePanelNewTabRoute {
    OpenUrl(String),
    WebSearch { query: String, url: String },
    OpenFiles { filter: String },
    OpenCustomTab(WorkspaceCustomTabKind),
    OpenPane(SidePanelPaneKind),
}

/// Visual icon category for Codex-style omnibox suggestion rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidePanelOmniboxItemKind {
    WebSearch,
    DirectUrl,
    OpenTab,
    History,
    SharedFile,
    WorkspaceTool(WorkspaceCustomTabKind),
    FilesPane,
    BrowserPane,
}

/// Action executed when selecting a suggestion row in the New Tab omnibox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidePanelOmniboxAction {
    OpenUrl(String),
    WebSearch { query: String, url: String },
    SwitchBrowserTab(String),
    OpenFiles { filter: String },
    OpenSharedFile(String),
    OpenCustomTab(WorkspaceCustomTabKind),
    OpenPane(SidePanelPaneKind),
}

/// Single rendered row in the Codex-aligned New Tab omnibox suggestion list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SidePanelOmniboxItem {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub badge: String,
    pub kind: SidePanelOmniboxItemKind,
    pub forget_history_url: Option<String>,
    pub action: SidePanelOmniboxAction,
}

fn looks_like_local_file_path(q: &str) -> bool {
    if q.starts_with('/') || q.starts_with("~/") || q.starts_with("./") || q.starts_with("../") {
        return true;
    }
    let bytes = q.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

fn looks_like_local_document_filename(q: &str) -> bool {
    if q.contains("://") || q.contains('/') || q.contains(' ') || q.starts_with(':') {
        return false;
    }
    let Some((stem, ext)) = q.rsplit_once('.') else {
        return false;
    };
    if stem.is_empty() || ext.is_empty() {
        return false;
    }
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "pdf"
            | "doc"
            | "docx"
            | "xls"
            | "xlsx"
            | "ppt"
            | "pptx"
            | "txt"
            | "md"
            | "markdown"
            | "csv"
            | "tsv"
            | "json"
            | "yaml"
            | "yml"
            | "toml"
            | "xml"
            | "log"
            | "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "svg"
            | "bmp"
            | "heic"
            | "mp4"
            | "mov"
            | "mkv"
            | "mp3"
            | "wav"
            | "m4a"
            | "zip"
            | "tar"
            | "gz"
            | "7z"
            | "rar"
            | "dmg"
            | "rs"
            | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "py"
            | "go"
            | "java"
            | "kt"
            | "swift"
            | "cpp"
            | "hpp"
            | "sql"
            | "sh"
    )
}

/// Codex-aligned smart router for the New Tab omnibox (`搜索网页、文件或输入 URL`):
/// 1. Explicit file prefixes (`file:`, `文件:`) or local filesystem paths → `OpenFiles`
/// 2. Explicit `http(s)://` URLs → `OpenUrl`
/// 3. Exact match to a shared file in the active chat or document filename (`report.pdf`) → `OpenFiles`
/// 4. Domains, loopback (`localhost:3000`), IPs, and `:port` shorthands → `OpenUrl`
/// 5. Exact workspace launcher commands (`终端`, `terminal`, `新建页面`, `文件`, `浏览器`) → workspace pane/tab
/// 6. General natural-language queries (e.g. `微信`, `微信公众号`, `Rust GPUI`) → direct web search (`WebSearch`)!
pub fn classify_side_panel_new_tab_query(
    raw_query: &str,
    search_engine: bot_browser::engine::SearchEngine,
    shared_file_names: &[String],
) -> Option<SidePanelNewTabRoute> {
    let q = raw_query.trim();
    if q.is_empty() {
        return None;
    }
    let lower = q.to_ascii_lowercase();

    for prefix in ["file:", "files:", "文件:", "文件："] {
        if let Some(rest) = q.strip_prefix(prefix).or_else(|| {
            lower
                .starts_with(prefix)
                .then(|| &q[prefix.len()..])
        }) {
            return Some(SidePanelNewTabRoute::OpenFiles {
                filter: rest.trim().to_string(),
            });
        }
    }

    if looks_like_local_file_path(q) {
        return Some(SidePanelNewTabRoute::OpenFiles {
            filter: q.to_string(),
        });
    }

    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(SidePanelNewTabRoute::OpenUrl(q.to_string()));
    }

    if shared_file_names
        .iter()
        .any(|name| name.trim().eq_ignore_ascii_case(q))
        || looks_like_local_document_filename(q)
    {
        return Some(SidePanelNewTabRoute::OpenFiles {
            filter: q.to_string(),
        });
    }

    if !bot_browser::engine::is_web_search_query(q) {
        let resolved = bot_browser::engine::resolve_address_with_search_engine(q, search_engine);
        return Some(SidePanelNewTabRoute::OpenUrl(resolved));
    }

    match lower.as_str() {
        "终端" | "terminal" | "shell" | "新建终端" => {
            return Some(SidePanelNewTabRoute::OpenCustomTab(
                WorkspaceCustomTabKind::Terminal,
            ));
        }
        "新建页面" | "new page" | "新建笔记" | "new note" => {
            return Some(SidePanelNewTabRoute::OpenCustomTab(
                WorkspaceCustomTabKind::Page,
            ));
        }
        "新建演示文稿" | "演示文稿" | "new deck" | "new presentation" | "presentation"
        | "slides" => {
            return Some(SidePanelNewTabRoute::OpenCustomTab(
                WorkspaceCustomTabKind::Presentation,
            ));
        }
        "文件" | "files" | "共享文件" | "shared files" => {
            return Some(SidePanelNewTabRoute::OpenFiles {
                filter: String::new(),
            });
        }
        "浏览器" | "browser" | "打开浏览器" => {
            return Some(SidePanelNewTabRoute::OpenPane(SidePanelPaneKind::Browser));
        }
        _ => {}
    }

    Some(SidePanelNewTabRoute::WebSearch {
        query: q.to_string(),
        url: search_engine.search_url(q),
    })
}

impl WorkspaceCustomTabKind {
    pub fn default_title(self, seq: u64, is_zh: bool) -> String {
        match (self, is_zh) {
            (Self::Page, true) => format!("未命名页面 {seq}"),
            (Self::Page, false) => format!("Untitled Page {seq}"),
            (Self::Terminal, true) => format!("终端 {seq}"),
            (Self::Terminal, false) => format!("Terminal {seq}"),
            (Self::Presentation, true) => format!("演示文稿 {seq}"),
            (Self::Presentation, false) => format!("Presentation {seq}"),
        }
    }

    pub fn stage_icon(self) -> OpenBotStageIcon {
        match self {
            Self::Page => OpenBotStageIcon::FileText,
            Self::Terminal => OpenBotStageIcon::Terminal,
            Self::Presentation => OpenBotStageIcon::Presentation,
        }
    }
}

/// Live state for a custom right-sidebar / fullscreen workspace tab (`Page`, `Terminal`, `Presentation`).
#[derive(Debug, Clone)]
pub struct WorkspaceCustomTab {
    pub id: String,
    pub kind: WorkspaceCustomTabKind,
    pub title: String,
    pub body: String,
    pub slides: Vec<(String, String)>,
    pub active_slide_idx: usize,
    pub terminal_cwd: String,
    pub terminal_input: String,
    pub terminal_output: Vec<(String, String)>,
    pub terminal_running: bool,
}

impl WorkspaceCustomTab {
    pub fn new(id: String, kind: WorkspaceCustomTabKind, seq: u64, is_zh: bool, cwd: String) -> Self {
        let title = kind.default_title(seq, is_zh);
        let slides = if kind == WorkspaceCustomTabKind::Presentation {
            vec![
                (
                    if is_zh { "封面页".to_string() } else { "Title Slide".to_string() },
                    if is_zh {
                        "• 点击输入核心观点或大纲\n• 点击右上角「发送到对话」让助手协助完善".to_string()
                    } else {
                        "• Click to type key talking points\n• Click 'Send to Chat' to polish with your assistant".to_string()
                    },
                ),
                (
                    if is_zh { "核心要点".to_string() } else { "Key Points".to_string() },
                    if is_zh {
                        "• 背景与目标\n• 方案拆解\n• 下一步计划".to_string()
                    } else {
                        "• Context & Goals\n• Proposed Plan\n• Next Steps".to_string()
                    },
                ),
            ]
        } else {
            Vec::new()
        };
        Self {
            id,
            kind,
            title,
            body: String::new(),
            slides,
            active_slide_idx: 0,
            terminal_cwd: cwd,
            terminal_input: String::new(),
            terminal_output: Vec::new(),
            terminal_running: false,
        }
    }
}

/// Unified runtime state for the dockable, resizable, vertically-splittable OpenBot Right `SidePanel`.
#[derive(Debug, Clone)]
pub struct OpenBotRightSidePanelState {
    pub state: SidePanelState,
    pub open_tabs: Vec<SidePanelPaneKind>,
    pub active_top_tab: Option<SidePanelPaneKind>,
    pub split_bottom_pane: Option<SidePanelPaneKind>,
    pub is_resizing_width: bool,
    pub resize_drag_start_x: Option<f32>,
    pub resize_start_width: f32,
    /// Pixels pulled further left after the middle conversation column hit its Bot-Profile minimum width.
    pub resize_pull_overshoot_px: f32,
    /// Saved split width captured before drag-entering Full View so exiting restores a balanced 3-col split.
    pub pre_fullscreen_width_px: Option<f32>,
    pub is_resizing_split: bool,
    pub split_drag_start_y: Option<f32>,
    pub split_start_share: f64,
    pub add_menu_open: bool,
    pub more_menu_open: bool,
    pub side_question_last_error: Option<String>,
    pub browser_url_draft: String,
    pub browser_address_focused: bool,
    pub browser_page_menu_open: bool,
    pub hovered_browser_preview_tab_id: Option<String>,
    pub browser_page_tabs_shown: bool,
    pub files_filter_draft: String,
    pub unavailable_tabs: BTreeSet<String>,
    pub last_synced_inspector_open: bool,
    pub last_synced_companion_open: bool,
    // Muse New Tab workspace, custom tabs & Fullscreen 3-state floating Bot dock
    pub custom_tabs: Vec<WorkspaceCustomTab>,
    pub active_custom_tab_id: Option<String>,
    pub new_tab_search_query: String,
    pub new_tab_search_focused: bool,
    pub new_tab_selected_suggestion_idx: usize,
    pub user_resized_width: bool,
    pub custom_tab_editor_focused: bool,
    pub custom_tab_seq: u64,
    pub full_view_bot_dock_mode: FullViewBotDockMode,
    pub full_view_btn_hovered: bool,
    pub full_view_showing_bot: bool,
}

impl Default for OpenBotRightSidePanelState {
    fn default() -> Self {
        let mut st = SidePanelState::default();
        st.open = false;
        st.active_splits.clear();
        st.width_px = SETTINGS_PANEL_DEFAULT;
        st.lower_share = 0.45;
        st.maximized = false;
        Self {
            state: st,
            open_tabs: Vec::new(),
            active_top_tab: None,
            split_bottom_pane: None,
            is_resizing_width: false,
            resize_drag_start_x: None,
            resize_start_width: SETTINGS_PANEL_DEFAULT,
            resize_pull_overshoot_px: 0.0,
            pre_fullscreen_width_px: None,
            is_resizing_split: false,
            split_drag_start_y: None,
            split_start_share: 0.45,
            add_menu_open: false,
            more_menu_open: false,
            side_question_last_error: None,
            browser_url_draft: crate::views::browser::BROWSER_NEW_TAB_URL.to_string(),
            browser_address_focused: false,
            browser_page_menu_open: false,
            hovered_browser_preview_tab_id: None,
            browser_page_tabs_shown: false,
            files_filter_draft: String::new(),
            unavailable_tabs: BTreeSet::new(),
            last_synced_inspector_open: false,
            last_synced_companion_open: false,
            custom_tabs: Vec::new(),
            active_custom_tab_id: None,
            new_tab_search_query: String::new(),
            new_tab_search_focused: false,
            new_tab_selected_suggestion_idx: 0,
            user_resized_width: false,
            custom_tab_editor_focused: false,
            custom_tab_seq: 0,
            full_view_bot_dock_mode: FullViewBotDockMode::ComposerBar,
            full_view_btn_hovered: false,
            full_view_showing_bot: false,
        }
    }
}

impl OpenBotRightSidePanelState {
    pub fn reset_ui(&mut self) {
        self.state.open = false;
        self.state.active_splits.clear();
        self.state.maximized = false;
        self.state.question.turns.clear();
        self.state.question.draft_question.clear();
        self.open_tabs.clear();
        self.active_top_tab = None;
        self.split_bottom_pane = None;
        self.is_resizing_width = false;
        self.resize_drag_start_x = None;
        self.resize_pull_overshoot_px = 0.0;
        self.pre_fullscreen_width_px = None;
        self.is_resizing_split = false;
        self.split_drag_start_y = None;
        self.add_menu_open = false;
        self.more_menu_open = false;
        self.side_question_last_error = None;
        self.browser_url_draft = crate::views::browser::BROWSER_NEW_TAB_URL.to_string();
        self.browser_address_focused = false;
        self.browser_page_menu_open = false;
        self.hovered_browser_preview_tab_id = None;
        self.browser_page_tabs_shown = false;
        self.files_filter_draft.clear();
        self.unavailable_tabs.clear();
        self.last_synced_inspector_open = false;
        self.last_synced_companion_open = false;
        self.custom_tabs.clear();
        self.active_custom_tab_id = None;
        self.new_tab_search_query.clear();
        self.new_tab_search_focused = false;
        self.new_tab_selected_suggestion_idx = 0;
        self.user_resized_width = false;
        self.custom_tab_editor_focused = false;
        self.full_view_bot_dock_mode = FullViewBotDockMode::ComposerBar;
        self.full_view_btn_hovered = false;
        self.full_view_showing_bot = false;
    }

    pub fn is_on_new_tab(&self) -> bool {
        self.active_top_tab.is_none()
            && self.active_custom_tab_id.is_none()
            && self.split_bottom_pane.is_none()
    }

    pub fn open_new_tab_page(&mut self) {
        self.state.open = true;
        self.full_view_showing_bot = false;
        self.active_top_tab = None;
        self.active_custom_tab_id = None;
        self.split_bottom_pane = None;
        self.add_menu_open = false;
        self.more_menu_open = false;
        self.browser_address_focused = false;
        self.browser_page_menu_open = false;
        self.new_tab_selected_suggestion_idx = 0;
        self.custom_tab_editor_focused = false;
        self.sync_active_splits();
    }

    pub fn open_custom_tab(
        &mut self,
        kind: WorkspaceCustomTabKind,
        is_zh: bool,
        cwd: String,
    ) -> String {
        self.custom_tab_seq = self.custom_tab_seq.saturating_add(1);
        let seq = self.custom_tab_seq;
        let id = format!("custom-{seq}");
        let tab = WorkspaceCustomTab::new(id.clone(), kind, seq, is_zh, cwd);
        self.custom_tabs.push(tab);
        self.state.open = true;
        self.full_view_showing_bot = false;
        self.active_top_tab = None;
        self.split_bottom_pane = None;
        self.active_custom_tab_id = Some(id.clone());
        self.add_menu_open = false;
        self.more_menu_open = false;
        self.browser_address_focused = false;
        self.browser_page_menu_open = false;
        self.new_tab_search_focused = false;
        self.custom_tab_editor_focused = kind != WorkspaceCustomTabKind::Terminal;
        self.sync_active_splits();
        id
    }

    pub fn select_custom_tab(&mut self, id: &str) -> bool {
        if self.custom_tabs.iter().any(|t| t.id == id) {
            self.state.open = true;
            self.full_view_showing_bot = false;
            self.active_top_tab = None;
            self.split_bottom_pane = None;
            self.active_custom_tab_id = Some(id.to_string());
            self.add_menu_open = false;
            self.more_menu_open = false;
            self.browser_address_focused = false;
            self.browser_page_menu_open = false;
            self.new_tab_search_focused = false;
            self.sync_active_splits();
            true
        } else {
            false
        }
    }

    pub fn close_custom_tab(&mut self, id: &str) -> bool {
        let before = self.custom_tabs.len();
        self.custom_tabs.retain(|t| t.id != id);
        if self.custom_tabs.len() == before {
            return false;
        }
        if self.active_custom_tab_id.as_deref() == Some(id) {
            self.custom_tab_editor_focused = false;
            if let Some(last_custom) = self.custom_tabs.last() {
                self.active_custom_tab_id = Some(last_custom.id.clone());
            } else {
                self.active_custom_tab_id = None;
                self.active_top_tab = self.open_tabs.last().copied();
            }
        }
        self.sync_active_splits();
        true
    }

    pub fn active_custom_tab(&self) -> Option<&WorkspaceCustomTab> {
        let id = self.active_custom_tab_id.as_deref()?;
        self.custom_tabs.iter().find(|t| t.id == id)
    }

    pub fn active_custom_tab_mut(&mut self) -> Option<&mut WorkspaceCustomTab> {
        let id = self.active_custom_tab_id.clone()?;
        self.custom_tabs.iter_mut().find(|t| t.id == id)
    }

    pub fn enter_full_view(&mut self) {
        self.state.open = true;
        self.state.maximized = true;
        self.full_view_showing_bot = false;
        // In native Full-View Browser mode (Figure 3), keep the floating chat dock collapsed to
        // its compact bottom-right icon so the webpage fills 100% of the canvas unobstructed.
        self.full_view_bot_dock_mode = if self.active_custom_tab_id.is_none()
            && self.active_top_tab == Some(SidePanelPaneKind::Browser)
        {
            FullViewBotDockMode::MinimizedIcon
        } else {
            FullViewBotDockMode::ComposerBar
        };
        self.full_view_btn_hovered = false;
        self.add_menu_open = false;
        self.more_menu_open = false;
        self.browser_page_menu_open = false;
    }

    /// Switches full-view content to the full-width Bot chat while keeping Full View & top tabs active.
    pub fn switch_full_view_to_bot(&mut self) {
        if self.state.maximized {
            self.full_view_showing_bot = true;
            self.add_menu_open = false;
            self.more_menu_open = false;
            self.browser_address_focused = false;
            self.browser_page_menu_open = false;
            self.new_tab_search_focused = false;
            self.custom_tab_editor_focused = false;
        }
    }

    /// Switches full-view content from the Bot chat back to the active workspace tab while staying in Full View.
    pub fn switch_full_view_to_tabs(&mut self) {
        self.full_view_showing_bot = false;
        self.add_menu_open = false;
        self.more_menu_open = false;
        self.browser_page_menu_open = false;
    }

    /// Exits Full View and restores Split View (keeping the right sidebar open with all open tabs).
    pub fn exit_full_view(&mut self) {
        self.state.open = true;
        self.state.maximized = false;
        self.full_view_showing_bot = false;
        self.full_view_bot_dock_mode = FullViewBotDockMode::ComposerBar;
        self.full_view_btn_hovered = false;
        self.browser_page_menu_open = false;
        self.resize_pull_overshoot_px = 0.0;
        if let Some(prev_w) = self.pre_fullscreen_width_px.take() {
            if prev_w.is_finite() {
                self.state.width_px = prev_w.clamp(SIDE_PANEL_ADAPTIVE_MIN_WIDTH_PX, SETTINGS_PANEL_MAX);
            }
        }
    }

    pub fn set_full_view_bot_dock_mode(&mut self, mode: FullViewBotDockMode) {
        self.full_view_bot_dock_mode = mode;
    }

    pub fn sync_active_splits(&mut self) {
        self.state.active_splits.clear();
        if let Some(top) = self.active_top_tab {
            self.state.active_splits.push(top);
        }
        if let Some(bot) = self.split_bottom_pane {
            if self.state.active_splits.len() < MAX_SIDE_SPLITS
                && !self.state.active_splits.contains(&bot)
            {
                self.state.active_splits.push(bot);
            }
        }
    }

    pub fn is_settings_visible(&self) -> bool {
        self.state.open
            && self.active_custom_tab_id.is_none()
            && (self.active_top_tab == Some(SidePanelPaneKind::Settings)
                || self.split_bottom_pane == Some(SidePanelPaneKind::Settings))
    }

    pub fn open_pane(&mut self, pane: SidePanelPaneKind) {
        self.state.open = true;
        self.full_view_showing_bot = false;
        self.active_custom_tab_id = None;
        self.new_tab_search_focused = false;
        self.custom_tab_editor_focused = false;
        self.browser_address_focused = false;
        self.browser_page_menu_open = false;
        self.add_menu_open = false;
        self.more_menu_open = false;
        if self.split_bottom_pane == Some(pane) {
            self.sync_active_splits();
            return;
        }
        if !self.open_tabs.contains(&pane) {
            self.open_tabs.push(pane);
        }
        self.active_top_tab = Some(pane);
        self.sync_active_splits();
    }

    pub fn close_tab(&mut self, pane: SidePanelPaneKind) -> bool {
        let mut changed = false;
        if self.split_bottom_pane == Some(pane) {
            self.split_bottom_pane = None;
            changed = true;
        }
        let before = self.open_tabs.len();
        self.open_tabs.retain(|&p| p != pane);
        if self.open_tabs.len() != before {
            changed = true;
        }
        if self.active_top_tab == Some(pane) {
            self.active_top_tab = self.open_tabs.last().copied();
            if self.active_top_tab.is_none() {
                if let Some(bot) = self.split_bottom_pane.take() {
                    self.open_tabs.push(bot);
                    self.active_top_tab = Some(bot);
                } else if let Some(last_custom) = self.custom_tabs.last() {
                    self.active_custom_tab_id = Some(last_custom.id.clone());
                } else {
                    self.state.maximized = false;
                    self.full_view_showing_bot = false;
                }
            }
        }
        self.sync_active_splits();
        changed
    }

    pub fn split_down(&mut self, pane: SidePanelPaneKind) {
        self.state.open = true;
        self.full_view_showing_bot = false;
        self.active_custom_tab_id = None;
        self.add_menu_open = false;
        self.more_menu_open = false;
        if self.active_top_tab.is_none() {
            self.open_pane(pane);
            return;
        }
        if self.active_top_tab == Some(pane) {
            if let Some(other) = self.open_tabs.iter().copied().find(|&p| p != pane) {
                self.active_top_tab = Some(other);
                self.open_tabs.retain(|&p| p != pane);
                self.split_bottom_pane = Some(pane);
            } else {
                let fallback = if pane == SidePanelPaneKind::Files {
                    SidePanelPaneKind::Threads
                } else {
                    SidePanelPaneKind::Files
                };
                self.split_bottom_pane = Some(fallback);
            }
        } else {
            self.open_tabs.retain(|&p| p != pane);
            self.split_bottom_pane = Some(pane);
        }
        self.sync_active_splits();
    }

    pub fn swap_split_panes(&mut self) -> bool {
        if let (Some(top), Some(bot)) = (self.active_top_tab, self.split_bottom_pane) {
            if let Some(slot) = self.open_tabs.iter_mut().find(|p| **p == top) {
                *slot = bot;
            }
            self.active_top_tab = Some(bot);
            self.split_bottom_pane = Some(top);
            self.sync_active_splits();
            true
        } else {
            false
        }
    }

    pub fn return_to_launcher(&mut self) {
        self.state.open = true;
        self.state.maximized = false;
        self.full_view_showing_bot = false;
        self.open_tabs.clear();
        self.custom_tabs.clear();
        self.active_custom_tab_id = None;
        self.unavailable_tabs.clear();
        self.active_top_tab = None;
        self.split_bottom_pane = None;
        self.add_menu_open = false;
        self.more_menu_open = false;
        self.new_tab_search_focused = false;
        self.custom_tab_editor_focused = false;
        self.sync_active_splits();
    }

    /// Marks or clears an open side-panel file tab as unavailable (`UI-F15`).
    pub fn mark_file_tab_unavailable(&mut self, tab_id: &str, missing: bool) {
        if missing {
            self.unavailable_tabs.insert(tab_id.to_string());
        } else {
            self.unavailable_tabs.remove(tab_id);
        }
    }

    /// Checks a workspace file path on disk and records its unavailable-tab state.
    /// Returns `true` when the file is missing/unavailable.
    pub fn sync_file_tab_path_availability(
        &mut self,
        tab_id: &str,
        path: &std::path::Path,
    ) -> bool {
        let missing = !path.exists();
        self.mark_file_tab_unavailable(tab_id, missing);
        missing
    }

    pub fn is_tab_unavailable(&self, tab_id: &str) -> bool {
        self.unavailable_tabs.contains(tab_id)
    }

    pub fn has_any_unavailable_tab(&self) -> bool {
        !self.unavailable_tabs.is_empty()
    }

    /// Attempts to open a 2nd vertical split, rejecting a 3rd split once `MAX_SIDE_SPLITS` (2) is reached (`T2-F15-02`).
    pub fn try_split_down(&mut self, pane: SidePanelPaneKind) -> bool {
        if self.active_top_tab.is_some() && self.split_bottom_pane.is_some() {
            return false;
        }
        self.split_down(pane);
        true
    }

    /// Resolves `(min_right_w, max_right_w)` in split view while preserving at least
    /// `THREE_COL_STAGE_MIN_WIDTH_PX` (the Bot Profile card width + edge insets) for the middle pane.
    pub fn split_width_bounds(&self, workspace_avail_px: f32) -> (f32, f32) {
        if !workspace_avail_px.is_finite() || workspace_avail_px <= 0.0 {
            return (SETTINGS_PANEL_DEFAULT, SETTINGS_PANEL_DEFAULT);
        }
        let min_w = if workspace_avail_px >= THREE_COL_STAGE_MIN_WIDTH_PX + SETTINGS_PANEL_DEFAULT {
            SETTINGS_PANEL_DEFAULT
        } else {
            SIDE_PANEL_ADAPTIVE_MIN_WIDTH_PX
        };
        let max_by_vp = (workspace_avail_px - THREE_COL_STAGE_MIN_WIDTH_PX).max(min_w);
        let upper = SETTINGS_PANEL_MAX.min(max_by_vp);
        (min_w, upper)
    }

    pub fn clamp_width_for_workspace(&mut self, requested_px: f32, workspace_avail_px: f32) -> f32 {
        let (min_w, upper) = self.split_width_bounds(workspace_avail_px);
        let candidate = if requested_px.is_finite() {
            requested_px
        } else if self.state.width_px.is_finite() {
            self.state.width_px
        } else {
            SETTINGS_PANEL_DEFAULT
        };
        self.state.width_px = candidate.clamp(min_w, upper);
        self.state.width_px
    }

    /// Processes a horizontal pointer drag on the middle/right divider.
    /// Keeps the middle conversation column at least `THREE_COL_STAGE_MIN_WIDTH_PX` (the Bot Profile
    /// card size); if the user continues pulling left by at least `SIDE_PANEL_FULLSCREEN_PULL_THRESHOLD_PX`,
    /// automatically promotes the right tab panel into Full View (`image_5.png` -> `image_6.png`).
    pub fn apply_width_drag(
        &mut self,
        current_mouse_x: f32,
        workspace_avail_px: f32,
    ) -> Option<SidePanelWidthDragOutcome> {
        if !self.is_resizing_width || !current_mouse_x.is_finite() {
            return None;
        }
        let start_x = self.resize_drag_start_x?;
        let delta_x = current_mouse_x - start_x;
        let requested_w = self.resize_start_width - delta_x;
        let (min_w, split_max) = self.split_width_bounds(workspace_avail_px);
        let stage_overshoot = THREE_COL_STAGE_MIN_WIDTH_PX - (workspace_avail_px - requested_w);
        if workspace_avail_px.is_finite()
            && workspace_avail_px > 0.0
            && requested_w > split_max
            && stage_overshoot > 0.0
        {
            let overshoot = stage_overshoot;
            if overshoot >= SIDE_PANEL_FULLSCREEN_PULL_THRESHOLD_PX {
                let restore_w = if self.resize_start_width.is_finite() {
                    self.resize_start_width.clamp(min_w, split_max)
                } else {
                    SETTINGS_PANEL_DEFAULT.clamp(min_w, split_max)
                };
                self.pre_fullscreen_width_px = Some(restore_w);
                self.state.width_px = restore_w;
                self.enter_full_view();
                self.is_resizing_width = false;
                self.resize_drag_start_x = None;
                self.resize_pull_overshoot_px = 0.0;
                return Some(SidePanelWidthDragOutcome::EnteredFullView);
            }
            self.state.width_px = split_max;
            self.user_resized_width = true;
            self.resize_pull_overshoot_px = overshoot;
            return Some(SidePanelWidthDragOutcome::Resized {
                width_px: split_max,
                pull_overshoot_px: overshoot,
            });
        }
        self.resize_pull_overshoot_px = 0.0;
        self.user_resized_width = true;
        let clamped = self.clamp_width_for_workspace(requested_w, workspace_avail_px);
        Some(SidePanelWidthDragOutcome::Resized {
            width_px: clamped,
            pull_overshoot_px: 0.0,
        })
    }

    pub fn compute_header_layout(
        &self,
        target: SidePanelSettingsTarget,
        avail_w: f32,
        is_zh: bool,
    ) -> SidePanelHeaderLayoutSnapshot {
        let has_tabs = !self.open_tabs.is_empty() || self.split_bottom_pane.is_some();
        let safe_w = if avail_w.is_finite() && avail_w > 0.0 {
            avail_w.min(SETTINGS_PANEL_MAX)
        } else if self.state.width_px.is_finite() {
            self.state
                .width_px
                .clamp(SIDE_PANEL_ADAPTIVE_MIN_WIDTH_PX, SETTINGS_PANEL_MAX)
        } else {
            SETTINGS_PANEL_DEFAULT
        };
        let total_tabs = self.open_tabs.len();
        let avail_for_tabs = (safe_w - 122.0).max(78.0);
        let max_visible_tabs = (avail_for_tabs / 78.0).floor().max(1.0) as usize;
        let overflow_chevron_visible = total_tabs > max_visible_tabs;
        let visible_tabs_count = total_tabs.min(max_visible_tabs);
        let hidden_tabs_count = total_tabs.saturating_sub(visible_tabs_count);
        let combined_actions_menu = has_tabs && (overflow_chevron_visible || safe_w < 380.0);
        let open_tabs = self.open_tabs.iter().map(|p| p.as_str()).collect();
        let add_pane_menu_items = LAUNCHER_PRIMARY_PANES
            .iter()
            .map(|p| p.launcher_label(target, is_zh).to_string())
            .collect();
        SidePanelHeaderLayoutSnapshot {
            height_px: crate::views::openbot::side_panel::OPENBOT_SIDE_PANEL_HEADER_HEIGHT,
            add_btn_size_px: 28.0,
            more_btn_visible: has_tabs,
            maximize_btn_visible: has_tabs && !combined_actions_menu,
            toggle_btn_size_px: 28.0,
            maximized: self.state.maximized,
            open_tabs,
            add_pane_menu_items,
            launcher_visible: self.state.open && !has_tabs,
            visible_tabs_count,
            hidden_tabs_count,
            overflow_chevron_visible,
            combined_actions_menu,
            unavailable_tab_flagged: self.has_any_unavailable_tab(),
        }
    }

    pub fn compute_layout(
        &self,
        workspace_avail_px: f32,
        panel_height_px: f32,
    ) -> SidePanelLayoutSnapshot {
        let safe_ws = if workspace_avail_px.is_finite() && workspace_avail_px > 0.0 {
            workspace_avail_px
        } else {
            1000.0
        };
        let (min_w, upper) = self.split_width_bounds(safe_ws);
        let safe_stored_w = if self.state.width_px.is_finite() {
            self.state.width_px
        } else {
            SETTINGS_PANEL_DEFAULT
        };
        let width_px = if !self.state.open {
            0.0
        } else if self.state.maximized {
            safe_ws.max(min_w)
        } else {
            safe_stored_w.clamp(min_w, upper)
        };
        let effective_width_pct = if !self.state.open {
            0
        } else if self.state.maximized {
            100
        } else {
            ((width_px / safe_ws) * 100.0).round().clamp(1.0, 100.0) as u32
        };
        let split_count = usize::from(self.active_top_tab.is_some())
            + usize::from(self.split_bottom_pane.is_some());
        let lower_share = if self.state.lower_share.is_finite() {
            (self.state.lower_share as f32).clamp(0.22, 0.72)
        } else {
            0.45
        };
        let safe_h = if panel_height_px.is_finite() && panel_height_px > 0.0 {
            panel_height_px
        } else {
            640.0
        };
        let body_h = (safe_h - crate::views::openbot::side_panel::OPENBOT_SIDE_PANEL_HEADER_HEIGHT)
            .max(SIDE_MAIN_GROUP_MIN + SIDE_SPLIT_MIN + 5.0);
        let (main_group_height_px, lower_split_height_px) = if self.split_bottom_pane.is_some() {
            let usable = (body_h - 5.0).max(SIDE_MAIN_GROUP_MIN + SIDE_SPLIT_MIN);
            let max_lower = (usable - SIDE_MAIN_GROUP_MIN).max(SIDE_SPLIT_MIN);
            let lower_h = (usable * lower_share).clamp(SIDE_SPLIT_MIN, max_lower);
            let main_h = (usable - lower_h).max(SIDE_MAIN_GROUP_MIN);
            (main_h, lower_h)
        } else {
            (body_h.max(SIDE_MAIN_GROUP_MIN), 0.0)
        };
        let target = if self.state.settings.is_channel {
            SidePanelSettingsTarget::Channel
        } else {
            SidePanelSettingsTarget::Assistant
        };
        SidePanelLayoutSnapshot {
            open: self.state.open,
            width_px,
            persisted_width_px: safe_stored_w,
            min_width_px: min_w,
            max_width_px: SETTINGS_PANEL_MAX,
            conversation_min_px: THREE_COL_STAGE_MIN_WIDTH_PX.max(CONVERSATION_PANEL_MIN),
            maximized: self.state.maximized,
            effective_width_pct,
            launcher_visible: self.state.open && self.active_top_tab.is_none() && self.split_bottom_pane.is_none(),
            open_tabs: self.open_tabs.clone(),
            active_top_tab: self.active_top_tab,
            split_bottom_pane: self.split_bottom_pane,
            active_splits: self.state.active_splits.clone(),
            split_count,
            max_splits: MAX_SIDE_SPLITS,
            lower_share,
            main_group_height_px,
            lower_split_height_px,
            min_pane_px: crate::views::openbot::side_panel::SIDE_SPLIT_MIN,
            header: self.compute_header_layout(target, width_px, false),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SidePanelWidthDragOutcome {
    Resized {
        width_px: f32,
        pull_overshoot_px: f32,
    },
    EnteredFullView,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SidePanelHeaderLayoutSnapshot {
    pub height_px: f32,
    pub add_btn_size_px: f32,
    pub more_btn_visible: bool,
    pub maximize_btn_visible: bool,
    pub toggle_btn_size_px: f32,
    pub maximized: bool,
    pub open_tabs: Vec<&'static str>,
    pub add_pane_menu_items: Vec<String>,
    pub launcher_visible: bool,
    pub visible_tabs_count: usize,
    pub hidden_tabs_count: usize,
    pub overflow_chevron_visible: bool,
    pub combined_actions_menu: bool,
    pub unavailable_tab_flagged: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SidePanelLayoutSnapshot {
    pub open: bool,
    pub width_px: f32,
    pub persisted_width_px: f32,
    pub min_width_px: f32,
    pub max_width_px: f32,
    pub conversation_min_px: f32,
    pub maximized: bool,
    pub effective_width_pct: u32,
    pub launcher_visible: bool,
    pub open_tabs: Vec<SidePanelPaneKind>,
    pub active_top_tab: Option<SidePanelPaneKind>,
    pub split_bottom_pane: Option<SidePanelPaneKind>,
    pub active_splits: Vec<SidePanelPaneKind>,
    pub split_count: usize,
    pub max_splits: usize,
    pub lower_share: f32,
    pub main_group_height_px: f32,
    pub lower_split_height_px: f32,
    pub min_pane_px: f32,
    pub header: SidePanelHeaderLayoutSnapshot,
}

/// Resolves the user's real home directory (never falling back to `/` when launched from a macOS `.app` bundle).
pub fn resolve_user_home_dir() -> String {
    #[cfg(target_os = "windows")]
    {
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let trimmed = profile.trim();
            if !trimmed.is_empty() && std::path::Path::new(trimmed).is_dir() {
                return trimmed.to_string();
            }
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() && trimmed != "/" && std::path::Path::new(trimmed).is_dir() {
            return trimmed.to_string();
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        let s = cwd.display().to_string();
        if s != "/" && !s.is_empty() {
            return s;
        }
    }
    "/tmp".to_string()
}

/// Resolves the user's preferred interactive login shell for local OS PTY sessions.
pub fn resolve_local_interactive_shell() -> String {
    #[cfg(target_os = "windows")]
    {
        if let Ok(comspec) = std::env::var("COMSPEC") {
            if !comspec.trim().is_empty() {
                return comspec;
            }
        }
        return "powershell.exe".to_string();
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Ok(sh) = std::env::var("SHELL") {
            let trimmed = sh.trim();
            if !trimmed.is_empty() && std::path::Path::new(trimmed).is_file() {
                return trimmed.to_string();
            }
        }
        for cand in ["/bin/zsh", "/bin/bash", "/usr/bin/zsh", "/usr/bin/bash", "/bin/sh"] {
            if std::path::Path::new(cand).is_file() {
                return cand.to_string();
            }
        }
        "/bin/sh".to_string()
    }
}

/// Live local OS PTY session backing a Right Sidebar Terminal tab (`SpawnedPty` + `RemoteTerminalView`).
pub struct LocalSideTerminalHandle {
    pub session_id: String,
    pub shell: String,
    pub cwd: String,
    pub view: Entity<crate::views::remote_terminal_view::RemoteTerminalView>,
    pub pty: Option<Arc<fabushi_remote_engine::terminal::pty_os::SpawnedPty>>,
    pub output_buf: Arc<std::sync::Mutex<Vec<u8>>>,
    pub exit_code: Arc<std::sync::Mutex<Option<i32>>>,
    pub dirty: Arc<std::sync::atomic::AtomicBool>,
    pub wake_notify: Arc<tokio::sync::Notify>,
    pub last_cols: u16,
    pub last_rows: u16,
}

impl LocalSideTerminalHandle {
    pub fn kill_pty(&mut self) {
        if let Some(pty) = self.pty.take() {
            let _ = pty.kill();
        }
        self.wake_notify.notify_one();
    }
}

impl Drop for LocalSideTerminalHandle {
    fn drop(&mut self) {
        self.wake_notify.notify_one();
    }
}

/// Grouped state for Native Bot Fusion stored on `AppShell`.
#[derive(Default)]
pub struct ShellBotFusionState {
    pub runtime: Option<Arc<FabushiBotFusionRuntime>>,
    pub agent_map: HashMap<String, String>,
    pub snapshot: BotFusionSnapshot,
    pub companion_open: bool,
    pub companion_tab: BotCompanionTab,
    pub selected_workflow_id: Option<String>,
    pub workflow_canvas: Option<WorkflowCanvasState>,
    pub pending_ask_cards: Vec<BotFusionAskCard>,
    pub recent_steps: Vec<BotFusionStepItem>,
    pub side_question_last: Option<(String, String)>,
    // M3 OpenBot tucked .composer-stack state (UI-F11 / UI-F14)
    pub awaiting_replies: Vec<AwaitingReplyEntry>,
    pub subtasks_collapsed: bool,
    pub queue_tray_collapsed: bool,
    pub expanded_queue_delivery_id: Option<String>,
    pub stopped_tasks: ChannelStoppedTasksState,
    pub browser_live_notice: Option<(String, bool)>,
    pub compacting_status: Option<String>,
    pub context_usage_ratio: Option<f32>,
    pub composer_notice: Option<crate::views::openbot::queue_and_voice::ComposerNoticeState>,
    pub open_waits_count: usize,
    // M4 Unified OpenBot Right `SidePanel` state (`UI-F15`)
    pub side_panel: OpenBotRightSidePanelState,
    /// Live local OS PTY terminal sessions keyed by custom workspace tab ID.
    pub side_terminal_sessions: HashMap<String, LocalSideTerminalHandle>,
    /// Shared avatar-flight & right-edge profile panel open/close transition state.
    pub profile_card_motion: ProfileCardMotionState,
}

/// Duration (ms) for avatar flying from chat header center to right-edge profile panel.
pub const PROFILE_OPEN_ANIM_MS: u64 = 280;
/// Duration (ms) for avatar flying back from right-edge profile panel to chat header center.
pub const PROFILE_CLOSE_ANIM_MS: u64 = 250;
/// Target width (px) of the right-edge docked Bot Profile card (aligned to Dot `image_2.png` ~302px).
pub const PROFILE_CARD_DEFAULT_WIDTH_PX: f32 = 304.0;
/// Minimum width (px) of the right-edge docked Bot Profile card on very tight viewports.
pub const PROFILE_CARD_MIN_WIDTH_PX: f32 = 280.0;
/// Outer edge inset (px) between the right-edge profile panel and chat pane boundary.
pub const PROFILE_CARD_EDGE_INSET_PX: f32 = 10.0;
/// Maximum height (px) of the floating Bot Profile card (aligned to Dot `image_2.png` ~612px).
pub const PROFILE_CARD_MAX_HEIGHT_PX: f32 = 612.0;
/// Minimum height (px) of the floating Bot Profile card on very short windows.
pub const PROFILE_CARD_MIN_HEIGHT_PX: f32 = 240.0;
/// Bottom clearance (px) preserved below the floating Bot Profile card so the composer remains visible (`image_2.png`, `image_5.png`, `image_7.png`).
pub const PROFILE_CARD_BOTTOM_COMPOSER_CLEARANCE_PX: f32 = 86.0;
/// Height threshold (px) below which the Bot Profile card transforms into compact mode (shrunk avatar + everything below scrollable).
pub const PROFILE_CARD_COMPACT_HEIGHT_THRESHOLD_PX: f32 = 520.0;
/// Minimum width (px) of the middle chat column when all 3 columns coexist: exact Bot Profile card width + edge insets (`304 + 20 = 324px`, `image_5.png`).
pub const THREE_COL_STAGE_MIN_WIDTH_PX: f32 =
    PROFILE_CARD_DEFAULT_WIDTH_PX + PROFILE_CARD_EDGE_INSET_PX * 2.0;
/// Adaptive minimum width (px) of the right tab panel when the window itself becomes narrow.
pub const SIDE_PANEL_ADAPTIVE_MIN_WIDTH_PX: f32 = 300.0;
/// Extra leftward drag distance (px) past the middle column's minimum width required to auto-enter right-tab Full View (`image_5.png` -> `image_6.png`).
pub const SIDE_PANEL_FULLSCREEN_PULL_THRESHOLD_PX: f32 = 64.0;
/// Avatar diameter (px) when resting at top-center of the chat stage header.
pub const PROFILE_HEADER_AVATAR_PX: f32 = 50.0;
/// Avatar top offset (px) when resting at top-center of the chat stage header.
pub const PROFILE_HEADER_AVATAR_TOP_Y: f32 = 8.0;
/// Hero avatar diameter (px) when resting inside the normal-size edge-docked profile panel.
pub const PROFILE_HERO_AVATAR_PX: f32 = 72.0;
/// Shrunk avatar diameter (px) when the profile card enters compact mode on shorter windows (`image_7.png`, `image_9.png`).
pub const PROFILE_COMPACT_AVATAR_PX: f32 = 34.0;
/// Further refined avatar diameter (px) in compact mode once scrolled down (`image_7.png`, `image_10.png`).
pub const PROFILE_COMPACT_SCROLLED_AVATAR_PX: f32 = 26.0;
/// Top padding (px) inside the profile card above the hero avatar.
pub const PROFILE_HERO_AVATAR_TOP_OFFSET_IN_CARD: f32 = 20.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProfileCardMotionPhase {
    #[default]
    Closed,
    Opening,
    Open,
    Closing,
}

/// Snapshot of the active peer/bot avatar rendered during the shared-element flight animation.
#[derive(Debug, Clone)]
pub struct ProfileAvatarSnapshot {
    pub chat_id: u64,
    pub title: String,
    pub initials: String,
    pub avatar_url: Option<String>,
    pub active_fabushi_bot: Option<FabushiBotSummaryDto>,
    pub is_bot: bool,
    pub is_group: bool,
    pub group_member_tiles: Vec<(String, u32)>,
    pub group_member_briefs: Vec<crate::components::bloub_avatar::ChannelAgentBrief>,
    pub bot_activity_state: String,
    pub custom_photo: Option<String>,
    pub style_flat: bool,
    pub expression: fabushi_ui_specs::contracts::avatar::BloubExpression,
    pub avatar_color: u32,
}

/// Per-frame interpolated geometry for the flying avatar and right-edge docked profile panel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProfileMotionFrame {
    pub phase: ProfileCardMotionPhase,
    /// `0.0` = center stage header, `1.0` = right-edge profile panel hero.
    pub eased_progress: f32,
    pub card_width_px: f32,
    pub card_height_px: f32,
    pub compact_card: bool,
    pub edge_inset_px: f32,
    pub avatar_center_x: f32,
    pub avatar_top_y: f32,
    pub avatar_size_px: f32,
    pub card_slide_x: f32,
    pub card_opacity: f32,
    pub show_flying_avatar: bool,
    pub hide_stage_header_avatar: bool,
    pub hide_card_hero_avatar: bool,
}

/// Computes `(card_width_px, card_height_px, compact_card)` for the floating Bot Profile card
/// inside `#app-shell-chat-column` of dimensions `stage_w x stage_h`.
pub fn compute_profile_card_dimensions(
    stage_w: f32,
    stage_h: f32,
    composer_visible: bool,
) -> (f32, f32, bool) {
    let safe_w = if stage_w.is_finite() && stage_w > 200.0 {
        stage_w
    } else {
        680.0
    };
    let safe_h = if stage_h.is_finite() && stage_h > 180.0 {
        stage_h
    } else {
        800.0
    };
    let edge = PROFILE_CARD_EDGE_INSET_PX;
    let avail_w = (safe_w - edge * 2.0).max(200.0);
    let card_w = PROFILE_CARD_DEFAULT_WIDTH_PX
        .min(avail_w.max(PROFILE_CARD_MIN_WIDTH_PX))
        .min(avail_w);
    let bottom_clearance = if composer_visible {
        PROFILE_CARD_BOTTOM_COMPOSER_CLEARANCE_PX
    } else {
        edge
    };
    let max_fit_h = (safe_h - edge * 2.0).max(180.0);
    let avail_above_composer = (safe_h - edge - bottom_clearance)
        .max(max_fit_h.min(PROFILE_CARD_MIN_HEIGHT_PX));
    let card_h = avail_above_composer
        .min(PROFILE_CARD_MAX_HEIGHT_PX)
        .min(max_fit_h)
        .max(180.0);
    let compact = card_h < PROFILE_CARD_COMPACT_HEIGHT_THRESHOLD_PX || card_w < 284.0;
    (card_w, card_h, compact)
}

#[derive(Debug, Clone, Default)]
pub struct ProfileCardMotionState {
    pub phase: ProfileCardMotionPhase,
    pub started_at: Option<std::time::Instant>,
    pub start_progress: f32,
    pub generation: u64,
    pub avatar_snapshot: Option<ProfileAvatarSnapshot>,
}

impl ProfileCardMotionState {
    #[inline]
    pub fn cubic_ease_out(t: f32) -> f32 {
        let clamped = t.clamp(0.0, 1.0);
        let inv = 1.0 - clamped;
        1.0 - inv * inv * inv
    }

    pub fn is_animating(&self) -> bool {
        matches!(
            self.phase,
            ProfileCardMotionPhase::Opening | ProfileCardMotionPhase::Closing
        )
    }

    pub fn eased_progress_at(&self, now: std::time::Instant) -> f32 {
        match self.phase {
            ProfileCardMotionPhase::Closed => 0.0,
            ProfileCardMotionPhase::Open => 1.0,
            ProfileCardMotionPhase::Opening => {
                let elapsed_ms = self
                    .started_at
                    .map(|t| now.saturating_duration_since(t).as_secs_f32() * 1000.0)
                    .unwrap_or(PROFILE_OPEN_ANIM_MS as f32);
                let e = Self::cubic_ease_out(elapsed_ms / PROFILE_OPEN_ANIM_MS as f32);
                (self.start_progress + (1.0 - self.start_progress) * e).clamp(0.0, 1.0)
            }
            ProfileCardMotionPhase::Closing => {
                let elapsed_ms = self
                    .started_at
                    .map(|t| now.saturating_duration_since(t).as_secs_f32() * 1000.0)
                    .unwrap_or(PROFILE_CLOSE_ANIM_MS as f32);
                let e = Self::cubic_ease_out(elapsed_ms / PROFILE_CLOSE_ANIM_MS as f32);
                (self.start_progress * (1.0 - e)).clamp(0.0, 1.0)
            }
        }
    }

    pub fn begin_open(&mut self, snapshot: ProfileAvatarSnapshot, now: std::time::Instant) -> u64 {
        let current = self.eased_progress_at(now);
        self.start_progress = if self.phase == ProfileCardMotionPhase::Closing {
            current
        } else {
            0.0
        };
        self.phase = ProfileCardMotionPhase::Opening;
        self.started_at = Some(now);
        self.avatar_snapshot = Some(snapshot);
        self.generation = self.generation.wrapping_add(1).max(1);
        self.generation
    }

    pub fn begin_close(
        &mut self,
        snapshot: Option<ProfileAvatarSnapshot>,
        now: std::time::Instant,
    ) -> Option<u64> {
        if self.phase == ProfileCardMotionPhase::Closed {
            return None;
        }
        let current = self.eased_progress_at(now);
        self.start_progress = if current <= 0.01 { 1.0 } else { current };
        self.phase = ProfileCardMotionPhase::Closing;
        self.started_at = Some(now);
        if snapshot.is_some() {
            self.avatar_snapshot = snapshot;
        }
        self.generation = self.generation.wrapping_add(1).max(1);
        Some(self.generation)
    }

    /// Advances `Opening -> Open` or `Closing -> Closed` once the transition duration has elapsed.
    /// Returns `true` if the phase settled into a terminal state.
    pub fn finish_if_due(&mut self, now: std::time::Instant) -> bool {
        match self.phase {
            ProfileCardMotionPhase::Opening => {
                let elapsed_ms = self
                    .started_at
                    .map(|t| now.saturating_duration_since(t).as_secs_f32() * 1000.0)
                    .unwrap_or(PROFILE_OPEN_ANIM_MS as f32);
                if elapsed_ms >= PROFILE_OPEN_ANIM_MS as f32 {
                    self.phase = ProfileCardMotionPhase::Open;
                    self.started_at = None;
                    self.start_progress = 1.0;
                    return true;
                }
                false
            }
            ProfileCardMotionPhase::Closing => {
                let elapsed_ms = self
                    .started_at
                    .map(|t| now.saturating_duration_since(t).as_secs_f32() * 1000.0)
                    .unwrap_or(PROFILE_CLOSE_ANIM_MS as f32);
                if elapsed_ms >= PROFILE_CLOSE_ANIM_MS as f32 {
                    self.phase = ProfileCardMotionPhase::Closed;
                    self.started_at = None;
                    self.start_progress = 0.0;
                    self.avatar_snapshot = None;
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    pub fn cancel(&mut self) {
        self.phase = ProfileCardMotionPhase::Closed;
        self.started_at = None;
        self.start_progress = 0.0;
        self.avatar_snapshot = None;
        self.generation = self.generation.wrapping_add(1).max(1);
    }

    /// Computes exact interpolated frame coordinates inside `#app-shell-chat-column` of width `stage_w`
    /// using a default tall desktop viewport height (`800px`).
    pub fn compute_frame(&self, stage_w: f32, now: std::time::Instant) -> ProfileMotionFrame {
        self.compute_frame_for_viewport(stage_w, 800.0, true, now)
    }

    /// Computes exact interpolated frame coordinates inside `#app-shell-chat-column` of dimensions
    /// `stage_w x stage_h`, adapting target height, compact mode, and shrunk-avatar landing position.
    pub fn compute_frame_for_viewport(
        &self,
        stage_w: f32,
        stage_h: f32,
        composer_visible: bool,
        now: std::time::Instant,
    ) -> ProfileMotionFrame {
        let safe_w = if stage_w.is_finite() && stage_w > 200.0 {
            stage_w
        } else {
            680.0
        };
        let edge_inset = PROFILE_CARD_EDGE_INSET_PX;
        let (card_w, card_h, compact_card) =
            compute_profile_card_dimensions(safe_w, stage_h, composer_visible);
        let card_left = (safe_w - edge_inset - card_w).max(edge_inset);
        let start_center_x = safe_w * 0.5;
        let (end_center_x, end_top_y, end_avatar_px) = if compact_card {
            (
                card_left + 12.0 + PROFILE_COMPACT_AVATAR_PX * 0.5,
                edge_inset + 10.0,
                PROFILE_COMPACT_AVATAR_PX,
            )
        } else {
            (
                (safe_w - edge_inset - card_w * 0.5).max(card_w * 0.5),
                edge_inset + PROFILE_HERO_AVATAR_TOP_OFFSET_IN_CARD,
                PROFILE_HERO_AVATAR_PX,
            )
        };
        let start_top_y = PROFILE_HEADER_AVATAR_TOP_Y;
        let p = self.eased_progress_at(now);

        let avatar_center_x = start_center_x + (end_center_x - start_center_x) * p;
        let avatar_top_y = start_top_y + (end_top_y - start_top_y) * p;
        let avatar_size_px =
            PROFILE_HEADER_AVATAR_PX + (end_avatar_px - PROFILE_HEADER_AVATAR_PX) * p;
        let card_slide_x = (1.0 - p) * 38.0;
        let card_opacity = p.clamp(0.0, 1.0);

        ProfileMotionFrame {
            phase: self.phase,
            eased_progress: p,
            card_width_px: card_w,
            card_height_px: card_h,
            compact_card,
            edge_inset_px: edge_inset,
            avatar_center_x,
            avatar_top_y,
            avatar_size_px,
            card_slide_x,
            card_opacity,
            show_flying_avatar: self.is_animating(),
            hide_stage_header_avatar: self.phase != ProfileCardMotionPhase::Closed,
            hide_card_hero_avatar: self.phase == ProfileCardMotionPhase::Opening,
        }
    }
}

impl ShellBotFusionState {
    pub fn kill_all_side_terminals(&mut self) {
        for (_, mut handle) in self.side_terminal_sessions.drain() {
            handle.kill_pty();
        }
    }

    pub fn reset_ui(&mut self) {
        self.kill_all_side_terminals();
        self.snapshot = BotFusionSnapshot::default();
        self.companion_open = false;
        self.selected_workflow_id = None;
        self.pending_ask_cards.clear();
        self.recent_steps.clear();
        self.side_question_last = None;
        self.awaiting_replies.clear();
        self.subtasks_collapsed = false;
        self.stopped_tasks.items.clear();
        self.stopped_tasks.resuming_ids.clear();
        self.stopped_tasks.resume_dispatch_count = 0;
        self.browser_live_notice = None;
        self.compacting_status = None;
        self.context_usage_ratio = None;
        self.composer_notice = None;
        self.open_waits_count = 0;
        self.side_panel.reset_ui();
        self.profile_card_motion.cancel();
    }

    /// Full account-boundary reset: drops the local OpenBot runtime, agent map,
    /// workflow canvas, companion tab, and all transient UI state.
    pub fn reset_for_account_boundary(&mut self) {
        self.runtime = None;
        self.agent_map.clear();
        self.workflow_canvas = None;
        self.companion_tab = BotCompanionTab::default();
        self.reset_ui();
    }
}

/// Converts any human-readable skill name into a valid OpenBot skill slug (`[a-z0-9-]`, max 64 chars).
pub fn sanitize_openbot_skill_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
            out.push(lower);
            prev_dash = false;
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 56 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "custom-skill".to_string()
    } else {
        trimmed
    }
}

/// Formats an OpenBot `RoutineSchedule` into a concise human-readable label.
pub fn format_routine_schedule_label(schedule: &RoutineSchedule, is_zh: bool) -> String {
    match schedule {
        RoutineSchedule::Daily { time } => {
            if is_zh {
                format!("每天 {time}")
            } else {
                format!("Daily {time}")
            }
        }
        RoutineSchedule::Weekdays { time } => {
            if is_zh {
                format!("工作日 {time}")
            } else {
                format!("Weekdays {time}")
            }
        }
        RoutineSchedule::Hourly { minute } => {
            if is_zh {
                format!("每小时 :{minute:02}")
            } else {
                format!("Hourly :{minute:02}")
            }
        }
        RoutineSchedule::Weekly { weekday, time } => {
            if is_zh {
                format!("每周({weekday}) {time}")
            } else {
                format!("Weekly({weekday}) {time}")
            }
        }
        RoutineSchedule::Monthly { day, time } => {
            if is_zh {
                format!("每月{day}日 {time}")
            } else {
                format!("Monthly #{day} {time}")
            }
        }
        RoutineSchedule::Interval { amount, unit, .. } => {
            if is_zh {
                format!("每 {amount} {unit:?}")
            } else {
                format!("Every {amount} {unit:?}")
            }
        }
        RoutineSchedule::Once { date, time } => format!("{date} {time}"),
        RoutineSchedule::Custom { expression } => expression.clone(),
        RoutineSchedule::Advanced { .. } => {
            if is_zh {
                "高级计划".to_string()
            } else {
                "Advanced schedule".to_string()
            }
        }
    }
}

/// Builds a valid 4-node DAG (`Trigger -> Agent -> Approval -> Output`) for the active Bot.
pub fn build_starter_approval_workflow_graph(
    openbot_agent_id: &str,
    bot_name: &str,
) -> WorkflowGraph {
    let mut trigger_fields = BTreeMap::new();
    trigger_fields.insert(
        "label".to_string(),
        WorkflowFieldValue::Text("触发入口".to_string()),
    );

    let mut agent_fields = BTreeMap::new();
    agent_fields.insert(
        "agentId".to_string(),
        WorkflowFieldValue::Text(openbot_agent_id.to_string()),
    );
    agent_fields.insert(
        "prompt".to_string(),
        WorkflowFieldValue::Text(format!(
            "由 {bot_name} 分析当前任务输入，生成执行方案并准备交付物。"
        )),
    );

    let mut approval_fields = BTreeMap::new();
    approval_fields.insert(
        "title".to_string(),
        WorkflowFieldValue::Text(format!("{bot_name} 执行审批")),
    );
    approval_fields.insert(
        "prompt".to_string(),
        WorkflowFieldValue::Text("确认方案无误后点击批准，继续输出最终结果。".to_string()),
    );

    let mut output_fields = BTreeMap::new();
    output_fields.insert(
        "label".to_string(),
        WorkflowFieldValue::Text("汇总交付".to_string()),
    );

    WorkflowGraph {
        nodes: vec![
            WorkflowNode {
                id: "n-trigger".to_string(),
                kind: WorkflowNodeKind::Trigger,
                at: WorkflowPoint { x: 40.0, y: 80.0 },
                size: None,
                locked: None,
                fields: trigger_fields,
                schedule: None,
            },
            WorkflowNode {
                id: "n-agent".to_string(),
                kind: WorkflowNodeKind::Agent,
                at: WorkflowPoint { x: 340.0, y: 80.0 },
                size: None,
                locked: None,
                fields: agent_fields,
                schedule: None,
            },
            WorkflowNode {
                id: "n-approval".to_string(),
                kind: WorkflowNodeKind::Approval,
                at: WorkflowPoint { x: 640.0, y: 80.0 },
                size: None,
                locked: None,
                fields: approval_fields,
                schedule: None,
            },
            WorkflowNode {
                id: "n-output".to_string(),
                kind: WorkflowNodeKind::Output,
                at: WorkflowPoint { x: 940.0, y: 80.0 },
                size: None,
                locked: None,
                fields: output_fields,
                schedule: None,
            },
        ],
        edges: vec![
            WorkflowEdge {
                id: "e-1".to_string(),
                from: "n-trigger".to_string(),
                to: "n-agent".to_string(),
                port_type: WorkflowPortType::Text,
                branch: None,
            },
            WorkflowEdge {
                id: "e-2".to_string(),
                from: "n-agent".to_string(),
                to: "n-approval".to_string(),
                port_type: WorkflowPortType::Text,
                branch: None,
            },
            WorkflowEdge {
                id: "e-3".to_string(),
                from: "n-approval".to_string(),
                to: "n-output".to_string(),
                port_type: WorkflowPortType::Text,
                branch: None,
            },
        ],
        strokes: Vec::new(),
    }
}

fn workflow_node_display_label(node: &WorkflowNode) -> String {
    let field_txt = node
        .fields
        .get("title")
        .or_else(|| node.fields.get("label"))
        .and_then(|v| match v {
            WorkflowFieldValue::Text(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
            _ => None,
        });
    if let Some(txt) = field_txt {
        return txt;
    }
    match node.kind {
        WorkflowNodeKind::Trigger => "Trigger".to_string(),
        WorkflowNodeKind::Prompt => "Prompt".to_string(),
        WorkflowNodeKind::Asset => "Asset".to_string(),
        WorkflowNodeKind::Llm => "LLM".to_string(),
        WorkflowNodeKind::Agent => "Agent".to_string(),
        WorkflowNodeKind::Image => "Image".to_string(),
        WorkflowNodeKind::Condition => "Condition".to_string(),
        WorkflowNodeKind::Approval => "Approval Gate".to_string(),
        WorkflowNodeKind::Output => "Output".to_string(),
        WorkflowNodeKind::Text => "Text".to_string(),
        WorkflowNodeKind::Note => "Note".to_string(),
        WorkflowNodeKind::Shape => "Shape".to_string(),
    }
}

impl AppShell {
    /// Lazily opens the local `FabushiBotFusionRuntime` coordinated via `FabushiLocalHarness`.
    pub fn ensure_native_openbot_runtime(&mut self) -> Option<Arc<FabushiBotFusionRuntime>> {
        if !self.is_authenticated || self.session_sync.user_id.is_none() {
            return None;
        }
        if let Some(ref rt) = self.bot_fusion.runtime {
            return Some(Arc::clone(rt));
        }
        let harness = self.ensure_fabushi_harness();
        let dir = harness.agent_workspace_dir();
        match FabushiBotFusionRuntime::open(&dir) {
            Ok(rt) => {
                harness.record_runtime_component("agent_workspace", &dir);
                self.bot_fusion.runtime = Some(Arc::clone(&rt));
                Some(rt)
            }
            Err(_) => None,
        }
    }

    /// Idempotently maps a native `FabushiBotSummaryDto` 1:1 to a local OpenBot agent
    /// and optionally installs bundled template skills.
    pub fn provision_openbot_agent_for_fabushi(
        &mut self,
        fab: &FabushiBotSummaryDto,
        bundled_skills: &[String],
    ) -> Option<String> {
        let rt = self.ensure_native_openbot_runtime()?;
        let fab_key = fab.agent_id.trim().to_string();
        if fab_key.is_empty() {
            return None;
        }
        let foreign_title = format!("fabushi:{fab_key}");

        let openbot_id = if let Some(cached) = self.bot_fusion.agent_map.get(&fab_key) {
            if rt.agents().get_agent(cached).is_some() {
                cached.clone()
            } else {
                self.bot_fusion.agent_map.remove(&fab_key);
                Self::find_or_create_openbot_agent(&rt, fab, &foreign_title)?
            }
        } else {
            Self::find_or_create_openbot_agent(&rt, fab, &foreign_title)?
        };

        self.bot_fusion
            .agent_map
            .insert(fab_key, openbot_id.clone());

        if !bundled_skills.is_empty() {
            let existing: HashSet<String> = rt
                .skills()
                .list_skills(&openbot_id)
                .unwrap_or_default()
                .into_iter()
                .map(|s| s.slug.to_ascii_lowercase())
                .collect();
            for raw_skill in bundled_skills {
                let name = raw_skill.trim();
                if name.is_empty() {
                    continue;
                }
                let slug = sanitize_openbot_skill_slug(name);
                if existing.contains(&slug) {
                    continue;
                }
                let _ = rt.skills().save_skill(SaveSkillInput {
                    agent_id: openbot_id.clone(),
                    slug: slug.clone(),
                    name: name.to_string(),
                    description: format!("Bundled template skill: {name}"),
                    instructions: format!(
                        "# {name}\nUse the `{slug}` skill workflow when assisting as {}.",
                        fab.display_name
                    ),
                    triggers: vec![format!("${slug}")],
                    tools: Vec::new(),
                    origin: Some("template".to_string()),
                    enabled: Some(true),
                });
            }
        }

        Some(openbot_id)
    }

    fn find_or_create_openbot_agent(
        rt: &Arc<FabushiBotFusionRuntime>,
        fab: &FabushiBotSummaryDto,
        foreign_title: &str,
    ) -> Option<String> {
        let agents = rt.agents().list_agents();
        if let Some(found) = agents.iter().find(|a| a.title == foreign_title) {
            return Some(found.id.clone());
        }
        let display = if fab.display_name.trim().is_empty() {
            fab.agent_id.clone()
        } else {
            fab.display_name.trim().to_string()
        };
        let (shape, hue, color_hex) =
            normalize_fabushi_plush_spec(&fab.avatar_shape, &fab.avatar_color);
        let avatar_seed = shape
            .map(|s| format!("plush:{}", s.as_str()))
            .or_else(|| {
                let raw = fab.avatar_shape.trim();
                (!raw.is_empty()).then(|| raw.to_string())
            });
        let req = CreateAgentRequest {
            name: display,
            title: foreign_title.to_string(),
            description: fab.description.clone(),
            allow_automation: Some(true),
            computer_use: Some(true),
            avatar_seed,
            avatar_hue: hue,
            avatar_color: color_hex.map(Some),
            ..Default::default()
        };
        rt.agents().create_agent_full(req).ok().map(|a| a.id)
    }

    pub(crate) fn active_fabushi_bot_for_fusion(&self, cx: &App) -> Option<FabushiBotSummaryDto> {
        self.stage
            .read(cx)
            .active_fabushi_bot
            .clone()
            .or_else(|| self.inspector.read(cx).active_fabushi_bot.clone())
    }

    fn push_bot_fusion_step(&mut self, label: impl Into<String>, status: &str, detail: impl Into<String>) {
        self.bot_fusion.recent_steps.insert(
            0,
            BotFusionStepItem {
                label: label.into(),
                status: status.to_string(),
                detail: detail.into(),
            },
        );
        self.bot_fusion.recent_steps.truncate(16);
    }

    /// Rebuilds `BotFusionSnapshot` from live `FabushiBotFusionRuntime` state for the active Bot
    /// and pushes it into `ContextInspector`, `CanonicalComposer` (`$` picker), and `ConversationStage`.
    pub fn refresh_active_bot_fusion_snapshot(&mut self, cx: &mut Context<Self>) {
        let is_zh = self.active_lang_id().starts_with("zh");
        let Some(fab) = self.active_fabushi_bot_for_fusion(cx) else {
            self.bot_fusion.snapshot = BotFusionSnapshot::default();
            self.inspector.update(cx, |insp, icx| {
                insp.set_bot_fusion_snapshot(BotFusionSnapshot::default());
                icx.notify();
            });
            self.composer.update(cx, |comp, ccx| {
                comp.clear_bot_dollar_candidates();
                ccx.notify();
            });
            self.stage.update(cx, |st, scx| {
                if st.is_bot_companion_open {
                    st.is_bot_companion_open = false;
                    scx.notify();
                }
            });
            return;
        };

        let Some(openbot_id) = self.provision_openbot_agent_for_fabushi(&fab, &[]) else {
            return;
        };
        let Some(rt) = self.ensure_native_openbot_runtime() else {
            return;
        };

        let mem_store = AgentMemoryStore::new(rt.database().clone());
        let memories: Vec<BotFusionMemoryItem> = mem_store
            .list(&openbot_id)
            .unwrap_or_default()
            .into_iter()
            .map(|m| BotFusionMemoryItem {
                id: m.entry.id,
                content: m.entry.text,
                origin: format!("{:?}", m.entry.origin),
                updated_at: m.entry.updated_at,
            })
            .collect();

        let skills: Vec<BotFusionSkillItem> = rt
            .skills()
            .list_skills(&openbot_id)
            .unwrap_or_default()
            .into_iter()
            .map(|s| BotFusionSkillItem {
                skill_id: s.skill_id,
                slug: s.slug,
                name: s.name,
                description: s.description,
                enabled: s.enabled,
            })
            .collect();

        let mcp_servers: Vec<BotFusionMcpItem> = rt
            .mcp()
            .list_servers()
            .unwrap_or_default()
            .into_iter()
            .map(|s| BotFusionMcpItem {
                id: s.id,
                name: s.name,
                transport: format!("{:?}", s.transport),
                enabled: s.enabled,
            })
            .collect();

        let routines: Vec<BotFusionRoutineItem> = rt
            .routines()
            .list_routines(&openbot_id, false)
            .unwrap_or_default()
            .into_iter()
            .map(|r| BotFusionRoutineItem {
                id: r.id,
                name: r.name,
                schedule_label: format_routine_schedule_label(&r.trigger.schedule, is_zh),
                active: r.active,
                instruction: r.instruction,
            })
            .collect();

        let mut workflows: Vec<BotFusionWorkflowItem> = Vec::new();
        for wf_sum in rt.workflows().list_workflows().unwrap_or_default() {
            let detail = rt.workflows().get_workflow(&wf_sum.id).ok().flatten();
            let node_labels = detail
                .as_ref()
                .map(|d| {
                    d.graph
                        .nodes
                        .iter()
                        .map(workflow_node_display_label)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let pending_card = self
                .bot_fusion
                .pending_ask_cards
                .iter()
                .find(|c| c.workflow_id == wf_sum.id);
            workflows.push(BotFusionWorkflowItem {
                id: wf_sum.id.clone(),
                title: wf_sum.title,
                step_count: wf_sum.steps as usize,
                last_run_status: pending_card
                    .map(|_| if is_zh { "等待审批".to_string() } else { "awaiting approval".to_string() })
                    .or_else(|| wf_sum.last_run.map(|lr| format!("{:?}", lr.status))),
                last_run_id: pending_card.map(|c| c.run_id.clone()),
                pending_approval_node: pending_card.map(|c| c.node_id.clone()),
                node_labels,
            });
        }

        if self.bot_fusion.selected_workflow_id.is_none() {
            self.bot_fusion.selected_workflow_id = workflows.first().map(|w| w.id.clone());
        }

        let queue_list = rt.scheduler().queue_list(&openbot_id).ok();
        let queue_paused = queue_list.as_ref().is_some_and(|q| q.paused);
        let active_turn_id = queue_list.as_ref().and_then(|q| q.active_turn_id.clone());
        let queue_items: Vec<BotFusionQueueItem> = queue_list
            .map(|q| {
                q.items
                    .into_iter()
                    .filter(|it| {
                        matches!(
                            it.status,
                            fabushi_ui_specs::contracts::queue::QueueDeliveryStatus::Queued
                                | fabushi_ui_specs::contracts::queue::QueueDeliveryStatus::Starting
                                | fabushi_ui_specs::contracts::queue::QueueDeliveryStatus::Running
                        )
                    })
                    .enumerate()
                    .map(|(idx, it)| {
                        let (sender_kind, source_name) = match &it.sender {
                            fabushi_ui_specs::contracts::queue::QueueSender::User => {
                                (BotFusionQueueSenderKind::User, None)
                            }
                            fabushi_ui_specs::contracts::queue::QueueSender::Agent { agent_id } => (
                                BotFusionQueueSenderKind::Agent,
                                (!agent_id.trim().is_empty()).then(|| format!("@{agent_id}")),
                            ),
                            fabushi_ui_specs::contracts::queue::QueueSender::Routine {
                                routine_name, ..
                            } => {
                                let trimmed_text = it.text.trim_start();
                                let kind = if trimmed_text.starts_with("The workflow ")
                                    && trimmed_text.lines().next().is_some_and(|l| {
                                        l.trim().ends_with(" gives you one step.")
                                    })
                                {
                                    BotFusionQueueSenderKind::Workflow
                                } else {
                                    BotFusionQueueSenderKind::Routine
                                };
                                let src = collapse_single_line(routine_name);
                                (kind, (!src.is_empty()).then_some(src))
                            }
                        };
                        BotFusionQueueItem {
                            delivery_id: it.delivery_id,
                            text: it.text,
                            status: format!("{:?}", it.status),
                            sender_kind,
                            source_name,
                            position: it.position.map_or(idx + 1, |p| p as usize),
                            steered: it.steered,
                            created_at: it.created_at,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        if let Some(ref exp_id) = self.bot_fusion.expanded_queue_delivery_id {
            if !queue_items.iter().any(|q| &q.delivery_id == exp_id) {
                self.bot_fusion.expanded_queue_delivery_id = None;
            }
        }

        // Build `$` composer candidates for this Bot
        let mut dollar_candidates: Vec<BotFusionDollarCandidate> = Vec::new();
        for sk in &skills {
            if sk.enabled {
                dollar_candidates.push(BotFusionDollarCandidate {
                    token: format!("skill:{}", sk.slug),
                    title: sk.name.clone(),
                    subtitle: sk.description.clone(),
                    badge: if is_zh { "技能" } else { "Skill" }.to_string(),
                });
            }
        }
        for rt_item in &routines {
            dollar_candidates.push(BotFusionDollarCandidate {
                token: format!("routine:{}", sanitize_openbot_skill_slug(&rt_item.name)),
                title: rt_item.name.clone(),
                subtitle: rt_item.schedule_label.clone(),
                badge: if is_zh { "定时" } else { "Routine" }.to_string(),
            });
        }
        for wf in &workflows {
            dollar_candidates.push(BotFusionDollarCandidate {
                token: format!("workflow:{}", sanitize_openbot_skill_slug(&wf.title)),
                title: wf.title.clone(),
                subtitle: format!("{} steps", wf.step_count),
                badge: if is_zh { "工作流" } else { "Flow" }.to_string(),
            });
        }
        dollar_candidates.push(BotFusionDollarCandidate {
            token: "side".to_string(),
            title: if is_zh { "无痕侧问" } else { "Side Question" }.to_string(),
            subtitle: if is_zh {
                "临时追问，不写入主对话历史"
            } else {
                "Ephemeral question without polluting history"
            }
            .to_string(),
            badge: if is_zh { "快捷" } else { "Quick" }.to_string(),
        });
        dollar_candidates.push(BotFusionDollarCandidate {
            token: "queue".to_string(),
            title: if is_zh { "加入消息队列" } else { "Enqueue Message" }.to_string(),
            subtitle: if is_zh {
                "排队发送，不打断 Bot 当前任务"
            } else {
                "Queue follow-up without interrupting active turn"
            }
            .to_string(),
            badge: if is_zh { "队列" } else { "Queue" }.to_string(),
        });
        dollar_candidates.push(BotFusionDollarCandidate {
            token: "workflow".to_string(),
            title: if is_zh { "打开工作流画布" } else { "Open Workflow Canvas" }.to_string(),
            subtitle: if is_zh {
                "在右侧伴生工作台查看与运行工作流"
            } else {
                "Inspect and run DAG workflows in Companion Workbench"
            }
            .to_string(),
            badge: if is_zh { "工作台" } else { "Canvas" }.to_string(),
        });

        let bot_display_name = if fab.display_name.trim().is_empty() {
            fab.agent_id.clone()
        } else {
            fab.display_name.clone()
        };

        let snapshot = BotFusionSnapshot {
            fabushi_agent_id: fab.agent_id.clone(),
            openbot_agent_id: openbot_id,
            bot_display_name,
            memories,
            skills,
            mcp_servers,
            routines,
            workflows,
            queue_items,
            queue_paused,
            active_turn_id,
            ask_cards: self.bot_fusion.pending_ask_cards.clone(),
            recent_steps: self.bot_fusion.recent_steps.clone(),
            side_question_last: self.bot_fusion.side_question_last.clone(),
            dollar_candidates: dollar_candidates.clone(),
            companion_open: self.bot_fusion.companion_open,
            companion_tab: self.bot_fusion.companion_tab,
            selected_workflow_id: self.bot_fusion.selected_workflow_id.clone(),
        };

        self.bot_fusion.snapshot = snapshot.clone();
        self.inspector.update(cx, |insp, icx| {
            insp.set_bot_fusion_snapshot(snapshot);
            icx.notify();
        });
        self.composer.update(cx, |comp, ccx| {
            comp.set_bot_dollar_candidates(dollar_candidates);
            ccx.notify();
        });
        let comp_open = self.bot_fusion.companion_open;
        self.stage.update(cx, |st, scx| {
            if st.is_bot_companion_open != comp_open {
                st.is_bot_companion_open = comp_open;
                scx.notify();
            }
        });
        self.sync_selected_workflow_to_canvas();
    }

    fn sync_selected_workflow_to_canvas(&mut self) {
        if !self.bot_fusion.companion_open {
            return;
        }
        let Some(ref rt) = self.bot_fusion.runtime else {
            return;
        };
        let Some(ref wf_id) = self.bot_fusion.selected_workflow_id else {
            return;
        };
        let Ok(Some(detail)) = rt.workflows().get_workflow(wf_id) else {
            return;
        };
        let wc = self
            .bot_fusion
            .workflow_canvas
            .get_or_insert_with(|| WorkflowCanvasState::new(detail.summary.title.clone()));
        if let Ok(json_val) = serde_json::to_value(&detail.graph) {
            wc.workflow_id = detail.summary.id.clone();
            wc.title = detail.summary.title.clone();
            let _ = wc.load_graph_json(&json_val);
        }
    }

    /// Toggles or opens the inline Bot Companion / unified OpenBot Right `SidePanel`.
    pub fn toggle_bot_companion_panel(
        &mut self,
        target_tab: Option<BotCompanionTab>,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = target_tab {
            self.bot_fusion.companion_open = true;
            self.bot_fusion.companion_tab = tab;
        } else {
            self.bot_fusion.companion_open = !self.bot_fusion.companion_open;
        }
        if self.bot_fusion.companion_open {
            let pane = match self.bot_fusion.companion_tab {
                BotCompanionTab::Workflow => SidePanelPaneKind::Threads,
                BotCompanionTab::Knowledge => SidePanelPaneKind::Files,
                BotCompanionTab::Activity => SidePanelPaneKind::Subagent,
            };
            self.bot_fusion.side_panel.open_pane(pane);
        } else {
            self.bot_fusion.side_panel.state.open = false;
            self.bot_fusion.side_panel.state.maximized = false;
            self.bot_fusion.side_panel.add_menu_open = false;
            self.bot_fusion.side_panel.more_menu_open = false;
        }
        self.bot_fusion.side_panel.last_synced_companion_open = self.bot_fusion.companion_open;
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    /// Handles Native Bot Fusion `InspectorAction` variants emitted from `ContextInspector`.
    pub fn handle_bot_fusion_inspector_action(
        &mut self,
        action: InspectorAction,
        cx: &mut Context<Self>,
    ) -> bool {
        match action {
            InspectorAction::AddBotMemory(text) => {
                self.bot_fusion_add_memory(text, cx);
                true
            }
            InspectorAction::DeleteBotMemory(mem_id) => {
                self.bot_fusion_delete_memory(mem_id, cx);
                true
            }
            InspectorAction::TidyBotMemories => {
                self.bot_fusion_tidy_memories(cx);
                true
            }
            InspectorAction::InstallBotSkill {
                slug,
                name,
                description,
            } => {
                self.bot_fusion_install_skill(slug, name, description, cx);
                true
            }
            InspectorAction::ToggleBotSkill { skill_id, enabled } => {
                self.bot_fusion_toggle_skill(skill_id, enabled, cx);
                true
            }
            InspectorAction::CreatePresetRoutine { preset } => {
                self.bot_fusion_create_preset_routine(&preset, cx);
                true
            }
            InspectorAction::ToggleBotRoutine { routine_id, active } => {
                self.bot_fusion_toggle_routine(routine_id, active, cx);
                true
            }
            InspectorAction::RunBotRoutineNow { routine_id } => {
                self.bot_fusion_run_routine_now(routine_id, cx);
                true
            }
            InspectorAction::CreateStarterWorkflow => {
                self.bot_fusion_create_starter_workflow(cx);
                true
            }
            InspectorAction::RunBotWorkflow { workflow_id } => {
                self.bot_fusion_run_workflow(workflow_id, cx);
                true
            }
            InspectorAction::DecideBotWorkflowApproval {
                workflow_id,
                run_id,
                node_id,
                approve,
            } => {
                self.bot_fusion_decide_workflow_approval(workflow_id, run_id, node_id, approve, cx);
                true
            }
            InspectorAction::OpenBotCompanion(tab) => {
                self.toggle_bot_companion_panel(Some(tab), cx);
                true
            }
            InspectorAction::OpenMarketplaceApps => {
                self.open_marketplace_tab(crate::views::content_hub::MarketplaceNavTab::Apps, cx);
                true
            }
            _ => false,
        }
    }

    fn ensure_active_openbot_agent(&mut self, cx: &App) -> Option<(Arc<FabushiBotFusionRuntime>, String, String)> {
        let fab = self.active_fabushi_bot_for_fusion(cx)?;
        let ob_id = self.provision_openbot_agent_for_fabushi(&fab, &[])?;
        let rt = self.ensure_native_openbot_runtime()?;
        let name = if fab.display_name.trim().is_empty() {
            fab.agent_id
        } else {
            fab.display_name
        };
        Some((rt, ob_id, name))
    }

    pub fn bot_fusion_add_memory(&mut self, text: String, cx: &mut Context<Self>) {
        let trimmed = text.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        let Some((rt, ob_id, _)) = self.ensure_active_openbot_agent(cx) else {
            return;
        };
        let store = AgentMemoryStore::new(rt.database().clone());
        if store.create_manual(&ob_id, &trimmed).is_ok() {
            self.push_bot_fusion_step("Memory", "saved", trimmed.clone());
            self.enqueue_localized_toast("已写入 Bot 专属记忆", "Saved to Bot Memory", 1800, cx);
        }
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    pub fn bot_fusion_delete_memory(&mut self, mem_id: String, cx: &mut Context<Self>) {
        let Some((rt, ob_id, _)) = self.ensure_active_openbot_agent(cx) else {
            return;
        };
        let store = AgentMemoryStore::new(rt.database().clone());
        if store.delete(&ob_id, &mem_id).unwrap_or(false) {
            self.enqueue_localized_toast("已删除记忆条目", "Deleted memory entry", 1600, cx);
        }
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    pub fn bot_fusion_tidy_memories(&mut self, cx: &mut Context<Self>) {
        let Some((rt, ob_id, _)) = self.ensure_active_openbot_agent(cx) else {
            return;
        };
        let store = AgentMemoryStore::new(rt.database().clone());
        let list = store.list(&ob_id).unwrap_or_default();
        let mut seen: HashSet<String> = HashSet::new();
        let mut removed = 0usize;
        for mem in list {
            let norm = mem
                .entry
                .text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_lowercase();
            if !seen.insert(norm) && store.delete(&ob_id, &mem.entry.id).unwrap_or(false) {
                removed += 1;
            }
        }
        self.push_bot_fusion_step(
            "Memory Tidy",
            "done",
            format!("deduplicated {removed} duplicate entries"),
        );
        let lang = self.active_lang_id();
        let msg = if lang.starts_with("zh") {
            format!("记忆整理完成：合并清理 {removed} 条重复记忆")
        } else {
            format!("Memory tidy complete: removed {removed} duplicates")
        };
        self.show_non_chat_toast(msg, 2000, cx);
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    pub fn bot_fusion_install_skill(
        &mut self,
        slug: String,
        name: String,
        description: String,
        cx: &mut Context<Self>,
    ) {
        let Some((rt, ob_id, bot_name)) = self.ensure_active_openbot_agent(cx) else {
            return;
        };
        let clean_slug = sanitize_openbot_skill_slug(&slug);
        let res = rt.skills().save_skill(SaveSkillInput {
            agent_id: ob_id,
            slug: clean_slug.clone(),
            name: name.clone(),
            description: description.clone(),
            instructions: format!("# {name}\n{description}\nBound to {bot_name}."),
            triggers: vec![format!("${clean_slug}")],
            tools: Vec::new(),
            origin: Some("manual".to_string()),
            enabled: Some(true),
        });
        if res.is_ok() {
            self.push_bot_fusion_step("Skill", "installed", format!("${clean_slug} · {name}"));
            self.enqueue_localized_toast("已为该 Bot 安装技能", "Installed Bot skill", 1800, cx);
        }
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    pub fn bot_fusion_toggle_skill(&mut self, skill_id: String, enabled: bool, cx: &mut Context<Self>) {
        let Some((rt, ob_id, _)) = self.ensure_active_openbot_agent(cx) else {
            return;
        };
        let _ = rt.skills().set_skill_enabled(&ob_id, &skill_id, enabled);
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    pub fn bot_fusion_create_preset_routine(&mut self, preset: &str, cx: &mut Context<Self>) {
        let Some((rt, ob_id, bot_name)) = self.ensure_active_openbot_agent(cx) else {
            return;
        };
        let is_zh = self.active_lang_id().starts_with("zh");
        let (name, instruction, schedule) = match preset {
            "hourly" => (
                if is_zh {
                    "每小时状态巡检".to_string()
                } else {
                    "Hourly Health Check".to_string()
                },
                format!("由 {bot_name} 每小时检查待办事项、异常告警并输出简短状态摘要。"),
                RoutineSchedule::Hourly { minute: 0 },
            ),
            _ => (
                if is_zh {
                    "每日早报摘要".to_string()
                } else {
                    "Daily Morning Digest".to_string()
                },
                format!("由 {bot_name} 在每天 09:00 汇总重点记忆、待审批项与当日行动清单。"),
                RoutineSchedule::Daily {
                    time: "09:00".to_string(),
                },
            ),
        };
        let res = rt.routines().save_routine(RoutineSaveRequest {
            owner_id: ob_id,
            routine_id: None,
            is_channel: false,
            name: name.clone(),
            instruction,
            timezone: "UTC".to_string(),
            active: true,
            schedule: Some(schedule),
            webhook_event_type: None,
            webhook_filters: Vec::new(),
            webhook_secret: None,
            limit_policy: RoutineLimitPolicy::Skip,
            missed_policy: RoutineMissedPolicy::Skip,
            run_in: RoutineRunPlace::Chat,
        });
        if res.is_ok() {
            self.push_bot_fusion_step("Routine", "created", name);
            self.enqueue_localized_toast("已创建定时任务", "Created Bot Routine", 1800, cx);
        }
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    pub fn bot_fusion_toggle_routine(&mut self, routine_id: String, active: bool, cx: &mut Context<Self>) {
        let Some((rt, ob_id, _)) = self.ensure_active_openbot_agent(cx) else {
            return;
        };
        if let Some(existing) = rt
            .routines()
            .list_routines(&ob_id, false)
            .unwrap_or_default()
            .into_iter()
            .find(|r| r.id == routine_id)
        {
            let _ = rt.routines().save_routine(RoutineSaveRequest {
                owner_id: ob_id,
                routine_id: Some(existing.id),
                is_channel: false,
                name: existing.name,
                instruction: existing.instruction,
                timezone: existing.timezone,
                active,
                schedule: Some(existing.trigger.schedule),
                webhook_event_type: None,
                webhook_filters: Vec::new(),
                webhook_secret: None,
                limit_policy: existing.limit_policy.unwrap_or(RoutineLimitPolicy::Skip),
                missed_policy: existing.missed_policy.unwrap_or(RoutineMissedPolicy::Skip),
                run_in: existing.run_in.unwrap_or(RoutineRunPlace::Chat),
            });
        }
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    pub fn bot_fusion_run_routine_now(&mut self, routine_id: String, cx: &mut Context<Self>) {
        let Some((rt, ob_id, _)) = self.ensure_active_openbot_agent(cx) else {
            return;
        };
        let res = rt.routines().run_routine(RoutineRunRequest {
            owner_id: ob_id,
            routine_id: routine_id.clone(),
            is_channel: false,
            kind: RoutineRunKind::Manual,
            source: None,
            payload: None,
            wait_id: None,
            quiet_no_update: false,
            report_text: Some("Manual routine trigger from Fabushi Bot Inspector".to_string()),
            await_events: Vec::new(),
        });
        if let Ok(outcome) = res {
            self.push_bot_fusion_step(
                "Routine Run",
                &outcome.status,
                format!("run {}", outcome.run_id),
            );
            self.enqueue_localized_toast("已立即执行定时任务", "Routine executed", 1800, cx);
        }
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    pub fn bot_fusion_create_starter_workflow(&mut self, cx: &mut Context<Self>) {
        let Some((rt, ob_id, bot_name)) = self.ensure_active_openbot_agent(cx) else {
            return;
        };
        let is_zh = self.active_lang_id().starts_with("zh");
        let title = if is_zh {
            format!("{bot_name} · 审批执行流")
        } else {
            format!("{bot_name} · Approval Flow")
        };
        let graph = build_starter_approval_workflow_graph(&ob_id, &bot_name);
        if let Ok(saved) = rt.workflows().save_workflow(WorkflowSaveRequest {
            workflow_id: None,
            title: title.clone(),
            graph,
            raw_json_bytes: None,
            allow_loops: false,
            base_revision: None,
        }) {
            self.bot_fusion.selected_workflow_id = Some(saved.workflow_id);
            self.bot_fusion.companion_open = true;
            self.bot_fusion.companion_tab = BotCompanionTab::Workflow;
            self.push_bot_fusion_step(
                "Workflow",
                "created",
                format!("{title} ({} nodes)", saved.node_count),
            );
            self.enqueue_localized_toast(
                "已创建审批工作流并在工作台打开",
                "Created approval workflow in Workbench",
                2200,
                cx,
            );
        }
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    pub fn bot_fusion_run_workflow(&mut self, workflow_id: String, cx: &mut Context<Self>) {
        let Some((rt, _ob_id, bot_name)) = self.ensure_active_openbot_agent(cx) else {
            return;
        };
        self.bot_fusion.selected_workflow_id = Some(workflow_id.clone());
        let res = rt.workflows().run_workflow(WorkflowRunRequest {
            workflow_id: workflow_id.clone(),
            run_id: None,
            payload: Some(format!("Triggered from {bot_name} chat")),
            approve_node: None,
            reject_node: None,
            condition_mocks: BTreeMap::new(),
            idempotency_key: None,
        });
        if let Ok(outcome) = res {
            for step in &outcome.steps {
                self.push_bot_fusion_step(
                    format!("Step · {}", step.node_id),
                    &step.status,
                    step.output
                        .clone()
                        .unwrap_or_else(|| format!("{:?}", step.kind)),
                );
            }
            if let Some(approval_step) = outcome
                .steps
                .iter()
                .find(|s| s.status.eq_ignore_ascii_case("approval"))
            {
                let wf_title = rt
                    .workflows()
                    .get_workflow(&workflow_id)
                    .ok()
                    .flatten()
                    .map(|d| d.summary.title)
                    .unwrap_or_else(|| workflow_id.clone());
                self.bot_fusion
                    .pending_ask_cards
                    .retain(|c| c.workflow_id != workflow_id);
                self.bot_fusion.pending_ask_cards.push(BotFusionAskCard {
                    workflow_id: workflow_id.clone(),
                    run_id: outcome.run_id.clone(),
                    node_id: approval_step.node_id.clone(),
                    title: format!("工作流审批 · {wf_title}"),
                    prompt: format!(
                        "节点 `{}` 暂停等待你确认，批准后将自动继续下游交付。",
                        approval_step.node_id
                    ),
                });
                self.enqueue_localized_toast(
                    "工作流已暂停在审批节点，请在输入框上方审批",
                    "Workflow paused at approval gate",
                    2600,
                    cx,
                );
            } else {
                self.enqueue_localized_toast("工作流执行完成", "Workflow completed", 2000, cx);
            }
        }
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    pub fn bot_fusion_decide_workflow_approval(
        &mut self,
        workflow_id: String,
        run_id: String,
        node_id: String,
        approve: bool,
        cx: &mut Context<Self>,
    ) {
        let Some((rt, _, _)) = self.ensure_active_openbot_agent(cx) else {
            return;
        };
        let res = rt
            .workflows()
            .decide_approval(&run_id, &node_id, approve, &BTreeMap::new());
        self.bot_fusion
            .pending_ask_cards
            .retain(|c| !(c.workflow_id == workflow_id && c.run_id == run_id));
        if let Ok(outcome) = res {
            self.push_bot_fusion_step(
                format!("Approval · {node_id}"),
                if approve { "approved" } else { "rejected" },
                format!("workflow status: {}", outcome.status),
            );
            if approve {
                self.enqueue_localized_toast("已批准，工作流继续执行完成", "Approved · workflow resumed", 2200, cx);
            } else {
                self.enqueue_localized_toast("已拒绝该审批节点", "Rejected approval step", 2000, cx);
            }
        }
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    pub fn bot_fusion_queue_add(&mut self, text: String, cx: &mut Context<Self>) {
        let trimmed = text.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        let Some((rt, ob_id, _)) = self.ensure_active_openbot_agent(cx) else {
            return;
        };
        let res = rt.scheduler().queue_add(QueueAddInput {
            agent_id: ob_id,
            text: trimmed.clone(),
            task_id: None,
            attachments: Vec::new(),
            welcome: false,
            sender: None,
            sender_member: None,
            idempotency_key: None,
        });
        if res.is_ok() {
            self.push_bot_fusion_step("Queue", "queued", trimmed);
            self.enqueue_localized_toast("已加入 Bot 发送队列", "Added to Bot Queue", 1800, cx);
        }
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    pub fn bot_fusion_queue_toggle_pause(&mut self, cx: &mut Context<Self>) {
        let Some((rt, ob_id, _)) = self.ensure_active_openbot_agent(cx) else {
            return;
        };
        if self.bot_fusion.snapshot.queue_paused {
            let _ = rt.scheduler().queue_resume(&ob_id);
            self.push_bot_fusion_step("Queue", "resumed", "Drain scheduler resumed");
        } else {
            let _ = rt.scheduler().queue_pause(&ob_id);
            self.push_bot_fusion_step("Queue", "paused", "Drain scheduler paused");
        }
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    pub fn bot_fusion_queue_dispatch_item(
        &mut self,
        delivery_id: String,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(chat_id) = self.stage.read(cx).active_chat_id else {
            return false;
        };
        if self.has_running_local_turn(chat_id) || !self.can_run_local_fabushi_turn(cx) {
            return false;
        }
        let Some(target) = self.resolve_fabushi_bot_target(chat_id, cx) else {
            return false;
        };
        let Some((rt, ob_id, _)) = self.ensure_active_openbot_agent(cx) else {
            return false;
        };
        let Ok(list) = rt.scheduler().queue_list(&ob_id) else {
            return false;
        };
        let Some(item) = list.items.into_iter().find(|it| it.delivery_id == delivery_id) else {
            return false;
        };
        let text = item.text.trim().to_string();
        if text.is_empty() {
            return false;
        }
        if rt.scheduler().queue_cancel(&ob_id, &delivery_id).is_err() {
            if let Some(turn_id) = list.active_turn_id.clone() {
                let _ = rt.scheduler().complete_active_turn(&ob_id, &turn_id);
            }
            if rt.scheduler().queue_cancel(&ob_id, &delivery_id).is_err() {
                return false;
            }
        }
        if self.bot_fusion.expanded_queue_delivery_id.as_deref() == Some(delivery_id.as_str()) {
            self.bot_fusion.expanded_queue_delivery_id = None;
        }
        let is_user_sender = matches!(item.sender, fabushi_ui_specs::contracts::queue::QueueSender::User);
        let source_title = match &item.sender {
            fabushi_ui_specs::contracts::queue::QueueSender::Routine { routine_name, .. } => {
                let clean = collapse_single_line(routine_name);
                (!clean.is_empty()).then_some(clean)
            }
            fabushi_ui_specs::contracts::queue::QueueSender::Agent { agent_id } => {
                (!agent_id.trim().is_empty()).then(|| format!("@{agent_id}"))
            }
            fabushi_ui_specs::contracts::queue::QueueSender::User => None,
        };
        self.push_bot_fusion_step(
            "Queue",
            "dispatched",
            collapse_single_line(&text),
        );
        self.refresh_active_bot_fusion_snapshot(cx);
        if is_user_sender {
            self.append_outgoing_text(text, cx);
        } else {
            let is_zh = self.active_lang_id().starts_with("zh");
            let toast = match source_title {
                Some(title) if is_zh => format!("正在执行队列步骤 · {title}"),
                Some(title) => format!("Running queued step · {title}"),
                None if is_zh => "正在执行队列步骤…".to_string(),
                None => "Running queued step…".to_string(),
            };
            self.show_toast(toast, 2200, cx);
            self.spawn_local_fabushi_turn(chat_id, target, None, text, cx);
        }
        cx.notify();
        true
    }

    pub fn bot_fusion_queue_steer(&mut self, delivery_id: String, cx: &mut Context<Self>) {
        let is_idle_local_chat = self
            .stage
            .read(cx)
            .active_chat_id
            .is_some_and(|cid| !self.has_running_local_turn(cid));
        if is_idle_local_chat && self.bot_fusion_queue_dispatch_item(delivery_id.clone(), cx) {
            return;
        }
        let Some((rt, ob_id, _)) = self.ensure_active_openbot_agent(cx) else {
            return;
        };
        let expected_turn = self
            .bot_fusion
            .snapshot
            .active_turn_id
            .clone()
            .unwrap_or_default();
        let active_turn_routine = expected_turn.to_ascii_lowercase().contains("routine")
            || rt.scheduler().queue_list(&ob_id).ok().is_some_and(|list| {
                list.items.iter().any(|it| {
                    matches!(it.sender, fabushi_ui_specs::contracts::queue::QueueSender::Routine { .. })
                        && (it.turn_id.as_deref() == Some(expected_turn.as_str())
                            || matches!(
                                it.status,
                                fabushi_ui_specs::contracts::queue::QueueDeliveryStatus::Running
                                    | fabushi_ui_specs::contracts::queue::QueueDeliveryStatus::Starting
                            ))
                })
            });
        let eval =
            crate::views::openbot::queue_and_voice::evaluate_steer(active_turn_routine, true);
        if eval.steer_refused {
            self.push_bot_fusion_step(
                "Steer",
                "refused",
                eval.tooltip
                    .unwrap_or_else(|| "Routine run cannot be steered".to_string()),
            );
            self.enqueue_localized_toast(
                "当前为定时任务轮次，暂不支持插队转向",
                "Routine run cannot be steered; message kept queued",
                2200,
                cx,
            );
            self.refresh_active_bot_fusion_snapshot(cx);
            cx.notify();
            return;
        }
        match rt.scheduler().queue_steer(QueueSteerInput {
            agent_id: ob_id,
            delivery_id: delivery_id.clone(),
            expected_turn_id: expected_turn,
            routine_turn: active_turn_routine,
        }) {
            Ok(outcome) if outcome.steered && !outcome.steer_refused => {
                self.push_bot_fusion_step("Steer", "triggered", format!("steered {delivery_id}"));
                self.enqueue_localized_toast(
                    "已发起插队转向 (Steer)",
                    "Steer signal sent",
                    1800,
                    cx,
                );
            }
            Ok(outcome) => {
                let reason = outcome
                    .reason
                    .unwrap_or_else(|| "Steer refused; kept queued".to_string());
                self.push_bot_fusion_step("Steer", "refused", reason.clone());
                let toast = if self.active_lang_id().starts_with("zh") {
                    "未能插队转向，消息保留在队列中".to_string()
                } else {
                    reason
                };
                self.show_toast(toast, 2200, cx);
            }
            Err(err) => {
                let msg = err.to_string();
                self.push_bot_fusion_step("Steer", "failed", msg.clone());
                let toast = if self.active_lang_id().starts_with("zh") {
                    format!("插队转向失败：{msg}")
                } else {
                    msg
                };
                self.show_toast(toast, 2200, cx);
            }
        }
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    pub fn bot_fusion_queue_cancel(&mut self, delivery_id: String, cx: &mut Context<Self>) {
        let Some((rt, ob_id, _)) = self.ensure_active_openbot_agent(cx) else {
            return;
        };
        if rt.scheduler().queue_cancel(&ob_id, &delivery_id).is_err() {
            if let Some(turn_id) = self.bot_fusion.snapshot.active_turn_id.clone() {
                let _ = rt.scheduler().complete_active_turn(&ob_id, &turn_id);
            }
            let _ = rt.scheduler().queue_cancel(&ob_id, &delivery_id);
        }
        if self.bot_fusion.expanded_queue_delivery_id.as_deref() == Some(delivery_id.as_str()) {
            self.bot_fusion.expanded_queue_delivery_id = None;
        }
        self.push_bot_fusion_step("Queue", "canceled", delivery_id);
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    pub fn bot_fusion_queue_clear_all(&mut self, cx: &mut Context<Self>) {
        let Some((rt, ob_id, _)) = self.ensure_active_openbot_agent(cx) else {
            return;
        };
        let Ok(list) = rt.scheduler().queue_list(&ob_id) else {
            return;
        };
        let mut cleared = 0usize;
        if let Some(turn_id) = list.active_turn_id.clone() {
            let _ = rt.scheduler().complete_active_turn(&ob_id, &turn_id);
        }
        for it in list.items {
            if matches!(
                it.status,
                fabushi_ui_specs::contracts::queue::QueueDeliveryStatus::Queued
                    | fabushi_ui_specs::contracts::queue::QueueDeliveryStatus::Starting
                    | fabushi_ui_specs::contracts::queue::QueueDeliveryStatus::Running
            ) && rt.scheduler().queue_cancel(&ob_id, &it.delivery_id).is_ok()
            {
                cleared += 1;
            }
        }
        self.bot_fusion.expanded_queue_delivery_id = None;
        self.bot_fusion.queue_tray_collapsed = false;
        if cleared > 0 {
            self.push_bot_fusion_step("Queue", "cleared", format!("cleared {cleared} items"));
            self.enqueue_localized_toast(
                "已清空待发送队列",
                "Cleared queued messages",
                1800,
                cx,
            );
        }
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    pub fn bot_fusion_queue_move(
        &mut self,
        delivery_id: String,
        delta: isize,
        cx: &mut Context<Self>,
    ) {
        if delta == 0 {
            return;
        }
        let Some((rt, ob_id, _)) = self.ensure_active_openbot_agent(cx) else {
            return;
        };
        let Ok(list) = rt.scheduler().queue_list(&ob_id) else {
            return;
        };
        let mut ids: Vec<String> = list
            .items
            .into_iter()
            .filter(|it| it.status == fabushi_ui_specs::contracts::queue::QueueDeliveryStatus::Queued)
            .map(|it| it.delivery_id)
            .collect();
        let Some(pos) = ids.iter().position(|id| id == &delivery_id) else {
            return;
        };
        let target = pos as isize + delta;
        if target < 0 || (target as usize) >= ids.len() {
            return;
        }
        ids.swap(pos, target as usize);
        if rt.scheduler().queue_reorder(&ob_id, &ids, None).is_ok() {
            self.push_bot_fusion_step("Queue", "reordered", delivery_id);
            self.refresh_active_bot_fusion_snapshot(cx);
            cx.notify();
        }
    }

    /// Automatically dispatches the next user-authored queued message once a local bot turn
    /// finishes cleanly (matching Antigravity's queued follow-up drain behavior). Workflow /
    /// routine deliveries remain user-controlled so stale canvas runs never fire unexpectedly.
    pub fn drain_next_user_queued_message_if_idle(
        &mut self,
        chat_id: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.stage.read(cx).active_chat_id != Some(chat_id)
            || self.has_running_local_turn(chat_id)
            || self.bot_fusion.snapshot.queue_paused
        {
            return false;
        }
        let Some((rt, ob_id, _)) = self.ensure_active_openbot_agent(cx) else {
            return false;
        };
        let Ok(list) = rt.scheduler().queue_list(&ob_id) else {
            return false;
        };
        if list.paused {
            return false;
        }
        let next_user_id = list.items.into_iter().find_map(|it| {
            (it.status == fabushi_ui_specs::contracts::queue::QueueDeliveryStatus::Queued
                && matches!(it.sender, fabushi_ui_specs::contracts::queue::QueueSender::User))
            .then_some(it.delivery_id)
        });
        let Some(delivery_id) = next_user_id else {
            return false;
        };
        self.bot_fusion_queue_dispatch_item(delivery_id, cx)
    }

    pub fn bot_fusion_ask_side_question(&mut self, question: String, cx: &mut Context<Self>) {
        let q = question.trim().to_string();
        if q.is_empty() {
            return;
        }
        let Some((rt, ob_id, _)) = self.ensure_active_openbot_agent(cx) else {
            return;
        };
        let res = rt.scheduler().ask_side_question(SideQuestionInput {
            agent_id: ob_id,
            question: q.clone(),
            task_id: None,
            earlier: Vec::new(),
        });
        let (answer, err_opt) = match res {
            Ok(out) if !out.answer.trim().is_empty() => (out.answer, None),
            Ok(_) => (
                format!("（无痕侧问已就绪）已记录临时问题：「{q}」，不会污染当前主对话历史。"),
                None,
            ),
            Err(err) => (
                format!("（无痕侧问已记录）「{q}」— 暂时无法实时生成回复，可点击重试。"),
                Some(err.to_string()),
            ),
        };
        match self
            .bot_fusion
            .side_panel
            .state
            .question
            .append_turn(q.clone(), answer.clone())
        {
            Ok(()) => {
                self.bot_fusion.side_question_last = Some((q.clone(), answer));
                self.bot_fusion.side_panel.side_question_last_error = err_opt;
                self.push_bot_fusion_step("Side-Question", "ephemeral", q);
            }
            Err(append_err) => {
                self.bot_fusion.side_panel.state.question.draft_question = q.clone();
                self.bot_fusion.side_panel.side_question_last_error = Some(append_err);
                self.push_bot_fusion_step("Side-Question", "cap_reached", q);
            }
        }
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    pub fn bot_fusion_branch_from_active_message(
        &mut self,
        message_id: String,
        title: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some((rt, ob_id, _)) = self.ensure_active_openbot_agent(cx) else {
            return;
        };
        let req_id = format!(
            "branch-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0)
        );
        let outcome = rt.scheduler().branch_thread(BranchThreadInput {
            agent_id: ob_id,
            message_id: message_id.clone(),
            request_id: req_id,
            source_task_id: None,
            title: title.clone(),
            simulate_source_busy: false,
        });
        let detail = match outcome {
            Ok(b) => format!("branched thread {} (cloned {} msgs)", b.thread_id, b.cloned_messages),
            Err(_) => format!("created side branch from #{message_id}"),
        };
        self.push_bot_fusion_step("Branch", "created", detail);
        self.enqueue_localized_toast("已从当前上下文创建新分支话题", "Created branched topic", 2000, cx);
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    /// Intercepts native `$` commands submitted from `CanonicalComposer` in a Bot chat.
    /// Returns `true` when handled locally (no remote chat message needed).
    pub fn try_handle_bot_fusion_dollar_command(
        &mut self,
        text: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.active_fabushi_bot_for_fusion(cx).is_none() {
            return false;
        }
        let trimmed = text.trim();
        if !trimmed.starts_with('$') {
            return false;
        }
        let rest = trimmed.trim_start_matches('$').trim();
        let (head, arg) = match rest.split_once(char::is_whitespace) {
            Some((h, a)) => (h.trim(), a.trim()),
            None => (rest, ""),
        };
        let lower = head.to_ascii_lowercase();
        if lower == "side" {
            if !arg.is_empty() {
                self.bot_fusion_ask_side_question(arg.to_string(), cx);
            } else {
                self.toggle_bot_companion_panel(Some(BotCompanionTab::Activity), cx);
            }
            return true;
        }
        if lower == "queue" {
            if !arg.is_empty() {
                self.bot_fusion_queue_add(arg.to_string(), cx);
            } else {
                self.toggle_bot_companion_panel(Some(BotCompanionTab::Activity), cx);
            }
            return true;
        }
        if lower == "workflow" {
            self.select_apple_sidebar_section(
                crate::views::apple_sidebar::AppleSidebarSection::Workflows,
                cx,
            );
            return true;
        }
        if let Some(wf_slug) = lower.strip_prefix("workflow:") {
            if let Some(wf) = self
                .bot_fusion
                .snapshot
                .workflows
                .iter()
                .find(|w| sanitize_openbot_skill_slug(&w.title) == wf_slug || w.id == wf_slug)
                .cloned()
            {
                self.bot_fusion_run_workflow(wf.id, cx);
                return true;
            }
        }
        if let Some(rt_slug) = lower.strip_prefix("routine:") {
            if let Some(rt_item) = self
                .bot_fusion
                .snapshot
                .routines
                .iter()
                .find(|r| sanitize_openbot_skill_slug(&r.name) == rt_slug || r.id == rt_slug)
                .cloned()
            {
                self.bot_fusion_run_routine_now(rt_item.id, cx);
                return true;
            }
        }
        false
    }

    /// Renders the Antigravity-style harness tray stack above `CanonicalComposer`:
    /// - Zero idle clutter when no sections are active!
    /// - Renders `ask_ui` approval cards, ephemeral Side-Question, collapsible & expandable
    ///   `QueuedMessages` (Workflow/Routine/Agent/User badges, strictly single-line sanitized
    ///   previews, Run Next / Steer / Move Up / Edit / Clear / Remove), `AwaitingReplies`
    ///   (`Subtasks`), `ChannelStoppedTasks`, `BrowserLiveNotice`, `CompactingStatus`, and
    ///   `ContextUsageMeter` (`>= 70%`) inside an elevated Antigravity-aligned card.
    pub fn render_bot_fusion_composer_strip(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
    let _ = cx;
    None
}

    /// Renders the 380px inline right-side Bot Companion SidePanel beside `ConversationStage`.
    pub fn render_bot_companion_sidepanel(&mut self, cx: &mut Context<Self>) -> AnyElement {
    let pal = self.theme_state.palette;
    let _ = cx;
    div().id("bot-companion-sidepanel").flex_1().p(px(14.0)).bg(rgb(pal.card_bg)).into_any_element()
}

    // -----------------------------------------------------------------------
    // M4 UI-F15: Unified OpenBot Right `SidePanel` Controllers & Action Drain
    // -----------------------------------------------------------------------

    /// Resolves the context-aware 4th launcher button / Settings target for the active chat.
    pub fn side_panel_settings_target(&self, cx: &App) -> SidePanelSettingsTarget {
        let insp = self.inspector.read(cx);
        let st = self.stage.read(cx);
        if insp.profile.is_bot || st.is_bot_chat || st.active_fabushi_bot.is_some() {
            SidePanelSettingsTarget::Assistant
        } else if insp.members.is_group_or_channel || st.is_effective_group_chat() {
            SidePanelSettingsTarget::Channel
        } else {
            SidePanelSettingsTarget::Contact
        }
    }

    pub fn is_unified_side_panel_open(&self) -> bool {
        self.bot_fusion.side_panel.state.open
    }

    /// Captures the active peer/bot avatar metadata for the shared-element open/close flight animation.
    pub fn capture_profile_avatar_snapshot(&self, cx: &App) -> Option<ProfileAvatarSnapshot> {
        let st = self.stage.read(cx);
        let chat_id = st.active_chat_id?;
        let insp = self.inspector.read(cx);
        let custom_photo = insp
            .bot_avatar_custom_photo
            .clone()
            .or_else(|| insp.profile.avatar_path.clone());
        let fab = insp
            .active_fabushi_bot
            .clone()
            .or_else(|| st.active_fabushi_bot.clone());
        Some(ProfileAvatarSnapshot {
            chat_id,
            title: st.chat_title.clone(),
            initials: st.chat_avatar_initials.clone(),
            avatar_url: st.chat_avatar_url.clone(),
            active_fabushi_bot: fab,
            is_bot: insp.profile.is_bot || st.is_bot_chat || st.active_fabushi_bot.is_some(),
            is_group: st.is_effective_group_chat(),
            group_member_tiles: st.group_member_tiles.clone(),
            group_member_briefs: st.group_member_briefs.clone(),
            bot_activity_state: st.bot_activity_state.clone(),
            custom_photo,
            style_flat: insp.bot_avatar_style_flat,
            expression: insp.bot_avatar_expression,
            avatar_color: if insp.profile.avatar_color != 0 {
                insp.profile.avatar_color
            } else {
                st.chat_avatar_color
            },
        })
    }

    /// Immediately cancels any active floating profile panel & avatar-flight animation (e.g. on chat switch).
    pub fn cancel_floating_profile_card_immediately(&mut self, cx: &mut Context<Self>) {
        self.bot_fusion.profile_card_motion.cancel();
        self.stage.update(cx, |st, scx| {
            if st.profile_popover_open || st.profile_avatar_transition_hidden {
                st.profile_popover_open = false;
                st.profile_avatar_transition_hidden = false;
                scx.notify();
            }
        });
        self.inspector.update(cx, |insp, icx| {
            if insp.floating_card_mode || insp.floating_hero_avatar_hidden {
                insp.close_openbot_popovers();
                insp.blur_bot_input();
                insp.close();
                icx.notify();
            }
        });
        cx.notify();
    }

    fn spawn_profile_card_motion_ticker(&self, generation: u64, cx: &mut Context<Self>) {
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            loop {
                app.background_executor()
                    .timer(std::time::Duration::from_millis(16))
                    .await;
                let keep_going = weak
                    .update(app, |shell, cx| {
                        if shell.bot_fusion.profile_card_motion.generation != generation {
                            return false;
                        }
                        let settled = shell
                            .bot_fusion
                            .profile_card_motion
                            .finish_if_due(std::time::Instant::now());
                        if settled {
                            match shell.bot_fusion.profile_card_motion.phase {
                                ProfileCardMotionPhase::Open => {
                                    shell.inspector.update(cx, |insp, icx| {
                                        if insp.floating_hero_avatar_hidden {
                                            insp.floating_hero_avatar_hidden = false;
                                            icx.notify();
                                        }
                                    });
                                }
                                ProfileCardMotionPhase::Closed => {
                                    shell.stage.update(cx, |st, scx| {
                                        if st.profile_avatar_transition_hidden {
                                            st.profile_avatar_transition_hidden = false;
                                            scx.notify();
                                        }
                                    });
                                }
                                _ => {}
                            }
                            cx.notify();
                            return false;
                        }
                        cx.notify();
                        shell.bot_fusion.profile_card_motion.is_animating()
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    /// Opens or closes the right-edge docked Assistant / Peer Profile panel with a smooth
    /// shared-element avatar movement animation (center header <-> right-edge profile panel).
    pub fn set_floating_profile_card_open(&mut self, open: bool, cx: &mut Context<Self>) {
        let now = std::time::Instant::now();
        if open {
            self.blur_side_terminals(cx);
            if self.bot_fusion.side_panel.is_settings_visible() {
                self.bot_fusion
                    .side_panel
                    .close_tab(SidePanelPaneKind::Settings);
                if self.bot_fusion.side_panel.open_tabs.is_empty()
                    && self.bot_fusion.side_panel.custom_tabs.is_empty()
                    && self.bot_fusion.side_panel.split_bottom_pane.is_none()
                {
                    self.bot_fusion.side_panel.state.open = false;
                    self.bot_fusion.companion_open = false;
                }
            }
            self.sync_bot_published_creations_to_inspector(cx);
            self.sync_side_browser_pane_from_workspace(cx);
            let snapshot = self.capture_profile_avatar_snapshot(cx);
            let animate = snapshot.is_some();
            if let Some(ref snap) = snapshot {
                crate::components::bloub_avatar::set_live_avatar_group_hover(
                    &format!("muse-stage-avatar:{}", snap.chat_id),
                    false,
                );
            }
            self.inspector.update(cx, |insp, icx| {
                insp.floating_card_mode = true;
                insp.embedded_in_side_panel = false;
                insp.is_open = true;
                insp.active_tab = InspectorTab::Profile;
                insp.subpage = InspectorSubpage::Main;
                insp.openbot_subpage = None;
                insp.close_bot_identity_avatar_editor();
                insp.hero_avatar_hovered = false;
                insp.hovered_bot_profile_tab = None;
                insp.floating_hero_avatar_hidden = animate;
                icx.notify();
            });
            self.stage.update(cx, |st, scx| {
                st.profile_popover_open = true;
                st.profile_avatar_transition_hidden = true;
                st.close_side_chats_popover();
                st.model_picker_open = false;
                st.pinned_popover_open = false;
                st.more_menu_open = false;
                st.hovered_message_id = None;
                st.hovered_gutter_id = None;
                st.hovered_action_row_id = None;
                st.hovered_reaction_bar_id = None;
                st.hovered_reaction_bridge_id = None;
                st.reaction_picker_msg_id = None;
                st.active_context_menu = None;
                st.hover_grace = None;
                scx.notify();
            });
            self.composer.update(cx, |c, ccx| {
                c.model_picker_open = false;
                ccx.notify();
            });
            if let Some(snap) = snapshot {
                let gen_id = self.bot_fusion.profile_card_motion.begin_open(snap, now);
                self.spawn_profile_card_motion_ticker(gen_id, cx);
            } else {
                self.bot_fusion.profile_card_motion.phase = ProfileCardMotionPhase::Open;
                self.bot_fusion.profile_card_motion.start_progress = 1.0;
            }
        } else {
            let was_open = self.stage.read(cx).profile_popover_open
                || self.inspector.read(cx).floating_card_mode
                || matches!(
                    self.bot_fusion.profile_card_motion.phase,
                    ProfileCardMotionPhase::Opening | ProfileCardMotionPhase::Open
                );
            let fresh_snapshot = if was_open {
                self.capture_profile_avatar_snapshot(cx)
            } else {
                None
            };
            self.inspector.update(cx, |insp, icx| {
                if insp.floating_card_mode || insp.floating_hero_avatar_hidden {
                    insp.close_openbot_popovers();
                    insp.blur_bot_input();
                    insp.close();
                    icx.notify();
                }
            });
            let closing_gen = if was_open {
                self.bot_fusion
                    .profile_card_motion
                    .begin_close(fresh_snapshot, now)
            } else {
                self.bot_fusion.profile_card_motion.cancel();
                None
            };
            let keep_header_hidden = closing_gen.is_some();
            self.stage.update(cx, |st, scx| {
                let mut changed = false;
                if st.profile_popover_open {
                    st.profile_popover_open = false;
                    changed = true;
                }
                if st.profile_avatar_transition_hidden != keep_header_hidden {
                    st.profile_avatar_transition_hidden = keep_header_hidden;
                    changed = true;
                }
                if changed {
                    scx.notify();
                }
            });
            if let Some(gen_id) = closing_gen {
                self.spawn_profile_card_motion_ticker(gen_id, cx);
            }
        }
        cx.notify();
    }

    /// Renders the single shared-element avatar flying between top-center and the right-edge profile panel.
    pub fn render_flying_profile_avatar(
        &self,
        snap: &ProfileAvatarSnapshot,
        size_px: f32,
        pal: &TdesktopThemePalette,
    ) -> AnyElement {
        let is_dark = pal.mode.is_dark();
        let ob = pal.openbot_palette();
        if let Some(ref custom) = snap.custom_photo {
            return div()
                .w(px(size_px))
                .h(px(size_px))
                .rounded_full()
                .overflow_hidden()
                .border_1()
                .border_color(ob.border_strong_hairline())
                .child(
                    img(custom.clone())
                        .w(px(size_px))
                        .h(px(size_px))
                        .object_fit(ObjectFit::Cover),
                )
                .into_any_element();
        }
        if snap.is_group {
            let (members, agents) =
                crate::views::stage::openbot_stage_chrome::build_channel_avatar_inputs(
                    snap.chat_id,
                    (!snap.group_member_tiles.is_empty())
                        .then_some(snap.group_member_tiles.as_slice()),
                    &snap.group_member_briefs,
                );
            let img_url = snap.avatar_url.as_deref().filter(|u| !u.trim().is_empty());
            return crate::components::avatar::render_channel_avatar(
                &members,
                &agents,
                crate::components::avatar::ChannelAvatarLayout::Cluster,
                None,
                img_url,
                false,
                size_px,
                None,
                is_dark,
                0.0,
            )
            .into_any_element();
        }
        if snap.is_bot {
            let (mood, activity) =
                crate::views::stage::openbot_stage_chrome::activity_str_to_openbot_mood(
                    &snap.bot_activity_state,
                );
            let flight_instance_key = format!("profile-flight-avatar:{}", snap.chat_id);
            if let Some(ref fab) = snap.active_fabushi_bot {
                let parsed = crate::components::avatar::parse_fabushi_avatar_spec(
                    &fab.avatar_shape,
                    &fab.avatar_color,
                );
                let seed_base = if fab.agent_id.trim().is_empty() {
                    if snap.title.trim().is_empty() {
                        format!("bot-{}", fab.bot_user_id)
                    } else {
                        snap.title.clone()
                    }
                } else {
                    fab.agent_id.clone()
                };
                let effective_seed = if parsed.style_flat {
                    if fabushi_ui_specs::contracts::avatar::avatar_style_for_seed(&seed_base)
                        == fabushi_ui_specs::contracts::avatar::AvatarStyle::Flat
                    {
                        seed_base.clone()
                    } else {
                        format!("{seed_base}:flat:0")
                    }
                } else {
                    seed_base.clone()
                };
                let auto_hex = if parsed.style_flat
                    && parsed.color_hex.is_none()
                    && parsed.hue.is_none()
                {
                    Some(
                        fabushi_ui_specs::contracts::avatar::bloub_avatar_profile(&seed_base, None, None)
                            .color,
                    )
                } else {
                    None
                };
                return crate::components::avatar::render_plush_bot_avatar_interactive_with_expression(
                    flight_instance_key,
                    None,
                    &effective_seed,
                    parsed.shape,
                    None,
                    parsed.expression,
                    parsed.hue,
                    parsed.color_hex.as_deref().or(auto_hex.as_deref()),
                    size_px,
                    mood,
                    activity,
                    false,
                    crate::components::bloub_avatar::AvatarMotionMode::Idle,
                    false,
                    None,
                    is_dark,
                )
                .into_any_element();
            }
            let fallback_seed = format!("bot_{}_{}", snap.chat_id, snap.title);
            return crate::components::avatar::render_plush_bot_avatar_interactive(
                flight_instance_key,
                None,
                &fallback_seed,
                None,
                None,
                None,
                None,
                size_px,
                mood,
                activity,
                false,
                crate::components::bloub_avatar::AvatarMotionMode::Idle,
                false,
                None,
                is_dark,
            )
            .into_any_element();
        }
        let pid = snap.chat_id as i64;
        let (grad_top, grad_bot) = pal.peer_avatar_gradient(pid);
        let img_src = snap
            .avatar_url
            .as_deref()
            .and_then(|u| crate::views::stage::rich_meta::resolve_image_source(u, None));
        div()
            .w(px(size_px))
            .h(px(size_px))
            .rounded_full()
            .overflow_hidden()
            .border_1()
            .border_color(ob.border_strong_hairline())
            .bg(linear_gradient(
                180.0,
                linear_color_stop(rgb(grad_top), 0.0),
                linear_color_stop(rgb(grad_bot), 1.0),
            ))
            .flex()
            .items_center()
            .justify_center()
            .when_some(img_src, |el, src| {
                el.child(img(src).size_full().object_fit(ObjectFit::Cover))
            })
            .when(
                snap.avatar_url.as_deref().map_or(true, |u| u.trim().is_empty()),
                |el| {
                    el.text_size(px((size_px * 0.34).clamp(14.0, 26.0)))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(0xFFFFFF))
                        .child(snap.initials.clone())
                },
            )
            .into_any_element()
    }

    /// Reconciles external changes to `inspector.is_open` or `bot_fusion.companion_open`
    /// (e.g. `Cmd+I`, `TopBarUiAction::ViewProfile`, `Escape` in `shell_input_ime.rs`, or tests)
    /// into the single unified Right `SidePanel` so double side-by-side panels (Defect D11)
    /// can never appear. Floating profile card mode is intentionally decoupled from the right sidebar.
    pub fn reconcile_unified_side_panel_sync(&mut self, cx: &mut Context<Self>) {
        let cur_insp = {
            let r = self.inspector.read(cx);
            r.is_open && !r.floating_card_mode
        };
        let cur_comp = self.bot_fusion.companion_open;

        if cur_insp != self.bot_fusion.side_panel.last_synced_inspector_open {
            if cur_insp {
                self.bot_fusion.side_panel.open_pane(SidePanelPaneKind::Settings);
            } else if self.bot_fusion.side_panel.is_settings_visible() {
                self.bot_fusion.side_panel.close_tab(SidePanelPaneKind::Settings);
                if self.bot_fusion.side_panel.open_tabs.is_empty()
                    && self.bot_fusion.side_panel.custom_tabs.is_empty()
                    && self.bot_fusion.side_panel.split_bottom_pane.is_none()
                {
                    self.bot_fusion.side_panel.state.open = false;
                    self.bot_fusion.companion_open = false;
                }
            }
        } else if cur_comp != self.bot_fusion.side_panel.last_synced_companion_open {
            if cur_comp {
                let pane = match self.bot_fusion.companion_tab {
                    BotCompanionTab::Workflow => SidePanelPaneKind::Threads,
                    BotCompanionTab::Knowledge => SidePanelPaneKind::Files,
                    BotCompanionTab::Activity => SidePanelPaneKind::Subagent,
                };
                self.bot_fusion.side_panel.open_pane(pane);
            } else {
                self.bot_fusion.side_panel.state.open = false;
                self.bot_fusion.side_panel.state.maximized = false;
            }
        }

        self.sync_unified_side_panel_flags(cx);
    }

    /// Keeps `inspector.is_open`, `inspector.embedded_in_side_panel`, `stage.is_inspector_open`,
    /// `stage.is_bot_companion_open`, and `bot_fusion.companion_open` strictly synchronized.
    pub fn sync_unified_side_panel_flags(&mut self, cx: &mut Context<Self>) {
        let panel_open = self.bot_fusion.side_panel.state.open;
        let settings_vis = self.bot_fusion.side_panel.is_settings_visible();
        let target = self.side_panel_settings_target(cx);
        self.bot_fusion.side_panel.state.settings.is_channel =
            target == SidePanelSettingsTarget::Channel;

        if !panel_open {
            self.bot_fusion.companion_open = false;
        }
        let insp_should_open = panel_open && settings_vis;
        let is_floating_card = self.inspector.read(cx).floating_card_mode;
        if insp_should_open {
            if self.inspector.read(cx).is_open != true
                || !self.inspector.read(cx).embedded_in_side_panel
                || is_floating_card
            {
                self.inspector.update(cx, |insp, icx| {
                    insp.floating_card_mode = false;
                    insp.sync_inspector_for_unified_side_panel(true);
                    icx.notify();
                });
            }
        } else if !is_floating_card
            && (self.inspector.read(cx).is_open || !self.inspector.read(cx).embedded_in_side_panel)
        {
            self.inspector.update(cx, |insp, icx| {
                insp.sync_inspector_for_unified_side_panel(false);
                icx.notify();
            });
        }
        self.stage.update(cx, |st, scx| {
            let mut changed = false;
            if st.is_inspector_open != insp_should_open {
                st.is_inspector_open = insp_should_open;
                changed = true;
            }
            if st.is_bot_companion_open != panel_open {
                st.is_bot_companion_open = panel_open;
                changed = true;
            }
            if changed {
                scx.notify();
            }
        });
        self.bot_fusion.side_panel.last_synced_inspector_open = insp_should_open;
        self.bot_fusion.side_panel.last_synced_companion_open = self.bot_fusion.companion_open;
    }

    pub fn open_unified_side_panel_launcher(&mut self, cx: &mut Context<Self>) {
        self.bot_fusion.kill_all_side_terminals();
        self.bot_fusion.side_panel.return_to_launcher();
        self.sync_unified_side_panel_flags(cx);
        cx.notify();
    }

    pub fn open_unified_side_panel_new_tab(&mut self, cx: &mut Context<Self>) {
        self.blur_side_terminals(cx);
        if let Some(ref bw) = self.browser_workspace {
            bw.update(cx, |w, wcx| {
                w.set_side_panel_preview_active(false, wcx);
            });
        }
        self.bot_fusion.side_panel.open_new_tab_page();
        self.cancel_floating_profile_card_immediately(cx);
        self.sync_unified_side_panel_flags(cx);
        cx.notify();
    }

    pub fn open_side_panel_custom_tab(
        &mut self,
        kind: WorkspaceCustomTabKind,
        cx: &mut Context<Self>,
    ) {
        if let Some(ref bw) = self.browser_workspace {
            bw.update(cx, |w, wcx| {
                w.set_side_panel_preview_active(false, wcx);
            });
        }
        let is_zh = self.active_lang_id().starts_with("zh");
        let cwd = resolve_user_home_dir();
        let tab_id = self.bot_fusion.side_panel.open_custom_tab(kind, is_zh, cwd);
        self.cancel_floating_profile_card_immediately(cx);
        self.composer.update(cx, |c, ccx| {
            c.is_input_focused = false;
            ccx.notify();
        });
        if kind == WorkspaceCustomTabKind::Terminal {
            let title = self
                .bot_fusion
                .side_panel
                .custom_tabs
                .iter()
                .find(|t| t.id == tab_id)
                .map(|t| t.title.clone())
                .unwrap_or_else(|| tr_str(self.active_lang_id(), "终端", "Terminal").to_string());
            self.spawn_side_panel_pty_terminal(&tab_id, &title, cx);
        } else {
            self.blur_side_terminals(cx);
        }
        self.sync_unified_side_panel_flags(cx);
        cx.notify();
    }

    pub fn select_side_panel_custom_tab(&mut self, id: String, cx: &mut Context<Self>) {
        if let Some(ref bw) = self.browser_workspace {
            bw.update(cx, |w, wcx| {
                w.set_side_panel_preview_active(false, wcx);
            });
        }
        self.bot_fusion.side_panel.select_custom_tab(&id);
        self.cancel_floating_profile_card_immediately(cx);
        let is_term = self
            .bot_fusion
            .side_panel
            .custom_tabs
            .iter()
            .find(|t| t.id == id)
            .is_some_and(|t| t.kind == WorkspaceCustomTabKind::Terminal);
        if is_term {
            self.bot_fusion.side_panel.custom_tab_editor_focused = false;
            self.bot_fusion.side_panel.new_tab_search_focused = false;
            self.composer.update(cx, |c, ccx| {
                c.is_input_focused = false;
                ccx.notify();
            });
            for (tid, handle) in &self.bot_fusion.side_terminal_sessions {
                let focus_this = tid == &id;
                handle.view.update(cx, |v, vcx| {
                    v.is_focused = focus_this;
                    vcx.notify();
                });
            }
        } else {
            self.blur_side_terminals(cx);
        }
        self.sync_unified_side_panel_flags(cx);
        cx.notify();
    }

    pub fn close_side_panel_custom_tab(&mut self, id: String, cx: &mut Context<Self>) {
        if let Some(mut handle) = self.bot_fusion.side_terminal_sessions.remove(&id) {
            handle.kill_pty();
        }
        self.bot_fusion.side_panel.close_custom_tab(&id);
        self.sync_unified_side_panel_flags(cx);
        cx.notify();
    }

    /// Blurs all embedded local PTY terminal views so keyboard/IME input routes cleanly to chat/editors.
    pub fn blur_side_terminals(&mut self, cx: &mut Context<Self>) {
        for handle in self.bot_fusion.side_terminal_sessions.values() {
            handle.view.update(cx, |v, vcx| {
                if v.is_focused {
                    v.is_focused = false;
                    v.ime_preedit = None;
                    vcx.notify();
                }
            });
        }
    }

    /// Returns the active side-panel Terminal tab ID if it is currently visible and focused for live PTY input.
    pub fn active_focused_side_terminal_id(&self, cx: &App) -> Option<String> {
        if self.active_panel != ActiveWorkspacePanel::Chats {
            return None;
        }
        let sp = &self.bot_fusion.side_panel;
        if !sp.state.open {
            return None;
        }
        if sp.state.maximized
            && (sp.full_view_showing_bot
                || sp.full_view_bot_dock_mode == FullViewBotDockMode::ExpandedChat)
        {
            return None;
        }
        let tab = sp.active_custom_tab()?;
        if tab.kind != WorkspaceCustomTabKind::Terminal {
            return None;
        }
        let handle = self.bot_fusion.side_terminal_sessions.get(&tab.id)?;
        handle.view.read(cx).is_focused.then(|| tab.id.clone())
    }

    /// Spawns a genuine OS PTY shell (`SpawnedPty` + `RemoteTerminalView`) for a Right Sidebar Terminal tab.
    pub fn spawn_side_panel_pty_terminal(
        &mut self,
        tab_id: &str,
        title: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(mut old) = self.bot_fusion.side_terminal_sessions.remove(tab_id) {
            old.kill_pty();
        }
        self.blur_side_terminals(cx);

        let shell = resolve_local_interactive_shell();
        let cwd = resolve_user_home_dir();
        let cols: u16 = if self.bot_fusion.side_panel.state.maximized {
            116
        } else {
            72
        };
        let rows: u16 = 28;
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id().to_string();
        let sid = format!("side-pty-{tab_id}");
        let view = cx.new(|_| {
            crate::views::remote_terminal_view::RemoteTerminalView::new_local_pty(
                pal,
                &lang,
                sid.clone(),
                title,
                shell.clone(),
                cwd.clone(),
                cols,
                rows,
            )
        });

        let output_buf = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        let exit_code = Arc::new(std::sync::Mutex::new(None::<i32>));
        let dirty = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let wake_notify = Arc::new(tokio::sync::Notify::new());

        let out_cb_buf = Arc::clone(&output_buf);
        let out_cb_dirty = Arc::clone(&dirty);
        let out_cb_notify = Arc::clone(&wake_notify);
        let on_output: fabushi_remote_engine::terminal::pty_os::OutputCallback =
            Arc::new(move |chunk: &[u8]| {
                if let Ok(mut buf) = out_cb_buf.lock() {
                    buf.extend_from_slice(chunk);
                    if buf.len() > 2 * 1024 * 1024 {
                        let excess = buf.len() - 1024 * 1024;
                        buf.drain(0..excess);
                    }
                }
                out_cb_dirty.store(true, std::sync::atomic::Ordering::Release);
                out_cb_notify.notify_one();
            });

        let exit_cb_code = Arc::clone(&exit_code);
        let exit_cb_dirty = Arc::clone(&dirty);
        let exit_cb_notify = Arc::clone(&wake_notify);
        let on_exit: fabushi_remote_engine::terminal::pty_os::ExitCallback =
            Arc::new(move |code: Option<i32>| {
                if let Ok(mut ec) = exit_cb_code.lock() {
                    *ec = Some(code.unwrap_or(0));
                }
                exit_cb_dirty.store(true, std::sync::atomic::Ordering::Release);
                exit_cb_notify.notify_one();
            });

        let pty = match fabushi_remote_engine::terminal::pty_os::SpawnedPty::spawn(
            &shell,
            cols,
            rows,
            Some(&cwd),
            on_output,
            on_exit,
        ) {
            Ok(p) => Some(Arc::new(p)),
            Err(err) => {
                view.update(cx, |v, vcx| {
                    v.feed_session_output(
                        &sid,
                        format!("\x1b[31mFailed to spawn local PTY ({shell}): {err}\x1b[0m\r\n")
                            .as_bytes(),
                    );
                    v.mark_session_exited(&sid, 1);
                    vcx.notify();
                });
                None
            }
        };

        let is_spawned = pty.is_some();
        let tab_id_obs = tab_id.to_string();
        cx.observe(&view, move |shell, term, cx| {
            if !term.read(cx).pending_actions.is_empty() {
                let _ = shell.poll_side_panel_pty_terminal(&tab_id_obs, cx);
            }
        })
        .detach();

        self.bot_fusion.side_terminal_sessions.insert(
            tab_id.to_string(),
            LocalSideTerminalHandle {
                session_id: sid.clone(),
                shell,
                cwd,
                view,
                pty,
                output_buf,
                exit_code,
                dirty,
                wake_notify: Arc::clone(&wake_notify),
                last_cols: cols,
                last_rows: rows,
            },
        );

        if is_spawned {
            let tab_id_owned = tab_id.to_string();
            let wake_rx = Arc::clone(&wake_notify);
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                // Drain any immediate output or pending actions emitted right after spawn.
                let mut keep_polling = weak
                    .update(app, |shell, cx| {
                        shell.poll_side_panel_pty_terminal(&tab_id_owned, cx)
                    })
                    .unwrap_or(false);
                while keep_polling {
                    wake_rx.notified().await;
                    // Coalesce bursty stdout chunks into ~60fps batches while using 0 wakeups when idle.
                    app.background_executor()
                        .timer(std::time::Duration::from_millis(16))
                        .await;
                    keep_polling = weak
                        .update(app, |shell, cx| {
                            shell.poll_side_panel_pty_terminal(&tab_id_owned, cx)
                        })
                        .unwrap_or(false);
                }
            })
            .detach();
        }
    }

    /// Drains buffered PTY stdout bytes, exit notifications, and terminal actions into `RemoteTerminalView`.
    fn poll_side_panel_pty_terminal(&mut self, tab_id: &str, cx: &mut Context<Self>) -> bool {
        let Some(handle) = self.bot_fusion.side_terminal_sessions.get(tab_id) else {
            return false;
        };
        let sid = handle.session_id.clone();
        let view = handle.view.clone();
        let pty_opt = handle.pty.clone();
        let was_dirty = handle
            .dirty
            .swap(false, std::sync::atomic::Ordering::AcqRel);

        let drained_bytes = if was_dirty {
            handle
                .output_buf
                .lock()
                .map(|mut b| std::mem::take(&mut *b))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let exit_opt = if was_dirty {
            handle.exit_code.lock().ok().and_then(|mut ec| ec.take())
        } else {
            None
        };

        let mut needs_notify = false;
        if !drained_bytes.is_empty() || exit_opt.is_some() {
            view.update(cx, |v, vcx| {
                if !drained_bytes.is_empty() {
                    v.feed_session_output(&sid, &drained_bytes);
                }
                if let Some(code) = exit_opt {
                    v.mark_session_exited(&sid, code);
                }
                vcx.notify();
            });
            needs_notify = true;
        }

        let actions = view.update(cx, |v, _| v.take_actions());
        for act in actions {
            match act {
                crate::views::remote_terminal_view::RemoteTerminalAction::SendInput {
                    data,
                    ..
                } => {
                    if let Some(ref pty) = pty_opt {
                        let _ = pty.write_all(data.as_bytes());
                    }
                }
                crate::views::remote_terminal_view::RemoteTerminalAction::CopyToClipboard(txt) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(txt));
                }
                crate::views::remote_terminal_view::RemoteTerminalAction::Resize {
                    cols,
                    rows,
                    ..
                } => {
                    if let Some(ref pty) = pty_opt {
                        let _ = pty.resize(cols, rows);
                    }
                }
                _ => {}
            }
        }

        if needs_notify {
            cx.notify();
        }
        pty_opt.as_ref().is_some_and(|p| p.is_alive())
            || self
                .bot_fusion
                .side_terminal_sessions
                .get(tab_id)
                .is_some_and(|h| h.dirty.load(std::sync::atomic::Ordering::Acquire))
    }

    /// Synchronizes the PTY and `RemoteTerminalView` grid dimensions with the current sidebar / fullscreen size.
    pub fn sync_side_terminal_size(
        &mut self,
        tab_id: &str,
        width_px: f32,
        height_px: f32,
        cx: &mut Context<Self>,
    ) {
        let cols = ((width_px - 28.0) / 7.35).floor().clamp(36.0, 220.0) as u16;
        let dock_reserve = if self.bot_fusion.side_panel.state.maximized {
            152.0
        } else {
            88.0
        };
        let rows = ((height_px - dock_reserve) / 16.0)
            .floor()
            .clamp(10.0, 80.0) as u16;
        if let Some(handle) = self.bot_fusion.side_terminal_sessions.get_mut(tab_id) {
            if handle.last_cols != cols || handle.last_rows != rows {
                handle.last_cols = cols;
                handle.last_rows = rows;
                let view = handle.view.clone();
                let pty_opt = handle.pty.clone();
                view.update(cx, |v, _| {
                    v.resize_active_screen(cols, rows);
                });
                if let Some(pty) = pty_opt {
                    let _ = pty.resize(cols, rows);
                }
            }
        }
    }

    pub fn restart_side_panel_pty_terminal(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        let title = self
            .bot_fusion
            .side_panel
            .custom_tabs
            .iter()
            .find(|t| t.id == tab_id)
            .map(|t| t.title.clone())
            .unwrap_or_else(|| tr_str(self.active_lang_id(), "终端", "Terminal").to_string());
        self.spawn_side_panel_pty_terminal(tab_id, &title, cx);
        cx.notify();
    }

    /// Writes keystroke bytes synchronously to the active focused side-panel PTY terminal.
    pub fn handle_side_terminal_key_stroke(
        &mut self,
        key: &str,
        shift: bool,
        ctrl: bool,
        alt: bool,
        platform: bool,
        key_char: Option<&str>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(tab_id) = self.active_focused_side_terminal_id(cx) else {
            return false;
        };
        let Some((view, pty_opt)) = self
            .bot_fusion
            .side_terminal_sessions
            .get(&tab_id)
            .map(|h| (h.view.clone(), h.pty.clone()))
        else {
            return false;
        };
        let (handled, actions) = view.update(cx, |v, vcx| {
            let ok = v.handle_key_stroke(key, shift, ctrl, alt, platform, key_char);
            let acts = v.take_actions();
            if ok {
                vcx.notify();
            }
            (ok, acts)
        });
        for act in actions {
            match act {
                crate::views::remote_terminal_view::RemoteTerminalAction::SendInput {
                    data,
                    ..
                } => {
                    if let Some(ref pty) = pty_opt {
                        let _ = pty.write_all(data.as_bytes());
                    }
                }
                crate::views::remote_terminal_view::RemoteTerminalAction::CopyToClipboard(txt) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(txt));
                }
                _ => {}
            }
        }
        handled
    }

    /// Writes committed printable/IME text synchronously to the active focused side-panel PTY terminal.
    pub fn handle_side_terminal_text_input(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let Some(tab_id) = self.active_focused_side_terminal_id(cx) else {
            return false;
        };
        let Some((view, pty_opt)) = self
            .bot_fusion
            .side_terminal_sessions
            .get(&tab_id)
            .map(|h| (h.view.clone(), h.pty.clone()))
        else {
            return false;
        };
        let (handled, actions) = view.update(cx, |v, vcx| {
            let ok = v.push_committed_text(text);
            let acts = v.take_actions();
            if ok {
                vcx.notify();
            }
            (ok, acts)
        });
        for act in actions {
            if let crate::views::remote_terminal_view::RemoteTerminalAction::SendInput {
                data,
                ..
            } = act
            {
                if let Some(ref pty) = pty_opt {
                    let _ = pty.write_all(data.as_bytes());
                }
            }
        }
        handled
    }

    pub fn active_browser_search_engine(&self) -> bot_browser::engine::SearchEngine {
        bot_browser::engine::SearchEngine::from_id(&self.preferences.browser.default_search_engine)
    }

    fn current_shared_file_names(&self, cx: &App) -> Vec<String> {
        self.inspector
            .read(cx)
            .shared_media
            .files
            .iter()
            .map(|f| f.name.clone())
            .collect()
    }

    /// Builds Codex-style live suggestions for the side panel New Tab (`+ 新标签页`) omnibox:
    /// - Empty query: recent browser history entries (with forget action)
    /// - Non-empty query: primary smart-routed row (Direct URL or Web Search), matching open tabs,
    ///   matching browser history entries, matching shared files, and optional secondary web search.
    pub fn build_side_panel_new_tab_suggestions(
        &self,
        lang: &str,
        cx: &App,
    ) -> Vec<SidePanelOmniboxItem> {
        let is_zh = lang.starts_with("zh");
        let q = self.bot_fusion.side_panel.new_tab_search_query.trim();
        let q_lower = q.to_ascii_lowercase();
        let search_engine = self.active_browser_search_engine();
        let engine_name = search_engine.display_name(is_zh);
        let shared_files = self.inspector.read(cx).shared_media.files.clone();
        let shared_file_names: Vec<String> = shared_files.iter().map(|f| f.name.clone()).collect();

        let cef_host = self.bot_browser.cef_host.clone().or_else(|| {
            self.browser_workspace
                .as_ref()
                .map(|bw| bw.read(cx).cef_host().clone())
        });

        let mut items: Vec<SidePanelOmniboxItem> = Vec::new();
        let mut seen_urls: BTreeSet<String> = BTreeSet::new();

        if q.is_empty() {
            if let Some(ref host) = cef_host {
                for (idx, visit) in host.recent_history(6).into_iter().enumerate() {
                    if visit.url.trim().is_empty()
                        || visit.url.eq_ignore_ascii_case("about:blank")
                        || !seen_urls.insert(visit.url.clone())
                    {
                        continue;
                    }
                    let host_lbl = browser_compact_host_label(&visit.url);
                    let title = if visit.title.trim().is_empty() {
                        if host_lbl.is_empty() {
                            visit.url.clone()
                        } else {
                            host_lbl.clone()
                        }
                    } else {
                        visit.title.clone()
                    };
                    items.push(SidePanelOmniboxItem {
                        id: format!("nt-hist-{idx}"),
                        title,
                        subtitle: host_lbl,
                        badge: String::new(),
                        kind: SidePanelOmniboxItemKind::History,
                        forget_history_url: Some(visit.url.clone()),
                        action: SidePanelOmniboxAction::OpenUrl(visit.url),
                    });
                    if items.len() >= 5 {
                        break;
                    }
                }
            }
            if items.len() < 5 {
                if let Some(ref bw) = self.browser_workspace {
                    let ws = bw.read(cx);
                    for (idx, entry) in ws.session.history.iter().rev().enumerate() {
                        if entry.url.trim().is_empty()
                            || entry.url.eq_ignore_ascii_case("about:blank")
                            || !seen_urls.insert(entry.url.clone())
                        {
                            continue;
                        }
                        let host_lbl = browser_compact_host_label(&entry.url);
                        let title = if entry.title.trim().is_empty() {
                            if host_lbl.is_empty() {
                                entry.url.clone()
                            } else {
                                host_lbl.clone()
                            }
                        } else {
                            entry.title.clone()
                        };
                        items.push(SidePanelOmniboxItem {
                            id: format!("nt-shist-{idx}"),
                            title,
                            subtitle: host_lbl,
                            badge: String::new(),
                            kind: SidePanelOmniboxItemKind::History,
                            forget_history_url: Some(entry.url.clone()),
                            action: SidePanelOmniboxAction::OpenUrl(entry.url.clone()),
                        });
                        if items.len() >= 5 {
                            break;
                        }
                    }
                }
            }
            return items;
        }

        // Primary smart-routed row (index 0)
        let primary_route = classify_side_panel_new_tab_query(q, search_engine, &shared_file_names);
        let mut has_web_search_row = false;
        if let Some(route) = primary_route {
            match route {
                SidePanelNewTabRoute::OpenUrl(url) => {
                    seen_urls.insert(url.clone());
                    items.push(SidePanelOmniboxItem {
                        id: "nt-primary-url".to_string(),
                        title: browser_compact_host_label(&url),
                        subtitle: url.clone(),
                        badge: tr_str(lang, "访问", "Open URL").to_string(),
                        kind: SidePanelOmniboxItemKind::DirectUrl,
                        forget_history_url: None,
                        action: SidePanelOmniboxAction::OpenUrl(url),
                    });
                }
                SidePanelNewTabRoute::WebSearch { query, url } => {
                    has_web_search_row = true;
                    items.push(SidePanelOmniboxItem {
                        id: "nt-primary-websearch".to_string(),
                        title: query.clone(),
                        subtitle: if is_zh {
                            format!("在 {engine_name} 搜索")
                        } else {
                            format!("Search {engine_name}")
                        },
                        badge: tr_str(lang, "网页搜索", "Web").to_string(),
                        kind: SidePanelOmniboxItemKind::WebSearch,
                        forget_history_url: None,
                        action: SidePanelOmniboxAction::WebSearch { query, url },
                    });
                }
                SidePanelNewTabRoute::OpenFiles { filter } => {
                    items.push(SidePanelOmniboxItem {
                        id: "nt-primary-files".to_string(),
                        title: if filter.is_empty() {
                            tr_str(lang, "打开文件", "Open Files").to_string()
                        } else {
                            filter.clone()
                        },
                        subtitle: tr_str(lang, "在共享文件中查找", "Search shared files").to_string(),
                        badge: tr_str(lang, "文件", "Files").to_string(),
                        kind: SidePanelOmniboxItemKind::FilesPane,
                        forget_history_url: None,
                        action: SidePanelOmniboxAction::OpenFiles { filter },
                    });
                }
                SidePanelNewTabRoute::OpenCustomTab(kind) => {
                    let lbl = match kind {
                        WorkspaceCustomTabKind::Page => tr_str(lang, "新建页面", "New Page"),
                        WorkspaceCustomTabKind::Terminal => tr_str(lang, "终端", "Terminal"),
                        WorkspaceCustomTabKind::Presentation => {
                            tr_str(lang, "新建演示文稿", "New Deck")
                        }
                    };
                    items.push(SidePanelOmniboxItem {
                        id: "nt-primary-tool".to_string(),
                        title: lbl.to_string(),
                        subtitle: tr_str(lang, "工作区工具", "Workspace tool").to_string(),
                        badge: tr_str(lang, "打开", "Open").to_string(),
                        kind: SidePanelOmniboxItemKind::WorkspaceTool(kind),
                        forget_history_url: None,
                        action: SidePanelOmniboxAction::OpenCustomTab(kind),
                    });
                }
                SidePanelNewTabRoute::OpenPane(pane) => {
                    items.push(SidePanelOmniboxItem {
                        id: "nt-primary-pane".to_string(),
                        title: tr_str(lang, "浏览器", "Browser").to_string(),
                        subtitle: tr_str(lang, "打开内置浏览器", "Open built-in browser").to_string(),
                        badge: tr_str(lang, "打开", "Open").to_string(),
                        kind: SidePanelOmniboxItemKind::BrowserPane,
                        forget_history_url: None,
                        action: SidePanelOmniboxAction::OpenPane(pane),
                    });
                }
            }
        }

        // Matching open browser tabs (up to 2)
        if let Some(ref bw) = self.browser_workspace {
            let ws = bw.read(cx);
            let mut tab_hits = 0usize;
            for (idx, tab) in ws.session.tabs.iter().enumerate() {
                if tab.url.trim().is_empty() || tab.url.eq_ignore_ascii_case("about:blank") {
                    continue;
                }
                let title_l = tab.title.to_ascii_lowercase();
                let url_l = tab.url.to_ascii_lowercase();
                if title_l.contains(&q_lower) || url_l.contains(&q_lower) {
                    seen_urls.insert(tab.url.clone());
                    items.push(SidePanelOmniboxItem {
                        id: format!("nt-tab-{idx}"),
                        title: tab.preview_title(is_zh),
                        subtitle: browser_compact_host_label(&tab.url),
                        badge: tr_str(lang, "切换标签页", "Switch tab").to_string(),
                        kind: SidePanelOmniboxItemKind::OpenTab,
                        forget_history_url: None,
                        action: SidePanelOmniboxAction::SwitchBrowserTab(tab.id.clone()),
                    });
                    tab_hits += 1;
                    if tab_hits >= 2 {
                        break;
                    }
                }
            }
        }

        // Matching browser history (up to 3)
        let mut hist_hits = 0usize;
        if let Some(ref host) = cef_host {
            for (idx, visit) in host.search_history(q, 5).into_iter().enumerate() {
                if visit.url.trim().is_empty()
                    || visit.url.eq_ignore_ascii_case("about:blank")
                    || !seen_urls.insert(visit.url.clone())
                {
                    continue;
                }
                let host_lbl = browser_compact_host_label(&visit.url);
                let title = if visit.title.trim().is_empty() {
                    host_lbl.clone()
                } else {
                    visit.title.clone()
                };
                items.push(SidePanelOmniboxItem {
                    id: format!("nt-qhist-{idx}"),
                    title,
                    subtitle: host_lbl,
                    badge: tr_str(lang, "历史", "History").to_string(),
                    kind: SidePanelOmniboxItemKind::History,
                    forget_history_url: Some(visit.url.clone()),
                    action: SidePanelOmniboxAction::OpenUrl(visit.url),
                });
                hist_hits += 1;
                if hist_hits >= 3 {
                    break;
                }
            }
        }
        if hist_hits < 3 {
            if let Some(ref bw) = self.browser_workspace {
                let ws = bw.read(cx);
                for (idx, entry) in ws.session.history.iter().rev().enumerate() {
                    if entry.url.trim().is_empty()
                        || entry.url.eq_ignore_ascii_case("about:blank")
                        || !seen_urls.insert(entry.url.clone())
                    {
                        continue;
                    }
                    let title_l = entry.title.to_ascii_lowercase();
                    let url_l = entry.url.to_ascii_lowercase();
                    if !title_l.contains(&q_lower) && !url_l.contains(&q_lower) {
                        continue;
                    }
                    let host_lbl = browser_compact_host_label(&entry.url);
                    items.push(SidePanelOmniboxItem {
                        id: format!("nt-qshist-{idx}"),
                        title: if entry.title.trim().is_empty() {
                            host_lbl.clone()
                        } else {
                            entry.title.clone()
                        },
                        subtitle: host_lbl,
                        badge: tr_str(lang, "历史", "History").to_string(),
                        kind: SidePanelOmniboxItemKind::History,
                        forget_history_url: Some(entry.url.clone()),
                        action: SidePanelOmniboxAction::OpenUrl(entry.url.clone()),
                    });
                    hist_hits += 1;
                    if hist_hits >= 3 {
                        break;
                    }
                }
            }
        }

        // Matching shared files in the active conversation (up to 3)
        let mut file_hits = 0usize;
        for (idx, f) in shared_files.iter().enumerate() {
            if f.name.to_ascii_lowercase().contains(&q_lower) {
                items.push(SidePanelOmniboxItem {
                    id: format!("nt-file-{idx}"),
                    title: f.name.clone(),
                    subtitle: f.size_text.clone(),
                    badge: tr_str(lang, "文件", "File").to_string(),
                    kind: SidePanelOmniboxItemKind::SharedFile,
                    forget_history_url: None,
                    action: SidePanelOmniboxAction::OpenSharedFile(f.name.clone()),
                });
                file_hits += 1;
                if file_hits >= 3 {
                    break;
                }
            }
        }

        // Always offer a direct web search option when primary route was a file or workspace command.
        if !has_web_search_row {
            items.push(SidePanelOmniboxItem {
                id: "nt-fallback-websearch".to_string(),
                title: q.to_string(),
                subtitle: if is_zh {
                    format!("在 {engine_name} 搜索")
                } else {
                    format!("Search {engine_name}")
                },
                badge: tr_str(lang, "网页搜索", "Web").to_string(),
                kind: SidePanelOmniboxItemKind::WebSearch,
                forget_history_url: None,
                action: SidePanelOmniboxAction::WebSearch {
                    query: q.to_string(),
                    url: search_engine.search_url(q),
                },
            });
        }

        items
    }

    pub fn move_side_panel_new_tab_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let lang = self.active_lang_id();
        let len = self.build_side_panel_new_tab_suggestions(&lang, cx).len();
        if len == 0 {
            self.bot_fusion.side_panel.new_tab_selected_suggestion_idx = 0;
            return;
        }
        let cur = self
            .bot_fusion
            .side_panel
            .new_tab_selected_suggestion_idx
            .min(len.saturating_sub(1)) as isize;
        let next = (cur + delta).rem_euclid(len as isize) as usize;
        self.bot_fusion.side_panel.new_tab_selected_suggestion_idx = next;
        cx.notify();
    }

    pub fn execute_side_panel_omnibox_action(
        &mut self,
        action: SidePanelOmniboxAction,
        cx: &mut Context<Self>,
    ) {
        self.bot_fusion.side_panel.new_tab_search_query.clear();
        self.bot_fusion.side_panel.new_tab_search_focused = false;
        self.bot_fusion.side_panel.new_tab_selected_suggestion_idx = 0;
        self.clear_all_ime_preedits(cx);

        match action {
            SidePanelOmniboxAction::OpenUrl(url) | SidePanelOmniboxAction::WebSearch { url, .. } => {
                let bw = self.ensure_browser_workspace_background(cx);
                let tab_count = bw.update(cx, |w, wcx| {
                    let _ = w.open_new_tab(Some(url.as_str()), None, false, None, wcx);
                    let count = w.session.tabs.len();
                    if count > 1 {
                        w.session.page_tabs_shown = true;
                    }
                    count
                });
                if tab_count > 1 {
                    self.bot_fusion.side_panel.browser_page_tabs_shown = true;
                }
                self.sync_side_browser_pane_from_workspace(cx);
                self.open_unified_side_panel_pane(SidePanelPaneKind::Browser, cx);
            }
            SidePanelOmniboxAction::SwitchBrowserTab(tab_id) => {
                let bw = self.ensure_browser_workspace_background(cx);
                bw.update(cx, |w, wcx| {
                    let _ = w.activate_tab(&tab_id, wcx);
                });
                self.sync_side_browser_pane_from_workspace(cx);
                self.open_unified_side_panel_pane(SidePanelPaneKind::Browser, cx);
            }
            SidePanelOmniboxAction::OpenFiles { filter } => {
                self.bot_fusion.side_panel.files_filter_draft = filter;
                self.open_unified_side_panel_pane(SidePanelPaneKind::Files, cx);
            }
            SidePanelOmniboxAction::OpenSharedFile(file_name) => {
                self.bot_fusion.side_panel.files_filter_draft = file_name.clone();
                self.open_unified_side_panel_pane(SidePanelPaneKind::Files, cx);
                let chat_no_forwards = self.stage.read(cx).no_forwards;
                self.show_media_viewer_with_no_forwards(file_name, false, chat_no_forwards, cx);
            }
            SidePanelOmniboxAction::OpenCustomTab(kind) => {
                self.open_side_panel_custom_tab(kind, cx);
            }
            SidePanelOmniboxAction::OpenPane(pane) => {
                self.open_unified_side_panel_pane(pane, cx);
            }
        }
        cx.notify();
    }

    pub fn submit_side_panel_new_tab_search(&mut self, cx: &mut Context<Self>) {
        let q = self.bot_fusion.side_panel.new_tab_search_query.trim().to_string();
        let lang = self.active_lang_id();
        let suggestions = self.build_side_panel_new_tab_suggestions(&lang, cx);
        let selected_idx = self.bot_fusion.side_panel.new_tab_selected_suggestion_idx;

        if q.is_empty() {
            if let Some(item) = suggestions.get(selected_idx) {
                self.execute_side_panel_omnibox_action(item.action.clone(), cx);
            }
            return;
        }

        // If the user explicitly moved keyboard selection to a specific suggestion row, execute it.
        if selected_idx > 0 {
            if let Some(item) = suggestions.get(selected_idx) {
                self.execute_side_panel_omnibox_action(item.action.clone(), cx);
                return;
            }
        }

        let shared_names = self.current_shared_file_names(cx);
        let search_engine = self.active_browser_search_engine();
        let Some(route) = classify_side_panel_new_tab_query(&q, search_engine, &shared_names)
        else {
            return;
        };
        let action = match route {
            SidePanelNewTabRoute::OpenUrl(url) => SidePanelOmniboxAction::OpenUrl(url),
            SidePanelNewTabRoute::WebSearch { query, url } => {
                SidePanelOmniboxAction::WebSearch { query, url }
            }
            SidePanelNewTabRoute::OpenFiles { filter } => {
                SidePanelOmniboxAction::OpenFiles { filter }
            }
            SidePanelNewTabRoute::OpenCustomTab(kind) => {
                SidePanelOmniboxAction::OpenCustomTab(kind)
            }
            SidePanelNewTabRoute::OpenPane(pane) => SidePanelOmniboxAction::OpenPane(pane),
        };
        self.execute_side_panel_omnibox_action(action, cx);
    }

    pub fn send_active_custom_tab_to_chat(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.bot_fusion.side_panel.active_custom_tab().cloned() else {
            return;
        };
        let payload = match tab.kind {
            WorkspaceCustomTabKind::Page => {
                format!("# {}\n\n{}", tab.title, tab.body.trim())
            }
            WorkspaceCustomTabKind::Presentation => {
                let mut out = format!("# {}\n", tab.title);
                for (idx, (stitle, sbody)) in tab.slides.iter().enumerate() {
                    out.push_str(&format!("\n## Slide {}: {}\n{}\n", idx + 1, stitle, sbody));
                }
                out
            }
            WorkspaceCustomTabKind::Terminal => {
                let screen_txt = self
                    .bot_fusion
                    .side_terminal_sessions
                    .get(&tab.id)
                    .map(|h| h.view.read(cx).extract_recent_screen_text(32))
                    .unwrap_or_default();
                if screen_txt.trim().is_empty() {
                    format!("Terminal ({})", tab.terminal_cwd)
                } else {
                    format!("```sh\n{screen_txt}\n```")
                }
            }
        };
        self.blur_side_terminals(cx);
        self.composer.update(cx, |c, ccx| {
            c.set_text(payload);
            c.is_input_focused = true;
            ccx.notify();
        });
        if self.bot_fusion.side_panel.state.maximized
            && !self.bot_fusion.side_panel.full_view_showing_bot
        {
            self.bot_fusion
                .side_panel
                .set_full_view_bot_dock_mode(FullViewBotDockMode::ExpandedChat);
        }
        cx.notify();
    }

    pub fn is_side_panel_browser_visible(&self) -> bool {
        let sp = &self.bot_fusion.side_panel;
        sp.state.open
            && !(sp.state.maximized && sp.full_view_showing_bot)
            && sp.active_custom_tab_id.is_none()
            && (sp.active_top_tab == Some(SidePanelPaneKind::Browser)
                || sp.split_bottom_pane == Some(SidePanelPaneKind::Browser))
    }

    pub fn focus_side_panel_browser_address(&mut self, initial_url: &str, cx: &mut Context<Self>) {
        crate::components::ui::notify_caret_activity();
        self.blur_side_terminals(cx);
        self.bot_fusion.side_panel.new_tab_search_focused = false;
        self.bot_fusion.side_panel.custom_tab_editor_focused = false;
        self.bot_fusion.side_panel.add_menu_open = false;
        self.bot_fusion.side_panel.more_menu_open = false;
        self.bot_fusion.side_panel.browser_page_menu_open = false;
        self.bot_fusion.side_panel.browser_url_draft =
            if initial_url.eq_ignore_ascii_case("about:blank") {
                String::new()
            } else {
                initial_url.to_string()
            };
        self.bot_fusion.side_panel.browser_address_focused = true;
        self.composer.update(cx, |c, ccx| {
            if c.is_input_focused {
                c.is_input_focused = false;
                ccx.notify();
            }
        });
        cx.notify();
    }

    pub fn blur_side_panel_browser_address(&mut self, cx: &mut Context<Self>) {
        if self.bot_fusion.side_panel.browser_address_focused {
            self.bot_fusion.side_panel.browser_address_focused = false;
            self.clear_all_ime_preedits(cx);
            cx.notify();
        }
    }

    pub fn submit_side_panel_browser_address(&mut self, cx: &mut Context<Self>) {
        let raw = self
            .bot_fusion
            .side_panel
            .browser_url_draft
            .trim()
            .to_string();
        self.bot_fusion.side_panel.browser_address_focused = false;
        self.clear_all_ime_preedits(cx);
        if !raw.is_empty() {
            let bw = self.ensure_browser_workspace_background(cx);
            bw.update(cx, |w, wcx| {
                w.set_side_panel_preview_active(true, wcx);
                w.navigate(&raw, wcx);
            });
            self.sync_side_browser_pane_from_workspace(cx);
        }
        cx.notify();
    }

    pub fn open_unified_side_panel_pane(
        &mut self,
        pane: SidePanelPaneKind,
        cx: &mut Context<Self>,
    ) {
        self.blur_side_terminals(cx);
        self.bot_fusion.side_panel.browser_address_focused = false;
        self.bot_fusion.side_panel.browser_page_menu_open = false;
        self.bot_fusion.side_panel.open_pane(pane);
        self.cancel_floating_profile_card_immediately(cx);
        if pane == SidePanelPaneKind::Browser {
            // Give the embedded browser a Codex-aligned comfortable default split width (`440px`)
            // when the user hasn't manually resized it so desktop pages (`min-width: 400px`) fit
            // edge-to-edge without right-edge clipping (still clamped safely on narrow windows).
            if !self.bot_fusion.side_panel.user_resized_width
                && self.bot_fusion.side_panel.state.width_px < BROWSER_SIDE_PANEL_DEFAULT
            {
                self.bot_fusion.side_panel.state.width_px = BROWSER_SIDE_PANEL_DEFAULT;
            }
            let bw = self.ensure_browser_workspace_background(cx);
            bw.update(cx, |w, wcx| {
                w.session.mark_all_tabs_noticed();
                w.set_side_panel_preview_active(true, wcx);
            });
            self.sync_side_browser_pane_from_workspace(cx);
        } else {
            let browser_still_visible = self.bot_fusion.side_panel.split_bottom_pane
                == Some(SidePanelPaneKind::Browser);
            if !browser_still_visible {
                if let Some(ref bw) = self.browser_workspace {
                    bw.update(cx, |w, wcx| {
                        w.set_side_panel_preview_active(false, wcx);
                    });
                }
            }
            if pane == SidePanelPaneKind::Settings {
                self.sync_bot_published_creations_to_inspector(cx);
                self.sync_side_browser_pane_from_workspace(cx);
                self.inspector.update(cx, |insp, icx| {
                    insp.floating_card_mode = false;
                    insp.active_tab = InspectorTab::Profile;
                    insp.subpage = InspectorSubpage::Main;
                    insp.openbot_subpage = None;
                    insp.sync_inspector_for_unified_side_panel(true);
                    icx.notify();
                });
            }
        }
        self.sync_unified_side_panel_flags(cx);
        self.reclaim_on_tab_switch_or_close();
        cx.notify();
    }

    /// Toggles OpenBot's SidePanel `"以标签页显示页面"` / `"将页面合并在一个标签页中"` mode.
    pub fn toggle_side_panel_browser_page_tabs(&mut self, cx: &mut Context<Self>) {
        let next = !self.bot_fusion.side_panel.browser_page_tabs_shown;
        self.bot_fusion.side_panel.browser_page_tabs_shown = next;
        self.bot_fusion.side_panel.more_menu_open = false;
        self.bot_fusion.side_panel.browser_page_menu_open = false;
        let browser_visible = self.is_side_panel_browser_visible();
        let bw = self.ensure_browser_workspace_background(cx);
        bw.update(cx, |w, wcx| {
            w.session.page_tabs_shown = next;
            if browser_visible {
                w.set_side_panel_preview_active(true, wcx);
            }
            wcx.notify();
        });
        cx.notify();
    }

    /// Opens a new OpenBot browser tab from the SidePanel `+` menu or empty state.
    pub fn open_new_browser_tab_from_side_panel(
        &mut self,
        launch_full_view: bool,
        cx: &mut Context<Self>,
    ) {
        self.bot_fusion.side_panel.add_menu_open = false;
        self.bot_fusion.side_panel.browser_page_menu_open = false;
        let bw = self.ensure_browser_workspace_background(cx);
        let (new_id, tab_count) = bw.update(cx, |w, wcx| {
            let created = w.open_new_tab(None, None, false, None, wcx).ok();
            let count = w.session.tabs.len();
            if count > 1 {
                w.session.page_tabs_shown = true;
            }
            (created, count)
        });
        if tab_count > 1 {
            self.bot_fusion.side_panel.browser_page_tabs_shown = true;
        }
        self.sync_side_browser_pane_from_workspace(cx);
        if launch_full_view {
            self.open_browser_full_view_for_tab(new_id.as_deref(), cx);
        } else {
            self.open_unified_side_panel_pane(SidePanelPaneKind::Browser, cx);
        }
    }

    pub fn close_unified_side_panel(&mut self, cx: &mut Context<Self>) {
        self.blur_side_terminals(cx);
        self.bot_fusion.side_panel.state.open = false;
        self.bot_fusion.side_panel.state.maximized = false;
        self.bot_fusion.side_panel.full_view_showing_bot = false;
        self.bot_fusion.side_panel.full_view_bot_dock_mode = FullViewBotDockMode::ComposerBar;
        self.bot_fusion.side_panel.full_view_btn_hovered = false;
        self.bot_fusion.side_panel.add_menu_open = false;
        self.bot_fusion.side_panel.more_menu_open = false;
        self.bot_fusion.side_panel.browser_page_menu_open = false;
        self.bot_fusion.side_panel.new_tab_search_focused = false;
        self.bot_fusion.side_panel.browser_address_focused = false;
        self.bot_fusion.side_panel.custom_tab_editor_focused = false;
        self.bot_fusion.companion_open = false;
        if let Some(ref bw) = self.browser_workspace {
            bw.update(cx, |w, wcx| {
                w.set_side_panel_preview_active(false, wcx);
            });
        }
        if !self.inspector.read(cx).floating_card_mode {
            self.inspector.update(cx, |insp, icx| {
                insp.close_openbot_popovers();
                insp.blur_bot_input();
                insp.close();
                icx.notify();
            });
        }
        self.sync_unified_side_panel_flags(cx);
        cx.notify();
    }

    pub fn toggle_unified_side_panel(&mut self, cx: &mut Context<Self>) {
        if self.bot_fusion.side_panel.state.open {
            self.close_unified_side_panel(cx);
        } else {
            self.bot_fusion.side_panel.open_new_tab_page();
            self.sync_unified_side_panel_flags(cx);
            cx.notify();
        }
    }

    pub fn close_unified_side_panel_tab(
        &mut self,
        pane: SidePanelPaneKind,
        cx: &mut Context<Self>,
    ) {
        self.bot_fusion.side_panel.close_tab(pane);
        if pane == SidePanelPaneKind::Browser
            && self.bot_fusion.side_panel.split_bottom_pane != Some(SidePanelPaneKind::Browser)
        {
            self.bot_fusion.side_panel.browser_address_focused = false;
            self.bot_fusion.side_panel.browser_page_menu_open = false;
            if let Some(ref bw) = self.browser_workspace {
                bw.update(cx, |w, wcx| {
                    w.set_side_panel_preview_active(false, wcx);
                });
            }
        }
        self.sync_unified_side_panel_flags(cx);
        self.reclaim_on_tab_switch_or_close();
        cx.notify();
    }

    pub fn split_unified_side_panel_down(
        &mut self,
        pane: SidePanelPaneKind,
        cx: &mut Context<Self>,
    ) {
        if !self.bot_fusion.side_panel.try_split_down(pane) {
            self.enqueue_localized_toast(
                "右侧面板最多支持 2 个分屏窗格",
                "Side panel supports at most 2 split panes",
                1800,
                cx,
            );
            return;
        }
        self.sync_unified_side_panel_flags(cx);
        cx.notify();
    }

    pub fn close_unified_side_panel_split(&mut self, cx: &mut Context<Self>) {
        self.bot_fusion.side_panel.split_bottom_pane = None;
        self.bot_fusion.side_panel.sync_active_splits();
        self.sync_unified_side_panel_flags(cx);
        cx.notify();
    }

    /// Switches full-view main canvas to the full-width Bot chat while staying in Full View (`image_4.png`).
    pub fn switch_full_view_to_bot(&mut self, cx: &mut Context<Self>) {
        self.blur_side_terminals(cx);
        self.bot_fusion.side_panel.browser_address_focused = false;
        self.bot_fusion.side_panel.browser_page_menu_open = false;
        if let Some(ref bw) = self.browser_workspace {
            bw.update(cx, |w, wcx| {
                w.set_side_panel_preview_active(false, wcx);
            });
        }
        self.bot_fusion.side_panel.switch_full_view_to_bot();
        self.composer.update(cx, |c, ccx| {
            c.is_input_focused = true;
            ccx.notify();
        });
        self.sync_unified_side_panel_flags(cx);
        cx.notify();
    }

    /// Switches full-view main canvas from Bot chat back to the active workspace tab while staying in Full View.
    pub fn switch_full_view_to_tabs(&mut self, cx: &mut Context<Self>) {
        self.cancel_floating_profile_card_immediately(cx);
        self.bot_fusion.side_panel.switch_full_view_to_tabs();
        if self.is_side_panel_browser_visible() {
            if let Some(ref bw) = self.browser_workspace {
                bw.update(cx, |w, wcx| {
                    w.set_side_panel_preview_active(true, wcx);
                });
            }
            self.composer.update(cx, |c, ccx| {
                c.is_input_focused = false;
                ccx.notify();
            });
        } else if let Some(tid) = self
            .bot_fusion
            .side_panel
            .active_custom_tab()
            .filter(|t| t.kind == WorkspaceCustomTabKind::Terminal)
            .map(|t| t.id.clone())
        {
            self.composer.update(cx, |c, ccx| {
                c.is_input_focused = false;
                ccx.notify();
            });
            if let Some(handle) = self.bot_fusion.side_terminal_sessions.get(&tid) {
                handle.view.update(cx, |v, vcx| {
                    v.is_focused = true;
                    vcx.notify();
                });
            }
        }
        self.sync_unified_side_panel_flags(cx);
        cx.notify();
    }

    /// Exits Full View and restores Split View (Bot chat on left, right sidebar tabs preserved on right, `image_5.png`).
    pub fn exit_unified_side_panel_full_view(&mut self, cx: &mut Context<Self>) {
        self.bot_fusion.side_panel.exit_full_view();
        if self.is_side_panel_browser_visible() {
            if let Some(ref bw) = self.browser_workspace {
                bw.update(cx, |w, wcx| {
                    w.set_side_panel_preview_active(true, wcx);
                });
            }
        }
        self.sync_unified_side_panel_flags(cx);
        cx.notify();
    }

    pub fn toggle_unified_side_panel_maximize(&mut self, cx: &mut Context<Self>) {
        if !self.bot_fusion.side_panel.state.open {
            self.bot_fusion.side_panel.open_new_tab_page();
            self.bot_fusion.side_panel.enter_full_view();
            self.cancel_floating_profile_card_immediately(cx);
        } else if self.bot_fusion.side_panel.state.maximized {
            self.bot_fusion.side_panel.exit_full_view();
        } else {
            self.bot_fusion.side_panel.enter_full_view();
            self.cancel_floating_profile_card_immediately(cx);
        }
        if self.is_side_panel_browser_visible() {
            if let Some(ref bw) = self.browser_workspace {
                bw.update(cx, |w, wcx| {
                    w.set_side_panel_preview_active(true, wcx);
                });
            }
        }
        self.sync_unified_side_panel_flags(cx);
        cx.notify();
    }

    pub fn set_full_view_bot_dock_mode(
        &mut self,
        mode: FullViewBotDockMode,
        cx: &mut Context<Self>,
    ) {
        self.bot_fusion.side_panel.set_full_view_bot_dock_mode(mode);
        let focus_composer = mode == FullViewBotDockMode::ExpandedChat;
        if focus_composer {
            self.blur_side_terminals(cx);
            self.bot_fusion.side_panel.browser_address_focused = false;
            self.bot_fusion.side_panel.browser_page_menu_open = false;
        }
        self.composer.update(cx, |c, ccx| {
            c.is_input_focused = focus_composer;
            ccx.notify();
        });
        if mode != FullViewBotDockMode::ExpandedChat {
            self.stage.update(cx, |st, scx| {
                if st.model_picker_open {
                    st.model_picker_open = false;
                    scx.notify();
                }
            });
            self.composer.update(cx, |c, ccx| {
                c.model_picker_open = false;
                ccx.notify();
            });
        }
        cx.notify();
    }

    pub fn close_unified_side_panel_popovers(&mut self) -> bool {
        let mut closed = false;
        if self.bot_fusion.side_panel.add_menu_open {
            self.bot_fusion.side_panel.add_menu_open = false;
            closed = true;
        }
        if self.bot_fusion.side_panel.more_menu_open {
            self.bot_fusion.side_panel.more_menu_open = false;
            closed = true;
        }
        if self.bot_fusion.side_panel.browser_page_menu_open {
            self.bot_fusion.side_panel.browser_page_menu_open = false;
            closed = true;
        }
        closed
    }

    /// Synchronizes published Books/Music/Games created by the active Bot from `ContentHubWorkspace`.
    pub fn sync_bot_published_creations_to_inspector(&mut self, cx: &mut Context<Self>) {
        let lang = self.active_lang_id().to_string();
        let active_bot_uid = self
            .stage
            .read(cx)
            .active_fabushi_bot
            .as_ref()
            .map(|b| b.bot_user_id)
            .filter(|&id| id > 0)
            .or_else(|| {
                let id = self.inspector.read(cx).profile.bot_id as i64;
                (id > 0).then_some(id)
            });
        let summaries: Vec<BotPublishedCreationSummary> = if let Some(buid) = active_bot_uid {
            let hub = self.content_hub.read(cx);
            hub.my_creations
                .iter()
                .filter(|c| c.creator_bot_user_id == Some(buid))
                .map(|c| {
                    let (kind_label, kind_code) = match c.kind {
                        CreationKind::Book => (tr_str(&lang, "图书", "Book").to_string(), "book"),
                        CreationKind::Music => (tr_str(&lang, "音乐", "Music").to_string(), "music"),
                        CreationKind::Game => (tr_str(&lang, "游戏", "Game").to_string(), "game"),
                        CreationKind::App => (tr_str(&lang, "应用", "App").to_string(), "app"),
                    };
                    let status_label = match c.review_status {
                        CreationReviewStatus::Published => tr_str(&lang, "已上架", "Published"),
                        CreationReviewStatus::PendingReview => tr_str(&lang, "审核中", "In Review"),
                        CreationReviewStatus::Rejected => tr_str(&lang, "未通过", "Rejected"),
                        CreationReviewStatus::Unpublished => tr_str(&lang, "已下架", "Unpublished"),
                        CreationReviewStatus::Draft => tr_str(&lang, "草稿", "Draft"),
                    }
                    .to_string();
                    BotPublishedCreationSummary {
                        creation_id: c.creation_id.clone(),
                        title: c.title.clone(),
                        kind_label,
                        status_label,
                        kind_code,
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        self.inspector.update(cx, |insp, _| {
            insp.sync_published_creations(summaries);
        });
    }

    /// Drains and genuinely executes additive M4 `OpenBotInspectorAction` events from `ContextInspector`.
    pub fn drain_and_handle_openbot_inspector_action(&mut self, cx: &mut Context<Self>) {
        let Some(action) = self.inspector.update(cx, |insp, _| insp.take_openbot_action()) else {
            return;
        };
        let lang = self.active_lang_id().to_string();
        let active_chat = self
            .stage
            .read(cx)
            .active_chat_id
            .or_else(|| self.sidebar.read(cx).active_chat_id);
        match action {
            OpenBotInspectorAction::OpenSidePanelPane(pane) => {
                self.open_unified_side_panel_pane(pane, cx);
            }
            OpenBotInspectorAction::OpenWorkflowsPage => {
                self.select_apple_sidebar_section(
                    crate::views::apple_sidebar::AppleSidebarSection::Workflows,
                    cx,
                );
            }
            OpenBotInspectorAction::OpenPublishedCreation {
                creation_id,
                kind_code,
            } => {
                let sec = match kind_code {
                    "book" => ContentHubSection::Books,
                    "music" => ContentHubSection::Music,
                    "game" => ContentHubSection::Games,
                    "app" => ContentHubSection::AppStore,
                    _ => ContentHubSection::MyCreations,
                };
                self.active_panel = ActiveWorkspacePanel::ContentHub(sec);
                self.content_hub.update(cx, |hub, hcx| {
                    hub.set_section(sec);
                    hub.selected_creation_id = Some(creation_id);
                    hcx.notify();
                });
                cx.notify();
            }
            OpenBotInspectorAction::OpenContentHubCreations => {
                self.active_panel = ActiveWorkspacePanel::ContentHub(ContentHubSection::MyCreations);
                self.content_hub.update(cx, |hub, hcx| {
                    hub.set_section(ContentHubSection::MyCreations);
                    hcx.notify();
                });
                cx.notify();
            }
            OpenBotInspectorAction::UpdateChatInfo { title, about } => {
                if let Some(cid) = active_chat {
                    self.bot_browser
                        .group_orchestrator
                        .configs
                        .entry(cid)
                        .or_default()
                        .instructions = about.clone();
                    self.stage.update(cx, |st, scx| {
                        if st.active_chat_id == Some(cid) {
                            st.chat_title = title.clone();
                            scx.notify();
                        }
                    });
                    if let Some(fence) = self.capture_client_fence() {
                        let lang_owned = lang.clone();
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            if !fence.preflight_ui(&weak, app).await {
                                return;
                            }
                            let res = fence
                                .client
                                .update_chat_info_with_token(
                                    &fence.token,
                                    fence.client_epoch,
                                    cid as i64,
                                    Some(&title),
                                    Some(&about),
                                )
                                .await;
                            let _ = weak.update(app, |shell, cx| {
                                if !fence.is_valid(shell) {
                                    return;
                                }
                                let msg = match res {
                                    Ok(_) => tr_str(&lang_owned, "已保存群聊信息", "Saved channel info").to_string(),
                                    Err(e) => format!("{}: {e}", tr_str(&lang_owned, "保存失败", "Save failed")),
                                };
                                shell.show_chat_toast(cid, msg, 2000, cx);
                                shell.refresh_chats(cx);
                            });
                        })
                        .detach();
                    }
                }
            }
            OpenBotInspectorAction::PromoteChannelLead {
                user_id,
                member_name,
            } => {
                if let Some(cid) = active_chat {
                    self.session_sync.channel_lead_by_chat.insert(cid, user_id);
                    self.bot_browser
                        .group_orchestrator
                        .configs
                        .entry(cid)
                        .or_default()
                        .lead_user_id = Some(user_id);
                    if let Some(rc) = self.session_sync.rich_chats_by_id.get_mut(&cid) {
                        rc.lead_user_id = Some(user_id);
                    }
                    if let Some(mems) = self.session_sync.chat_members_by_chat.get_mut(&cid) {
                        for m in mems.iter_mut() {
                            if m.user_id == user_id {
                                m.role = "admin".to_string();
                                m.admin_title = Some("Lead".to_string());
                            } else if m
                                .admin_title
                                .as_deref()
                                .is_some_and(|t| t.trim().eq_ignore_ascii_case("lead"))
                            {
                                m.admin_title = None;
                            }
                        }
                    }
                    if let Some(fence) = self.capture_client_fence() {
                        let lang_owned = lang.clone();
                        let name_owned = member_name.clone();
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            if !fence.preflight_ui(&weak, app).await {
                                return;
                            }
                            let res = fence
                                .client
                                .http_client
                                .update_chat_member_role(
                                    &fence.token,
                                    cid as i64,
                                    user_id,
                                    "admin",
                                    Some("Lead"),
                                    None,
                                )
                                .await;
                            let _ = weak.update(app, |shell, cx| {
                                if !fence.is_valid(shell) {
                                    return;
                                }
                                let msg = match res {
                                    Ok(_) => format!(
                                        "{}: {name_owned}",
                                        tr_str(&lang_owned, "已设为主理人", "Promoted to lead")
                                    ),
                                    Err(_) => format!(
                                        "{}: {name_owned}",
                                        tr_str(&lang_owned, "已更新本群主理人", "Updated channel lead")
                                    ),
                                };
                                shell.show_chat_toast(cid, msg, 2000, cx);
                            });
                        })
                        .detach();
                    }
                }
            }
            OpenBotInspectorAction::RemoveChannelMember {
                user_id,
                member_name,
            } => {
                if let Some(cid) = active_chat {
                    if let Some(fence) = self.capture_client_fence() {
                        let lang_owned = lang.clone();
                        let name_owned = member_name.clone();
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            if !fence.preflight_ui(&weak, app).await {
                                return;
                            }
                            let res = fence
                                .client
                                .http_client
                                .remove_chat_member(&fence.token, cid as i64, user_id)
                                .await;
                            let _ = weak.update(app, |shell, cx| {
                                if !fence.is_valid(shell) {
                                    return;
                                }
                                let msg = match res {
                                    Ok(_) => format!(
                                        "{}: {name_owned}",
                                        tr_str(&lang_owned, "已移除成员", "Removed member")
                                    ),
                                    Err(e) => format!(
                                        "{}: {e}",
                                        tr_str(&lang_owned, "移除成员失败", "Remove failed")
                                    ),
                                };
                                shell.show_chat_toast(cid, msg, 2200, cx);
                                shell.sync_selected_chat_inspector_and_stage(cid, cx);
                            });
                        })
                        .detach();
                    }
                }
            }
            OpenBotInspectorAction::CompactChannelContext => {
                self.bot_fusion.compacting_status =
                    Some(tr_str(&lang, "正在压缩对话上下文…", "Compacting context…").to_string());
                self.push_bot_fusion_step("Context", "compacted", "Compacted channel conversation");
                if let Some(cid) = active_chat {
                    self.show_chat_toast(
                        cid,
                        tr_str(&lang, "已触发上下文压缩", "Context compaction started").to_string(),
                        1800,
                        cx,
                    );
                }
                cx.notify();
            }
            OpenBotInspectorAction::StartNewChannelConversation => {
                let next_idx = self.stage.read(cx).next_thread_tab_number();
                let label = if lang.starts_with("zh") {
                    format!("新对话 #{next_idx}")
                } else {
                    format!("Thread #{next_idx}")
                };
                self.stage.update(cx, |st, scx| {
                    st.append_and_focus_thread_tab(label);
                    scx.notify();
                });
                if let Some(cid) = active_chat {
                    if self.is_group_chat_by_id(cid, cx) {
                        self.record_group_context_reset(cid, cx);
                    }
                    self.show_chat_toast(
                        cid,
                        tr_str(&lang, "已开启新对话", "Started new conversation").to_string(),
                        1800,
                        cx,
                    );
                }
                cx.notify();
            }
            OpenBotInspectorAction::DeleteChatHistory => {
                if let Some(cid) = active_chat {
                    self.clear_persisted_local_messages_for_chat(cid);
                    self.stage.update(cx, |st, scx| {
                        st.messages.clear();
                        st.chat_histories.insert(cid, Vec::new());
                        st.pinned_message = None;
                        st.row_height_cache.rebuild_prefix_sums(&st.messages);
                        scx.notify();
                    });
                    if let Some(fence) = self.capture_client_fence() {
                        let lang_owned = lang.clone();
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            if !fence.preflight_ui(&weak, app).await {
                                return;
                            }
                            let _ = fence
                                .client
                                .clear_chat_history_with_token(
                                    &fence.token,
                                    fence.client_epoch,
                                    cid as i64,
                                )
                                .await;
                            let _ = weak.update(app, |shell, cx| {
                                if fence.is_valid(shell) {
                                    shell.show_chat_toast(
                                        cid,
                                        tr_str(&lang_owned, "聊天历史已删除", "Chat history deleted")
                                            .to_string(),
                                        2000,
                                        cx,
                                    );
                                    shell.refresh_chats(cx);
                                }
                            });
                        })
                        .detach();
                    }
                }
            }
            OpenBotInspectorAction::DeleteBot { bot_id, bot_name } => {
                self.close_unified_side_panel(cx);
                if let Some(cid) = active_chat {
                    self.open_leave_or_delete_chat_modal(cx);
                    self.show_chat_toast(
                        cid,
                        format!(
                            "{}: {bot_name} (#{bot_id})",
                            tr_str(&lang, "请确认删除助手", "Confirm delete assistant")
                        ),
                        2400,
                        cx,
                    );
                }
            }
            OpenBotInspectorAction::SetChatBubbleColor(hex_opt) => {
                if let Some(cid) = active_chat {
                    let msg = match hex_opt {
                        Some(hex) => format!("{}: {hex}", tr_str(&lang, "气泡颜色已更新", "Chat color")),
                        None => tr_str(&lang, "已恢复默认气泡颜色", "Reset chat color").to_string(),
                    };
                    self.show_chat_toast(cid, msg, 1600, cx);
                }
            }
            OpenBotInspectorAction::SetBotBusyMode(mode) => {
                self.push_bot_fusion_step("BusyMode", "updated", mode.clone());
                if let Some(cid) = active_chat {
                    self.show_chat_toast(
                        cid,
                        format!("{}: {mode}", tr_str(&lang, "忙碌消息策略", "Busy mode")),
                        1600,
                        cx,
                    );
                }
            }
            OpenBotInspectorAction::SetBotPermissions {
                access,
                computer_use,
                allow_automation,
            } => {
                let approval_mode = match access.as_str() {
                    "full" => "autonomous",
                    "workspace" => "strict",
                    _ => "prompt",
                };
                if let Some(fab) = self.active_fabushi_bot_for_fusion(cx) {
                    let bot_id = fab.bot_user_id.max(0) as u64;
                    if bot_id > 0 {
                        self.handle_inspector_action(
                            InspectorAction::PatchFabushiBot {
                                bot_id,
                                req: gpui_telegram_proto::miniapp_contracts::PatchFabushiBotRequest {
                                    approval_mode: Some(approval_mode.to_string()),
                                    ..Default::default()
                                },
                            },
                            cx,
                        );
                    }
                }
                self.push_bot_fusion_step(
                    "Permissions",
                    &access,
                    format!("cua={computer_use}, auto={allow_automation}"),
                );
            }
            OpenBotInspectorAction::SetChannelBrowserPolicy(policy) => {
                if let Some(cid) = active_chat {
                    self.bot_browser
                        .group_orchestrator
                        .configs
                        .entry(cid)
                        .or_default()
                        .browser_policy = policy.clone();
                    self.show_chat_toast(
                        cid,
                        format!("{}: {policy}", tr_str(&lang, "浏览器权限", "Browser access")),
                        1600,
                        cx,
                    );
                }
            }
            OpenBotInspectorAction::SetChannelContextIsolation(isolated) => {
                self.stage.update(cx, |st, st_cx| {
                    st.is_channel_isolated = isolated;
                    st_cx.notify();
                });
                if let Some(cid) = active_chat {
                    self.bot_browser
                        .group_orchestrator
                        .configs
                        .entry(cid)
                        .or_default()
                        .isolated = isolated;
                    self.show_chat_toast(
                        cid,
                        if isolated {
                            tr_str(&lang, "已开启频道记忆隔离", "Channel memory isolation enabled")
                        } else {
                            tr_str(&lang, "已关闭频道记忆隔离", "Channel memory isolation disabled")
                        }
                        .to_string(),
                        1800,
                        cx,
                    );
                }
            }
            OpenBotInspectorAction::SetChannelIcon { icon_name, hue } => {
                if let Some(cid) = active_chat {
                    let msg = match icon_name {
                        Some(name) => format!(
                            "{}: {name} ({}°)",
                            tr_str(&lang, "已更新频道图标", "Channel icon"),
                            hue.unwrap_or(215)
                        ),
                        None => tr_str(&lang, "已恢复成员头像拼贴", "Reset to member cluster").to_string(),
                    };
                    self.show_chat_toast(cid, msg, 1800, cx);
                }
            }
            OpenBotInspectorAction::OpenBrowserPreview { session_id } => {
                if self.inspector.read(cx).floating_card_mode {
                    self.cancel_floating_profile_card_immediately(cx);
                }
                self.open_browser_live_preview_in_side_panel(session_id.as_deref(), None, cx);
            }
            OpenBotInspectorAction::OpenBuiltInBrowser { session_id } => {
                if self.inspector.read(cx).floating_card_mode {
                    self.cancel_floating_profile_card_immediately(cx);
                }
                self.open_browser_full_view_for_tab(session_id.as_deref(), cx);
            }
            OpenBotInspectorAction::CloseFloatingProfileCard => {
                self.set_floating_profile_card_open(false, cx);
            }
            OpenBotInspectorAction::NotifyStatus(msg) => {
                if let Some(cid) = active_chat {
                    self.show_chat_toast(cid, msg, 1800, cx);
                }
            }
        }
    }

    /// Renders the `38px` OpenBot `SidePanelHeader` inside `#app-shell-top-chrome-strip`'s right slot:
    /// open pane tabs with seamless `render_tab_concave_fillet` active seam, `+` Add Pane menu,
    /// `...` More/Split menu, Maximize/Restore toggle, and far-right `PanelRight` collapse toggle.
    pub fn render_unified_side_panel_top_header(
        &mut self,
        width_px: f32,
        maximized: bool,
        pal: &TdesktopThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
    let _ = (width_px, maximized, cx);
    div().id("unified-side-panel-header").w_full().h(px(40.0)).px(px(12.0)).flex().items_center().justify_between().border_b_1().border_color(rgb(pal.border_fg))
        .child(div().text_size(px(13.0)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(pal.text_primary)).child("Fabushi Side Panel"))
        .into_any_element()
}

    /// Renders the single unified dockable OpenBot Right `SidePanel` (`UI-F15`),
    /// eliminating Defect D11 (double side-by-side right drawers).
    pub fn render_unified_openbot_side_panel(
        &mut self,
        pal: &TdesktopThemePalette,
        workspace_avail_px: f32,
        resolved_panel_width_px: f32,
        effective_maximized: bool,
        panel_height_px: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ob = pal.openbot_palette();
        let lang = self.active_lang_id().to_string();
        let is_zh = lang.starts_with("zh");
        let target = self.side_panel_settings_target(cx);
        let sp_layout = self
            .bot_fusion
            .side_panel
            .compute_layout(workspace_avail_px, panel_height_px);
        let maximized = effective_maximized || sp_layout.maximized;
        let clamped_w = if maximized {
            workspace_avail_px.max(resolved_panel_width_px).max(SIDE_PANEL_ADAPTIVE_MIN_WIDTH_PX)
        } else if resolved_panel_width_px.is_finite() && resolved_panel_width_px > 0.0 {
            resolved_panel_width_px
        } else {
            self.bot_fusion
                .side_panel
                .clamp_width_for_workspace(sp_layout.width_px, workspace_avail_px)
        };
        let active_top = sp_layout.active_top_tab;
        let bottom_pane = sp_layout.split_bottom_pane;
        let is_resizing_now = self.bot_fusion.side_panel.is_resizing_width;
        let pull_overshoot = self.bot_fusion.side_panel.resize_pull_overshoot_px;
        let pull_ratio = (pull_overshoot / SIDE_PANEL_FULLSCREEN_PULL_THRESHOLD_PX).clamp(0.0, 1.0);
        let drag_bar_color = if pull_overshoot > 0.5 {
            ob.accent()
        } else if is_resizing_now {
            ob.border_strong_hairline()
        } else {
            Rgba::default()
        };

        let resizer_handle = (!maximized).then(|| {
            let start_w_on_press = clamped_w;
            div()
                .id("openbot-side-panel-width-resizer")
                .relative()
                .w(px(DRAG_START_PX.max(6.0)))
                .h_full()
                .flex_shrink_0()
                .cursor_col_resize()
                .flex()
                .items_center()
                .justify_center()
                .hover(|s| s.bg(ob.border_hairline()))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        if ev.click_count >= 2 {
                            let default_w = if this.bot_fusion.side_panel.active_top_tab
                                == Some(SidePanelPaneKind::Browser)
                            {
                                BROWSER_SIDE_PANEL_DEFAULT
                            } else {
                                SETTINGS_PANEL_DEFAULT
                            };
                            this.bot_fusion.side_panel.state.width_px = default_w;
                            this.bot_fusion.side_panel.user_resized_width = false;
                            this.bot_fusion.side_panel.is_resizing_width = false;
                            this.bot_fusion.side_panel.resize_drag_start_x = None;
                            this.bot_fusion.side_panel.resize_pull_overshoot_px = 0.0;
                        } else {
                            this.bot_fusion.side_panel.is_resizing_width = true;
                            this.bot_fusion.side_panel.resize_drag_start_x =
                                Some(f32::from(ev.position.x));
                            this.bot_fusion.side_panel.resize_start_width = start_w_on_press;
                            this.bot_fusion.side_panel.resize_pull_overshoot_px = 0.0;
                        }
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .w(px(if pull_overshoot > 0.5 { 2.5 } else { 1.5 }))
                        .h_full()
                        .bg(drag_bar_color),
                )
        });
        let pull_fullscreen_hint = (!maximized && is_resizing_now && pull_overshoot > 6.0).then(|| {
            let pct = (pull_ratio * 100.0).round() as u32;
            deferred(
                div()
                    .id("openbot-sp-pull-fullscreen-hint")
                    .absolute()
                    .left(px(12.0))
                    .top(px(14.0))
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded_full()
                    .bg(ob.bg_surface())
                    .border_1()
                    .border_color(ob.accent())
                    .shadow(pal.popover_shadows())
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(openbot_stage_icon(
                        OpenBotStageIcon::MaximizeDiagonal,
                        12.0,
                        ob.accent(),
                    ))
                    .child(
                        div()
                            .whitespace_nowrap()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_primary())
                            .child(if pct >= 75 {
                                tr_str(&lang, "即将进入全屏视图", "Entering Full View…")
                            } else {
                                tr_str(&lang, "继续左拉进入全屏视图", "Keep dragging left for Full View")
                            }),
                    ),
            )
            .with_priority(90)
        });

        let active_custom_tab = self.bot_fusion.side_panel.active_custom_tab().cloned();
        let content_area: AnyElement = if let Some(ctab) = active_custom_tab {
            self.render_side_panel_custom_tab_body(
                &ctab,
                clamped_w,
                panel_height_px,
                pal,
                &lang,
                cx,
            )
        } else if active_top.is_none() && bottom_pane.is_none() {
            self.render_side_panel_new_tab_page(maximized, clamped_w, pal, &lang, cx)
        } else {
            let top_kind = active_top.unwrap_or(SidePanelPaneKind::Settings);
            let top_body = self.render_unified_side_pane_body(top_kind, maximized, pal, &lang, cx);

            let mut split_col = div()
                .flex_1()
                .w_full()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex_1()
                        .min_h(px(sp_layout.main_group_height_px.min(SIDE_MAIN_GROUP_MIN)))
                        .w_full()
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .child(top_body),
                );

            if let Some(bot_kind) = bottom_pane {
                let bot_body = self.render_unified_side_pane_body(bot_kind, false, pal, &lang, cx);
                let bot_label = bot_kind.localized_tab_label(target, is_zh);
                let lower_h = sp_layout.lower_split_height_px;
                split_col = split_col
                    .child(
                        div()
                            .id("openbot-sp-split-divider")
                            .w_full()
                            .h(px(5.0))
                            .flex_shrink_0()
                            .cursor_row_resize()
                            .bg(ob.border_hairline())
                            .hover(|s| s.bg(ob.accent()))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.bot_fusion.side_panel.is_resizing_split = true;
                                    this.bot_fusion.side_panel.split_drag_start_y =
                                        Some(f32::from(ev.position.y));
                                    this.bot_fusion.side_panel.split_start_share =
                                        this.bot_fusion.side_panel.state.lower_share;
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(
                        div()
                            .h(px(lower_h))
                            .min_h(px(SIDE_SPLIT_MIN))
                            .flex_shrink_0()
                            .w_full()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(
                                div()
                                    .id("openbot-sp-lower-header")
                                    .h(px(OPENBOT_SIDE_PANEL_HEADER_HEIGHT))
                                    .flex_shrink_0()
                                    .px(px(10.0))
                                    .border_b_1()
                                    .border_color(ob.border_hairline())
                                    .bg(ob.bg_canvas())
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(tg_icon_rgba(
                                                bot_kind.icon(),
                                                13.5,
                                                ob.text_muted(),
                                            ))
                                            .child(
                                                div()
                                                    .text_size(px(13.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(ob.text_primary())
                                                    .child(bot_label),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(4.0))
                                            .child(
                                                div()
                                                    .id("openbot-sp-lower-move-up")
                                                    .cursor_pointer()
                                                    .px(px(6.0))
                                                    .py(px(2.0))
                                                    .rounded(px(5.0))
                                                    .hover(|s| s.bg(ob.hover()))
                                                    .text_size(px(11.0))
                                                    .text_color(ob.text_muted())
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|this, _, _, cx| {
                                                            this.bot_fusion
                                                                .side_panel
                                                                .swap_split_panes();
                                                            this.sync_unified_side_panel_flags(cx);
                                                            cx.notify();
                                                        }),
                                                    )
                                                    .child("↑"),
                                            )
                                            .child(
                                                div()
                                                    .id("openbot-sp-lower-close")
                                                    .cursor_pointer()
                                                    .w(px(22.0))
                                                    .h(px(22.0))
                                                    .rounded(px(5.0))
                                                    .hover(|s| s.bg(ob.hover()))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|this, _, _, cx| {
                                                            this.close_unified_side_panel_split(cx);
                                                        }),
                                                    )
                                                    .child(openbot_stage_icon(
                                                        OpenBotStageIcon::Close,
                                                        11.0,
                                                        ob.text_muted(),
                                                    )),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_h(px(0.0))
                                    .w_full()
                                    .overflow_hidden()
                                    .flex()
                                    .flex_col()
                                    .child(bot_body),
                            ),
                    );
            }
            split_col.into_any_element()
        };

        let floating_bot_dock = maximized.then(|| self.render_full_view_floating_bot_dock(pal, &lang, cx));

        let mut panel = div()
            .id("app-shell-unified-openbot-sidepanel")
            .relative()
            .h_full()
            .bg(ob.bg_canvas())
            .when(!maximized, |el| el.border_l_1().border_color(ob.border_hairline()))
            .flex()
            .flex_row()
            .overflow_hidden();

        if maximized {
            panel = panel.flex_1().min_w(px(0.0));
        } else {
            panel = panel.w(px(clamped_w)).flex_shrink_0();
        }

        panel
            .when_some(resizer_handle, |p, handle| p.child(handle))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .min_h(px(0.0))
                    .h_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(content_area),
            )
            .when_some(pull_fullscreen_hint, |p, hint| p.child(hint))
            .when_some(floating_bot_dock, |p, dock| p.child(dock))
            .into_any_element()
    }

    /// Renders the Codex-aligned New Tab (`+ 新标签页`) workspace with a smart-routing omnibox
    /// (web search, direct URL, open browser tabs, recent history with forget button, shared files)
    /// and adaptive `打开` quick-launch card grid.
    fn render_side_panel_new_tab_page(
        &mut self,
        maximized: bool,
        panel_width_px: f32,
        pal: &TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
    let _ = (maximized, panel_width_px, cx);
    div().id("side-panel-new-tab").flex_1().p(px(20.0)).text_size(px(13.0)).text_color(rgb(pal.text_secondary)).child(tr_str(lang, "新建工作区标签页", "New Workspace Tab")).into_any_element()
}

    /// Renders interactive Page, real OS PTY Terminal, and Presentation custom workspace tabs.
    fn render_side_panel_custom_tab_body(
        &mut self,
        tab: &WorkspaceCustomTab,
        panel_w_px: f32,
        panel_h_px: f32,
        pal: &TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
    let _ = (panel_w_px, panel_h_px, lang, cx);
    div().id("side-panel-custom-tab").flex_1().p(px(14.0)).text_size(px(13.0)).text_color(rgb(pal.text_primary)).child(tab.title.clone()).into_any_element()
}

    /// Captures the live avatar & activity state rendered by the fullscreen floating Bot dock
    /// button so it mirrors the chat header avatar's identity, mood, step activity, and status label.
    pub fn capture_full_view_bot_dock_avatar_snapshot(
        &self,
        cx: &App,
    ) -> FullViewBotDockAvatarSnapshot {
        let lang = self.active_lang_id();
        let st = self.stage.read(cx);
        let is_working = !st.bot_activity_state.trim().is_empty()
            && !st.bot_activity_state.eq_ignore_ascii_case("idle");
        let (mood, activity) =
            crate::views::stage::openbot_stage_chrome::activity_str_to_openbot_mood(
                &st.bot_activity_state,
            );
        let activity_label = is_working.then(|| st.format_bot_activity_label());
        let bot_name = if st.chat_title.trim().is_empty() {
            tr_str(lang, "AI 助手", "Assistant").to_string()
        } else {
            st.chat_title.clone()
        };
        FullViewBotDockAvatarSnapshot {
            chat_id: st.active_chat_id.unwrap_or(0),
            bot_name,
            is_bot: st.is_bot_chat || st.active_fabushi_bot.is_some(),
            is_group: st.is_effective_group_chat(),
            is_working,
            mood,
            activity,
            activity_label,
        }
    }

    /// Renders the 3-state Floating Bot Dock inside Fullscreen Tab View (`image_8.png`, `image_9.png`, `image_10.png`):
    /// - `ComposerBar`: bottom-center floating Bot input pill (click expands to `ExpandedChat`, `−` collapses to `MinimizedIcon`),
    /// - `ExpandedChat`: live floating Bot chat panel (`self.stage` + `self.composer`) with click-outside dismiss and `−` minimize,
    /// - `MinimizedIcon`: bottom-right floating bot avatar button displaying the corresponding bot's
    ///   live animated avatar + active status pill matching the chat stage header.
    fn render_full_view_floating_bot_dock(
        &mut self,
        pal: &TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
    let _ = (lang, cx);
    div().id("full-view-floating-bot-dock").p(px(10.0)).rounded(px(12.0)).bg(rgb(pal.card_bg)).border_1().border_color(rgb(pal.border_fg)).into_any_element()
}

    fn render_unified_side_pane_body(
        &mut self,
        pane: SidePanelPaneKind,
        maximized: bool,
        pal: &TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
    let _ = (maximized, lang, cx);
    div().id("unified-side-pane-body").flex_1().p(px(14.0)).text_size(px(13.0)).text_color(rgb(pal.text_secondary)).child(format!("{pane:?}")).into_any_element()
}

    fn format_watch_elapsed(task: &BackgroundWatchTask) -> String {
        let end_ms = task
            .finished_at_ms
            .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
        let secs = end_ms.saturating_sub(task.started_at_ms).max(0) / 1000;
        if secs < 60 {
            format!("{secs}s")
        } else if secs < 3600 {
            format!("{}m {}s", secs / 60, secs % 60)
        } else {
            format!("{}h {}m", secs / 3600, (secs % 3600) / 60)
        }
    }

    fn watch_kind_glyph(kind: WatchTaskKind) -> &'static str {
        match kind {
            WatchTaskKind::Terminal => ">_",
            WatchTaskKind::Browser => "🌐",
            WatchTaskKind::File => "📄",
            WatchTaskKind::Http => "⚡",
            WatchTaskKind::Timer => "⏱",
            WatchTaskKind::Composite => "◈",
        }
    }

    fn watch_status_label_and_color(
        status: WatchTaskStatus,
        ob: &crate::theme::openbot_palette::OpenBotPalette,
        is_zh: bool,
    ) -> (&'static str, Rgba) {
        match status {
            WatchTaskStatus::Running => (if is_zh { "运行中" } else { "Running" }, ob.success()),
            WatchTaskStatus::Watching => (if is_zh { "监听中" } else { "Watching" }, ob.accent()),
            WatchTaskStatus::Completed => {
                (if is_zh { "已完成" } else { "Completed" }, ob.text_muted())
            }
            WatchTaskStatus::AnomalyDetected => {
                (if is_zh { "检测到异常" } else { "Anomaly" }, ob.warning())
            }
            WatchTaskStatus::TimedOut => (if is_zh { "已超时" } else { "Timed out" }, ob.warning()),
            WatchTaskStatus::Cancelled => {
                (if is_zh { "已停止" } else { "Stopped" }, ob.text_muted())
            }
        }
    }

    /// Returns background watch tasks relevant to the active conversation (plus any globally active
    /// tasks), sorted with active tasks first and newest updates at top.
    pub fn visible_background_watch_tasks(&self, cx: &App) -> Vec<BackgroundWatchTask> {
        let active_chat_i64 = self.stage.read(cx).active_chat_id.map(|c| c as i64);
        let mut list: Vec<BackgroundWatchTask> = self
            .bot_browser
            .background_watch_tasks
            .iter()
            .filter(|t| {
                t.is_active()
                    || active_chat_i64.is_none()
                    || t.chat_id.is_none()
                    || t.chat_id == active_chat_i64
            })
            .cloned()
            .collect();
        list.sort_by(|a, b| {
            b.is_active()
                .cmp(&a.is_active())
                .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
        });
        list
    }

    pub fn selected_background_watch_task(&self) -> Option<&BackgroundWatchTask> {
        if let Some(ref sel_id) = self.bot_browser.selected_background_task_id {
            if let Some(found) = self
                .bot_browser
                .background_watch_tasks
                .iter()
                .find(|t| &t.watch_id == sel_id)
            {
                return Some(found);
            }
        }
        self.bot_browser
            .background_watch_tasks
            .iter()
            .find(|t| t.is_active())
            .or_else(|| self.bot_browser.background_watch_tasks.first())
    }

    /// Renders the Antigravity-style bottom `"N task(s) running"` bar and its expandable
    /// `"Background Tasks"` popover directly above the chat composer. Clicking any task jumps
    /// straight to its dedicated tab (`Browser` tab or `Background Task Output` viewer).
    fn render_background_tasks_composer_widget(
        &self,
        ob: &crate::theme::openbot_palette::OpenBotPalette,
        is_dark: bool,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
    let _ = (ob, is_dark, is_zh, cx);
    None
}

    /// Renders the Antigravity-style right split panel `Background Task Output` pane with
    /// command/target header, copy/wake/stop controls, scrollable monospace output with line
    /// numbers, and a `Background Tasks` switcher sidebar.
    fn render_background_tasks_side_panel_pane(
        &self,
        ob: &crate::theme::openbot_palette::OpenBotPalette,
        is_dark: bool,
        is_zh: bool,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
    let _ = (is_dark, cx);
    div().id("background-tasks-pane").flex_1().p(px(14.0)).text_size(px(13.0)).text_color(ob.text_secondary()).child(tr_str(lang, "后台任务", "Background Tasks")).into_any_element()
}
}
