//! Native Bot Fusion Controller & Inline UI (`AppShell` <-> `FabushiBotFusionRuntime`).
//!
//! Unifies OpenBot & Orca capabilities directly inside Fabushi's existing native Bot system:
//! - Automatic 1:1 local `FabushiBotFusionRuntime` agent provisioning keyed by `FabushiBotSummaryDto::agent_id`.
//! - Live Memory CRUD + Tidy-Up, Skills & MCP management, Routines, and Approval Workflows.
//! - In-chat Bot Quick Bar, inline `ask_ui` approval cards, Queue/Steer bar, ephemeral Side-Question,
//!   `$` Skills/Routines/Workflows composer command execution, and 380px Bot Companion SidePanel.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use crate::views::app_shell::bot_fusion_runtime::{
    AgentMemoryStore, BranchThreadInput, CreateAgentRequest, FabushiBotFusionRuntime,
    QueueAddInput, QueueSteerInput, RoutineRunRequest, RoutineSaveRequest, SaveSkillInput,
    SideQuestionInput, WorkflowRunRequest, WorkflowSaveRequest,
};
use fabushi_ui_specs::contracts::routines::{
    RoutineLimitPolicy, RoutineMissedPolicy, RoutineRunKind, RoutineRunPlace, RoutineSchedule,
};
use fabushi_ui_specs::contracts::workflows::{
    WorkflowEdge, WorkflowFieldValue, WorkflowGraph, WorkflowNode, WorkflowNodeKind, WorkflowPoint,
    WorkflowPortType,
};
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_agent::hermes::{BackgroundWatchTask, WatchTaskKind, WatchTaskStatus};
use gpui_telegram_proto::creations::{CreationKind, CreationReviewStatus};
use gpui_telegram_proto::miniapp_contracts::FabushiBotSummaryDto;

use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette, tg_icon, tg_icon_rgba};
use crate::views::composer::{
    QueueItemOriginKind, QueueItemStatusKind, collapse_single_line, present_bot_fusion_queue_item,
};
use crate::views::content_hub::ContentHubSection;
use crate::views::drawer::inspector_tabs::{BotPublishedCreationSummary, OpenBotInspectorAction};
use crate::views::drawer::{
    BotCompanionTab, BotFusionActivityTopic, BotFusionAskCard, BotFusionDollarCandidate,
    BotFusionMcpItem, BotFusionMemoryItem, BotFusionQueueItem, BotFusionQueueSenderKind,
    BotFusionRoutineItem, BotFusionSkillItem, BotFusionSnapshot, BotFusionStepItem,
    BotFusionWorkflowItem, InspectorAction, InspectorSubpage, InspectorTab,
};
use crate::views::openbot::WorkflowCanvasState;
use crate::views::openbot::channel_view::{
    AwaitingReplyEntry, AwaitingReplyState, ChannelStoppedTasksState,
    render_tucked_awaiting_replies_section, render_tucked_stopped_tasks_section,
};
use crate::views::openbot::side_panel::{
    BROWSER_SIDE_PANEL_DEFAULT, CONVERSATION_PANEL_MIN, DRAG_START_PX, FEED_SIDE_PANEL_DEFAULT,
    LAUNCHER_PRIMARY_PANES, MAX_SIDE_SPLITS, OPENBOT_SIDE_PANEL_HEADER_HEIGHT,
    SETTINGS_PANEL_DEFAULT, SETTINGS_PANEL_MAX, SIDE_MAIN_GROUP_MIN, SIDE_SPLIT_MIN,
    SidePanelPaneKind, SidePanelSettingsTarget, SidePanelState,
};
use crate::views::app_shell::shell_floating_tabs::{
    SidePanelMiniAppTab, TabDragGhostView, TabDragPayload, TabDragSource,
};
use crate::views::shell::{ActiveWorkspacePanel, AppShell};
use crate::views::stage::openbot_stage_chrome::{
    OpenBotStageIcon, normalize_fabushi_plush_spec, openbot_stage_icon, render_tab_concave_fillet,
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
    OpenBotMarkdownDoc(fabushi_harness::BotMarkdownDocKind),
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
    FeedPane,
    MiniAppsPane,
    PluginsPane,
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
    OpenBotMarkdownDoc(fabushi_harness::BotMarkdownDocKind),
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
        if let Some(rest) = q
            .strip_prefix(prefix)
            .or_else(|| lower.starts_with(prefix).then(|| &q[prefix.len()..]))
        {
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

    if let Some(doc_kind) = fabushi_harness::BotMarkdownDocKind::parse(q) {
        return Some(SidePanelNewTabRoute::OpenBotMarkdownDoc(doc_kind));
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
        "动态" | "feed" | "moments" | "社区" | "信息流" | "打开动态" => {
            return Some(SidePanelNewTabRoute::OpenPane(SidePanelPaneKind::Feed));
        }
        "浏览器" | "browser" | "打开浏览器" => {
            return Some(SidePanelNewTabRoute::OpenPane(SidePanelPaneKind::Browser));
        }
        "小程序" | "miniapp" | "miniapps" | "mini app" | "mini apps" | "打开小程序" => {
            return Some(SidePanelNewTabRoute::OpenPane(SidePanelPaneKind::MiniApps));
        }
        "插件" | "plugin" | "plugins" | "fapp" | ".fapp" | "离线插件" | "打开插件" => {
            return Some(SidePanelNewTabRoute::OpenPane(SidePanelPaneKind::Plugins));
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
    pub bot_doc: Option<crate::views::app_shell::side_panel_markdown_editor::BotBoundMarkdownDoc>,
    pub doc_editor: crate::views::app_shell::side_panel_markdown_editor::SidePanelDocEditorRuntime,
}

impl WorkspaceCustomTab {
    pub fn new(
        id: String,
        kind: WorkspaceCustomTabKind,
        seq: u64,
        is_zh: bool,
        cwd: String,
    ) -> Self {
        let title = kind.default_title(seq, is_zh);
        let slides = if kind == WorkspaceCustomTabKind::Presentation {
            vec![
                (
                    if is_zh {
                        "封面页".to_string()
                    } else {
                        "Title Slide".to_string()
                    },
                    if is_zh {
                        "• 点击输入核心观点或大纲\n• 点击右上角「发送到对话」让助手协助完善"
                            .to_string()
                    } else {
                        "• Click to type key talking points\n• Click 'Send to Chat' to polish with your assistant".to_string()
                    },
                ),
                (
                    if is_zh {
                        "核心要点".to_string()
                    } else {
                        "Key Points".to_string()
                    },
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
            bot_doc: None,
            doc_editor:
                crate::views::app_shell::side_panel_markdown_editor::SidePanelDocEditorRuntime::default(),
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
    /// Ordered `BrowserWorkspace` tab IDs owned exclusively by THIS chat/bot's right sidebar.
    pub browser_tab_ids: Vec<String>,
    /// Currently selected `BrowserWorkspace` tab ID within THIS chat/bot's right sidebar.
    pub active_browser_tab_id: Option<String>,
    pub files_filter_draft: String,
    pub unavailable_tabs: BTreeSet<String>,
    pub last_synced_inspector_open: bool,
    pub last_synced_companion_open: bool,
    // Muse New Tab workspace, custom tabs, MiniApp tabs & Fullscreen 3-state floating Bot dock
    pub custom_tabs: Vec<WorkspaceCustomTab>,
    pub active_custom_tab_id: Option<String>,
    pub miniapp_tabs: Vec<SidePanelMiniAppTab>,
    pub active_miniapp_tab_id: Option<String>,
    pub miniapp_tab_seq: u64,
    pub miniapps_filter_draft: String,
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
            browser_tab_ids: Vec::new(),
            active_browser_tab_id: None,
            files_filter_draft: String::new(),
            unavailable_tabs: BTreeSet::new(),
            last_synced_inspector_open: false,
            last_synced_companion_open: false,
            custom_tabs: Vec::new(),
            active_custom_tab_id: None,
            miniapp_tabs: Vec::new(),
            active_miniapp_tab_id: None,
            miniapp_tab_seq: 0,
            miniapps_filter_draft: String::new(),
            new_tab_search_query: String::new(),
            new_tab_search_focused: false,
            new_tab_selected_suggestion_idx: 0,
            user_resized_width: false,
            custom_tab_editor_focused: false,
            custom_tab_seq: 0,
            full_view_bot_dock_mode: FullViewBotDockMode::MinimizedIcon,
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
        self.browser_tab_ids.clear();
        self.active_browser_tab_id = None;
        self.files_filter_draft.clear();
        self.unavailable_tabs.clear();
        self.last_synced_inspector_open = false;
        self.last_synced_companion_open = false;
        self.custom_tabs.clear();
        self.active_custom_tab_id = None;
        self.miniapp_tabs.clear();
        self.active_miniapp_tab_id = None;
        self.miniapps_filter_draft.clear();
        self.new_tab_search_query.clear();
        self.new_tab_search_focused = false;
        self.new_tab_selected_suggestion_idx = 0;
        self.user_resized_width = false;
        self.custom_tab_editor_focused = false;
        self.full_view_bot_dock_mode = FullViewBotDockMode::MinimizedIcon;
        self.full_view_btn_hovered = false;
        self.full_view_showing_bot = false;
    }

    /// Clears transient popovers, focus flags, and active drag/resize state when parking this
    /// chat's right-sidebar workspace during a bot/chat switch.
    pub fn clear_transient_ui_for_chat_switch(&mut self) {
        self.add_menu_open = false;
        self.more_menu_open = false;
        self.browser_page_menu_open = false;
        self.browser_address_focused = false;
        self.new_tab_search_focused = false;
        self.custom_tab_editor_focused = false;
        self.is_resizing_width = false;
        self.resize_drag_start_x = None;
        self.resize_pull_overshoot_px = 0.0;
        self.is_resizing_split = false;
        self.split_drag_start_y = None;
        self.full_view_btn_hovered = false;
        self.hovered_browser_preview_tab_id = None;
    }

    /// Registers a `BrowserWorkspace` tab ID as exclusively owned by this chat's right sidebar.
    pub fn register_browser_tab(&mut self, tab_id: String, activate: bool) {
        if tab_id.trim().is_empty() {
            return;
        }
        if !self.browser_tab_ids.iter().any(|id| id == &tab_id) {
            self.browser_tab_ids.push(tab_id.clone());
        }
        if activate || self.active_browser_tab_id.is_none() {
            self.active_browser_tab_id = Some(tab_id);
        }
        if self.browser_tab_ids.len() > 1 {
            self.browser_page_tabs_shown = true;
        }
    }

    /// Removes a `BrowserWorkspace` tab ID from this chat's right sidebar and reconciles
    /// `active_browser_tab_id` strictly within this chat's remaining owned browser tabs.
    pub fn remove_browser_tab(&mut self, tab_id: &str) -> bool {
        let before = self.browser_tab_ids.len();
        self.browser_tab_ids.retain(|id| id != tab_id);
        let removed = self.browser_tab_ids.len() != before;
        if self.active_browser_tab_id.as_deref() == Some(tab_id) {
            self.active_browser_tab_id = self.browser_tab_ids.last().cloned();
        }
        removed
    }

    /// Prunes stale or detached browser tab IDs that no longer belong in this chat's right sidebar.
    pub fn prune_browser_tabs(
        &mut self,
        live_tab_ids: &std::collections::HashSet<String>,
        detached_tab_ids: &std::collections::HashSet<String>,
    ) {
        self.browser_tab_ids
            .retain(|id| live_tab_ids.contains(id) && !detached_tab_ids.contains(id));
        if let Some(ref aid) = self.active_browser_tab_id {
            if !self.browser_tab_ids.iter().any(|id| id == aid) {
                self.active_browser_tab_id = self.browser_tab_ids.last().cloned();
            }
        } else {
            self.active_browser_tab_id = self.browser_tab_ids.last().cloned();
        }
    }

    /// Returns whether this right-sidebar workspace currently holds any open tabs or panes.
    pub fn has_any_workspace_tabs(&self) -> bool {
        !self.miniapp_tabs.is_empty()
            || !self.custom_tabs.is_empty()
            || !self.open_tabs.is_empty()
            || !self.browser_tab_ids.is_empty()
            || self.split_bottom_pane.is_some()
    }

    /// Counts distinct right-sidebar tabs owned by this chat (MiniApp + Custom + Browser + other panes).
    pub fn total_tab_count(&self) -> usize {
        let non_browser_panes = self
            .open_tabs
            .iter()
            .filter(|&&p| p != SidePanelPaneKind::Browser)
            .count();
        let bottom_extra = self
            .split_bottom_pane
            .filter(|p| *p != SidePanelPaneKind::Browser && !self.open_tabs.contains(p))
            .is_some() as usize;
        self.miniapp_tabs.len()
            + self.custom_tabs.len()
            + self.browser_tab_ids.len()
            + non_browser_panes
            + bottom_extra
    }

    pub fn is_on_new_tab(&self) -> bool {
        self.active_top_tab.is_none()
            && self.active_custom_tab_id.is_none()
            && self.active_miniapp_tab_id.is_none()
            && self.split_bottom_pane.is_none()
    }

    pub fn alloc_miniapp_instance_id(&mut self) -> String {
        self.miniapp_tab_seq = self.miniapp_tab_seq.saturating_add(1).max(1);
        format!("miniapp-tab-{}", self.miniapp_tab_seq)
    }

    pub fn open_miniapp_tab(&mut self, tab: SidePanelMiniAppTab) {
        let id = tab.instance_id.clone();
        if let Some(slot) = self.miniapp_tabs.iter_mut().find(|t| t.instance_id == id) {
            *slot = tab;
        } else {
            self.miniapp_tabs.push(tab);
        }
        self.state.open = true;
        self.full_view_showing_bot = false;
        self.active_top_tab = None;
        self.active_custom_tab_id = None;
        self.split_bottom_pane = None;
        self.active_miniapp_tab_id = Some(id);
        self.add_menu_open = false;
        self.more_menu_open = false;
        self.browser_address_focused = false;
        self.browser_page_menu_open = false;
        self.new_tab_search_focused = false;
        self.custom_tab_editor_focused = false;
        self.sync_active_splits();
    }

    pub fn select_miniapp_tab(&mut self, instance_id: &str) -> bool {
        if self
            .miniapp_tabs
            .iter()
            .any(|t| t.instance_id == instance_id)
        {
            self.state.open = true;
            self.full_view_showing_bot = false;
            self.active_top_tab = None;
            self.active_custom_tab_id = None;
            self.split_bottom_pane = None;
            self.active_miniapp_tab_id = Some(instance_id.to_string());
            self.add_menu_open = false;
            self.more_menu_open = false;
            self.browser_address_focused = false;
            self.browser_page_menu_open = false;
            self.new_tab_search_focused = false;
            self.custom_tab_editor_focused = false;
            self.sync_active_splits();
            true
        } else {
            false
        }
    }

    pub fn detach_miniapp_tab(&mut self, instance_id: &str) -> Option<SidePanelMiniAppTab> {
        let pos = self
            .miniapp_tabs
            .iter()
            .position(|t| t.instance_id == instance_id)?;
        let removed = self.miniapp_tabs.remove(pos);
        if self.active_miniapp_tab_id.as_deref() == Some(instance_id) {
            if let Some(last_m) = self.miniapp_tabs.last() {
                self.active_miniapp_tab_id = Some(last_m.instance_id.clone());
            } else if let Some(last_c) = self.custom_tabs.last() {
                self.active_miniapp_tab_id = None;
                self.active_custom_tab_id = Some(last_c.id.clone());
            } else {
                self.active_miniapp_tab_id = None;
                self.active_top_tab = self.open_tabs.last().copied();
            }
        }
        self.sync_active_splits();
        Some(removed)
    }

    pub fn active_miniapp_tab(&self) -> Option<&SidePanelMiniAppTab> {
        let id = self.active_miniapp_tab_id.as_deref()?;
        self.miniapp_tabs.iter().find(|t| t.instance_id == id)
    }

    pub fn detach_custom_tab(&mut self, id: &str) -> Option<WorkspaceCustomTab> {
        let pos = self.custom_tabs.iter().position(|t| t.id == id)?;
        let removed = self.custom_tabs.remove(pos);
        if self.active_custom_tab_id.as_deref() == Some(id) {
            self.custom_tab_editor_focused = false;
            if let Some(last_custom) = self.custom_tabs.last() {
                self.active_custom_tab_id = Some(last_custom.id.clone());
            } else if let Some(last_m) = self.miniapp_tabs.last() {
                self.active_custom_tab_id = None;
                self.active_miniapp_tab_id = Some(last_m.instance_id.clone());
            } else {
                self.active_custom_tab_id = None;
                self.active_top_tab = self.open_tabs.last().copied();
            }
        }
        self.sync_active_splits();
        Some(removed)
    }

    pub fn dock_custom_tab(&mut self, tab: WorkspaceCustomTab) {
        let id = tab.id.clone();
        if let Some(slot) = self.custom_tabs.iter_mut().find(|t| t.id == id) {
            *slot = tab;
        } else {
            self.custom_tabs.push(tab);
        }
        self.select_custom_tab(&id);
    }

    pub fn open_new_tab_page(&mut self) {
        self.state.open = true;
        self.full_view_showing_bot = false;
        self.active_top_tab = None;
        self.active_custom_tab_id = None;
        self.active_miniapp_tab_id = None;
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
        self.custom_tab_seq = self.custom_tab_seq.saturating_add(1).max(1);
        let seq = self.custom_tab_seq;
        let id = format!("custom-{seq}");
        self.open_custom_tab_with_id(id, seq, kind, is_zh, cwd)
    }

    pub fn open_custom_tab_with_id(
        &mut self,
        id: String,
        seq: u64,
        kind: WorkspaceCustomTabKind,
        is_zh: bool,
        cwd: String,
    ) -> String {
        self.custom_tab_seq = self.custom_tab_seq.max(seq);
        let tab = WorkspaceCustomTab::new(id.clone(), kind, seq, is_zh, cwd);
        self.custom_tabs.push(tab);
        self.state.open = true;
        self.full_view_showing_bot = false;
        self.active_top_tab = None;
        self.active_miniapp_tab_id = None;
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
            self.active_miniapp_tab_id = None;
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
            } else if let Some(last_m) = self.miniapp_tabs.last() {
                self.active_custom_tab_id = None;
                self.active_miniapp_tab_id = Some(last_m.instance_id.clone());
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
        // Every fullscreen tab (MiniApp, Browser, Feed, Files, Tasks, Custom tabs, New Tab, etc.)
        // starts with the compact bottom-right floating bot avatar (`MinimizedIcon`) so the canvas
        // stays 100% unobstructed while keeping one-click floating Bot chat access.
        self.full_view_bot_dock_mode = FullViewBotDockMode::MinimizedIcon;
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
        self.full_view_bot_dock_mode = FullViewBotDockMode::MinimizedIcon;
        self.full_view_btn_hovered = false;
        self.browser_page_menu_open = false;
        self.resize_pull_overshoot_px = 0.0;
        if let Some(prev_w) = self.pre_fullscreen_width_px.take() {
            if prev_w.is_finite() {
                self.state.width_px =
                    prev_w.clamp(SIDE_PANEL_ADAPTIVE_MIN_WIDTH_PX, SETTINGS_PANEL_MAX);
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
            && self.active_miniapp_tab_id.is_none()
            && (self.active_top_tab == Some(SidePanelPaneKind::Settings)
                || self.split_bottom_pane == Some(SidePanelPaneKind::Settings))
    }

    pub fn open_pane(&mut self, pane: SidePanelPaneKind) {
        self.state.open = true;
        self.full_view_showing_bot = false;
        self.active_custom_tab_id = None;
        self.active_miniapp_tab_id = None;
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
                } else if let Some(last_m) = self.miniapp_tabs.last() {
                    self.active_miniapp_tab_id = Some(last_m.instance_id.clone());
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
        self.active_miniapp_tab_id = None;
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
        self.miniapp_tabs.clear();
        self.active_miniapp_tab_id = None;
        self.browser_tab_ids.clear();
        self.active_browser_tab_id = None;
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
            launcher_visible: self.state.open
                && self.active_top_tab.is_none()
                && self.split_bottom_pane.is_none(),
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
        for cand in [
            "/bin/zsh",
            "/bin/bash",
            "/usr/bin/zsh",
            "/usr/bin/bash",
            "/bin/sh",
        ] {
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

/// Last committed native macOS bot-dock overlay snapshot used to short-circuit unchanged frames
/// in O(1) before running `premultiply_bgra8_for_cg` or any AppKit/CoreGraphics calls.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, PartialEq)]
pub struct NativeBotDockOverlayCommitState {
    pub instance_key: String,
    pub image_id: u64,
    pub width: u32,
    pub height: u32,
    pub viewport_size_bits: [u32; 2],
    pub cluster_bounds_bits: [u32; 4],
    pub avatar_slot_bounds_bits: [u32; 4],
    pub pill_bounds_bits: Option<[u32; 4]>,
    pub sprite_layout_bits: [u32; 5],
    pub peer_initials: Option<(String, u32)>,
    pub pill_style: Option<crate::components::bots::bot_dock_overlay::BotDockPillStyle>,
    pub visible: bool,
}

#[cfg(target_os = "macos")]
#[inline]
fn bounds_to_bits(bounds: Bounds<Pixels>) -> [u32; 4] {
    [
        f32::from(bounds.origin.x).to_bits(),
        f32::from(bounds.origin.y).to_bits(),
        f32::from(bounds.size.width).to_bits(),
        f32::from(bounds.size.height).to_bits(),
    ]
}

/// Grouped state for Native Bot Fusion stored on `AppShell`.
#[derive(Default)]
pub struct ShellBotFusionState {
    pub runtime: Option<Arc<FabushiBotFusionRuntime>>,
    pub agent_map: HashMap<String, String>,
    pub active_bot_user_id: Option<i64>,
    pub snapshot: BotFusionSnapshot,
    pub companion_open: bool,
    pub companion_tab: BotCompanionTab,
    pub selected_workflow_id: Option<String>,
    pub workflow_canvas: Option<WorkflowCanvasState>,
    pub pending_ask_cards: Vec<BotFusionAskCard>,
    pub recent_steps: Vec<BotFusionStepItem>,
    pub selected_companion_activity_topic_id: Option<String>,
    pub companion_activity_filter: fabushi_ui_specs::contracts::activity::ActivityFilterKind,
    pub companion_activity_filter_open: bool,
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
    // M4 Unified OpenBot Right `SidePanel` state (`UI-F15`), isolated strictly per chat/bot:
    // `side_panel` holds the currently active chat's mounted workspace while `side_panel_by_chat`
    // parks every inactive chat's live tabs (MiniApps, Browser tab IDs, Custom tabs, splits).
    pub side_panel: OpenBotRightSidePanelState,
    pub active_side_panel_chat_id: Option<u64>,
    pub side_panel_by_chat: HashMap<u64, OpenBotRightSidePanelState>,
    pub global_miniapp_tab_seq: u64,
    pub global_custom_tab_seq: u64,
    /// Live local OS PTY terminal sessions keyed by custom workspace tab ID.
    pub side_terminal_sessions: HashMap<String, LocalSideTerminalHandle>,
    /// Shared avatar-flight & right-edge profile panel open/close transition state.
    pub profile_card_motion: ProfileCardMotionState,
    /// Last structured error from local `FabushiBotFusionRuntime` open/read/write operations.
    pub last_runtime_error: Option<String>,
    /// Native macOS topmost sibling `NSView` rendering the fullscreen bottom-right bot avatar
    /// above live `WKWebView` tabs (MiniApps and Built-in WebKit Browser).
    #[cfg(target_os = "macos")]
    pub native_bot_dock_overlay:
        Option<crate::components::bots::macos_bot_dock_overlay::MacOsFullViewBotDockOverlay>,
    /// Last committed overlay `(image_id, width, height, bounds, visible)` snapshot for O(1) skip.
    #[cfg(target_os = "macos")]
    pub native_bot_dock_last_commit: Option<NativeBotDockOverlayCommitState>,
    /// Active hover group key mirrored into the native macOS bot dock overlay for hover reactions.
    pub native_bot_dock_hover_key: Option<String>,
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
    let avail_above_composer =
        (safe_h - edge - bottom_clearance).max(max_fit_h.min(PROFILE_CARD_MIN_HEIGHT_PX));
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

    /// Kills only PTY terminal sessions owned by custom tabs in the currently active right sidebar
    /// (preserving parked background bots' terminals and chat-bound floating terminal windows).
    pub fn kill_active_side_panel_terminals(&mut self) {
        let ids: Vec<String> = self
            .side_panel
            .custom_tabs
            .iter()
            .filter(|t| t.kind == WorkspaceCustomTabKind::Terminal)
            .map(|t| t.id.clone())
            .collect();
        for tid in ids {
            if let Some(mut handle) = self.side_terminal_sessions.remove(&tid) {
                handle.kill_pty();
            }
        }
    }

    /// Allocates a globally unique MiniApp tab `instance_id` across all per-chat side panels.
    pub fn alloc_miniapp_instance_id(&mut self) -> String {
        let next = self
            .global_miniapp_tab_seq
            .max(self.side_panel.miniapp_tab_seq)
            .saturating_add(1)
            .max(1);
        self.global_miniapp_tab_seq = next;
        self.side_panel.miniapp_tab_seq = next;
        format!("miniapp-tab-{next}")
    }

    /// Reserves a persisted MiniApp tab `instance_id` (bumping global/local sequence counters
    /// above any numeric suffix to avoid future ID collisions), or allocates a fresh ID if empty.
    pub(crate) fn reserve_miniapp_instance_id(&mut self, preferred: Option<&str>) -> String {
        if let Some(raw) = preferred.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(suffix) = raw.rsplit('-').next().and_then(|s| s.parse::<u64>().ok()) {
                self.global_miniapp_tab_seq = self.global_miniapp_tab_seq.max(suffix);
                self.side_panel.miniapp_tab_seq = self.side_panel.miniapp_tab_seq.max(suffix);
            }
            return raw.to_string();
        }
        self.alloc_miniapp_instance_id()
    }

    /// Allocates a globally unique custom tab `(seq, id)` across all per-chat side panels so
    /// `side_terminal_sessions` keys never collide between bots.
    pub fn alloc_custom_tab_id(&mut self) -> (u64, String) {
        let next = self
            .global_custom_tab_seq
            .max(self.side_panel.custom_tab_seq)
            .saturating_add(1)
            .max(1);
        self.global_custom_tab_seq = next;
        self.side_panel.custom_tab_seq = next;
        (next, format!("custom-{next}"))
    }

    /// Reserves a persisted custom tab `id` (bumping global/local sequence counters above any
    /// numeric suffix to avoid future ID collisions), or allocates a fresh `(seq, id)` if empty.
    pub(crate) fn reserve_custom_tab_id(&mut self, preferred: Option<&str>) -> (u64, String) {
        if let Some(raw) = preferred.map(str::trim).filter(|s| !s.is_empty()) {
            let suffix = raw
                .rsplit('-')
                .next()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let next_seq = self
                .global_custom_tab_seq
                .max(self.side_panel.custom_tab_seq)
                .max(suffix);
            self.global_custom_tab_seq = next_seq;
            self.side_panel.custom_tab_seq = next_seq;
            let seq = if suffix > 0 { suffix } else { next_seq.max(1) };
            return (seq, raw.to_string());
        }
        self.alloc_custom_tab_id()
    }

    /// Swaps the active right-sidebar workspace (`self.side_panel`) from its previous chat to
    /// `target_chat_id` in O(1), parking all live tabs of the outgoing chat without reloading them.
    ///
    /// Returns `Some(previous_chat_id)` when switching from a different chat.
    pub fn switch_side_panel_chat(&mut self, target_chat_id: u64) -> Option<u64> {
        if self.active_side_panel_chat_id == Some(target_chat_id) {
            return None;
        }
        let prev = self.active_side_panel_chat_id;
        match prev {
            Some(prev_cid) => {
                self.side_panel.clear_transient_ui_for_chat_switch();
                let parked = std::mem::take(&mut self.side_panel);
                if parked.state.open
                    || parked.has_any_workspace_tabs()
                    || parked.user_resized_width
                    || !parked.state.question.turns.is_empty()
                {
                    self.side_panel_by_chat.insert(prev_cid, parked);
                } else {
                    self.side_panel_by_chat.remove(&prev_cid);
                }
                self.side_panel = self
                    .side_panel_by_chat
                    .remove(&target_chat_id)
                    .unwrap_or_default();
                self.active_side_panel_chat_id = Some(target_chat_id);
                Some(prev_cid)
            }
            None => {
                if let Some(existing) = self.side_panel_by_chat.remove(&target_chat_id) {
                    self.side_panel = existing;
                } else if !self.side_panel.has_any_workspace_tabs() && !self.side_panel.state.open {
                    self.side_panel = OpenBotRightSidePanelState::default();
                }
                self.active_side_panel_chat_id = Some(target_chat_id);
                None
            }
        }
    }

    /// Binds `active_side_panel_chat_id` if unset and switches if needed.
    pub fn ensure_active_side_panel_chat(&mut self, chat_id: Option<u64>) {
        if let Some(cid) = chat_id {
            let _ = self.switch_side_panel_chat(cid);
        }
    }

    /// Read-only view of a specific chat/bot's isolated right-sidebar workspace.
    pub fn side_panel_for_chat(&self, chat_id: u64) -> Option<&OpenBotRightSidePanelState> {
        if self.active_side_panel_chat_id == Some(chat_id) {
            Some(&self.side_panel)
        } else {
            self.side_panel_by_chat.get(&chat_id)
        }
    }

    /// Mutable view of a specific chat/bot's isolated right-sidebar workspace (active or parked).
    pub fn side_panel_for_chat_mut(&mut self, chat_id: u64) -> &mut OpenBotRightSidePanelState {
        if self.active_side_panel_chat_id == Some(chat_id) {
            &mut self.side_panel
        } else {
            self.side_panel_by_chat.entry(chat_id).or_default()
        }
    }

    /// Iterates mutably over both the active right sidebar and every parked per-chat right sidebar.
    pub fn for_each_side_panel_mut(
        &mut self,
        mut f: impl FnMut(Option<u64>, &mut OpenBotRightSidePanelState),
    ) {
        f(self.active_side_panel_chat_id, &mut self.side_panel);
        for (&cid, panel) in &mut self.side_panel_by_chat {
            f(Some(cid), panel);
        }
    }

    /// Returns references to ALL live docked MiniApp tabs across the active and parked side panels.
    pub fn all_side_panel_miniapp_tabs(&self) -> Vec<&SidePanelMiniAppTab> {
        let mut out: Vec<&SidePanelMiniAppTab> = self.side_panel.miniapp_tabs.iter().collect();
        for panel in self.side_panel_by_chat.values() {
            out.extend(panel.miniapp_tabs.iter());
        }
        out
    }

    /// Returns references to docked MiniApp tabs belonging ONLY to inactive/parked chats.
    pub fn parked_side_panel_miniapp_tabs(&self) -> Vec<&SidePanelMiniAppTab> {
        let mut out = Vec::new();
        for panel in self.side_panel_by_chat.values() {
            out.extend(panel.miniapp_tabs.iter());
        }
        out
    }

    /// Detaches a MiniApp tab by `instance_id` from whichever chat's right sidebar currently owns it.
    pub fn detach_miniapp_tab_any_chat(
        &mut self,
        instance_id: &str,
    ) -> Option<(Option<u64>, SidePanelMiniAppTab)> {
        if let Some(tab) = self.side_panel.detach_miniapp_tab(instance_id) {
            return Some((self.active_side_panel_chat_id, tab));
        }
        let owner_cid = self
            .side_panel_by_chat
            .iter()
            .find(|(_, p)| p.miniapp_tabs.iter().any(|t| t.instance_id == instance_id))
            .map(|(&cid, _)| cid)?;
        let panel = self.side_panel_by_chat.get_mut(&owner_cid)?;
        let tab = panel.detach_miniapp_tab(instance_id)?;
        Some((Some(owner_cid), tab))
    }

    /// Detaches a custom workspace tab by `tab_id` from whichever chat's right sidebar currently owns it.
    pub fn detach_custom_tab_any_chat(
        &mut self,
        tab_id: &str,
    ) -> Option<(Option<u64>, WorkspaceCustomTab)> {
        if let Some(tab) = self.side_panel.detach_custom_tab(tab_id) {
            return Some((self.active_side_panel_chat_id, tab));
        }
        let owner_cid = self
            .side_panel_by_chat
            .iter()
            .find(|(_, p)| p.custom_tabs.iter().any(|t| t.id == tab_id))
            .map(|(&cid, _)| cid)?;
        let panel = self.side_panel_by_chat.get_mut(&owner_cid)?;
        let tab = panel.detach_custom_tab(tab_id)?;
        Some((Some(owner_cid), tab))
    }

    /// Finds which chat/bot's right sidebar owns browser `tab_id`, if any.
    pub fn browser_tab_owner_chat(&self, tab_id: &str) -> Option<u64> {
        if self.side_panel.browser_tab_ids.iter().any(|id| id == tab_id) {
            return self.active_side_panel_chat_id;
        }
        self.side_panel_by_chat
            .iter()
            .find(|(_, p)| p.browser_tab_ids.iter().any(|id| id == tab_id))
            .map(|(&cid, _)| cid)
    }

    /// Returns whether `tab_id` is already owned by any chat's right sidebar (active or parked).
    pub fn is_browser_tab_owned_by_any_panel(&self, tab_id: &str) -> bool {
        self.side_panel.browser_tab_ids.iter().any(|id| id == tab_id)
            || self
                .side_panel_by_chat
                .values()
                .any(|p| p.browser_tab_ids.iter().any(|id| id == tab_id))
    }

    /// Removes `tab_id` from every chat's right sidebar (e.g. when detached to a floating window or closed).
    pub fn remove_browser_tab_from_all_panels(&mut self, tab_id: &str) {
        self.side_panel.remove_browser_tab(tab_id);
        for panel in self.side_panel_by_chat.values_mut() {
            if panel.remove_browser_tab(tab_id) && panel.browser_tab_ids.is_empty() {
                let _ = panel.close_tab(SidePanelPaneKind::Browser);
            }
        }
    }

    /// Returns per-chat docked right-sidebar tab counts for left-sidebar indicators.
    pub fn side_panel_tab_counts_by_chat(&self) -> HashMap<u64, usize> {
        let mut counts = HashMap::new();
        if let Some(active_cid) = self.active_side_panel_chat_id {
            let n = self.side_panel.total_tab_count();
            if n > 0 {
                counts.insert(active_cid, n);
            }
        }
        for (&cid, panel) in &self.side_panel_by_chat {
            let n = panel.total_tab_count();
            if n > 0 {
                counts.insert(cid, n);
            }
        }
        counts
    }

    pub fn reset_ui(&mut self) {
        self.kill_all_side_terminals();
        self.active_bot_user_id = None;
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
        self.active_side_panel_chat_id = None;
        self.side_panel_by_chat.clear();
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

/// Returns the canonical per-bot storage key (`bot_user_id` when positive, else `agent_id`).
fn canonical_bot_key(fab: &FabushiBotSummaryDto) -> String {
    if fab.bot_user_id > 0 {
        fab.bot_user_id.to_string()
    } else {
        fab.agent_id.clone()
    }
}

fn infer_bot_activity_kind(label: &str) -> fabushi_harness::BotActivityKind {
    let lower = label.trim().to_ascii_lowercase();
    if lower.starts_with("memory") {
        fabushi_harness::BotActivityKind::Memory
    } else if lower.starts_with("skill") {
        fabushi_harness::BotActivityKind::Skill
    } else if lower.starts_with("routine") {
        fabushi_harness::BotActivityKind::Routine
    } else if lower.starts_with("workflow")
        || lower.starts_with("step")
        || lower.starts_with("approval")
    {
        fabushi_harness::BotActivityKind::Workflow
    } else if lower.starts_with("checkpoint") {
        fabushi_harness::BotActivityKind::Checkpoint
    } else {
        fabushi_harness::BotActivityKind::Tool
    }
}

fn infer_bot_activity_status(status: &str) -> fabushi_harness::BotActivityStatus {
    let lower = status.trim().to_ascii_lowercase();
    if lower.contains("error")
        || lower.contains("failed")
        || lower.contains("unavailable")
        || lower.contains("rejected")
        || lower.contains("refused")
    {
        fabushi_harness::BotActivityStatus::Failed
    } else if lower.contains("paused") || lower.contains("approval") || lower.contains("awaiting") {
        fabushi_harness::BotActivityStatus::Paused
    } else if lower.contains("running") || lower.contains("queued") || lower.contains("starting") {
        fabushi_harness::BotActivityStatus::Running
    } else {
        fabushi_harness::BotActivityStatus::Completed
    }
}

fn normalize_memory_dedup_key(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// Formats a Layer-1 `fabushi_harness::ScheduleSpec` into a concise human-readable label.
fn format_harness_schedule_label(spec: &fabushi_harness::ScheduleSpec, is_zh: bool) -> String {
    match spec {
        fabushi_harness::ScheduleSpec::Cron {
            expression,
            timezone,
        } => {
            let expr = expression.trim();
            if expr == "0 * * * *" || expr.eq_ignore_ascii_case("@hourly") {
                return if is_zh {
                    "每小时 :00".to_string()
                } else {
                    "Hourly :00".to_string()
                };
            }
            if expr == "0 9 * * *" {
                return if is_zh {
                    "每天 09:00".to_string()
                } else {
                    "Daily 09:00".to_string()
                };
            }
            if expr.eq_ignore_ascii_case("@daily") {
                return if is_zh {
                    "每天 00:00".to_string()
                } else {
                    "Daily 00:00".to_string()
                };
            }
            let parts: Vec<&str> = expr.split_whitespace().collect();
            if parts.len() == 5 {
                if let (Ok(min), Ok(hour)) = (parts[0].parse::<u32>(), parts[1].parse::<u32>()) {
                    if min <= 59
                        && hour <= 23
                        && parts[2] == "*"
                        && parts[3] == "*"
                        && parts[4] == "*"
                    {
                        return if is_zh {
                            format!("每天 {hour:02}:{min:02}")
                        } else {
                            format!("Daily {hour:02}:{min:02}")
                        };
                    }
                }
                if let Ok(min) = parts[0].parse::<u32>() {
                    if min <= 59
                        && parts[1] == "*"
                        && parts[2] == "*"
                        && parts[3] == "*"
                        && parts[4] == "*"
                    {
                        return if is_zh {
                            format!("每小时 :{min:02}")
                        } else {
                            format!("Hourly :{min:02}")
                        };
                    }
                }
            }
            match timezone.as_deref().filter(|s| !s.trim().is_empty()) {
                Some(tz) => format!("{expr} ({tz})"),
                None => expr.to_string(),
            }
        }
        fabushi_harness::ScheduleSpec::Interval { every_ms, .. } => {
            let secs = (*every_ms / 1000).max(1);
            if is_zh {
                format!("每 {secs}s")
            } else {
                format!("Every {secs}s")
            }
        }
        fabushi_harness::ScheduleSpec::OnceAt { run_at_ms } => {
            chrono::DateTime::<chrono::Utc>::from_timestamp_millis(*run_at_ms)
                .map(|dt| {
                    dt.with_timezone(&chrono::Local)
                        .format("%Y-%m-%d %H:%M")
                        .to_string()
                })
                .unwrap_or_else(|| format!("at {run_at_ms}ms"))
        }
    }
}

fn extract_workflow_instruction(rec: &fabushi_harness::WorkflowRecord) -> String {
    for node in &rec.workflow.nodes {
        if let fabushi_harness::FlowNodeKind::AiStep {
            prompt_template, ..
        } = &node.kind
        {
            let trimmed = prompt_template.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    if !rec.description.trim().is_empty() {
        rec.description.trim().to_string()
    } else {
        rec.workflow.description.trim().to_string()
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

/// Builds a valid 4-node DAG (`Trigger -> Approval -> Agent -> Output`) for the active Bot
/// so human approval gates execution before any Agent step runs.
pub fn build_starter_approval_workflow_graph(
    openbot_agent_id: &str,
    bot_name: &str,
) -> WorkflowGraph {
    let mut trigger_fields = BTreeMap::new();
    trigger_fields.insert(
        "label".to_string(),
        WorkflowFieldValue::Text("触发入口".to_string()),
    );

    let mut approval_fields = BTreeMap::new();
    approval_fields.insert(
        "title".to_string(),
        WorkflowFieldValue::Text(format!("{bot_name} 执行审批")),
    );
    approval_fields.insert(
        "prompt".to_string(),
        WorkflowFieldValue::Text("确认方案无误后点击批准，继续由 Agent 执行并输出最终结果。".to_string()),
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
                id: "n-approval".to_string(),
                kind: WorkflowNodeKind::Approval,
                at: WorkflowPoint { x: 340.0, y: 80.0 },
                size: None,
                locked: None,
                fields: approval_fields,
                schedule: None,
            },
            WorkflowNode {
                id: "n-agent".to_string(),
                kind: WorkflowNodeKind::Agent,
                at: WorkflowPoint { x: 640.0, y: 80.0 },
                size: None,
                locked: None,
                fields: agent_fields,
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
                to: "n-approval".to_string(),
                port_type: WorkflowPortType::Text,
                branch: None,
            },
            WorkflowEdge {
                id: "e-2".to_string(),
                from: "n-approval".to_string(),
                to: "n-agent".to_string(),
                port_type: WorkflowPortType::Text,
                branch: None,
            },
            WorkflowEdge {
                id: "e-3".to_string(),
                from: "n-agent".to_string(),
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
        WorkflowNodeKind::Run => "Run".to_string(),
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
        let wf_service = harness.workflow_service();
        let rt_handle = self.client.runtime().handle().clone();
        let owner_user_id = self.session_sync.user_id.map(|uid| uid.to_string());
        match FabushiBotFusionRuntime::open(&dir) {
            Ok(rt) => {
                let rt = rt
                    .with_workflow_service(Arc::clone(&wf_service))
                    .with_workflow_executor(Arc::new(
                        crate::views::app_shell::workflow_executors::HarnessWorkflowStepExecutor::new(
                            Arc::clone(&wf_service),
                            rt_handle.clone(),
                        )
                        .with_owner_context(None, owner_user_id.clone()),
                    ))
                    .with_routine_executor(Arc::new(
                        crate::views::app_shell::workflow_executors::HarnessRoutineStepExecutor::new(
                            wf_service,
                            rt_handle,
                        )
                        .with_owner_user_id(owner_user_id),
                    ));
                harness.record_runtime_component("agent_workspace", &dir);
                self.bot_fusion.last_runtime_error = None;
                self.bot_fusion.runtime = Some(Arc::clone(&rt));
                Some(rt)
            }
            Err(err) => {
                eprintln!(
                    "[FabushiDesktop][ERROR][shell_bot_fusion] P0: failed to open FabushiBotFusionRuntime dir={} error={err}",
                    dir.display()
                );
                self.bot_fusion.last_runtime_error = Some(err.clone());
                self.push_bot_fusion_step("Runtime", "error", err);
                None
            }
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
            let existing: HashSet<String> = match rt.skills().list_skills(&openbot_id) {
                Ok(list) => list
                    .into_iter()
                    .map(|s| s.slug.to_ascii_lowercase())
                    .collect(),
                Err(err) => {
                    eprintln!(
                        "[FabushiDesktop][WARN][shell_bot_fusion] failed to list existing skills agent_id={openbot_id} error={err}"
                    );
                    self.bot_fusion.last_runtime_error = Some(err);
                    HashSet::new()
                }
            };
            for raw_skill in bundled_skills {
                let name = raw_skill.trim();
                if name.is_empty() {
                    continue;
                }
                let slug = sanitize_openbot_skill_slug(name);
                if existing.contains(&slug) {
                    continue;
                }
                if let Err(err) = rt.skills().save_skill(SaveSkillInput {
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
                }) {
                    eprintln!(
                        "[FabushiDesktop][ERROR][shell_bot_fusion] failed to save bundled template skill agent_id={openbot_id} slug={slug} error={err}"
                    );
                    self.bot_fusion.last_runtime_error = Some(err);
                }
            }
        }

        Some(openbot_id)
    }

    fn find_or_create_openbot_agent(
        rt: &Arc<FabushiBotFusionRuntime>,
        fab: &FabushiBotSummaryDto,
        foreign_title: &str,
    ) -> Option<String> {
        let display = if fab.display_name.trim().is_empty() {
            fab.agent_id.clone()
        } else {
            fab.display_name.trim().to_string()
        };
        let agents = rt.agents().list_agents();
        if let Some(found) = agents.iter().find(|a| a.title == foreign_title) {
            if found.name != display || found.description != fab.description.trim() {
                let _ = rt
                    .agents()
                    .update_agent_identity(&found.id, &display, &fab.description);
            }
            return Some(found.id.clone());
        }
        let (shape, hue, color_hex) =
            normalize_fabushi_plush_spec(&fab.avatar_shape, &fab.avatar_color);
        let avatar_seed = shape.map(|s| format!("plush:{}", s.as_str())).or_else(|| {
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
        match rt.agents().create_agent_full(req) {
            Ok(a) => Some(a.id),
            Err(err) => {
                eprintln!(
                    "[FabushiDesktop][ERROR][shell_bot_fusion] failed to create local agent foreign_title={foreign_title} error={err}"
                );
                None
            }
        }
    }

    pub(crate) fn active_fabushi_bot_for_fusion(&self, cx: &App) -> Option<FabushiBotSummaryDto> {
        self.stage
            .read(cx)
            .active_fabushi_bot
            .clone()
            .or_else(|| self.inspector.read(cx).active_fabushi_bot.clone())
    }

    pub(crate) fn active_bot_hermes_engine(
        &self,
        fab: &FabushiBotSummaryDto,
    ) -> Option<Arc<gpui_telegram_agent::hermes::HermesEngine>> {
        let host = self.bot_browser.local_fabushi.as_ref()?;
        if fab.bot_user_id == gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID {
            Some(host.core_engine())
        } else {
            Some(host.engine_for_bot(Some(fab.bot_user_id)))
        }
    }

    pub(crate) fn record_bot_activity(
        &mut self,
        bot_id: &str,
        kind: fabushi_harness::BotActivityKind,
        title: impl Into<String>,
        detail: impl Into<String>,
        status: fabushi_harness::BotActivityStatus,
        source_ref: Option<String>,
    ) {
        let trimmed_bot_id = bot_id.trim();
        if trimmed_bot_id.is_empty() {
            return;
        }
        if let Err(err) = self.ensure_fabushi_harness().activity_store().record(
            fabushi_harness::RecordBotActivityInput {
                bot_id: trimmed_bot_id.to_string(),
                kind,
                title: title.into(),
                detail: detail.into(),
                status,
                source_ref,
                topic_id: None,
                created_at_ms: Some(chrono::Utc::now().timestamp_millis()),
            },
        ) {
            eprintln!(
                "[FabushiDesktop][WARN][shell_bot_fusion] failed to record bot activity bot_id={trimmed_bot_id} error={err}"
            );
        }
    }

    pub(super) fn push_bot_fusion_step(
        &mut self,
        label: impl Into<String>,
        status: &str,
        detail: impl Into<String>,
    ) {
        let label_str = label.into();
        let detail_str = detail.into();
        let kind = infer_bot_activity_kind(&label_str);
        let mapped_status = infer_bot_activity_status(status);
        if let Some(bid) = self.bot_fusion.active_bot_user_id.filter(|&id| id > 0) {
            self.record_bot_activity(
                &bid.to_string(),
                kind,
                label_str,
                detail_str,
                mapped_status,
                None,
            );
            return;
        }
        self.bot_fusion.recent_steps.insert(
            0,
            BotFusionStepItem {
                event_id: String::new(),
                label: label_str,
                status: status.to_string(),
                detail: detail_str,
                kind: kind.as_str().to_string(),
                created_at_ms: chrono::Utc::now().timestamp_millis(),
            },
        );
        self.bot_fusion.recent_steps.truncate(16);
    }

    /// Rebuilds `BotFusionSnapshot` from live `FabushiBotFusionRuntime`, Layer-1 `FabushiLocalHarness`,
    /// and `HermesEngine` state strictly scoped to the active Bot, and pushes it into
    /// `ContextInspector`, `CanonicalComposer` (`$` picker), and `ConversationStage`.
    pub fn refresh_active_bot_fusion_snapshot(&mut self, cx: &mut Context<Self>) {
        let is_zh = self.active_lang_id().starts_with("zh");
        let Some(fab) = self.active_fabushi_bot_for_fusion(cx) else {
            self.bot_fusion.active_bot_user_id = None;
            self.bot_fusion.selected_companion_activity_topic_id = None;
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

        let next_bot_uid = (fab.bot_user_id > 0).then_some(fab.bot_user_id);
        if self.bot_fusion.active_bot_user_id != next_bot_uid {
            self.bot_fusion.selected_companion_activity_topic_id = None;
        }
        self.bot_fusion.active_bot_user_id = next_bot_uid;
        let bid_str = canonical_bot_key(&fab);
        let bot_display_name = if fab.display_name.trim().is_empty() {
            fab.agent_id.clone()
        } else {
            fab.display_name.clone()
        };

        let Some(openbot_id) = self.provision_openbot_agent_for_fabushi(&fab, &[]) else {
            return;
        };
        let Some(rt) = self.ensure_native_openbot_runtime() else {
            return;
        };

        let hermes_engine = self.active_bot_hermes_engine(&fab);
        let harness = self.ensure_fabushi_harness();
        let harness_wfs = harness
            .workflow_service()
            .list_workflows(Some(&bid_str), None, false)
            .unwrap_or_default();
        let activity_store = harness.activity_store();
        let recent_steps: Vec<BotFusionStepItem> = activity_store
            .list_for_bot(&bid_str, 30)
            .unwrap_or_default()
            .into_iter()
            .map(|rec| BotFusionStepItem {
                event_id: rec.event_id,
                label: rec.title,
                status: rec.status.as_str().to_string(),
                detail: rec.detail,
                kind: rec.kind.as_str().to_string(),
                created_at_ms: rec.created_at_ms,
            })
            .collect();
        let activity_topics: Vec<BotFusionActivityTopic> = activity_store
            .list_topics_for_bot(&bid_str, 40, is_zh)
            .unwrap_or_default()
            .into_iter()
            .map(|thread| BotFusionActivityTopic {
                topic_id: thread.topic.topic_id,
                kind: thread.topic.kind.as_str().to_string(),
                title: thread.topic.title,
                summary: thread.topic.summary,
                status: thread.topic.status.as_str().to_string(),
                is_scheduled: thread.topic.is_scheduled,
                source_ref: thread.topic.source_ref,
                created_at_ms: thread.topic.created_at_ms,
                updated_at_ms: thread.topic.updated_at_ms,
                is_synthetic: thread.is_synthetic,
                steps: thread
                    .steps
                    .into_iter()
                    .map(|rec| BotFusionStepItem {
                        event_id: rec.event_id,
                        label: rec.title,
                        status: rec.status.as_str().to_string(),
                        detail: rec.detail,
                        kind: rec.kind.as_str().to_string(),
                        created_at_ms: rec.created_at_ms,
                    })
                    .collect(),
            })
            .collect();

        let mut first_read_err: Option<String> = None;
        let mut record_read_err = |domain: &str, err: String| {
            eprintln!(
                "[FabushiDesktop][WARN][shell_bot_fusion] failed to load snapshot section agent_id={openbot_id} domain={domain} error={err}"
            );
            if first_read_err.is_none() {
                first_read_err = Some(format!("{domain}: {err}"));
            }
        };

        let mut memories: Vec<BotFusionMemoryItem> = Vec::new();
        let mut seen_mem_keys: HashSet<String> = HashSet::new();
        if let Some(ref engine) = hermes_engine {
            for (target, id_prefix, origin_label) in [
                (
                    gpui_telegram_agent::hermes::memory::MemoryTarget::Memory,
                    "hermes:memory:",
                    "MEMORY.md",
                ),
                (
                    gpui_telegram_agent::hermes::memory::MemoryTarget::User,
                    "hermes:user:",
                    "USER.md",
                ),
            ] {
                match engine.memory().read(target) {
                    Ok(res) => {
                        for (idx, entry) in res.entries.into_iter().enumerate() {
                            let norm = normalize_memory_dedup_key(&entry);
                            if !norm.is_empty() {
                                seen_mem_keys.insert(norm);
                            }
                            memories.push(BotFusionMemoryItem {
                                id: format!("{id_prefix}{idx}"),
                                content: entry,
                                origin: origin_label.to_string(),
                                updated_at: String::new(),
                            });
                        }
                    }
                    Err(err) => {
                        record_read_err(origin_label, err.to_string());
                    }
                }
            }
        }
        let mem_store = AgentMemoryStore::new(rt.database().clone());
        match mem_store.list(&openbot_id) {
            Ok(list) => {
                for m in list {
                    let norm = normalize_memory_dedup_key(&m.entry.text);
                    if norm.is_empty() || seen_mem_keys.insert(norm) {
                        memories.push(BotFusionMemoryItem {
                            id: m.entry.id,
                            content: m.entry.text,
                            origin: format!("{:?}", m.entry.origin),
                            updated_at: m.entry.updated_at,
                        });
                    }
                }
            }
            Err(err) => {
                record_read_err("memories", err);
            }
        }

        let mut skills: Vec<BotFusionSkillItem> = Vec::new();
        let mut seen_skill_keys: HashSet<String> = HashSet::new();
        if let Some(ref engine) = hermes_engine {
            for doc in engine.skills().skills_list(None) {
                let skill_name = doc.frontmatter.name;
                let key = skill_name.trim().to_ascii_lowercase();
                if !key.is_empty() {
                    seen_skill_keys.insert(key);
                }
                skills.push(BotFusionSkillItem {
                    skill_id: format!("hermes:{skill_name}"),
                    slug: skill_name.clone(),
                    name: skill_name,
                    description: doc.frontmatter.description,
                    enabled: true,
                });
            }
        }
        match rt.skills().list_skills(&openbot_id) {
            Ok(list) => {
                for s in list {
                    let slug_key = s.slug.trim().to_ascii_lowercase();
                    let name_key = s.name.trim().to_ascii_lowercase();
                    if seen_skill_keys.contains(&slug_key) || seen_skill_keys.contains(&name_key) {
                        continue;
                    }
                    if !slug_key.is_empty() {
                        seen_skill_keys.insert(slug_key);
                    }
                    skills.push(BotFusionSkillItem {
                        skill_id: s.skill_id,
                        slug: s.slug,
                        name: s.name,
                        description: s.description,
                        enabled: s.enabled,
                    });
                }
            }
            Err(err) => {
                record_read_err("skills", err);
            }
        }

        let mcp_servers: Vec<BotFusionMcpItem> = match rt.mcp().list_servers() {
            Ok(list) => list
                .into_iter()
                .map(|s| BotFusionMcpItem {
                    id: s.id,
                    name: s.name,
                    transport: format!("{:?}", s.transport),
                    enabled: s.enabled,
                })
                .collect(),
            Err(err) => {
                record_read_err("mcp_servers", err);
                Vec::new()
            }
        };

        let mut routines: Vec<BotFusionRoutineItem> = Vec::new();
        let mut seen_routine_ids: HashSet<String> = HashSet::new();
        for rec in &harness_wfs {
            if let Some(ref sched) = rec.schedule {
                seen_routine_ids.insert(rec.workflow_id.clone());
                routines.push(BotFusionRoutineItem {
                    id: rec.workflow_id.clone(),
                    name: rec.name.clone(),
                    schedule_label: format_harness_schedule_label(sched, is_zh),
                    active: rec.enabled,
                    instruction: extract_workflow_instruction(rec),
                    last_run_status: rec.last_run_status.map(|s| s.as_str().to_string()),
                });
            }
        }
        match rt.routines().list_routines(&openbot_id, false) {
            Ok(list) => {
                for r in list {
                    if seen_routine_ids.insert(r.id.clone()) {
                        routines.push(BotFusionRoutineItem {
                            id: r.id,
                            name: r.name,
                            schedule_label: format_routine_schedule_label(
                                &r.trigger.schedule,
                                is_zh,
                            ),
                            active: r.active,
                            instruction: r.instruction,
                            last_run_status: None,
                        });
                    }
                }
            }
            Err(err) => {
                record_read_err("routines", err);
            }
        }

        // Start with this bot's real SQLite workflows from Layer-1 FabushiWorkflowService,
        // then append ONLY legacy canvas workflows explicitly associated with THIS bot.
        let mut workflows: Vec<BotFusionWorkflowItem> = Vec::with_capacity(harness_wfs.len());
        let mut harness_wf_ids: HashSet<String> = HashSet::with_capacity(harness_wfs.len());
        for rec in &harness_wfs {
            harness_wf_ids.insert(rec.workflow_id.clone());
            let node_labels: Vec<String> = rec
                .workflow
                .nodes
                .iter()
                .map(|n| {
                    let t = n.title.trim();
                    if !t.is_empty() {
                        t.to_string()
                    } else {
                        n.kind.kind_name().to_string()
                    }
                })
                .collect();
            workflows.push(BotFusionWorkflowItem {
                id: rec.workflow_id.clone(),
                title: rec.name.clone(),
                step_count: rec.workflow.nodes.len(),
                last_run_status: rec.last_run_status.map(|s| s.as_str().to_string()),
                last_run_id: rec.last_run_id.clone(),
                pending_approval_node: None,
                node_labels,
            });
        }

        let pending_by_wf: HashMap<&str, &BotFusionAskCard> = self
            .bot_fusion
            .pending_ask_cards
            .iter()
            .map(|c| (c.workflow_id.as_str(), c))
            .collect();
        let workflow_details = match rt.workflows().list_workflow_details() {
            Ok(list) => list,
            Err(err) => {
                record_read_err("workflows", err);
                Vec::new()
            }
        };
        for detail in workflow_details {
            let wf_sum = detail.summary;
            let studio_id = format!("studio_{}", wf_sum.id);
            if harness_wf_ids.contains(&wf_sum.id) || harness_wf_ids.contains(&studio_id) {
                continue;
            }
            let node_mentions_bot = detail.graph.nodes.iter().any(|node| {
                node.fields.values().any(|val| match val {
                    WorkflowFieldValue::Text(txt) => {
                        (!openbot_id.is_empty() && txt.contains(&openbot_id))
                            || (!bid_str.is_empty() && txt.contains(&bid_str))
                    }
                    _ => false,
                })
            });
            let title_mentions_bot = !bot_display_name.trim().is_empty()
                && wf_sum.title.contains(bot_display_name.trim());
            if !node_mentions_bot && !title_mentions_bot {
                continue;
            }
            let node_labels: Vec<String> = detail
                .graph
                .nodes
                .iter()
                .map(workflow_node_display_label)
                .collect();
            let pending_card = pending_by_wf.get(wf_sum.id.as_str()).copied();
            workflows.push(BotFusionWorkflowItem {
                id: wf_sum.id.clone(),
                title: wf_sum.title,
                step_count: wf_sum.steps as usize,
                last_run_status: pending_card
                    .map(|_| {
                        if is_zh {
                            "等待审批".to_string()
                        } else {
                            "awaiting approval".to_string()
                        }
                    })
                    .or_else(|| wf_sum.last_run.map(|lr| lr.status)),
                last_run_id: pending_card.map(|c| c.run_id.clone()),
                pending_approval_node: pending_card.map(|c| c.node_id.clone()),
                node_labels,
            });
        }
        if first_read_err.is_some() {
            self.bot_fusion.last_runtime_error = first_read_err;
        }

        if self.bot_fusion.selected_workflow_id.is_none()
            || self
                .bot_fusion
                .selected_workflow_id
                .as_deref()
                .is_some_and(|sel| !workflows.iter().any(|w| w.id == sel))
        {
            self.bot_fusion.selected_workflow_id = workflows.first().map(|w| w.id.clone());
        }

        let queue_list = match rt.scheduler().queue_list(&openbot_id) {
            Ok(q) => Some(q),
            Err(err) => {
                eprintln!(
                    "[FabushiDesktop][WARN][shell_bot_fusion] failed to load queue list agent_id={openbot_id} error={err}"
                );
                self.bot_fusion.last_runtime_error = Some(format!("queue: {err}"));
                None
            }
        };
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
                        let (sender_kind, source_name) =
                            match &it.sender {
                                fabushi_ui_specs::contracts::queue::QueueSender::User => {
                                    (BotFusionQueueSenderKind::User, None)
                                }
                                fabushi_ui_specs::contracts::queue::QueueSender::Agent {
                                    agent_id,
                                } => (
                                    BotFusionQueueSenderKind::Agent,
                                    (!agent_id.trim().is_empty()).then(|| format!("@{agent_id}")),
                                ),
                                fabushi_ui_specs::contracts::queue::QueueSender::Routine {
                                    routine_name,
                                    ..
                                } => {
                                    let trimmed_text = it.text.trim_start();
                                    let kind = if trimmed_text.starts_with("The workflow ")
                                        && trimmed_text.lines().next().is_some_and(|l| {
                                            l.trim().ends_with(" gives you one step.")
                                        }) {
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
            title: if is_zh {
                "无痕侧问"
            } else {
                "Side Question"
            }
            .to_string(),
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
            title: if is_zh {
                "加入消息队列"
            } else {
                "Enqueue Message"
            }
            .to_string(),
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
            title: if is_zh {
                "打开工作流画布"
            } else {
                "Open Workflow Canvas"
            }
            .to_string(),
            subtitle: if is_zh {
                "在右侧伴生工作台查看与运行工作流"
            } else {
                "Inspect and run DAG workflows in Companion Workbench"
            }
            .to_string(),
            badge: if is_zh { "工作台" } else { "Canvas" }.to_string(),
        });

        let bot_policy = self.resolve_effective_bot_runtime_policy(fab.bot_user_id);
        let local_workflows_count = harness_wfs.len();
        let usage = if let Some(ref engine) = hermes_engine {
            let tel = engine.usage_telemetry_summary(Some(&bid_str));
            crate::views::drawer::inspector_tabs::BotUsageTelemetry {
                total_sessions: tel.total_sessions,
                total_messages: tel.total_messages,
                input_tokens: tel.input_tokens,
                output_tokens: tel.output_tokens,
                total_tokens: tel.total_tokens,
                total_cost_micros_usd: (tel.total_cost_usd.max(0.0) * 1_000_000.0).round() as u64,
                local_memory_entries: tel.memory_entries,
                local_skills_count: tel.skills_count,
                local_workflows_count,
            }
        } else {
            crate::views::drawer::inspector_tabs::BotUsageTelemetry {
                local_workflows_count,
                ..Default::default()
            }
        };

        let bot_handle = if fab.username.trim().is_empty() {
            String::new()
        } else if fab.username.starts_with('@') {
            fab.username.clone()
        } else {
            format!("@{}", fab.username.trim())
        };
        if let Some(ref engine) = hermes_engine {
            self.sync_open_bot_markdown_doc_tabs_from_engine(
                fab.bot_user_id,
                &bot_display_name,
                &bot_handle,
                is_zh,
                engine,
            );
        }
        let soul_card_date = fabushi_harness::format_muse_card_date(
            hermes_engine.as_ref().and_then(|e| {
                e.memory()
                    .doc_updated_at_ms(fabushi_harness::BotMarkdownDocKind::Soul)
            }),
        );
        let memory_card_date = fabushi_harness::format_muse_card_date(
            hermes_engine.as_ref().and_then(|e| {
                e.memory()
                    .doc_updated_at_ms(fabushi_harness::BotMarkdownDocKind::Memory)
            }),
        );
        let active_doc_kind = if self.bot_fusion.side_panel.state.open {
            self.bot_fusion
                .side_panel
                .active_custom_tab()
                .and_then(|t| t.bot_doc.as_ref())
                .filter(|d| d.bot_user_id == fab.bot_user_id)
                .map(|d| d.doc_kind)
        } else {
            None
        };
        let soul_tab_active = active_doc_kind == Some(fabushi_harness::BotMarkdownDocKind::Soul);
        let memory_tab_active =
            active_doc_kind == Some(fabushi_harness::BotMarkdownDocKind::Memory);

        self.inspector.update(cx, |insp, icx| {
            insp.apply_bot_runtime_policy(&bot_policy);
            icx.notify();
        });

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
            recent_steps,
            activity_topics,
            side_question_last: self.bot_fusion.side_question_last.clone(),
            dollar_candidates: dollar_candidates.clone(),
            companion_open: self.bot_fusion.companion_open,
            companion_tab: self.bot_fusion.companion_tab,
            selected_workflow_id: self.bot_fusion.selected_workflow_id.clone(),
            usage,
            soul_card_date,
            memory_card_date,
            soul_tab_active,
            memory_tab_active,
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
            let normalized = match tab {
                BotCompanionTab::Workflow => BotCompanionTab::Knowledge,
                other => other,
            };
            self.bot_fusion.companion_open = true;
            self.bot_fusion.companion_tab = normalized;
        } else {
            self.bot_fusion.companion_open = !self.bot_fusion.companion_open;
            if self.bot_fusion.companion_tab == BotCompanionTab::Workflow {
                self.bot_fusion.companion_tab = BotCompanionTab::Knowledge;
            }
        }
        if self.bot_fusion.companion_open {
            let pane = match self.bot_fusion.companion_tab {
                BotCompanionTab::Workflow | BotCompanionTab::Knowledge => SidePanelPaneKind::Files,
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
        self.persist_workspace_tab_session_now(cx);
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
            InspectorAction::DeleteBotRoutine { routine_id } => {
                self.bot_fusion_delete_routine(routine_id, cx);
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

    fn ensure_active_openbot_agent(
        &mut self,
        cx: &App,
    ) -> Option<(Arc<FabushiBotFusionRuntime>, String, String)> {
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
        let Some(fab) = self.active_fabushi_bot_for_fusion(cx) else {
            return;
        };
        let bid_str = canonical_bot_key(&fab);
        if let Some(engine) = self.active_bot_hermes_engine(&fab) {
            match engine.memory().add(
                gpui_telegram_agent::hermes::memory::MemoryTarget::Memory,
                &trimmed,
            ) {
                Ok(res) => {
                    self.record_bot_activity(
                        &bid_str,
                        fabushi_harness::BotActivityKind::Memory,
                        "Memory",
                        trimmed.clone(),
                        fabushi_harness::BotActivityStatus::Completed,
                        Some("MEMORY.md".to_string()),
                    );
                    if res.changed {
                        self.enqueue_localized_toast(
                            "已写入 Bot 专属记忆 (MEMORY.md)",
                            "Saved to Bot Memory (MEMORY.md)",
                            1800,
                            cx,
                        );
                    } else {
                        self.enqueue_localized_toast(
                            "该记忆条目已存在",
                            "Memory entry already exists",
                            1800,
                            cx,
                        );
                    }
                }
                Err(err) => {
                    let err_str = err.to_string();
                    eprintln!(
                        "[FabushiDesktop][WARN][shell_bot_fusion] failed to add MEMORY.md entry bot_id={bid_str} error={err_str}"
                    );
                    self.bot_fusion.last_runtime_error = Some(err_str.clone());
                    self.record_bot_activity(
                        &bid_str,
                        fabushi_harness::BotActivityKind::Memory,
                        "Memory",
                        err_str.clone(),
                        fabushi_harness::BotActivityStatus::Failed,
                        Some("MEMORY.md".to_string()),
                    );
                    let is_zh = self.active_lang_id().starts_with("zh");
                    let msg = if is_zh {
                        format!("写入记忆失败：{err_str}")
                    } else {
                        format!("Failed to save memory: {err_str}")
                    };
                    self.show_non_chat_toast(msg, 2800, cx);
                }
            }
            self.refresh_active_bot_fusion_snapshot(cx);
            cx.notify();
            return;
        }

        let Some((rt, ob_id, _)) = self.ensure_active_openbot_agent(cx) else {
            return;
        };
        let store = AgentMemoryStore::new(rt.database().clone());
        match store.create_manual(&ob_id, &trimmed) {
            Ok(_) => {
                self.record_bot_activity(
                    &bid_str,
                    fabushi_harness::BotActivityKind::Memory,
                    "Memory",
                    trimmed,
                    fabushi_harness::BotActivityStatus::Completed,
                    None,
                );
                self.enqueue_localized_toast("已写入 Bot 专属记忆", "Saved to Bot Memory", 1800, cx);
            }
            Err(err) => {
                eprintln!(
                    "[FabushiDesktop][WARN][shell_bot_fusion] failed to save legacy memory agent_id={ob_id} error={err}"
                );
                self.bot_fusion.last_runtime_error = Some(err);
                self.enqueue_localized_toast("写入记忆失败", "Failed to save memory", 2200, cx);
            }
        }
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    pub fn bot_fusion_delete_memory(&mut self, mem_id: String, cx: &mut Context<Self>) {
        let Some(fab) = self.active_fabushi_bot_for_fusion(cx) else {
            return;
        };
        let bid_str = canonical_bot_key(&fab);
        let hermes_target_idx = mem_id
            .strip_prefix("hermes:memory:")
            .and_then(|s| s.parse::<usize>().ok())
            .map(|idx| {
                (
                    gpui_telegram_agent::hermes::memory::MemoryTarget::Memory,
                    idx,
                )
            })
            .or_else(|| {
                mem_id
                    .strip_prefix("hermes:user:")
                    .and_then(|s| s.parse::<usize>().ok())
                    .map(|idx| (gpui_telegram_agent::hermes::memory::MemoryTarget::User, idx))
            });

        if let Some((target, idx)) = hermes_target_idx {
            if let Some(engine) = self.active_bot_hermes_engine(&fab) {
                match engine.memory().read(target) {
                    Ok(read_res) => {
                        let mut entries = read_res.entries;
                        if idx < entries.len() {
                            let removed = entries.remove(idx);
                            let write_res = if entries.is_empty() {
                                engine.memory().clear(target)
                            } else {
                                let joined = entries
                                    .join(gpui_telegram_agent::hermes::memory::MEMORY_DELIMITER);
                                engine.memory().set_raw(target, &joined)
                            };
                            match write_res {
                                Ok(_) => {
                                    self.record_bot_activity(
                                        &bid_str,
                                        fabushi_harness::BotActivityKind::Memory,
                                        "Memory Deleted",
                                        removed,
                                        fabushi_harness::BotActivityStatus::Completed,
                                        Some(target.file_name().to_string()),
                                    );
                                    self.enqueue_localized_toast(
                                        "已删除记忆条目",
                                        "Deleted memory entry",
                                        1600,
                                        cx,
                                    );
                                }
                                Err(err) => {
                                    eprintln!(
                                        "[FabushiDesktop][WARN][shell_bot_fusion] failed to persist memory delete bot_id={bid_str} error={err}"
                                    );
                                    self.bot_fusion.last_runtime_error = Some(err.to_string());
                                    self.enqueue_localized_toast(
                                        "删除记忆失败",
                                        "Failed to delete memory entry",
                                        2200,
                                        cx,
                                    );
                                }
                            }
                        }
                    }
                    Err(err) => {
                        eprintln!(
                            "[FabushiDesktop][WARN][shell_bot_fusion] failed to read memory before delete bot_id={bid_str} error={err}"
                        );
                        self.bot_fusion.last_runtime_error = Some(err.to_string());
                    }
                }
            }
            self.refresh_active_bot_fusion_snapshot(cx);
            cx.notify();
            return;
        }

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
        let Some(fab) = self.active_fabushi_bot_for_fusion(cx) else {
            return;
        };
        let bid_str = canonical_bot_key(&fab);
        let mut seen: HashSet<String> = HashSet::new();
        let mut removed = 0usize;

        if let Some(engine) = self.active_bot_hermes_engine(&fab) {
            if let Ok(read_res) = engine
                .memory()
                .read(gpui_telegram_agent::hermes::memory::MemoryTarget::Memory)
            {
                let original_len = read_res.entries.len();
                let mut deduped: Vec<String> = Vec::with_capacity(original_len);
                for entry in read_res.entries {
                    let norm = normalize_memory_dedup_key(&entry);
                    if norm.is_empty() {
                        removed += 1;
                        continue;
                    }
                    if seen.insert(norm) {
                        deduped.push(entry);
                    } else {
                        removed += 1;
                    }
                }
                if deduped.len() != original_len {
                    let write_res = if deduped.is_empty() {
                        engine
                            .memory()
                            .clear(gpui_telegram_agent::hermes::memory::MemoryTarget::Memory)
                    } else {
                        let joined =
                            deduped.join(gpui_telegram_agent::hermes::memory::MEMORY_DELIMITER);
                        engine.memory().set_raw(
                            gpui_telegram_agent::hermes::memory::MemoryTarget::Memory,
                            &joined,
                        )
                    };
                    if let Err(err) = write_res {
                        eprintln!(
                            "[FabushiDesktop][WARN][shell_bot_fusion] failed to write tidied MEMORY.md bot_id={bid_str} error={err}"
                        );
                        self.bot_fusion.last_runtime_error = Some(err.to_string());
                    }
                }
            }
        }

        if let Some((rt, ob_id, _)) = self.ensure_active_openbot_agent(cx) {
            let store = AgentMemoryStore::new(rt.database().clone());
            let list = store.list(&ob_id).unwrap_or_default();
            for mem in list {
                let norm = normalize_memory_dedup_key(&mem.entry.text);
                if !seen.insert(norm) && store.delete(&ob_id, &mem.entry.id).unwrap_or(false) {
                    removed += 1;
                }
            }
        }

        self.record_bot_activity(
            &bid_str,
            fabushi_harness::BotActivityKind::Memory,
            "Memory Tidy",
            format!("deduplicated {removed} duplicate entries"),
            fabushi_harness::BotActivityStatus::Completed,
            Some("MEMORY.md".to_string()),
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
        let Some(fab) = self.active_fabushi_bot_for_fusion(cx) else {
            return;
        };
        let bid_str = canonical_bot_key(&fab);
        let bot_name = if fab.display_name.trim().is_empty() {
            fab.agent_id.clone()
        } else {
            fab.display_name.clone()
        };
        let clean_slug = sanitize_openbot_skill_slug(&slug);
        let effective_desc = if description.trim().is_empty() {
            name.clone()
        } else {
            description.trim().to_string()
        };
        let instructions = format!("# {name}\n{effective_desc}\nBound to {bot_name}.");

        let mut hermes_saved = false;
        let mut hermes_err: Option<String> = None;
        if let Some(engine) = self.active_bot_hermes_engine(&fab) {
            let create_req = gpui_telegram_agent::hermes::skills::CreateSkillRequest {
                name: clean_slug.clone(),
                description: effective_desc.clone(),
                body: instructions.clone(),
                platforms: None,
                toolsets: None,
                tags: None,
                version: None,
                origin: Some(gpui_telegram_agent::hermes::skills::SkillOrigin::User),
                trusted: Some(true),
            };
            match engine.skills().skill_create(create_req) {
                Ok(_) => {
                    hermes_saved = true;
                }
                Err(create_err) => {
                    let escaped_desc = effective_desc.replace('"', "\\\"");
                    let fallback_md = format!(
                        "---\nname: {clean_slug}\ndescription: \"{escaped_desc}\"\norigin: user\n---\n\n{instructions}\n"
                    );
                    match engine.skills().skill_upsert_markdown(
                        &fallback_md,
                        Some(gpui_telegram_agent::hermes::skills::SkillOrigin::User),
                        true,
                    ) {
                        Ok(_) => {
                            hermes_saved = true;
                        }
                        Err(upsert_err) => {
                            let err_str = upsert_err.to_string();
                            eprintln!(
                                "[FabushiDesktop][WARN][shell_bot_fusion] failed to persist hermes skill slug={clean_slug} create_err={create_err} upsert_err={err_str}"
                            );
                            hermes_err = Some(err_str);
                        }
                    }
                }
            }
        }

        let mut legacy_saved = false;
        if let Some((rt, ob_id, _)) = self.ensure_active_openbot_agent(cx) {
            match rt.skills().save_skill(SaveSkillInput {
                agent_id: ob_id,
                slug: clean_slug.clone(),
                name: name.clone(),
                description: effective_desc,
                instructions,
                triggers: vec![format!("${clean_slug}")],
                tools: Vec::new(),
                origin: Some("manual".to_string()),
                enabled: Some(true),
            }) {
                Ok(_) => {
                    legacy_saved = true;
                }
                Err(err) => {
                    eprintln!(
                        "[FabushiDesktop][WARN][shell_bot_fusion] failed to persist fusion skill slug={clean_slug} error={err}"
                    );
                    if hermes_err.is_none() {
                        hermes_err = Some(err);
                    }
                }
            }
        }

        if hermes_saved || legacy_saved {
            self.record_bot_activity(
                &bid_str,
                fabushi_harness::BotActivityKind::Skill,
                "Skill Installed",
                format!("${clean_slug} · {name}"),
                fabushi_harness::BotActivityStatus::Completed,
                Some(clean_slug),
            );
            self.enqueue_localized_toast("已为该 Bot 安装技能", "Installed Bot skill", 1800, cx);
        } else if let Some(err) = hermes_err {
            self.bot_fusion.last_runtime_error = Some(err.clone());
            self.record_bot_activity(
                &bid_str,
                fabushi_harness::BotActivityKind::Skill,
                "Skill Install Failed",
                err,
                fabushi_harness::BotActivityStatus::Failed,
                Some(clean_slug),
            );
            self.enqueue_localized_toast("技能安装失败", "Failed to install skill", 2200, cx);
        }
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    /// Installs a full `SKILL.md` document (for example discovered inside a standard `.zip`/`.tar.gz`
    /// plugin or Codex skill pack) into `~/.fabushi/skills/<slug>/SKILL.md` as well as the active
    /// Fabushi Bot's live skill registries without losing frontmatter or instructions.
    pub fn bot_fusion_install_skill_markdown(
        &mut self,
        slug: String,
        name: String,
        description: String,
        full_markdown: String,
        cx: &mut Context<Self>,
    ) -> bool {
        let clean_slug = sanitize_openbot_skill_slug(&slug);
        if clean_slug.is_empty() || full_markdown.trim().is_empty() {
            return false;
        }
        let effective_name = if name.trim().is_empty() {
            clean_slug.clone()
        } else {
            name.trim().to_string()
        };
        let effective_desc = if description.trim().is_empty() {
            effective_name.clone()
        } else {
            description.trim().to_string()
        };

        let mut persisted_any = false;
        if let Some(paths) = fabushi_harness::brand::BrandConfigPaths::detect() {
            if let Ok(skill_md_path) =
                paths.primary_file_for_write_checked(format!("skills/{clean_slug}/SKILL.md"))
            {
                if let Some(parent) = skill_md_path.parent() {
                    if std::fs::create_dir_all(parent).is_ok() {
                        let tmp = parent.join(format!(
                            ".SKILL.md.tmp.{}",
                            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
                        ));
                        if std::fs::write(&tmp, full_markdown.as_bytes()).is_ok()
                            && std::fs::rename(&tmp, &skill_md_path).is_ok()
                        {
                            persisted_any = true;
                        } else {
                            let _ = std::fs::remove_file(&tmp);
                        }
                    }
                }
            }
        }

        if let Some(fab) = self.active_fabushi_bot_for_fusion(cx) {
            let bid_str = canonical_bot_key(&fab);
            if let Some(engine) = self.active_bot_hermes_engine(&fab) {
                if engine
                    .skills()
                    .skill_upsert_markdown(
                        &full_markdown,
                        Some(gpui_telegram_agent::hermes::skills::SkillOrigin::User),
                        true,
                    )
                    .is_ok()
                {
                    persisted_any = true;
                }
            }
            if let Some((rt, ob_id, _)) = self.ensure_active_openbot_agent(cx) {
                if rt
                    .skills()
                    .save_skill(SaveSkillInput {
                        agent_id: ob_id,
                        slug: clean_slug.clone(),
                        name: effective_name.clone(),
                        description: effective_desc,
                        instructions: full_markdown,
                        triggers: vec![format!("${clean_slug}")],
                        tools: Vec::new(),
                        origin: Some("plugin".to_string()),
                        enabled: Some(true),
                    })
                    .is_ok()
                {
                    persisted_any = true;
                }
            }
            if persisted_any {
                self.record_bot_activity(
                    &bid_str,
                    fabushi_harness::BotActivityKind::Skill,
                    "Plugin Skill Installed",
                    format!("${clean_slug} · {effective_name}"),
                    fabushi_harness::BotActivityStatus::Completed,
                    Some(clean_slug),
                );
            }
        }
        if persisted_any {
            self.refresh_active_bot_fusion_snapshot(cx);
        }
        persisted_any
    }

    pub fn bot_fusion_toggle_skill(
        &mut self,
        skill_id: String,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(fab) = self.active_fabushi_bot_for_fusion(cx) else {
            return;
        };
        let bid_str = canonical_bot_key(&fab);
        if let Some(slug) = skill_id.strip_prefix("hermes:") {
            if !enabled {
                if let Some(engine) = self.active_bot_hermes_engine(&fab) {
                    match engine.skills().skill_delete(slug) {
                        Ok(_) => {
                            self.record_bot_activity(
                                &bid_str,
                                fabushi_harness::BotActivityKind::Skill,
                                "Skill Disabled",
                                format!("${slug}"),
                                fabushi_harness::BotActivityStatus::Completed,
                                Some(slug.to_string()),
                            );
                        }
                        Err(err) => {
                            eprintln!(
                                "[FabushiDesktop][WARN][shell_bot_fusion] failed to remove hermes skill slug={slug} error={err}"
                            );
                            self.bot_fusion.last_runtime_error = Some(err.to_string());
                        }
                    }
                }
                if let Some((rt, ob_id, _)) = self.ensure_active_openbot_agent(cx) {
                    let _ = rt.skills().set_skill_enabled(&ob_id, slug, false);
                }
            } else if let Some((rt, ob_id, _)) = self.ensure_active_openbot_agent(cx) {
                let _ = rt.skills().set_skill_enabled(&ob_id, slug, true);
            }
            self.refresh_active_bot_fusion_snapshot(cx);
            cx.notify();
            return;
        }

        if let Some((rt, ob_id, _)) = self.ensure_active_openbot_agent(cx) {
            let _ = rt.skills().set_skill_enabled(&ob_id, &skill_id, enabled);
            if enabled {
                if let Some(engine) = self.active_bot_hermes_engine(&fab) {
                    if let Ok(list) = rt.skills().list_skills(&ob_id) {
                        if let Some(sk) = list
                            .into_iter()
                            .find(|s| s.skill_id == skill_id || s.slug == skill_id)
                        {
                            let effective_desc = if sk.description.trim().is_empty() {
                                sk.name.clone()
                            } else {
                                sk.description.clone()
                            };
                            let _ = engine.skills().skill_create(
                                gpui_telegram_agent::hermes::skills::CreateSkillRequest {
                                    name: sk.slug,
                                    description: effective_desc,
                                    body: sk.instructions,
                                    platforms: None,
                                    toolsets: None,
                                    tags: None,
                                    version: None,
                                    origin: Some(
                                        gpui_telegram_agent::hermes::skills::SkillOrigin::User,
                                    ),
                                    trusted: Some(true),
                                },
                            );
                        }
                    }
                }
            }
        }
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    fn active_bot_allows_local_scripts(&mut self, cx: &App) -> bool {
        let Some(fab) = self.active_fabushi_bot_for_fusion(cx) else {
            return true;
        };
        self.resolve_effective_bot_runtime_policy(fab.bot_user_id)
            .allow_local_scripts
    }

    fn sync_bot_fusion_routine_record_to_harness(
        &mut self,
        routine: &crate::views::app_shell::bot_fusion_runtime::FusionRoutineRecord,
        cx: &mut Context<Self>,
    ) {
        let fab = self.active_fabushi_bot_for_fusion(cx);
        let owner_bot_id = fab.as_ref().map(|f| f.bot_user_id.to_string());
        let owner_user_id = self.session_sync.user_id.map(|u| u.to_string());
        let target_chat_id = fab
            .as_ref()
            .and_then(|f| f.companion_chat_id)
            .or_else(|| {
                crate::views::app_shell::shell_actions::resolve_active_target_chat_id(
                    self.stage.read(cx).active_chat_id,
                    self.sidebar.read(cx).active_chat_id,
                )
                .map(|cid| cid as i64)
            });
        let svc = self.ensure_fabushi_harness().workflow_service();
        if let Err(err) = crate::views::app_shell::workflow_executors::sync_fusion_routine_to_harness(
            &svc,
            routine,
            owner_bot_id,
            owner_user_id,
            target_chat_id,
            true,
        ) {
            eprintln!(
                "[FabushiDesktop][WARN][shell_bot_fusion] failed to sync routine into FabushiWorkflowService routine_id={} error={err}",
                routine.id
            );
            return;
        }
        self.ensure_workflow_event_sink_and_scheduler(cx);
        self.sync_local_workflows_to_tasks_workspace(cx);
    }

    pub fn bot_fusion_create_preset_routine(&mut self, preset: &str, cx: &mut Context<Self>) {
        if !self.active_bot_allows_local_scripts(cx) {
            self.enqueue_localized_toast(
                "已关闭「本地脚本」，无法创建自动化定时任务",
                "Local Scripts is disabled for this bot; cannot create automation routine",
                2400,
                cx,
            );
            return;
        }
        let Some(fab) = self.active_fabushi_bot_for_fusion(cx) else {
            return;
        };
        let bid_str = canonical_bot_key(&fab);
        let bot_name = if fab.display_name.trim().is_empty() {
            fab.agent_id.clone()
        } else {
            fab.display_name.clone()
        };
        let owner_user_id = self.session_sync.user_id.map(|u| u.to_string());
        let target_chat_id = fab.companion_chat_id.or_else(|| {
            crate::views::app_shell::shell_actions::resolve_active_target_chat_id(
                self.stage.read(cx).active_chat_id,
                self.sidebar.read(cx).active_chat_id,
            )
            .map(|cid| cid as i64)
        });
        let is_zh = self.active_lang_id().starts_with("zh");
        let tz = if is_zh { "Asia/Shanghai" } else { "UTC" }.to_string();
        let (name, instruction, cron_expr) = match preset {
            "hourly" => (
                if is_zh {
                    "每小时状态巡检".to_string()
                } else {
                    "Hourly Health Check".to_string()
                },
                format!("由 {bot_name} 每小时检查待办事项、异常告警并输出简短状态摘要。"),
                "0 * * * *",
            ),
            _ => (
                if is_zh {
                    "每日早报摘要".to_string()
                } else {
                    "Daily Morning Digest".to_string()
                },
                format!("由 {bot_name} 在每天 09:00 汇总重点记忆、待审批项与当日行动清单。"),
                "0 9 * * *",
            ),
        };
        let workflow_id = format!(
            "routine_{}_{}",
            fab.bot_user_id,
            uuid::Uuid::new_v4().simple()
        );
        let workflow = fabushi_harness::DurableWorkflow {
            workflow_id: workflow_id.clone(),
            name: name.clone(),
            version: 1,
            description: instruction.clone(),
            nodes: vec![
                fabushi_harness::FlowNode::new(
                    "trigger",
                    "Schedule Trigger",
                    fabushi_harness::FlowNodeKind::Trigger {
                        source: "schedule".to_string(),
                    },
                ),
                fabushi_harness::FlowNode::new(
                    "ai_step",
                    name.clone(),
                    fabushi_harness::FlowNodeKind::AiStep {
                        prompt_template: instruction.clone(),
                        model: None,
                        max_tokens: None,
                        bound_plugin_app_ids: Vec::new(),
                        bound_plugin_automation_id: None,
                    },
                ),
            ],
            self_heal: fabushi_harness::SelfHealPolicy::default(),
        };
        let input = fabushi_harness::CreateWorkflowInput {
            owner_bot_id: Some(bid_str.clone()),
            owner_user_id,
            target_chat_id,
            deliver_to_chat: true,
            mode: fabushi_harness::WorkflowExecutionMode::AiPrompt,
            workflow,
            schedule: Some(fabushi_harness::ScheduleSpec::Cron {
                expression: cron_expr.to_string(),
                timezone: Some(tz),
            }),
            misfire_policy: fabushi_harness::MisfirePolicy::RunOnceOnWake {
                misfire_grace_secs: Some(3600),
            },
            enabled: true,
            source_plugin_app_id: None,
            source_plugin_automation_id: None,
            has_plugin_ui: false,
        };
        match self
            .ensure_fabushi_harness()
            .workflow_service()
            .create_workflow(input)
        {
            Ok(rec) => {
                self.record_bot_activity(
                    &bid_str,
                    fabushi_harness::BotActivityKind::Routine,
                    name,
                    instruction,
                    fabushi_harness::BotActivityStatus::Completed,
                    Some(rec.workflow_id),
                );
                self.ensure_workflow_event_sink_and_scheduler(cx);
                self.sync_local_workflows_to_tasks_workspace(cx);
                self.enqueue_localized_toast(
                    "已创建定时任务并加入调度",
                    "Created & scheduled Bot Routine",
                    1800,
                    cx,
                );
            }
            Err(err) => {
                let err_str = err.to_string();
                eprintln!(
                    "[FabushiDesktop][ERROR][shell_bot_fusion] failed to create scheduled routine workflow_id={workflow_id} error={err_str}"
                );
                self.bot_fusion.last_runtime_error = Some(err_str.clone());
                self.record_bot_activity(
                    &bid_str,
                    fabushi_harness::BotActivityKind::Routine,
                    name,
                    err_str,
                    fabushi_harness::BotActivityStatus::Failed,
                    Some(workflow_id),
                );
                self.enqueue_localized_toast(
                    "创建定时任务失败",
                    "Failed to create Bot Routine",
                    2200,
                    cx,
                );
            }
        }
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    pub fn bot_fusion_toggle_routine(
        &mut self,
        routine_id: String,
        active: bool,
        cx: &mut Context<Self>,
    ) {
        let wf_svc = self.ensure_fabushi_harness().workflow_service();
        if matches!(wf_svc.get_workflow(&routine_id), Ok(Some(_))) {
            let res = if active {
                wf_svc.resume_workflow(&routine_id)
            } else {
                wf_svc.pause_workflow(&routine_id)
            };
            match res {
                Ok(rec) => {
                    if let Some(bid) = rec
                        .owner_bot_id
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                    {
                        self.record_bot_activity(
                            bid,
                            fabushi_harness::BotActivityKind::Routine,
                            rec.name,
                            if active { "resumed" } else { "paused" },
                            if active {
                                fabushi_harness::BotActivityStatus::Completed
                            } else {
                                fabushi_harness::BotActivityStatus::Paused
                            },
                            Some(routine_id),
                        );
                    }
                    self.sync_local_workflows_to_tasks_workspace(cx);
                }
                Err(err) => {
                    eprintln!(
                        "[FabushiDesktop][WARN][shell_bot_fusion] failed to toggle harness routine routine_id={routine_id} active={active} error={err}"
                    );
                    self.bot_fusion.last_runtime_error = Some(err.to_string());
                    self.enqueue_localized_toast(
                        "更新自动化任务状态失败",
                        "Failed to update routine state",
                        2200,
                        cx,
                    );
                }
            }
            self.refresh_active_bot_fusion_snapshot(cx);
            cx.notify();
            return;
        }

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
            if let Ok(updated_routine) = rt.routines().save_routine(RoutineSaveRequest {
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
            }) {
                self.sync_bot_fusion_routine_record_to_harness(&updated_routine, cx);
            }
        }
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    pub fn bot_fusion_delete_routine(&mut self, routine_id: String, cx: &mut Context<Self>) {
        let wf_svc = self.ensure_fabushi_harness().workflow_service();
        let existing_harness = wf_svc.get_workflow(&routine_id).ok().flatten();
        match wf_svc.delete_workflow(&routine_id) {
            Ok(true) => {
                if let Some(rec) = existing_harness {
                    if let Some(bid) = rec
                        .owner_bot_id
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                    {
                        self.record_bot_activity(
                            bid,
                            fabushi_harness::BotActivityKind::Routine,
                            rec.name,
                            "deleted",
                            fabushi_harness::BotActivityStatus::Completed,
                            Some(routine_id),
                        );
                    }
                }
                self.sync_local_workflows_to_tasks_workspace(cx);
                self.enqueue_localized_toast("已删除自动化任务", "Deleted routine", 1800, cx);
                self.refresh_active_bot_fusion_snapshot(cx);
                cx.notify();
                return;
            }
            Ok(false) => {}
            Err(err) => {
                eprintln!(
                    "[FabushiDesktop][WARN][shell_bot_fusion] failed to delete harness routine routine_id={routine_id} error={err}"
                );
                self.bot_fusion.last_runtime_error = Some(err.to_string());
                self.enqueue_localized_toast(
                    "删除自动化任务失败",
                    "Failed to delete routine",
                    2200,
                    cx,
                );
                self.refresh_active_bot_fusion_snapshot(cx);
                cx.notify();
                return;
            }
        }

        // Legacy routines in `bot_fusion_runtime` have no hard-delete API; disable cleanly.
        if let Some((rt, ob_id, _)) = self.ensure_active_openbot_agent(cx) {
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
                    active: false,
                    schedule: Some(existing.trigger.schedule),
                    webhook_event_type: None,
                    webhook_filters: Vec::new(),
                    webhook_secret: None,
                    limit_policy: existing.limit_policy.unwrap_or(RoutineLimitPolicy::Skip),
                    missed_policy: existing.missed_policy.unwrap_or(RoutineMissedPolicy::Skip),
                    run_in: existing.run_in.unwrap_or(RoutineRunPlace::Chat),
                });
                self.enqueue_localized_toast(
                    "已停用旧版定时任务",
                    "Disabled legacy routine",
                    2000,
                    cx,
                );
            }
        }
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    fn spawn_harness_workflow_run(
        &mut self,
        wf_svc: Arc<fabushi_harness::FabushiWorkflowService>,
        workflow_id: String,
        workflow_name: String,
        owner_bot_id: Option<String>,
        is_routine: bool,
        cx: &mut Context<Self>,
    ) {
        if is_routine {
            self.enqueue_localized_toast("正在执行自动化任务…", "Running routine…", 1800, cx);
        } else {
            self.enqueue_localized_toast("正在执行工作流…", "Running workflow…", 1800, cx);
        }
        let inputs = match owner_bot_id.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(bid) => serde_json::json!({
                "owner_bot_id": bid,
                "trigger_source": "manual",
            }),
            None => serde_json::json!({
                "trigger_source": "manual",
            }),
        };
        let tokio_handle = self.client.runtime().handle().clone();
        let wf_id_bg = workflow_id.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let (tx, rx) = futures::channel::oneshot::channel();
            tokio_handle.spawn(async move {
                let res = wf_svc
                    .run_workflow_now(&wf_id_bg, false, inputs)
                    .await
                    .map_err(|e| e.to_string());
                let _ = tx.send(res);
            });
            if let Ok(res) = rx.await {
                let _ = weak.update(app, |shell, cx| {
                    let is_zh = shell.active_lang_id().starts_with("zh");
                    match res {
                        Ok(report) => {
                            use fabushi_harness::WorkflowRunStatus;
                            match report.status {
                                WorkflowRunStatus::Completed => {
                                    let msg = if is_routine {
                                        if is_zh {
                                            format!("自动化任务已完成：{workflow_name}")
                                        } else {
                                            format!("Routine completed: {workflow_name}")
                                        }
                                    } else if is_zh {
                                        format!("工作流执行完成：{workflow_name}")
                                    } else {
                                        format!("Workflow completed: {workflow_name}")
                                    };
                                    shell.show_non_chat_toast(msg, 2200, cx);
                                }
                                WorkflowRunStatus::Skipped => {
                                    let msg = if is_zh {
                                        format!("自动化无变化跳过：{workflow_name}")
                                    } else {
                                        format!("Automation skipped (no changes): {workflow_name}")
                                    };
                                    shell.show_non_chat_toast(msg, 1800, cx);
                                }
                                WorkflowRunStatus::PausedForApproval
                                | WorkflowRunStatus::PausedForTakeover
                                | WorkflowRunStatus::PausedForSleep
                                | WorkflowRunStatus::PausedForEvent => {
                                    let reason = report
                                        .pending_approval_reason
                                        .as_deref()
                                        .or_else(|| {
                                            report
                                                .pending_takeover
                                                .as_ref()
                                                .map(|t| t.reason.as_str())
                                        })
                                        .unwrap_or(report.status.as_str());
                                    let msg = if is_zh {
                                        format!("任务已暂停：{workflow_name}（{reason}）")
                                    } else {
                                        format!("Run paused: {workflow_name} ({reason})")
                                    };
                                    shell.show_non_chat_toast(msg, 2800, cx);
                                }
                                WorkflowRunStatus::Running => {
                                    shell.enqueue_localized_toast(
                                        "任务正在后台执行",
                                        "Run in progress",
                                        1800,
                                        cx,
                                    );
                                }
                                WorkflowRunStatus::Failed
                                | WorkflowRunStatus::Cancelled
                                | WorkflowRunStatus::InterruptedRecovered => {
                                    let err_txt = report
                                        .error
                                        .clone()
                                        .unwrap_or_else(|| report.status.as_str().to_string());
                                    eprintln!(
                                        "[FabushiDesktop][WARN][shell_bot_fusion] harness workflow run ended with status={} workflow_id={workflow_id} error={err_txt}",
                                        report.status.as_str()
                                    );
                                    shell.bot_fusion.last_runtime_error = Some(err_txt.clone());
                                    let msg = if err_txt.contains("no_llm_provider_configured")
                                        || err_txt.contains("no WorkflowAiDriver")
                                    {
                                        if is_zh {
                                            format!("执行失败：{workflow_name}（未配置可用模型）")
                                        } else {
                                            format!(
                                                "Run failed: {workflow_name} (no LLM provider configured)"
                                            )
                                        }
                                    } else if is_zh {
                                        format!("执行失败：{workflow_name}（{err_txt}）")
                                    } else {
                                        format!("Run failed: {workflow_name} ({err_txt})")
                                    };
                                    shell.show_non_chat_toast(msg, 3000, cx);
                                }
                            }
                            shell.sync_local_workflows_to_tasks_workspace(cx);
                        }
                        Err(err) => {
                            eprintln!(
                                "[FabushiDesktop][ERROR][shell_bot_fusion] harness workflow run error workflow_id={workflow_id} error={err}"
                            );
                            shell.bot_fusion.last_runtime_error = Some(err.clone());
                            if let Some(ref bid) = owner_bot_id {
                                shell.record_bot_activity(
                                    bid,
                                    if is_routine {
                                        fabushi_harness::BotActivityKind::Routine
                                    } else {
                                        fabushi_harness::BotActivityKind::Workflow
                                    },
                                    workflow_name.clone(),
                                    err.clone(),
                                    fabushi_harness::BotActivityStatus::Failed,
                                    Some(workflow_id.clone()),
                                );
                            }
                            let msg = if is_zh {
                                format!("无法启动任务：{workflow_name}（{err}）")
                            } else {
                                format!("Failed to start run: {workflow_name} ({err})")
                            };
                            shell.show_non_chat_toast(msg, 3000, cx);
                        }
                    }
                    shell.refresh_active_bot_fusion_snapshot(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn bot_fusion_run_routine_now(&mut self, routine_id: String, cx: &mut Context<Self>) {
        if !self.active_bot_allows_local_scripts(cx) {
            self.enqueue_localized_toast(
                "已关闭「本地脚本」，无法运行定时任务",
                "Local Scripts is disabled for this bot; routine run blocked",
                2400,
                cx,
            );
            return;
        }
        let bid_str = self
            .active_fabushi_bot_for_fusion(cx)
            .map(|fab| canonical_bot_key(&fab));
        let wf_svc = self.ensure_fabushi_harness().workflow_service();
        if let Ok(Some(rec)) = wf_svc.get_workflow(&routine_id) {
            let owner_bot_id = rec.owner_bot_id.or(bid_str);
            self.spawn_harness_workflow_run(wf_svc, routine_id, rec.name, owner_bot_id, true, cx);
            return;
        }

        let Some((rt, ob_id, _)) = self.ensure_active_openbot_agent(cx) else {
            return;
        };
        let tokio_handle = self.client.runtime().handle().clone();
        let routine_id_bg = routine_id.clone();
        self.enqueue_localized_toast("正在执行自动化任务…", "Running routine…", 1800, cx);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let (tx, rx) = futures::channel::oneshot::channel();
            tokio_handle.spawn_blocking(move || {
                let res = rt.routines().run_routine(RoutineRunRequest {
                    owner_id: ob_id,
                    routine_id: routine_id_bg,
                    is_channel: false,
                    kind: RoutineRunKind::Manual,
                    source: None,
                    payload: None,
                    wait_id: None,
                    quiet_no_update: false,
                    report_text: Some(
                        "Manual routine trigger from Fabushi Bot Inspector".to_string(),
                    ),
                    await_events: Vec::new(),
                });
                let _ = tx.send(res);
            });
            if let Ok(res) = rx.await {
                let _ = weak.update(app, |shell, cx| {
                    match res {
                        Ok(outcome) => {
                            if let Some(ref bid) = bid_str {
                                shell.record_bot_activity(
                                    bid,
                                    fabushi_harness::BotActivityKind::Routine,
                                    "Routine Run",
                                    format!("run {}", outcome.run_id),
                                    infer_bot_activity_status(&outcome.status),
                                    Some(routine_id.clone()),
                                );
                            } else {
                                shell.push_bot_fusion_step(
                                    "Routine Run",
                                    &outcome.status,
                                    format!("run {}", outcome.run_id),
                                );
                            }
                            shell.sync_local_workflows_to_tasks_workspace(cx);
                            shell.enqueue_localized_toast(
                                "已立即执行定时任务",
                                "Routine executed",
                                1800,
                                cx,
                            );
                        }
                        Err(err) => {
                            let status =
                                if err.contains("unavailable") || err.contains("WorkflowAiDriver") {
                                    "unavailable"
                                } else {
                                    "error"
                                };
                            eprintln!(
                                "[FabushiDesktop][WARN][shell_bot_fusion] routine run did not execute routine_id={routine_id} status={status} error={err}"
                            );
                            shell.bot_fusion.last_runtime_error = Some(err.clone());
                            if let Some(ref bid) = bid_str {
                                shell.record_bot_activity(
                                    bid,
                                    fabushi_harness::BotActivityKind::Routine,
                                    "Routine Run",
                                    err.clone(),
                                    fabushi_harness::BotActivityStatus::Failed,
                                    Some(routine_id.clone()),
                                );
                            } else {
                                shell.push_bot_fusion_step("Routine Run", status, err.clone());
                            }
                            shell.sync_local_workflows_to_tasks_workspace(cx);
                            let toast = if shell.active_lang_id().starts_with("zh") {
                                format!("定时任务执行失败：{err}")
                            } else {
                                format!("Routine execution failed: {err}")
                            };
                            shell.show_non_chat_toast(toast, 3000, cx);
                        }
                    }
                    shell.refresh_active_bot_fusion_snapshot(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn bot_fusion_create_starter_workflow(&mut self, cx: &mut Context<Self>) {
        if !self.active_bot_allows_local_scripts(cx) {
            self.enqueue_localized_toast(
                "已关闭「本地脚本」，无法创建自动化工作流",
                "Local Scripts is disabled for this bot; workflow creation blocked",
                2400,
                cx,
            );
            return;
        }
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
        match rt.workflows().save_workflow(WorkflowSaveRequest {
            workflow_id: None,
            title: title.clone(),
            graph,
            raw_json_bytes: None,
            allow_loops: false,
            base_revision: None,
        }) {
            Ok(saved) => {
                self.bot_fusion.selected_workflow_id = Some(saved.workflow_id);
                self.bot_fusion.companion_open = true;
                self.bot_fusion.companion_tab = BotCompanionTab::Knowledge;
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
            Err(err) => {
                eprintln!(
                    "[FabushiDesktop][ERROR][shell_bot_fusion] failed to save starter approval workflow title={title} error={err}"
                );
                self.bot_fusion.last_runtime_error = Some(err.clone());
                self.push_bot_fusion_step("Workflow", "error", err);
            }
        }
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    pub fn bot_fusion_run_workflow(&mut self, workflow_id: String, cx: &mut Context<Self>) {
        if !self.active_bot_allows_local_scripts(cx) {
            self.enqueue_localized_toast(
                "已关闭「本地脚本」，无法运行工作流",
                "Local Scripts is disabled for this bot; workflow execution blocked",
                2400,
                cx,
            );
            return;
        }
        self.bot_fusion.selected_workflow_id = Some(workflow_id.clone());
        let bid_str = self
            .active_fabushi_bot_for_fusion(cx)
            .map(|fab| canonical_bot_key(&fab));
        let wf_svc = self.ensure_fabushi_harness().workflow_service();
        if let Ok(Some(rec)) = wf_svc.get_workflow(&workflow_id) {
            let owner_bot_id = rec.owner_bot_id.or(bid_str);
            self.spawn_harness_workflow_run(wf_svc, workflow_id, rec.name, owner_bot_id, false, cx);
            return;
        }

        let Some((rt, _ob_id, bot_name)) = self.ensure_active_openbot_agent(cx) else {
            return;
        };
        let res = rt.workflows().run_workflow(WorkflowRunRequest {
            workflow_id: workflow_id.clone(),
            run_id: None,
            payload: Some(format!("Triggered from {bot_name} chat")),
            approve_node: None,
            reject_node: None,
            idempotency_key: None,
        });
        match res {
            Ok(outcome) => {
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
                } else if outcome.status.eq_ignore_ascii_case("unavailable") {
                    eprintln!(
                        "[FabushiDesktop][WARN][shell_bot_fusion] workflow run halted as unavailable workflow_id={workflow_id} run_id={}",
                        outcome.run_id
                    );
                    self.enqueue_localized_toast(
                        "工作流未完成：当前缺少可用的模型/工具执行引擎",
                        "Workflow unavailable: no execution backend configured",
                        2600,
                        cx,
                    );
                } else if outcome.status.eq_ignore_ascii_case("failed") {
                    eprintln!(
                        "[FabushiDesktop][WARN][shell_bot_fusion] workflow run failed workflow_id={workflow_id} run_id={}",
                        outcome.run_id
                    );
                    self.enqueue_localized_toast(
                        "工作流执行失败，请查看步骤日志",
                        "Workflow execution failed",
                        2600,
                        cx,
                    );
                } else {
                    self.enqueue_localized_toast("工作流执行完成", "Workflow completed", 2000, cx);
                }
            }
            Err(err) => {
                eprintln!(
                    "[FabushiDesktop][ERROR][shell_bot_fusion] failed to run workflow workflow_id={workflow_id} error={err}"
                );
                self.bot_fusion.last_runtime_error = Some(err.clone());
                self.push_bot_fusion_step("Workflow", "error", err);
                self.enqueue_localized_toast(
                    "无法启动工作流",
                    "Failed to start workflow",
                    2400,
                    cx,
                );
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
        let res = rt.workflows().decide_approval(&run_id, &node_id, approve);
        self.bot_fusion
            .pending_ask_cards
            .retain(|c| !(c.workflow_id == workflow_id && c.run_id == run_id));
        match res {
            Ok(outcome) => {
                self.push_bot_fusion_step(
                    format!("Approval · {node_id}"),
                    if approve { "approved" } else { "rejected" },
                    format!("workflow status: {}", outcome.status),
                );
                if approve {
                    if let Some(next_node_id) = outcome.pending_approval_node.as_deref() {
                        let wf_title = rt
                            .workflows()
                            .get_workflow(&workflow_id)
                            .ok()
                            .flatten()
                            .map(|d| d.summary.title)
                            .unwrap_or_else(|| workflow_id.clone());
                        self.bot_fusion.pending_ask_cards.push(BotFusionAskCard {
                            workflow_id: workflow_id.clone(),
                            run_id: outcome.run_id.clone(),
                            node_id: next_node_id.to_string(),
                            title: format!("工作流审批 · {wf_title}"),
                            prompt: format!(
                                "节点 `{next_node_id}` 暂停等待你确认，批准后将自动继续下游交付。"
                            ),
                        });
                        self.enqueue_localized_toast(
                            "已批准，工作流进入下一审批节点",
                            "Approved · next approval gate awaiting",
                            2400,
                            cx,
                        );
                    } else if outcome.status.eq_ignore_ascii_case("unavailable") {
                        eprintln!(
                            "[FabushiDesktop][WARN][shell_bot_fusion] workflow approved but downstream step unavailable workflow_id={workflow_id} run_id={run_id}"
                        );
                        self.enqueue_localized_toast(
                            "已批准，但下游节点缺少可用执行引擎（未假成功）",
                            "Approved · downstream step unavailable (no backend configured)",
                            2600,
                            cx,
                        );
                    } else if outcome.status.eq_ignore_ascii_case("failed") {
                        self.enqueue_localized_toast(
                            "已批准，但下游节点执行失败",
                            "Approved · downstream step failed",
                            2600,
                            cx,
                        );
                    } else {
                        self.enqueue_localized_toast(
                            "已批准，工作流继续执行完成",
                            "Approved · workflow resumed",
                            2200,
                            cx,
                        );
                    }
                } else {
                    self.enqueue_localized_toast(
                        "已拒绝该审批节点",
                        "Rejected approval step",
                        2000,
                        cx,
                    );
                }
            }
            Err(err) => {
                eprintln!(
                    "[FabushiDesktop][ERROR][shell_bot_fusion] failed to record workflow approval decision workflow_id={workflow_id} run_id={run_id} node_id={node_id} error={err}"
                );
                self.bot_fusion.last_runtime_error = Some(err.clone());
                self.push_bot_fusion_step(format!("Approval · {node_id}"), "error", err);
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
        let Some(item) = list
            .items
            .into_iter()
            .find(|it| it.delivery_id == delivery_id)
        else {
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
        let is_user_sender = matches!(
            item.sender,
            fabushi_ui_specs::contracts::queue::QueueSender::User
        );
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
        self.push_bot_fusion_step("Queue", "dispatched", collapse_single_line(&text));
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
                    matches!(
                        it.sender,
                        fabushi_ui_specs::contracts::queue::QueueSender::Routine { .. }
                    ) && (it.turn_id.as_deref() == Some(expected_turn.as_str())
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
            self.enqueue_localized_toast("已清空待发送队列", "Cleared queued messages", 1800, cx);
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
            .filter(|it| {
                it.status == fabushi_ui_specs::contracts::queue::QueueDeliveryStatus::Queued
            })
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
                && matches!(
                    it.sender,
                    fabushi_ui_specs::contracts::queue::QueueSender::User
                ))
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
        });
        match outcome {
            Ok(b) => {
                let detail = format!(
                    "branched thread {} (cloned {} msgs)",
                    b.thread_id, b.cloned_messages
                );
                self.push_bot_fusion_step("Branch", "created", detail);
                self.enqueue_localized_toast(
                    "已从当前上下文创建新分支话题",
                    "Created branched topic",
                    2000,
                    cx,
                );
            }
            Err(err) => {
                eprintln!(
                    "[FabushiDesktop][ERROR][shell_bot_fusion] failed to persist branched thread message_id={message_id} error={err}"
                );
                self.bot_fusion.last_runtime_error = Some(err.clone());
                self.push_bot_fusion_step("Branch", "error", err);
                self.enqueue_localized_toast(
                    "创建分支话题失败",
                    "Failed to create branched topic",
                    2400,
                    cx,
                );
            }
        }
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
            self.open_marketplace_tab(
                crate::views::content_hub::MarketplaceNavTab::Plugins,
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
    pub fn render_bot_fusion_composer_strip(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pal = self.theme_state.palette;
        let is_apple = pal.is_apple_style();
        let lang = self.active_lang_id();
        let is_zh = lang.starts_with("zh");
        let snap = self.bot_fusion.snapshot.clone();
        let fab = self.active_fabushi_bot_for_fusion(cx);

        if is_apple {
            let ob = pal.openbot_palette();
            let is_dark = pal.mode.is_dark();
            let tucked_bg: Rgba = if is_dark {
                rgb(0x18191D).into()
            } else {
                rgb(0xFFFFFF).into()
            };
            let tucked_border: Rgba = if is_dark {
                rgb(0x2B2D35).into()
            } else {
                rgb(0xE2E4EA).into()
            };
            let divider_col: Rgba = if is_dark {
                rgb(0x252730).into()
            } else {
                rgb(0xEAECF1).into()
            };
            let row_hover: Rgba = if is_dark {
                rgb(0x23252C).into()
            } else {
                rgb(0xF2F4F8).into()
            };
            let inset_bg: Rgba = if is_dark {
                rgb(0x121317).into()
            } else {
                rgb(0xF6F7FA).into()
            };
            let hover_bg = row_hover;

            let mut sections: Vec<AnyElement> = Vec::new();

            if let Some(cid) = self.stage.read(cx).active_chat_id {
                if let Some(cua_pill) = self.render_cua_chat_action_pill(cid, &pal, lang, cx) {
                    sections.push(cua_pill);
                }
            }

            // 1. Active inline `ask_ui` approval cards
            for (idx, card) in snap.ask_cards.iter().enumerate() {
                let wf_ok = card.workflow_id.clone();
                let run_ok = card.run_id.clone();
                let node_ok = card.node_id.clone();
                let wf_no = card.workflow_id.clone();
                let run_no = card.run_id.clone();
                let node_no = card.node_id.clone();
                let card_title = collapse_single_line(&card.title);
                let card_prompt = collapse_single_line(&card.prompt);
                sections.push(
                    div()
                        .id(SharedString::from(format!("bot-ask-ui-card-{idx}")))
                        .w_full()
                        .px(px(13.0))
                        .py(px(9.0))
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .overflow_hidden()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .w_full()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(card_title),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(11.5))
                                        .text_color(ob.text_muted())
                                        .child(card_prompt),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .id(SharedString::from(format!("bot-ask-ui-approve-{idx}")))
                                        .cursor_pointer()
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .rounded(px(7.0))
                                        .bg(ob.surface_light())
                                        .hover(|s| s.opacity(0.88))
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_on_light())
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.bot_fusion_decide_workflow_approval(
                                                    wf_ok.clone(),
                                                    run_ok.clone(),
                                                    node_ok.clone(),
                                                    true,
                                                    cx,
                                                );
                                            }),
                                        )
                                        .child(tr_str(lang, "批准", "Approve")),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!("bot-ask-ui-reject-{idx}")))
                                        .cursor_pointer()
                                        .px(px(9.0))
                                        .py(px(4.0))
                                        .rounded(px(7.0))
                                        .bg(ob
                                            .rgba("--openbot-danger-soft")
                                            .unwrap_or_else(|| ob.danger()))
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.danger())
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.bot_fusion_decide_workflow_approval(
                                                    wf_no.clone(),
                                                    run_no.clone(),
                                                    node_no.clone(),
                                                    false,
                                                    cx,
                                                );
                                            }),
                                        )
                                        .child(tr_str(lang, "拒绝", "Reject")),
                                ),
                        )
                        .into_any_element(),
                );
            }

            // 2. Ephemeral Side-Question bubble
            if let Some((q, a)) = snap.side_question_last.clone() {
                let clean_q = collapse_single_line(&q);
                sections.push(
                    div()
                        .id("bot-side-question-card")
                        .w_full()
                        .px(px(13.0))
                        .py(px(8.0))
                        .overflow_hidden()
                        .flex()
                        .items_start()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .overflow_hidden()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .w_full()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_muted())
                                        .child(format!(
                                            "{} · {clean_q}",
                                            tr_str(lang, "旁问", "Side question")
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .text_color(ob.text_primary())
                                        .child(a),
                                ),
                        )
                        .child(
                            div()
                                .id("bot-side-question-dismiss")
                                .w(px(22.0))
                                .h(px(22.0))
                                .rounded(px(6.0))
                                .hover(move |s| s.bg(hover_bg))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.bot_fusion.side_question_last = None;
                                        this.refresh_active_bot_fusion_snapshot(cx);
                                        cx.notify();
                                    }),
                                )
                                .child(openbot_stage_icon(
                                    OpenBotStageIcon::Close,
                                    12.0,
                                    ob.text_muted(),
                                )),
                        )
                        .into_any_element(),
                );
            }

            // 3. Antigravity-style Harness Queued Messages Tray
            //    - Strictly single-line sanitized text (zero multi-line overlap/bleed!)
            //    - Structured Workflow / Routine / Agent / User badges & metadata subtitles
            //    - Collapsible tray header, scrollable list, click-to-expand inline detail card
            //    - Run Next (idle) / Steer (busy) / Move Up / Edit / Pause-Resume / Clear All
            if !snap.queue_items.is_empty() {
                let active_chat_id = self.stage.read(cx).active_chat_id;
                let is_bot_busy =
                    active_chat_id.is_some_and(|cid| self.has_running_local_turn(cid));
                let can_dispatch_locally = !is_bot_busy
                    && !snap.queue_paused
                    && active_chat_id.is_some_and(|cid| {
                        self.can_run_local_fabushi_turn(cx)
                            && self.resolve_fabushi_bot_target(cid, cx).is_some()
                    });
                let presented_items: Vec<_> = snap
                    .queue_items
                    .iter()
                    .map(|it| present_bot_fusion_queue_item(it, is_zh))
                    .collect();
                let total_count = snap.queue_items.len();
                let workflow_count = presented_items
                    .iter()
                    .filter(|p| p.origin == QueueItemOriginKind::Workflow)
                    .count();
                let has_running = is_bot_busy
                    || presented_items
                        .iter()
                        .any(|p| p.status != QueueItemStatusKind::Queued);
                let first_queued_id = snap
                    .queue_items
                    .iter()
                    .zip(presented_items.iter())
                    .find_map(|(it, p)| {
                        (p.status == QueueItemStatusKind::Queued).then(|| it.delivery_id.clone())
                    });
                let collapsed = self.bot_fusion.queue_tray_collapsed;
                let expanded_id = self.bot_fusion.expanded_queue_delivery_id.clone();

                let status_dot_col: Rgba = if snap.queue_paused {
                    ob.warning()
                } else if has_running {
                    ob.success()
                } else if workflow_count > 0 {
                    if is_dark {
                        rgb(0xA78BFA).into()
                    } else {
                        rgb(0x7C3AED).into()
                    }
                } else {
                    ob.accent()
                };
                let count_pill_bg: Rgba = if is_dark {
                    rgb(0x252730).into()
                } else {
                    rgb(0xECEEF4).into()
                };
                let wf_pill_bg: Rgba = if is_dark {
                    TdesktopThemePalette::rgba_with_alpha(0x8B5CF6, 0.18)
                } else {
                    TdesktopThemePalette::rgba_with_alpha(0x7C3AED, 0.12)
                };
                let wf_pill_fg: Rgba = if is_dark {
                    rgb(0xC4B5FD).into()
                } else {
                    rgb(0x6D28D9).into()
                };
                let routine_pill_bg: Rgba = TdesktopThemePalette::rgba_with_alpha(0xF59E0B, 0.16);
                let routine_pill_fg: Rgba = if is_dark {
                    rgb(0xFCD34D).into()
                } else {
                    rgb(0xB45309).into()
                };
                let agent_pill_bg: Rgba = TdesktopThemePalette::rgba_with_alpha(0x06B6D4, 0.16);
                let agent_pill_fg: Rgba = if is_dark {
                    rgb(0x67E8F9).into()
                } else {
                    rgb(0x0E7490).into()
                };
                let accent_soft_bg: Rgba = TdesktopThemePalette::rgba_with_alpha(
                    pal.accent,
                    if is_dark { 0.18 } else { 0.12 },
                );
                let accent_soft_hover: Rgba = TdesktopThemePalette::rgba_with_alpha(
                    pal.accent,
                    if is_dark { 0.28 } else { 0.20 },
                );
                let danger_soft_hover: Rgba = TdesktopThemePalette::rgba_with_alpha(0xEF4444, 0.14);

                let header_title = if snap.queue_paused {
                    tr_str(lang, "队列已暂停", "Queue paused")
                } else if workflow_count == total_count && workflow_count > 0 {
                    tr_str(lang, "工作流队列", "Workflow queue")
                } else {
                    tr_str(lang, "排队消息", "Queued")
                };
                let collapsed_preview = presented_items
                    .first()
                    .map(|p| p.primary_line.clone())
                    .unwrap_or_default();

                let mut q_col = div()
                    .id("bot-queue-steer-bar")
                    .w_full()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .h(px(34.0))
                            .px(px(12.0))
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("bot-queue-collapse-toggle")
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .h(px(26.0))
                                    .px(px(4.0))
                                    .rounded(px(6.0))
                                    .hover(move |s| s.bg(row_hover))
                                    .cursor_pointer()
                                    .overflow_hidden()
                                    .flex()
                                    .items_center()
                                    .gap(px(7.0))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.bot_fusion.queue_tray_collapsed =
                                                !this.bot_fusion.queue_tray_collapsed;
                                            cx.notify();
                                        }),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .w(px(6.5))
                                            .h(px(6.5))
                                            .rounded_full()
                                            .bg(status_dot_col),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(ob.text_primary())
                                            .child(header_title),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded_full()
                                            .bg(count_pill_bg)
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ob.text_secondary())
                                            .child(format!("{total_count}")),
                                    )
                                    .when(
                                        !collapsed
                                            && workflow_count > 0
                                            && workflow_count < total_count,
                                        |hdr| {
                                            hdr.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .px(px(6.0))
                                                    .py(px(1.0))
                                                    .rounded(px(5.0))
                                                    .bg(wf_pill_bg)
                                                    .text_size(px(10.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(wf_pill_fg)
                                                    .child(if is_zh {
                                                        format!("含 {workflow_count} 个工作流")
                                                    } else {
                                                        format!("{workflow_count} workflow")
                                                    }),
                                            )
                                        },
                                    )
                                    .when(collapsed && !collapsed_preview.is_empty(), |hdr| {
                                        hdr.child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .text_size(px(11.5))
                                                .text_color(ob.text_muted())
                                                .child(collapsed_preview.clone()),
                                        )
                                    })
                                    .child(div().flex_shrink_0().flex().items_center().child(
                                        openbot_stage_icon(
                                            if collapsed {
                                                OpenBotStageIcon::ChevronRight
                                            } else {
                                                OpenBotStageIcon::ChevronDown
                                            },
                                            11.5,
                                            ob.text_muted(),
                                        ),
                                    )),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .when_some(
                                        can_dispatch_locally.then_some(()).and(first_queued_id),
                                        |acts, next_id| {
                                            acts.child(
                                                div()
                                                    .id("bot-queue-run-next-btn")
                                                    .px(px(8.0))
                                                    .py(px(3.0))
                                                    .rounded(px(6.0))
                                                    .bg(accent_soft_bg)
                                                    .hover(move |s| s.bg(accent_soft_hover))
                                                    .cursor_pointer()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(4.0))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.bot_fusion_queue_dispatch_item(
                                                                next_id.clone(),
                                                                cx,
                                                            );
                                                        }),
                                                    )
                                                    .child(openbot_stage_icon(
                                                        OpenBotStageIcon::Play,
                                                        10.0,
                                                        ob.accent(),
                                                    ))
                                                    .child(
                                                        div()
                                                            .text_size(px(11.0))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(ob.accent())
                                                            .child(tr_str(
                                                                lang,
                                                                "运行下一条",
                                                                "Run next",
                                                            )),
                                                    ),
                                            )
                                        },
                                    )
                                    .child(
                                        div()
                                            .id("bot-queue-pause-btn")
                                            .px(px(7.5))
                                            .py(px(3.0))
                                            .rounded(px(6.0))
                                            .hover(move |s| s.bg(row_hover))
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .gap(px(4.0))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.bot_fusion_queue_toggle_pause(cx);
                                                }),
                                            )
                                            .child(openbot_stage_icon(
                                                if snap.queue_paused {
                                                    OpenBotStageIcon::Play
                                                } else {
                                                    OpenBotStageIcon::Pause
                                                },
                                                10.0,
                                                ob.text_muted(),
                                            ))
                                            .child(
                                                div()
                                                    .text_size(px(11.0))
                                                    .text_color(ob.text_secondary())
                                                    .child(if snap.queue_paused {
                                                        tr_str(lang, "恢复", "Resume")
                                                    } else {
                                                        tr_str(lang, "暂停", "Pause")
                                                    }),
                                            ),
                                    )
                                    .when(total_count > 1, |acts| {
                                        acts.child(
                                            div()
                                                .id("bot-queue-clear-btn")
                                                .px(px(7.0))
                                                .py(px(3.0))
                                                .rounded(px(6.0))
                                                .hover(move |s| s.bg(danger_soft_hover))
                                                .cursor_pointer()
                                                .text_size(px(11.0))
                                                .text_color(ob.text_muted())
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.bot_fusion_queue_clear_all(cx);
                                                    }),
                                                )
                                                .child(tr_str(lang, "清空", "Clear")),
                                        )
                                    }),
                            ),
                    );

                if !collapsed {
                    q_col = q_col.child(div().w_full().h(px(1.0)).bg(divider_col));
                    let mut rows_scroll = div()
                        .id("bot-queue-rows-scroll")
                        .w_full()
                        .max_h(px(236.0))
                        .overflow_y_scroll()
                        .p(px(6.0))
                        .flex()
                        .flex_col()
                        .gap(px(3.0));

                    for (idx, (item, presented)) in snap
                        .queue_items
                        .iter()
                        .zip(presented_items.into_iter())
                        .enumerate()
                    {
                        let is_expanded = expanded_id.as_deref() == Some(item.delivery_id.as_str());
                        let toggle_id = item.delivery_id.clone();
                        let move_up_id = item.delivery_id.clone();
                        let steer_id = item.delivery_id.clone();
                        let steer_id_detail = item.delivery_id.clone();
                        let edit_id = item.delivery_id.clone();
                        let edit_id_detail = item.delivery_id.clone();
                        let edit_txt = presented.editable_text.clone();
                        let edit_txt_detail = presented.editable_text.clone();
                        let cancel_id = item.delivery_id.clone();
                        let cancel_id_detail = item.delivery_id.clone();
                        let copy_raw = item.text.clone();
                        let is_running_row = presented.status != QueueItemStatusKind::Queued;
                        let can_move_up = idx > 0 && !is_running_row;

                        let badge_style: Option<(Rgba, Rgba, Option<OpenBotStageIcon>, String)> =
                            presented
                                .badge_label
                                .clone()
                                .map(|lbl| match presented.origin {
                                    QueueItemOriginKind::Workflow => (
                                        wf_pill_bg,
                                        wf_pill_fg,
                                        Some(OpenBotStageIcon::Workflow),
                                        lbl,
                                    ),
                                    QueueItemOriginKind::Routine => (
                                        routine_pill_bg,
                                        routine_pill_fg,
                                        Some(OpenBotStageIcon::CalendarClock),
                                        lbl,
                                    ),
                                    QueueItemOriginKind::Agent => {
                                        (agent_pill_bg, agent_pill_fg, None, lbl)
                                    }
                                    QueueItemOriginKind::User if is_running_row => (
                                        TdesktopThemePalette::rgba_with_alpha(0x22C55E, 0.16),
                                        ob.success(),
                                        None,
                                        lbl,
                                    ),
                                    QueueItemOriginKind::User => (
                                        TdesktopThemePalette::rgba_with_alpha(0xF59E0B, 0.16),
                                        ob.warning(),
                                        None,
                                        lbl,
                                    ),
                                });

                        let mut row_card = div()
                            .id(("bot-queue-row", idx))
                            .w_full()
                            .rounded(px(8.0))
                            .overflow_hidden()
                            .when(is_expanded, |d| {
                                d.bg(inset_bg).border_1().border_color(divider_col)
                            })
                            .flex()
                            .flex_col();

                        let main_row = div()
                            .id(("bot-queue-row-main", idx))
                            .w_full()
                            .px(px(8.0))
                            .py(px(6.0))
                            .overflow_hidden()
                            .cursor_pointer()
                            .when(!is_expanded, |d| d.hover(move |s| s.bg(row_hover)))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if this.bot_fusion.expanded_queue_delivery_id.as_deref()
                                        == Some(toggle_id.as_str())
                                    {
                                        this.bot_fusion.expanded_queue_delivery_id = None;
                                    } else {
                                        this.bot_fusion.expanded_queue_delivery_id =
                                            Some(toggle_id.clone());
                                    }
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .w(px(18.0))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(if is_running_row {
                                        div()
                                            .w(px(7.0))
                                            .h(px(7.0))
                                            .rounded_full()
                                            .bg(ob.success())
                                            .into_any_element()
                                    } else {
                                        div()
                                            .font_family("monospace")
                                            .text_size(px(11.0))
                                            .text_color(ob.text_muted())
                                            .child(format!("{}", idx + 1))
                                            .into_any_element()
                                    }),
                            )
                            .when_some(badge_style, |r, (bg_col, fg_col, icon_opt, lbl)| {
                                r.child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(5.0))
                                        .bg(bg_col)
                                        .flex()
                                        .items_center()
                                        .gap(px(3.5))
                                        .when_some(icon_opt, |b, ic| {
                                            b.child(openbot_stage_icon(ic, 10.0, fg_col))
                                        })
                                        .child(
                                            div()
                                                .text_size(px(10.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(fg_col)
                                                .child(lbl),
                                        ),
                                )
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .overflow_hidden()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .w_full()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_size(px(12.5))
                                            .line_height(px(17.0))
                                            .text_color(ob.text_primary())
                                            .child(presented.primary_line.clone()),
                                    )
                                    .when_some(presented.subtitle_line.clone(), |col, sub| {
                                        col.child(
                                            div()
                                                .w_full()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .text_size(px(11.0))
                                                .line_height(px(15.0))
                                                .text_color(ob.text_muted())
                                                .child(sub),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(2.0))
                                    .when(can_move_up, |acts| {
                                        acts.child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "bot-queue-up-btn-{idx}"
                                                )))
                                                .w(px(22.0))
                                                .h(px(22.0))
                                                .rounded(px(5.0))
                                                .hover(move |s| s.bg(row_hover))
                                                .cursor_pointer()
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.bot_fusion_queue_move(
                                                            move_up_id.clone(),
                                                            -1,
                                                            cx,
                                                        );
                                                    }),
                                                )
                                                .child(openbot_stage_icon(
                                                    OpenBotStageIcon::ChevronUp,
                                                    11.5,
                                                    ob.text_muted(),
                                                )),
                                        )
                                    })
                                    .child(
                                        div()
                                            .id(if idx == 0 {
                                                SharedString::from("bot-queue-steer-btn")
                                            } else {
                                                SharedString::from(format!(
                                                    "bot-queue-steer-btn-{idx}"
                                                ))
                                            })
                                            .w(px(24.0))
                                            .h(px(24.0))
                                            .rounded(px(6.0))
                                            .hover(move |s| {
                                                s.bg(if is_bot_busy {
                                                    row_hover
                                                } else {
                                                    accent_soft_bg
                                                })
                                            })
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.bot_fusion_queue_steer(
                                                        steer_id.clone(),
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child(openbot_stage_icon(
                                                if is_bot_busy {
                                                    OpenBotStageIcon::SteerZap
                                                } else {
                                                    OpenBotStageIcon::ArrowUp
                                                },
                                                12.5,
                                                if is_bot_busy {
                                                    ob.text_primary()
                                                } else {
                                                    ob.accent()
                                                },
                                            )),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "bot-queue-edit-btn-{idx}"
                                            )))
                                            .w(px(24.0))
                                            .h(px(24.0))
                                            .rounded(px(6.0))
                                            .hover(move |s| s.bg(row_hover))
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.bot_fusion_queue_cancel(
                                                        edit_id.clone(),
                                                        cx,
                                                    );
                                                    this.composer.update(cx, |c, ccx| {
                                                        c.set_text(edit_txt.clone());
                                                        c.is_input_focused = true;
                                                        ccx.notify();
                                                    });
                                                }),
                                            )
                                            .child(openbot_stage_icon(
                                                OpenBotStageIcon::Edit,
                                                12.0,
                                                ob.text_muted(),
                                            )),
                                    )
                                    .child(
                                        div()
                                            .id(if idx == 0 {
                                                SharedString::from("bot-queue-cancel-btn")
                                            } else {
                                                SharedString::from(format!(
                                                    "bot-queue-cancel-btn-{idx}"
                                                ))
                                            })
                                            .w(px(24.0))
                                            .h(px(24.0))
                                            .rounded(px(6.0))
                                            .hover(move |s| s.bg(danger_soft_hover))
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.bot_fusion_queue_cancel(
                                                        cancel_id.clone(),
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child(openbot_stage_icon(
                                                OpenBotStageIcon::Close,
                                                12.0,
                                                ob.text_muted(),
                                            )),
                                    ),
                            );

                        row_card = row_card.child(main_row);

                        if is_expanded {
                            let detail_panel = div()
                                .id(("bot-queue-row-detail", idx))
                                .w_full()
                                .border_t_1()
                                .border_color(divider_col)
                                .px(px(10.0))
                                .py(px(8.0))
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .when_some(presented.source_title.clone(), |panel, src| {
                                    panel.child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .text_size(px(11.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(ob.text_muted())
                                                    .child(src),
                                            ),
                                    )
                                })
                                .child(
                                    div()
                                        .id(("bot-queue-detail-scroll", idx))
                                        .w_full()
                                        .max_h(px(128.0))
                                        .overflow_y_scroll()
                                        .text_size(px(12.0))
                                        .line_height(px(18.0))
                                        .text_color(ob.text_secondary())
                                        .child(presented.detail_body.clone()),
                                )
                                .when_some(presented.detail_input.clone(), |panel, inp| {
                                    panel.child(
                                        div()
                                            .w_full()
                                            .px(px(8.0))
                                            .py(px(5.0))
                                            .rounded(px(6.0))
                                            .bg(tucked_bg)
                                            .border_1()
                                            .border_color(divider_col)
                                            .text_size(px(11.0))
                                            .line_height(px(16.0))
                                            .text_color(ob.text_muted())
                                            .child(format!(
                                                "{}: {}",
                                                tr_str(lang, "输入", "Input"),
                                                collapse_single_line(&inp)
                                            )),
                                    )
                                })
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_end()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .id(("bot-queue-detail-copy", idx))
                                                .px(px(8.0))
                                                .py(px(3.0))
                                                .rounded(px(6.0))
                                                .bg(tucked_bg)
                                                .border_1()
                                                .border_color(divider_col)
                                                .hover(move |s| s.bg(row_hover))
                                                .cursor_pointer()
                                                .text_size(px(11.0))
                                                .text_color(ob.text_secondary())
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        cx.write_to_clipboard(
                                                            gpui::ClipboardItem::new_string(
                                                                copy_raw.clone(),
                                                            ),
                                                        );
                                                        this.enqueue_localized_toast(
                                                            "已复制队列内容",
                                                            "Copied queued prompt",
                                                            1500,
                                                            cx,
                                                        );
                                                    }),
                                                )
                                                .child(tr_str(lang, "复制", "Copy")),
                                        )
                                        .child(
                                            div()
                                                .id(("bot-queue-detail-edit", idx))
                                                .px(px(8.0))
                                                .py(px(3.0))
                                                .rounded(px(6.0))
                                                .bg(tucked_bg)
                                                .border_1()
                                                .border_color(divider_col)
                                                .hover(move |s| s.bg(row_hover))
                                                .cursor_pointer()
                                                .text_size(px(11.0))
                                                .text_color(ob.text_secondary())
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.bot_fusion_queue_cancel(
                                                            edit_id_detail.clone(),
                                                            cx,
                                                        );
                                                        this.composer.update(cx, |c, ccx| {
                                                            c.set_text(edit_txt_detail.clone());
                                                            c.is_input_focused = true;
                                                            ccx.notify();
                                                        });
                                                    }),
                                                )
                                                .child(tr_str(lang, "编辑", "Edit")),
                                        )
                                        .child(
                                            div()
                                                .id(("bot-queue-detail-run", idx))
                                                .px(px(8.0))
                                                .py(px(3.0))
                                                .rounded(px(6.0))
                                                .bg(accent_soft_bg)
                                                .hover(move |s| s.bg(accent_soft_hover))
                                                .cursor_pointer()
                                                .text_size(px(11.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(ob.accent())
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.bot_fusion_queue_steer(
                                                            steer_id_detail.clone(),
                                                            cx,
                                                        );
                                                    }),
                                                )
                                                .child(if is_bot_busy {
                                                    tr_str(lang, "插队引导", "Steer")
                                                } else {
                                                    tr_str(lang, "立即运行", "Run now")
                                                }),
                                        )
                                        .child(
                                            div()
                                                .id(("bot-queue-detail-remove", idx))
                                                .px(px(8.0))
                                                .py(px(3.0))
                                                .rounded(px(6.0))
                                                .hover(move |s| s.bg(danger_soft_hover))
                                                .cursor_pointer()
                                                .text_size(px(11.0))
                                                .text_color(ob.danger())
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.bot_fusion_queue_cancel(
                                                            cancel_id_detail.clone(),
                                                            cx,
                                                        );
                                                    }),
                                                )
                                                .child(tr_str(lang, "移除", "Remove")),
                                        ),
                                );
                            row_card = row_card.child(detail_panel);
                        }

                        rows_scroll = rows_scroll.child(row_card);
                    }
                    q_col = q_col.child(rows_scroll);
                }
                sections.push(q_col.into_any_element());
            }

            // 4. AwaitingReplies (`Subtasks` tucked drawer)
            if let Some(subtasks_el) = render_tucked_awaiting_replies_section(
                &self.bot_fusion.awaiting_replies,
                self.bot_fusion.subtasks_collapsed,
                &pal,
                lang,
                cx,
                |this, cx| {
                    this.bot_fusion.subtasks_collapsed = !this.bot_fusion.subtasks_collapsed;
                    cx.notify();
                },
                |this, agent_id, cx| {
                    for entry in &mut this.bot_fusion.awaiting_replies {
                        if entry.agent_id == agent_id {
                            entry.state = AwaitingReplyState::Stopped;
                        }
                    }
                    cx.notify();
                },
                |this, _agent_id, cx| {
                    this.open_unified_side_panel_pane(SidePanelPaneKind::Subagent, cx);
                },
                |this, cx| {
                    this.bot_fusion.awaiting_replies.clear();
                    cx.notify();
                },
            ) {
                sections.push(subtasks_el);
            }

            // 5. ChannelStoppedTasks (`Continue` / `Resume all` / `Cancel`)
            if let Some(stopped_el) = render_tucked_stopped_tasks_section(
                &self.bot_fusion.stopped_tasks,
                &pal,
                lang,
                cx,
                |this, task_id, cx| {
                    if this.bot_fusion.stopped_tasks.begin_resume(&task_id) {
                        this.resume_stopped_group_task(&task_id, None, cx);
                        this.bot_fusion.stopped_tasks.finish_resume(&task_id);
                        cx.notify();
                    }
                },
                |this, cx| {
                    let ids: Vec<String> = this
                        .bot_fusion
                        .stopped_tasks
                        .items
                        .iter()
                        .map(|t| t.task_id.clone())
                        .collect();
                    let mut resumed_any = false;
                    for tid in ids {
                        if this.bot_fusion.stopped_tasks.begin_resume(&tid) {
                            this.resume_stopped_group_task(&tid, None, cx);
                            this.bot_fusion.stopped_tasks.finish_resume(&tid);
                            resumed_any = true;
                        }
                    }
                    if resumed_any {
                        cx.notify();
                    }
                },
                |this, task_id, cx| {
                    this.bot_fusion.stopped_tasks.finish_resume(&task_id);
                    this.cancel_stopped_group_task(&task_id, cx);
                    cx.notify();
                },
            ) {
                sections.push(stopped_el);
            }

            // 5b. OpenBot ConversationBrowserTabNotice (unseen browser tabs when Browser pane & FullView are closed,
            //     and suppressed whenever an active BrowserTakeoverCard is already pending — matching OpenBot `browser-store.ts`).
            let browser_side_pane_visible = self.is_unified_side_panel_open()
                && (self.bot_fusion.side_panel.active_top_tab == Some(SidePanelPaneKind::Browser)
                    || self.bot_fusion.side_panel.split_bottom_pane
                        == Some(SidePanelPaneKind::Browser));
            let has_pending_takeover = self.stage.read(cx).has_pending_browser_takeover();
            if self.active_panel != ActiveWorkspacePanel::Browser
                && !browser_side_pane_visible
                && !has_pending_takeover
            {
                if let Some(ref bw) = self.browser_workspace {
                    let stage_actor = {
                        let st = self.stage.read(cx);
                        st.active_fabushi_bot
                            .as_ref()
                            .map(|b| b.display_name.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .or_else(|| {
                                (st.is_bot_chat && !st.chat_title.trim().is_empty())
                                    .then(|| st.chat_title.trim().to_string())
                            })
                    };
                    let unseen_info = {
                        let r = bw.read(cx);
                        let unseen = r.session.unseen_tabs();
                        unseen.last().map(|newest| {
                            let actor = stage_actor
                                .clone()
                                .or_else(|| {
                                    let n = r.dock.active_agent.name.trim();
                                    (!n.is_empty()).then(|| n.to_string())
                                })
                                .unwrap_or_else(|| {
                                    if is_zh { "助手" } else { "Assistant" }.to_string()
                                });
                            (
                                newest.id.clone(),
                                newest.url.clone(),
                                newest.preview_title(is_zh),
                                unseen.len(),
                                actor,
                            )
                        })
                    };
                    if let Some((newest_id, newest_url, newest_title, unseen_count, agent_name)) =
                        unseen_info
                    {
                        // Exact OpenBot i18n copy (`packages/i18n/src/messages/{zh,en}/composer.ts`)
                        let notice_text = if unseen_count == 1 {
                            if is_zh {
                                format!("{agent_name} 在浏览器中打开了 {newest_title}。")
                            } else {
                                format!("{agent_name} opened {newest_title} in the browser.")
                            }
                        } else if is_zh {
                            format!("{agent_name} 在浏览器中打开了 {unseen_count} 个页面。")
                        } else {
                            format!("{agent_name} opened {unseen_count} pages in the browser.")
                        };
                        let open_tid = newest_id.clone();
                        let open_url = newest_url.clone();
                        sections.push(
                            div()
                                .id("composer-stack-browser-unseen-notice")
                                .h(px(32.0))
                                .px(px(13.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(crate::views::browser::openbot_browser_icon(
                                            crate::views::browser::OpenBotBrowserIcon::Globe2,
                                            13.0,
                                            ob.text_muted(),
                                        ))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .text_size(px(12.0))
                                                .text_color(ob.text_primary())
                                                .child(notice_text),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(4.0))
                                        .child(
                                            div()
                                                .id("browser-unseen-open-btn")
                                                .px(px(8.0))
                                                .py(px(2.0))
                                                .rounded(px(5.0))
                                                .bg(ob.bg_control_hover())
                                                .hover(move |s| s.bg(hover_bg))
                                                .cursor_pointer()
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(ob.text_primary())
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        if let Some(ref bw) = this.browser_workspace
                                                        {
                                                            bw.update(cx, |w, _| {
                                                                w.session.mark_all_tabs_noticed();
                                                            });
                                                        }
                                                        let url_opt = (!open_url.trim().is_empty())
                                                            .then_some(open_url.as_str());
                                                        this.open_browser_live_preview_in_side_panel(
                                                            Some(&open_tid),
                                                            url_opt,
                                                            cx,
                                                        );
                                                    }),
                                                )
                                                .child(if is_zh { "打开页面" } else { "Open page" }),
                                        )
                                        .child(
                                            div()
                                                .id("browser-unseen-hide-btn")
                                                .px(px(7.0))
                                                .py(px(2.0))
                                                .rounded(px(5.0))
                                                .hover(move |s| s.bg(hover_bg))
                                                .cursor_pointer()
                                                .text_size(px(11.5))
                                                .text_color(ob.text_muted())
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        if let Some(ref bw) = this.browser_workspace
                                                        {
                                                            bw.update(cx, |w, wcx| {
                                                                w.session.mark_all_tabs_noticed();
                                                                wcx.notify();
                                                            });
                                                        }
                                                        cx.notify();
                                                    }),
                                                )
                                                .child(if is_zh { "隐藏" } else { "Hide" }),
                                        ),
                                )
                                .into_any_element(),
                        );
                    }
                }
            }

            // 6. BrowserLiveNotice (active browser control banner)
            if let Some((ref label, paused)) = self.bot_fusion.browser_live_notice.clone() {
                sections.push(
                    div()
                        .id("composer-stack-browser-live")
                        .h(px(32.0))
                        .px(px(13.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(if paused {
                                    ob.warning()
                                } else {
                                    ob.success()
                                }))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(12.0))
                                        .text_color(ob.text_primary())
                                        .child(label.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .id("browser-live-pause-btn")
                                        .px(px(7.0))
                                        .py(px(2.0))
                                        .rounded(px(5.0))
                                        .hover(move |s| s.bg(hover_bg))
                                        .cursor_pointer()
                                        .text_size(px(11.0))
                                        .text_color(ob.text_muted())
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                if let Some((_, ref mut p)) =
                                                    this.bot_fusion.browser_live_notice
                                                {
                                                    *p = !*p;
                                                }
                                                cx.notify();
                                            }),
                                        )
                                        .child(if paused {
                                            tr_str(lang, "继续", "Resume")
                                        } else {
                                            tr_str(lang, "暂停", "Pause")
                                        }),
                                )
                                .child(
                                    div()
                                        .id("browser-live-stop-btn")
                                        .px(px(7.0))
                                        .py(px(2.0))
                                        .rounded(px(5.0))
                                        .hover(move |s| s.bg(hover_bg))
                                        .cursor_pointer()
                                        .text_size(px(11.0))
                                        .text_color(ob.danger())
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.bot_fusion.browser_live_notice = None;
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "停止", "Stop")),
                                ),
                        )
                        .into_any_element(),
                );
            }

            // 7. CompactingStatus + ContextUsageMeter (`>= 70%`)
            let high_ctx = self.bot_fusion.context_usage_ratio.filter(|&r| r >= 0.70);
            if self.bot_fusion.compacting_status.is_some() || high_ctx.is_some() {
                let status_txt = self
                    .bot_fusion
                    .compacting_status
                    .clone()
                    .unwrap_or_else(|| {
                        let pct = (high_ctx.unwrap_or(0.7) * 100.0).round() as u32;
                        if is_zh {
                            format!("上下文已使用 {pct}% · 接近上限")
                        } else {
                            format!("Context {pct}% full")
                        }
                    });
                sections.push(
                    div()
                        .id("composer-stack-context-meter")
                        .h(px(28.0))
                        .px(px(13.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(if high_ctx.is_some_and(|r| r >= 0.90) {
                                    ob.danger()
                                } else {
                                    ob.warning()
                                })
                                .child(status_txt),
                        )
                        .into_any_element(),
                );
            }

            let queue_texts: Vec<String> =
                snap.queue_items.iter().map(|q| q.text.clone()).collect();
            let awaiting_names: Vec<String> = self
                .bot_fusion
                .awaiting_replies
                .iter()
                .map(|a| a.agent_name.clone())
                .collect();
            let awaiting_all_settled = !self.bot_fusion.awaiting_replies.is_empty()
                && self.bot_fusion.awaiting_replies.iter().all(|a| {
                    matches!(
                        a.state,
                        AwaitingReplyState::Replied
                            | AwaitingReplyState::Stopped
                            | AwaitingReplyState::Failed
                    )
                });
            let stopped_ids: Vec<String> = self
                .bot_fusion
                .stopped_tasks
                .items
                .iter()
                .map(|s| s.task_id.clone())
                .collect();
            let stack_layout =
                crate::views::openbot::queue_and_voice::compute_composer_stack_layout(
                    &crate::views::openbot::queue_and_voice::ComposerStackInput {
                        queue_items: &queue_texts,
                        queue_can_steer: !snap.queue_paused,
                        reply_sender: None,
                        awaiting_tasks: &awaiting_names,
                        awaiting_all_settled,
                        stopped_tasks: &stopped_ids,
                        open_waits_count: self.bot_fusion.open_waits_count,
                        notice: self.bot_fusion.composer_notice.as_ref(),
                    },
                );
            if let Some(ref notice) = self.bot_fusion.composer_notice {
                let copyable = stack_layout.notice_has_copy_details || notice.has_copy_details();
                let dismissible = notice.dismissible;
                let copy_text = notice
                    .reference
                    .clone()
                    .unwrap_or_else(|| notice.body.clone());
                let notice_msg = collapse_single_line(
                    &notice
                        .title
                        .clone()
                        .filter(|t| !t.trim().is_empty())
                        .unwrap_or_else(|| notice.body.clone()),
                );
                sections.push(
                    div()
                        .id("composer-stack-notice-bar")
                        .min_h(px(28.0))
                        .px(px(13.0))
                        .py(px(4.0))
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(12.0))
                                .text_color(ob.warning())
                                .child(notice_msg),
                        )
                        .when(copyable, |row| {
                            row.child(
                                div()
                                    .id("composer-stack-notice-copy")
                                    .cursor_pointer()
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .rounded(px(6.0))
                                    .bg(ob.bg_control())
                                    .text_size(px(11.0))
                                    .text_color(ob.text_secondary())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                                copy_text.clone(),
                                            ));
                                            this.show_toast(
                                                tr_str(
                                                    this.active_lang_id(),
                                                    "已复制详情",
                                                    "Copied details",
                                                )
                                                .to_string(),
                                                1600,
                                                cx,
                                            );
                                        }),
                                    )
                                    .child(tr_str(&lang, "复制详情", "Copy details")),
                            )
                        })
                        .when(dismissible, |row| {
                            row.child(
                                div()
                                    .id("composer-stack-notice-dismiss")
                                    .cursor_pointer()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(6.0))
                                    .bg(ob.bg_control())
                                    .text_size(px(11.5))
                                    .text_color(ob.text_secondary())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.bot_fusion.composer_notice = None;
                                            cx.notify();
                                        }),
                                    )
                                    .child("×"),
                            )
                        })
                        .into_any_element(),
                );
            }
            if stack_layout.open_waits_count > 0 {
                let wait_count = stack_layout.open_waits_count;
                sections.push(
                    div()
                        .id("composer-stack-open-waits")
                        .h(px(28.0))
                        .px(px(13.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(div().text_size(px(11.5)).text_color(ob.text_muted()).child(
                            if lang.starts_with("zh") {
                                format!("等待确认 ({wait_count})")
                            } else {
                                format!("Open waits ({wait_count})")
                            },
                        ))
                        .into_any_element(),
                );
            }
            let bg_tasks_widget =
                self.render_background_tasks_composer_widget(&ob, is_dark, is_zh, cx);
            if sections.is_empty() && !stack_layout.visible && bg_tasks_widget.is_none() {
                return None;
            }

            let tucked_opt: Option<AnyElement> = if !sections.is_empty() || stack_layout.visible {
                let mut tucked = div()
                    .id("bot-fusion-composer-strip")
                    .w_full()
                    .rounded(px(12.0))
                    .bg(tucked_bg)
                    .border_1()
                    .border_color(tucked_border)
                    .shadow_sm()
                    .overflow_hidden()
                    .flex()
                    .flex_col();

                for (i, sec) in sections.into_iter().enumerate() {
                    if i > 0 {
                        tucked = tucked.child(div().w_full().h(px(1.0)).bg(divider_col));
                    }
                    tucked = tucked.child(sec);
                }
                Some(tucked.into_any_element())
            } else {
                None
            };

            let strip_mb = if tucked_opt.is_some() { 6.0 } else { 2.0 };

            return Some(
                div()
                    .w_full()
                    .bg(ob.bg_canvas())
                    .px(px(16.0))
                    .pt(px(2.0))
                    .mb(px(strip_mb))
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .w_full()
                            .max_w(px(760.0))
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .when_some(bg_tasks_widget, |col, widget| col.child(widget))
                            .when_some(tucked_opt, |col, tucked| col.child(tucked)),
                    )
                    .into_any_element(),
            );
        }

        // Classic (non-OpenBot) fallback preserves original quick bar when a Fabushi bot is active
        let ob = pal.openbot_palette();
        let is_dark = pal.mode.is_dark();
        let bg_tasks_widget = self.render_background_tasks_composer_widget(&ob, is_dark, is_zh, cx);
        let Some(fab) = fab else {
            return bg_tasks_widget.map(|widget| {
                div()
                    .id("bot-fusion-composer-strip")
                    .w_full()
                    .bg(rgb(pal.composer_bg))
                    .px(px(16.0))
                    .pt(px(4.0))
                    .pb(px(2.0))
                    .flex()
                    .justify_center()
                    .child(div().w_full().max_w(px(760.0)).child(widget))
                    .into_any_element()
            });
        };
        let mut stack = div()
            .id("bot-fusion-composer-strip")
            .w_full()
            .bg(rgb(pal.composer_bg))
            .px(px(16.0))
            .pt(px(6.0))
            .pb(px(2.0))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(6.0));
        if let Some(widget) = bg_tasks_widget {
            stack = stack.child(div().w_full().max_w(px(760.0)).child(widget));
        }
        let bot_label = if fab.display_name.trim().is_empty() {
            fab.agent_id
        } else {
            fab.display_name
        };
        stack = stack.child(
            div()
                .id("bot-native-quick-bar")
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(pal.text_secondary))
                        .child(format!("{bot_label} · $")),
                ),
        );
        Some(stack.into_any_element())
    }

    /// Renders the 380px inline right-side Bot Companion SidePanel beside `ConversationStage`.
    pub fn render_bot_companion_sidepanel(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id();
        let snap = self.bot_fusion.snapshot.clone();
        let active_tab = match self.bot_fusion.companion_tab {
            BotCompanionTab::Workflow => BotCompanionTab::Knowledge,
            other => other,
        };

        let tab_btn = |id: &'static str,
                       label: &'static str,
                       tab: BotCompanionTab,
                       cx: &mut Context<Self>| {
            let selected = active_tab == tab;
            div()
                .id(id)
                .flex_1()
                .cursor_pointer()
                .py(px(5.0))
                .rounded(px(7.0))
                .bg(if selected {
                    rgb(pal.card_bg).into()
                } else {
                    Rgba::default()
                })
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.5))
                .font_weight(if selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(rgb(if selected {
                    pal.text_primary
                } else {
                    pal.text_secondary
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.bot_fusion.companion_tab = tab;
                        this.refresh_active_bot_fusion_snapshot(cx);
                        cx.notify();
                    }),
                )
                .child(label)
        };

        let header = div()
            .w_full()
            .px(px(14.0))
            .py(px(12.0))
            .border_b_1()
            .border_color(pal.separator_rgba())
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .child(tg_icon(IconName::BotRobot, 15.0, pal.accent))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.text_primary))
                            .truncate()
                            .child(format!(
                                "{} · {}",
                                snap.bot_display_name,
                                tr_str(lang, "伴生工作台", "Workbench")
                            )),
                    ),
            )
            .child(
                div()
                    .id("bot-companion-close-btn")
                    .cursor_pointer()
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(6.0))
                    .hover(|s| s.bg(rgb(pal.menu_hover_bg)))
                    .text_size(px(13.0))
                    .text_color(rgb(pal.text_secondary))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.bot_fusion.companion_open = false;
                            this.refresh_active_bot_fusion_snapshot(cx);
                            cx.notify();
                        }),
                    )
                    .child("×"),
            );

        let tabs_bar = div()
            .mx(px(12.0))
            .mt(px(10.0))
            .p(px(3.0))
            .rounded(px(9.0))
            .bg(rgb(pal.input_bg))
            .flex()
            .items_center()
            .gap(px(2.0))
            .child(tab_btn(
                "bot-comp-tab-knowledge",
                tr_str(lang, "记忆与技能", "Knowledge"),
                BotCompanionTab::Knowledge,
                cx,
            ))
            .child(tab_btn(
                "bot-comp-tab-activity",
                tr_str(lang, "队列与活动", "Activity"),
                BotCompanionTab::Activity,
                cx,
            ));

        let body: AnyElement = match active_tab {
            BotCompanionTab::Workflow | BotCompanionTab::Knowledge => {
                let mut col = div().flex().flex_col().gap(px(12.0));
                col = col.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(pal.text_primary))
                                .child(format!(
                                    "{} ({})",
                                    tr_str(lang, "专属记忆", "Memories"),
                                    snap.memories.len()
                                )),
                        )
                        .child(
                            div()
                                .id("bot-comp-mem-tidy")
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded_full()
                                .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14))
                                .text_size(px(10.5))
                                .text_color(rgb(pal.accent))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.bot_fusion_tidy_memories(cx);
                                    }),
                                )
                                .child(tr_str(lang, "整理去重", "Tidy")),
                        ),
                );
                if snap.memories.is_empty() {
                    col = col.child(
                        div()
                            .p(px(10.0))
                            .rounded(px(8.0))
                            .bg(rgb(pal.input_bg))
                            .text_size(px(11.0))
                            .text_color(rgb(pal.text_secondary))
                            .child(tr_str(
                                lang,
                                "在右侧「Bot 资料 → 智能体配置」可直接添加长期记忆。",
                                "Add long-term memories in Bot Inspector → Agent Config.",
                            )),
                    );
                } else {
                    for (idx, m) in snap.memories.iter().enumerate() {
                        let mid = m.id.clone();
                        col = col.child(
                            div()
                                .id(SharedString::from(format!("bot-comp-mem-{idx}")))
                                .px(px(9.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .bg(rgb(pal.input_bg))
                                .border_1()
                                .border_color(pal.separator_rgba())
                                .flex()
                                .items_start()
                                .justify_between()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .text_size(px(11.5))
                                        .text_color(rgb(pal.text_primary))
                                        .child(m.content.clone()),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!("bot-comp-mem-del-{idx}")))
                                        .cursor_pointer()
                                        .text_size(px(11.0))
                                        .text_color(rgb(pal.text_secondary))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.bot_fusion_delete_memory(mid.clone(), cx);
                                            }),
                                        )
                                        .child("×"),
                                ),
                        );
                    }
                }

                col = col.child(
                    div()
                        .mt(px(4.0))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(pal.text_primary))
                        .child(format!(
                            "{} ({}) · {} ({})",
                            tr_str(lang, "已装技能", "Skills"),
                            snap.skills.len(),
                            tr_str(lang, "定时任务", "Routines"),
                            snap.routines.len()
                        )),
                );
                for (idx, sk) in snap.skills.iter().enumerate() {
                    let sid = sk.skill_id.clone();
                    let next_en = !sk.enabled;
                    col = col.child(
                        div()
                            .id(SharedString::from(format!("bot-comp-skill-{idx}")))
                            .px(px(9.0))
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .bg(rgb(pal.input_bg))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(rgb(pal.text_primary))
                                    .child(format!("${} · {}", sk.slug, sk.name)),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("bot-comp-skill-tgl-{idx}")))
                                    .cursor_pointer()
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .rounded_full()
                                    .bg(if sk.enabled {
                                        TdesktopThemePalette::rgba_with_alpha(pal.success, 0.16)
                                    } else {
                                        rgb(pal.card_bg).into()
                                    })
                                    .text_size(px(10.0))
                                    .text_color(rgb(if sk.enabled {
                                        pal.success
                                    } else {
                                        pal.text_secondary
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.bot_fusion_toggle_skill(sid.clone(), next_en, cx);
                                        }),
                                    )
                                    .child(if sk.enabled { "ON" } else { "OFF" }),
                            ),
                    );
                }
                col.into_any_element()
            }
            BotCompanionTab::Activity => {
                let is_zh = lang.starts_with("zh");
                let mut col = div().flex().flex_col().gap(px(10.0));
                col = col.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(pal.text_primary))
                                .child(format!(
                                    "{} ({})",
                                    tr_str(lang, "排队消息 & 转向", "Queue & Steer"),
                                    snap.queue_items.len()
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .id("bot-comp-queue-pause")
                                        .cursor_pointer()
                                        .px(px(8.0))
                                        .py(px(3.0))
                                        .rounded_full()
                                        .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14))
                                        .text_size(px(10.5))
                                        .text_color(rgb(pal.accent))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.bot_fusion_queue_toggle_pause(cx);
                                            }),
                                        )
                                        .child(if snap.queue_paused {
                                            tr_str(lang, "恢复队列", "Resume")
                                        } else {
                                            tr_str(lang, "暂停队列", "Pause")
                                        }),
                                )
                                .when(snap.queue_items.len() > 1, |row| {
                                    row.child(
                                        div()
                                            .id("bot-comp-queue-clear")
                                            .cursor_pointer()
                                            .px(px(7.0))
                                            .py(px(3.0))
                                            .rounded_full()
                                            .bg(rgb(pal.input_bg))
                                            .text_size(px(10.5))
                                            .text_color(rgb(pal.text_secondary))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    this.bot_fusion_queue_clear_all(cx);
                                                }),
                                            )
                                            .child(tr_str(lang, "清空", "Clear")),
                                    )
                                }),
                        ),
                );
                if snap.queue_items.is_empty() {
                    col = col.child(
                        div()
                            .p(px(10.0))
                            .rounded(px(8.0))
                            .bg(rgb(pal.input_bg))
                            .text_size(px(11.0))
                            .text_color(rgb(pal.text_secondary))
                            .child(tr_str(
                                lang,
                                "输入 `$queue 内容` 或在输入框输入后点「队列」可将消息排队。",
                                "Type `$queue text` or click Queue with draft text to enqueue.",
                            )),
                    );
                } else {
                    for (idx, q) in snap.queue_items.iter().enumerate() {
                        let sid = q.delivery_id.clone();
                        let cid = q.delivery_id.clone();
                        let presented = present_bot_fusion_queue_item(q, is_zh);
                        col = col.child(
                            div()
                                .id(SharedString::from(format!("bot-comp-q-{idx}")))
                                .w_full()
                                .px(px(9.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .bg(rgb(pal.input_bg))
                                .overflow_hidden()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .overflow_hidden()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .child(
                                            div()
                                                .w_full()
                                                .overflow_hidden()
                                                .flex()
                                                .items_center()
                                                .gap(px(5.0))
                                                .when_some(presented.badge_label.clone(), |r, lbl| {
                                                    r.child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .px(px(5.0))
                                                            .py(px(1.0))
                                                            .rounded(px(4.0))
                                                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                                                pal.accent, 0.14,
                                                            ))
                                                            .text_size(px(9.5))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(rgb(pal.accent))
                                                            .child(lbl),
                                                    )
                                                })
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w(px(0.0))
                                                        .overflow_hidden()
                                                        .whitespace_nowrap()
                                                        .text_ellipsis()
                                                        .text_size(px(11.5))
                                                        .text_color(rgb(pal.text_primary))
                                                        .child(presented.primary_line),
                                                ),
                                        )
                                        .when_some(presented.subtitle_line, |c, sub| {
                                            c.child(
                                                div()
                                                    .w_full()
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .text_size(px(10.5))
                                                    .text_color(rgb(pal.text_secondary))
                                                    .child(sub),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(4.0))
                                        .child(
                                            div()
                                                .id(SharedString::from(format!("bot-comp-q-steer-{idx}")))
                                                .cursor_pointer()
                                                .px(px(6.0))
                                                .py(px(2.0))
                                                .rounded(px(5.0))
                                                .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14))
                                                .text_size(px(10.0))
                                                .text_color(rgb(pal.accent))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        this.bot_fusion_queue_steer(sid.clone(), cx);
                                                    }),
                                                )
                                                .child("⚡"),
                                        )
                                        .child(
                                            div()
                                                .id(SharedString::from(format!("bot-comp-q-cancel-{idx}")))
                                                .cursor_pointer()
                                                .text_size(px(11.0))
                                                .text_color(rgb(pal.text_secondary))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        this.bot_fusion_queue_cancel(cid.clone(), cx);
                                                    }),
                                                )
                                                .child("×"),
                                        ),
                                ),
                        );
                    }
                }

                col = col.child(self.render_companion_activity_topics_widget(
                    &snap.activity_topics,
                    &pal,
                    lang,
                    "bot-comp-act",
                    cx,
                ));
                col.into_any_element()
            }
        };

        let panel_bg = if pal.is_apple_style() {
            pal.stage_bg
        } else {
            pal.dialogs_bg
        };

        div()
            .id("app-shell-bot-companion-slot")
            .w(px(380.0))
            .flex_shrink_0()
            .h_full()
            .bg(rgb(panel_bg))
            .border_l_1()
            .border_color(pal.separator_rgba())
            .flex()
            .flex_col()
            .child(header)
            .child(tabs_bar)
            .child(
                div()
                    .id("bot-companion-scroll-body")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .p(px(12.0))
                    .child(body),
            )
            .into_any_element()
    }

    /// Renders the unified two-level Activity interface (Topic Summary List -> Click-through
    /// Chronological Step Timeline) for Companion `Activity` tab and Right SidePanel `Subagent` pane.
    fn render_companion_activity_topics_widget(
        &self,
        topics: &[BotFusionActivityTopic],
        pal: &TdesktopThemePalette,
        lang: &str,
        id_prefix: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use crate::views::drawer::bot_activity_view::{
            format_topic_day_bucket, render_activity_chronological_timeline,
            render_activity_topic_icon, render_filter_bars_icon, render_topic_status_summary_line,
            status_tone_color,
        };
        use fabushi_ui_specs::contracts::activity::{
            ActivityFilterKind, ActivityStatusTone, classify_activity_topic_status,
        };

        let ob = pal.openbot_palette();
        let is_dark = pal.mode.is_dark();
        let is_zh = lang.starts_with("zh");
        let panel_bg: Rgba = if is_dark {
            rgb(0x1C1C1E).into()
        } else {
            rgb(0xFFFFFF).into()
        };
        let surface_bg: Rgba = if is_dark {
            rgb(0x252528).into()
        } else {
            rgb(0xF4F4F6).into()
        };
        let surface_hover: Rgba = if is_dark {
            rgb(0x2E2E32).into()
        } else {
            rgb(0xEAEAEF).into()
        };
        let pill_active: Rgba = if is_dark {
            rgb(0x36363B).into()
        } else {
            rgb(0xFFFFFF).into()
        };
        let hairline: Rgba = if is_dark {
            Rgba {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 0.08,
            }
        } else {
            Rgba {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.07,
            }
        };

        // Level 2: Selected Topic Detail Chronological Timeline (matches Image 2)
        if let Some(selected_id) = self
            .bot_fusion
            .selected_companion_activity_topic_id
            .as_deref()
        {
            if let Some(topic) = topics.iter().find(|t| t.topic_id == selected_id) {
                let (tone, status_label) = classify_activity_topic_status(
                    &topic.status,
                    is_zh,
                    topic.steps.len() >= 2,
                );
                let status_fg = status_tone_color(tone, &ob);
                let follow_title = topic.title.clone();
                let follow_summary = topic.summary.clone();
                let delete_tid = topic.topic_id.clone();
                let delete_eids: Vec<String> = topic
                    .steps
                    .iter()
                    .map(|s| s.event_id.clone())
                    .filter(|id| !id.trim().is_empty())
                    .collect();
                let fallback_steps: Vec<BotFusionStepItem>;
                let timeline_steps: &[BotFusionStepItem] = if topic.steps.is_empty() {
                    fallback_steps = vec![BotFusionStepItem {
                        event_id: String::new(),
                        label: if is_zh {
                            "任务已发起".to_string()
                        } else {
                            "Task initiated".to_string()
                        },
                        status: topic.status.clone(),
                        detail: topic.summary.clone(),
                        kind: topic.kind.clone(),
                        created_at_ms: topic.created_at_ms,
                    }];
                    &fallback_steps
                } else {
                    &topic.steps
                };

                return div()
                    .id(SharedString::from(format!("{id_prefix}-detail-root")))
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .id(SharedString::from(format!("{id_prefix}-detail-back")))
                                    .cursor_pointer()
                                    .w(px(28.0))
                                    .h(px(28.0))
                                    .rounded_full()
                                    .bg(surface_bg)
                                    .hover(move |s| s.bg(surface_hover))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.bot_fusion.selected_companion_activity_topic_id =
                                                None;
                                            cx.notify();
                                        }),
                                    )
                                    .child(tg_icon_rgba(
                                        IconName::BackArrow,
                                        13.0,
                                        ob.text_primary(),
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "{id_prefix}-detail-reply"
                                            )))
                                            .cursor_pointer()
                                            .w(px(28.0))
                                            .h(px(28.0))
                                            .rounded_full()
                                            .hover(move |s| s.bg(surface_hover))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.execute_openbot_inspector_action(
                                                        OpenBotInspectorAction::FollowUpActivityTopic {
                                                            title: follow_title.clone(),
                                                            summary: follow_summary.clone(),
                                                        },
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child(openbot_stage_icon(
                                                OpenBotStageIcon::Reply,
                                                14.0,
                                                ob.text_secondary(),
                                            )),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "{id_prefix}-detail-del"
                                            )))
                                            .cursor_pointer()
                                            .w(px(28.0))
                                            .h(px(28.0))
                                            .rounded_full()
                                            .hover(move |s| s.bg(surface_hover))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.execute_openbot_inspector_action(
                                                        OpenBotInspectorAction::DeleteActivityTopic {
                                                            topic_id: delete_tid.clone(),
                                                            event_ids: delete_eids.clone(),
                                                        },
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child(openbot_stage_icon(
                                                OpenBotStageIcon::Trash,
                                                13.5,
                                                ob.text_muted(),
                                            )),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(render_activity_topic_icon(
                                topic, 40.0, is_dark, &ob, panel_bg,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_size(px(14.5))
                                    .line_height(px(20.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.text_primary())
                                    .child(topic.title.clone()),
                            ),
                    )
                    .when(!topic.summary.trim().is_empty(), |col| {
                        col.child(
                            div()
                                .w_full()
                                .text_size(px(12.0))
                                .line_height(px(18.0))
                                .text_color(ob.text_secondary())
                                .child(topic.summary.clone()),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .px(px(7.5))
                                    .py(px(2.0))
                                    .rounded_full()
                                    .bg(if tone == ActivityStatusTone::Completed {
                                        surface_bg
                                    } else {
                                        Rgba {
                                            r: status_fg.r,
                                            g: status_fg.g,
                                            b: status_fg.b,
                                            a: 0.14,
                                        }
                                    })
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(status_fg)
                                    .child(status_label),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(ob.text_dim())
                                    .child(if is_zh {
                                        format!("共 {} 步", timeline_steps.len())
                                    } else {
                                        format!("{} steps", timeline_steps.len())
                                    }),
                            ),
                    )
                    .child(div().w_full().h(px(1.0)).bg(hairline))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .child(tr_str(lang, "进度", "Progress")),
                    )
                    .child(render_activity_chronological_timeline(
                        timeline_steps,
                        is_dark,
                        is_zh,
                        &ob,
                        id_prefix,
                    ))
                    .into_any_element();
            }
        }

        // Level 1: Summarized Topic List (matches Image 1)
        let active_filter = self.bot_fusion.companion_activity_filter;
        let filter_open = self.bot_fusion.companion_activity_filter_open;
        let filtered: Vec<&BotFusionActivityTopic> = topics
            .iter()
            .filter(|t| active_filter.matches_status(&t.status))
            .collect();

        let mut col = div()
            .id(SharedString::from(format!("{id_prefix}-list-root")))
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(5.0))
            .child(
                div()
                    .w_full()
                    .mt(px(4.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.text_primary())
                                    .child(tr_str(lang, "活动", "Activity")),
                            )
                            .when(active_filter != ActivityFilterKind::All, |r| {
                                r.child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(1.5))
                                        .rounded_full()
                                        .bg(pill_active)
                                        .border_1()
                                        .border_color(hairline)
                                        .text_size(px(10.0))
                                        .text_color(ob.text_secondary())
                                        .child(active_filter.label(is_zh)),
                                )
                            }),
                    )
                    .when(!topics.is_empty(), |r| {
                        r.child(
                            div()
                                .id(SharedString::from(format!("{id_prefix}-filter-toggle")))
                                .cursor_pointer()
                                .w(px(26.0))
                                .h(px(26.0))
                                .rounded(px(7.0))
                                .bg(if filter_open || active_filter != ActivityFilterKind::All {
                                    pill_active
                                } else {
                                    Rgba::default()
                                })
                                .hover(move |s| s.bg(surface_hover))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.bot_fusion.companion_activity_filter_open =
                                            !this.bot_fusion.companion_activity_filter_open;
                                        cx.notify();
                                    }),
                                )
                                .child(render_filter_bars_icon(
                                    if filter_open || active_filter != ActivityFilterKind::All {
                                        ob.text_primary()
                                    } else {
                                        ob.text_muted()
                                    },
                                )),
                        )
                    }),
            );

        if filter_open && !topics.is_empty() {
            let mut pills = div()
                .w_full()
                .pb(px(4.0))
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(4.0));
            for kind in ActivityFilterKind::ALL_VARIANTS {
                let cnt = topics
                    .iter()
                    .filter(|t| kind.matches_status(&t.status))
                    .count();
                if kind != ActivityFilterKind::All && cnt == 0 && kind != active_filter {
                    continue;
                }
                let selected = kind == active_filter;
                pills = pills.child(
                    div()
                        .id(SharedString::from(format!("{id_prefix}-flt-{kind:?}")))
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(2.5))
                        .rounded_full()
                        .bg(if selected { pill_active } else { surface_bg })
                        .border_1()
                        .border_color(hairline)
                        .hover(move |s| s.bg(surface_hover))
                        .text_size(px(10.5))
                        .text_color(if selected {
                            ob.text_primary()
                        } else {
                            ob.text_secondary()
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.bot_fusion.companion_activity_filter = kind;
                                cx.notify();
                            }),
                        )
                        .child(if kind == ActivityFilterKind::All {
                            kind.label(is_zh).to_string()
                        } else {
                            format!("{} {cnt}", kind.label(is_zh))
                        }),
                );
            }
            col = col.child(pills);
        }

        if filtered.is_empty() {
            col = col.child(
                div()
                    .p(px(12.0))
                    .rounded(px(10.0))
                    .bg(surface_bg)
                    .border_1()
                    .border_color(hairline)
                    .text_size(px(11.5))
                    .text_color(ob.text_muted())
                    .child(if topics.is_empty() {
                        tr_str(
                            lang,
                            "暂无活动主题，任务与自动化执行后将按主题总结在此",
                            "No activity topics yet. Tasks and automations will be summarized here.",
                        )
                    } else {
                        tr_str(
                            lang,
                            "当前筛选条件下暂无活动",
                            "No activities match this filter.",
                        )
                    }),
            );
            return col.into_any_element();
        }

        let now_local = chrono::Local::now();
        let mut last_bucket: Option<String> = None;
        for (idx, topic) in filtered.iter().take(16).enumerate() {
            let bucket = format_topic_day_bucket(topic.updated_at_ms, now_local, is_zh);
            if last_bucket.as_deref() != Some(bucket.as_str()) {
                col = col.child(
                    div()
                        .px(px(6.0))
                        .pt(px(if idx == 0 { 2.0 } else { 6.0 }))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_muted())
                        .child(bucket.clone()),
                );
                last_bucket = Some(bucket);
            }
            let tid_click = topic.topic_id.clone();
            col = col.child(
                div()
                    .id(SharedString::from(format!("{id_prefix}-topic-{idx}")))
                    .w_full()
                    .min_w(px(0.0))
                    .px(px(8.0))
                    .py(px(8.0))
                    .rounded(px(11.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(surface_hover))
                    .flex()
                    .items_start()
                    .gap(px(10.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.bot_fusion.selected_companion_activity_topic_id =
                                Some(tid_click.clone());
                            cx.notify();
                        }),
                    )
                    .child(render_activity_topic_icon(
                        topic, 36.0, is_dark, &ob, panel_bg,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.5))
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(
                                        div()
                                            .min_w(px(0.0))
                                            .truncate()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ob.text_primary())
                                            .child(topic.title.clone()),
                                    )
                                    .when(topic.is_scheduled, |r| {
                                        r.child(div().flex_shrink_0().child(openbot_stage_icon(
                                            OpenBotStageIcon::CalendarClock,
                                            11.0,
                                            ob.text_muted(),
                                        )))
                                    }),
                            )
                            .child(render_topic_status_summary_line(topic, is_zh, &ob, 11.0)),
                    ),
            );
        }

        col.into_any_element()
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
                    && self.bot_fusion.side_panel.miniapp_tabs.is_empty()
                    && self.bot_fusion.side_panel.split_bottom_pane.is_none()
                {
                    self.bot_fusion.side_panel.state.open = false;
                    self.bot_fusion.companion_open = false;
                }
                self.persist_workspace_tab_session_now(cx);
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
                let seed_base = if fab.agent_id.trim().is_empty() {
                    if snap.title.trim().is_empty() {
                        format!("bot-{}", fab.bot_user_id)
                    } else {
                        snap.title.clone()
                    }
                } else {
                    fab.agent_id.clone()
                };
                return crate::components::avatar::render_resolved_fabushi_bot_avatar_interactive(
                    flight_instance_key,
                    None,
                    &seed_base,
                    &fab.avatar_shape,
                    &fab.avatar_color,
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
            return crate::components::avatar::render_resolved_fabushi_bot_avatar_interactive(
                flight_instance_key,
                None,
                &fallback_seed,
                "",
                "",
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
                snap.avatar_url
                    .as_deref()
                    .map_or(true, |u| u.trim().is_empty()),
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

        let mut side_panel_mutated = false;
        if cur_insp != self.bot_fusion.side_panel.last_synced_inspector_open {
            if cur_insp {
                self.bot_fusion
                    .side_panel
                    .open_pane(SidePanelPaneKind::Settings);
                side_panel_mutated = true;
            } else if self.bot_fusion.side_panel.is_settings_visible() {
                self.bot_fusion
                    .side_panel
                    .close_tab(SidePanelPaneKind::Settings);
                if self.bot_fusion.side_panel.open_tabs.is_empty()
                    && self.bot_fusion.side_panel.custom_tabs.is_empty()
                    && self.bot_fusion.side_panel.miniapp_tabs.is_empty()
                    && self.bot_fusion.side_panel.split_bottom_pane.is_none()
                {
                    self.bot_fusion.side_panel.state.open = false;
                    self.bot_fusion.companion_open = false;
                }
                side_panel_mutated = true;
            }
        } else if cur_comp != self.bot_fusion.side_panel.last_synced_companion_open {
            if cur_comp {
                let pane = match self.bot_fusion.companion_tab {
                    BotCompanionTab::Workflow | BotCompanionTab::Knowledge => {
                        SidePanelPaneKind::Files
                    }
                    BotCompanionTab::Activity => SidePanelPaneKind::Subagent,
                };
                self.bot_fusion.side_panel.open_pane(pane);
            } else {
                self.bot_fusion.side_panel.state.open = false;
                self.bot_fusion.side_panel.state.maximized = false;
            }
            side_panel_mutated = true;
        }

        self.sync_unified_side_panel_flags(cx);
        if side_panel_mutated {
            self.persist_workspace_tab_session_now(cx);
        }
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

    /// Switches the mounted right-sidebar workspace (`self.bot_fusion.side_panel`) to `chat_id`,
    /// parking the outgoing bot/chat's live tabs (without reloading them) and immediately hiding
    /// any outgoing native `WKWebView` / CEF surfaces so zero tabs leak across bots.
    pub fn switch_right_side_panel_to_chat(&mut self, chat_id: u64, cx: &mut Context<Self>) {
        self.tab_session.pending_restore_active_chat_id = None;
        if self.bot_fusion.active_side_panel_chat_id == Some(chat_id) {
            return;
        }
        self.blur_side_terminals(cx);
        for tab in &self.bot_fusion.side_panel.miniapp_tabs {
            let (ai_ctrl, disc_ok) = {
                let r = tab.webview.read(cx);
                (
                    r.control_mode == gpui_telegram_proto::miniapp_contracts::MiniAppControlMode::AiControlling,
                    r.disclaimer_accepted,
                )
            };
            tab.webview.update(cx, |w, wcx| {
                if ai_ctrl && disc_ok {
                    w.park_native_webview_for_pip();
                } else {
                    w.hide_native_webview();
                }
                wcx.notify();
            });
        }
        let had_parked = self.bot_fusion.side_panel_by_chat.contains_key(&chat_id);
        let _ = self.bot_fusion.switch_side_panel_chat(chat_id);
        if !had_parked {
            let _ = self.hydrate_deferred_chat_workspace_if_needed(chat_id, cx);
        } else {
            let _ = self.hydrate_deferred_floating_windows_for_chat_if_needed(chat_id, false, cx);
            if self.bot_fusion.side_panel.open_tabs.contains(&SidePanelPaneKind::Feed)
                || self.bot_fusion.side_panel.split_bottom_pane == Some(SidePanelPaneKind::Feed)
            {
                let _ = self.ensure_community_workspace_background(cx);
                let _ = self.apply_deferred_moments_if_present(cx);
            }
            let side_visible = !self.has_browser_visual_occlusion_overlay(cx)
                && self.active_panel == ActiveWorkspacePanel::Chats
                && self.bot_fusion.side_panel.state.open
                && !self.bot_fusion.side_panel.full_view_showing_bot;
            if side_visible {
                if let Some((tid, title)) = self
                    .bot_fusion
                    .side_panel
                    .active_custom_tab()
                    .filter(|t| t.kind == WorkspaceCustomTabKind::Terminal)
                    .map(|t| (t.id.clone(), t.title.clone()))
                {
                    if !self.bot_fusion.side_terminal_sessions.contains_key(&tid) {
                        self.spawn_side_panel_pty_terminal(&tid, &title, cx);
                    }
                }
            }
        }

        // Keep `miniapp_overlay` scoped to the incoming chat (preserving any explicit legacy ModalSheet).
        let is_legacy_modal = self.miniapps.miniapp_overlay.as_ref().is_some_and(|ov| {
            ov.read(cx).presentation_mode
                == crate::components::bots::bot_attach_web_view::MiniAppPresentationMode::ModalSheet
        });
        if !is_legacy_modal {
            self.miniapps.miniapp_overlay = self
                .bot_fusion
                .side_panel
                .active_miniapp_tab()
                .map(|t| t.webview.clone())
                .or_else(|| {
                    self.floating_tabs
                        .windows_for_chat(chat_id)
                        .into_iter()
                        .rev()
                        .find_map(|fw| match &fw.content {
                            crate::views::app_shell::shell_floating_tabs::FloatingTabContent::MiniApp(t) => {
                                Some(t.webview.clone())
                            }
                            _ => None,
                        })
                });
        }

        // Synchronize BrowserWorkspace strictly to the incoming chat's owned browser tabs.
        let incoming_browser_visible = self.is_side_panel_browser_visible();
        if let Some(bw) = self.browser_workspace.clone() {
            let live_ids: std::collections::HashSet<String> = bw
                .read(cx)
                .session
                .tabs
                .iter()
                .map(|t| t.id.clone())
                .collect();
            let detached_ids = self.floating_tabs.detached_browser_tab_ids();
            self.bot_fusion
                .side_panel
                .prune_browser_tabs(&live_ids, &detached_ids);
            if incoming_browser_visible && self.active_panel == ActiveWorkspacePanel::Chats {
                if let Some(tid) = self
                    .bot_fusion
                    .side_panel
                    .active_browser_tab_id
                    .clone()
                    .or_else(|| self.bot_fusion.side_panel.browser_tab_ids.last().cloned())
                {
                    let page_tabs_shown = self.bot_fusion.side_panel.browser_page_tabs_shown;
                    let occluded = self.has_browser_visual_occlusion_overlay(cx);
                    bw.update(cx, |w, wcx| {
                        w.activate_tab(&tid, wcx);
                        w.session.page_tabs_shown = page_tabs_shown;
                        if occluded {
                            w.set_side_panel_occluded(true, wcx);
                            w.set_side_panel_preview_active(false, wcx);
                            w.set_native_webview_hidden(true);
                        } else {
                            w.set_side_panel_occluded(false, wcx);
                            w.set_side_panel_preview_active(true, wcx);
                        }
                        w.notify_surface_view_transition(wcx);
                    });
                } else {
                    bw.update(cx, |w, wcx| {
                        w.set_side_panel_preview_active(false, wcx);
                    });
                }
            } else {
                bw.update(cx, |w, wcx| {
                    w.set_side_panel_preview_active(false, wcx);
                });
            }
        }

        self.sync_side_browser_pane_from_workspace(cx);
        self.sync_unified_side_panel_flags(cx);
        self.sync_floating_counts_to_sidebar(cx);
        self.sync_local_miniapp_bridge_snapshot(cx);
        self.sync_moments_context_for_active_chat(Some(chat_id), cx);
        self.persist_workspace_tab_session_now(cx);
    }

    /// Ensures `bot_fusion.active_side_panel_chat_id` is bound to the currently active chat.
    pub fn ensure_active_side_panel_chat_bound(&mut self, cx: &mut Context<Self>) -> Option<u64> {
        let cid = self
            .stage
            .read(cx)
            .active_chat_id
            .or_else(|| self.sidebar.read(cx).active_chat_id);
        if let Some(cid) = cid {
            if self.bot_fusion.active_side_panel_chat_id != Some(cid) {
                self.switch_right_side_panel_to_chat(cid, cx);
            }
        }
        cid
    }

    /// Returns whether browser `tab_id` is owned by ANY chat's right sidebar or floating window
    /// (including unvisited deferred chats from a restored workspace session).
    pub fn is_browser_tab_owned_anywhere(&self, tab_id: &str) -> bool {
        self.bot_fusion.is_browser_tab_owned_by_any_panel(tab_id)
            || self
                .floating_tabs
                .detached_browser_tab_ids()
                .contains(tab_id)
            || self.is_browser_tab_owned_by_deferred_chat(tab_id)
    }

    /// Assigns exclusive ownership of browser `tab_id` to `chat_id`'s right sidebar and updates
    /// its bot-visibility scope in `BrowserSessionRegistry`.
    pub fn register_browser_tab_for_chat(
        &mut self,
        chat_id: Option<u64>,
        tab_id: String,
        activate: bool,
        bot_visible: bool,
        cx: &mut Context<Self>,
    ) {
        if tab_id.trim().is_empty() {
            return;
        }
        // Maintain strict single-chat ownership: remove from any other chat's side panel first.
        let prev_owner = self.bot_fusion.browser_tab_owner_chat(&tab_id);
        if prev_owner != chat_id {
            self.bot_fusion.remove_browser_tab_from_all_panels(&tab_id);
        }
        if let Some(cid) = chat_id {
            self.hydrate_deferred_chat_into_parked_if_needed(cid, cx);
            self.bot_fusion
                .side_panel_for_chat_mut(cid)
                .register_browser_tab(tab_id.clone(), activate);
        } else {
            self.bot_fusion
                .side_panel
                .register_browser_tab(tab_id.clone(), activate);
        }
        self.bot_browser.browser_registry.set_tab_visibility(
            tab_id,
            chat_id.map(|c| c as i64),
            bot_visible,
        );
        self.sync_floating_counts_to_sidebar(cx);
        self.persist_workspace_tab_session_now(cx);
    }

    /// Closes a single browser tab owned by the active chat's right sidebar without ever
    /// exposing or activating another bot's browser tabs.
    pub fn close_side_panel_browser_tab(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        self.bot_fusion.side_panel.remove_browser_tab(tab_id);
        self.bot_browser
            .browser_registry
            .clear_tab_visibility(tab_id);
        let next_owned_tid = self.bot_fusion.side_panel.active_browser_tab_id.clone();
        if let Some(ref bw) = self.browser_workspace {
            let tid_owned = tab_id.to_string();
            let next_clone = next_owned_tid.clone();
            bw.update(cx, |w, wcx| {
                w.close_tabs(std::slice::from_ref(&tid_owned), wcx);
                w.tab_text_snapshots.remove(&tid_owned);
                if let Some(ref next_id) = next_clone {
                    w.activate_tab(next_id, wcx);
                } else {
                    w.set_side_panel_preview_active(false, wcx);
                }
            });
        }
        if next_owned_tid.is_none() {
            self.bot_fusion
                .side_panel
                .close_tab(SidePanelPaneKind::Browser);
            self.bot_fusion.side_panel.browser_address_focused = false;
            self.bot_fusion.side_panel.browser_page_menu_open = false;
        }
        self.sync_side_browser_pane_from_workspace(cx);
        self.sync_unified_side_panel_flags(cx);
        self.sync_floating_counts_to_sidebar(cx);
        self.persist_workspace_tab_session_now(cx);
        cx.notify();
    }

    /// Claims a newly spawned child/popup browser tab (e.g. `target="_blank"`) into the active
    /// chat's isolated right sidebar when browsing inside the side panel.
    pub fn claim_new_side_browser_tab_if_unowned(&mut self, cx: &mut Context<Self>) {
        if self.active_panel != ActiveWorkspacePanel::Chats || !self.is_side_panel_browser_visible()
        {
            return;
        }
        let Some(active_tid) = self
            .browser_workspace
            .as_ref()
            .and_then(|bw| bw.read(cx).session.active_tab_id.clone())
        else {
            return;
        };
        if self.is_browser_tab_owned_anywhere(&active_tid) {
            return;
        }
        if let Some(reg_owner) = self
            .bot_browser
            .browser_registry
            .tab_owner_chat_id(&active_tid)
        {
            let active_cid = self
                .stage
                .read(cx)
                .active_chat_id
                .or_else(|| self.sidebar.read(cx).active_chat_id);
            if active_cid.is_some_and(|c| c as i64 != reg_owner) {
                return;
            }
        }
        let cid = self.ensure_active_side_panel_chat_bound(cx);
        self.register_browser_tab_for_chat(cid, active_tid, true, false, cx);
    }

    pub fn open_unified_side_panel_launcher(&mut self, cx: &mut Context<Self>) {
        self.bot_fusion.kill_active_side_panel_terminals();
        let owned_browser_ids = self.bot_fusion.side_panel.browser_tab_ids.clone();
        if !owned_browser_ids.is_empty() {
            for tid in &owned_browser_ids {
                self.bot_browser.browser_registry.clear_tab_visibility(tid);
            }
            if let Some(ref bw) = self.browser_workspace {
                bw.update(cx, |w, wcx| {
                    w.close_tabs(&owned_browser_ids, wcx);
                    w.set_side_panel_preview_active(false, wcx);
                });
            }
        }
        let miniapps: Vec<_> = self.bot_fusion.side_panel.miniapp_tabs.drain(..).collect();
        for tab in miniapps {
            tab.webview.update(cx, |w, wcx| {
                w.close();
                wcx.notify();
            });
        }
        self.bot_fusion.side_panel.return_to_launcher();
        self.sync_unified_side_panel_flags(cx);
        self.sync_floating_counts_to_sidebar(cx);
        self.sync_local_miniapp_bridge_snapshot(cx);
        self.persist_workspace_tab_session_now(cx);
        cx.notify();
    }

    pub fn open_unified_side_panel_new_tab(&mut self, cx: &mut Context<Self>) {
        self.ensure_active_side_panel_chat_bound(cx);
        self.blur_side_terminals(cx);
        if let Some(ref bw) = self.browser_workspace {
            bw.update(cx, |w, wcx| {
                w.set_side_panel_preview_active(false, wcx);
            });
        }
        self.bot_fusion.side_panel.open_new_tab_page();
        self.cancel_floating_profile_card_immediately(cx);
        self.sync_unified_side_panel_flags(cx);
        self.persist_workspace_tab_session_now(cx);
        cx.notify();
    }

    pub fn open_side_panel_custom_tab(
        &mut self,
        kind: WorkspaceCustomTabKind,
        cx: &mut Context<Self>,
    ) {
        self.ensure_active_side_panel_chat_bound(cx);
        if let Some(ref bw) = self.browser_workspace {
            bw.update(cx, |w, wcx| {
                w.set_side_panel_preview_active(false, wcx);
            });
        }
        let is_zh = self.active_lang_id().starts_with("zh");
        let cwd = resolve_user_home_dir();
        let (seq, alloc_id) = self.bot_fusion.alloc_custom_tab_id();
        let tab_id = self
            .bot_fusion
            .side_panel
            .open_custom_tab_with_id(alloc_id, seq, kind, is_zh, cwd);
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
        self.sync_floating_counts_to_sidebar(cx);
        self.persist_workspace_tab_session_now(cx);
        cx.notify();
    }

    pub fn select_side_panel_custom_tab(&mut self, id: String, cx: &mut Context<Self>) {
        if let Some(ref bw) = self.browser_workspace {
            bw.update(cx, |w, wcx| {
                w.set_side_panel_preview_active(false, wcx);
            });
        }
        self.bot_fusion.side_panel.select_custom_tab(&id);
        let is_bot_doc = self
            .bot_fusion
            .side_panel
            .custom_tabs
            .iter()
            .any(|t| t.id == id && t.bot_doc.is_some());
        if !is_bot_doc {
            self.cancel_floating_profile_card_immediately(cx);
        }
        let term_title = self
            .bot_fusion
            .side_panel
            .custom_tabs
            .iter()
            .find(|t| t.id == id && t.kind == WorkspaceCustomTabKind::Terminal)
            .map(|t| t.title.clone());
        if let Some(title) = term_title {
            self.bot_fusion.side_panel.custom_tab_editor_focused = false;
            self.bot_fusion.side_panel.new_tab_search_focused = false;
            self.composer.update(cx, |c, ccx| {
                c.is_input_focused = false;
                ccx.notify();
            });
            if !self.bot_fusion.side_terminal_sessions.contains_key(&id) {
                self.spawn_side_panel_pty_terminal(&id, &title, cx);
            }
            for (tid, handle) in &self.bot_fusion.side_terminal_sessions {
                let focus_this = tid == &id;
                handle.view.update(cx, |v, vcx| {
                    v.is_focused = focus_this;
                    vcx.notify();
                });
            }
        } else {
            self.blur_side_terminals(cx);
            self.bot_fusion.side_panel.custom_tab_editor_focused = true;
            self.bot_fusion.side_panel.new_tab_search_focused = false;
            self.composer.update(cx, |c, ccx| {
                c.is_input_focused = false;
                ccx.notify();
            });
        }
        self.sync_unified_side_panel_flags(cx);
        self.refresh_active_bot_fusion_snapshot(cx);
        self.persist_workspace_tab_session_now(cx);
        cx.notify();
    }

    pub fn close_side_panel_custom_tab(&mut self, id: String, cx: &mut Context<Self>) {
        if let Some(mut handle) = self.bot_fusion.side_terminal_sessions.remove(&id) {
            handle.kill_pty();
        }
        self.save_custom_tab_if_bot_doc(&id, false, cx);
        self.bot_fusion.side_panel.close_custom_tab(&id);
        self.refresh_bot_doc_tab_titles();
        self.sync_unified_side_panel_flags(cx);
        self.sync_floating_counts_to_sidebar(cx);
        self.refresh_active_bot_fusion_snapshot(cx);
        self.persist_workspace_tab_session_now(cx);
        cx.notify();
    }

    pub fn select_side_panel_miniapp_tab(&mut self, instance_id: String, cx: &mut Context<Self>) {
        self.blur_side_terminals(cx);
        if let Some(ref bw) = self.browser_workspace {
            bw.update(cx, |w, wcx| {
                w.set_side_panel_preview_active(false, wcx);
            });
        }
        if self.bot_fusion.side_panel.select_miniapp_tab(&instance_id) {
            if !self.bot_fusion.side_panel.user_resized_width
                && self.bot_fusion.side_panel.state.width_px < BROWSER_SIDE_PANEL_DEFAULT
            {
                self.bot_fusion.side_panel.state.width_px = BROWSER_SIDE_PANEL_DEFAULT;
            }
            if let Some(tab) = self.bot_fusion.side_panel.active_miniapp_tab() {
                self.miniapps.miniapp_overlay = Some(tab.webview.clone());
                tab.webview.update(cx, |w, w_cx| {
                    w.presentation_mode =
                        crate::components::bots::bot_attach_web_view::MiniAppPresentationMode::SidePanel;
                    w.is_open = true;
                    w.is_floating_pip = false;
                    w_cx.notify();
                });
            }
        }
        self.cancel_floating_profile_card_immediately(cx);
        self.sync_unified_side_panel_flags(cx);
        self.persist_workspace_tab_session_now(cx);
        cx.notify();
    }

    pub fn close_side_panel_miniapp_tab(&mut self, instance_id: String, cx: &mut Context<Self>) {
        if let Some((_, tab)) = self.bot_fusion.detach_miniapp_tab_any_chat(&instance_id) {
            let closing_eid = tab.webview.entity_id();
            let queued_cmds = tab.webview.update(cx, |w, w_cx| {
                let queued = w.take_pending_webmcp_commands();
                w.close();
                w_cx.notify();
                queued
            });
            self.fail_local_webmcp_waiters_for_commands(
                &queued_cmds,
                "Mini App tab was closed before command completed",
            );
            if self
                .miniapps
                .miniapp_overlay
                .as_ref()
                .is_some_and(|ov| ov.entity_id() == closing_eid)
            {
                let active_cid = self.stage.read(cx).active_chat_id;
                self.miniapps.miniapp_overlay = self
                    .bot_fusion
                    .side_panel
                    .active_miniapp_tab()
                    .map(|t| t.webview.clone())
                    .or_else(|| {
                        active_cid.and_then(|cid| {
                            self.floating_miniapp_entities_for_chat(cid)
                                .into_iter()
                                .next()
                        })
                    });
            }
            self.clear_ime_if_miniapp_unoccluded(cx);
        }
        self.sync_unified_side_panel_flags(cx);
        self.sync_floating_counts_to_sidebar(cx);
        self.sync_local_miniapp_bridge_snapshot(cx);
        self.persist_workspace_tab_session_now(cx);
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

    /// Returns the active side-panel or chat-floating Terminal tab ID if currently visible and focused.
    pub fn active_focused_side_terminal_id(&self, cx: &App) -> Option<String> {
        if self.active_panel != ActiveWorkspacePanel::Chats {
            return None;
        }
        if let Some(active_cid) = self.stage.read(cx).active_chat_id {
            for fw in self.floating_tabs.windows_for_chat(active_cid).into_iter().rev() {
                if !fw.collapsed {
                    if let crate::views::app_shell::shell_floating_tabs::FloatingTabContent::CustomTab(
                        ref tab,
                    ) = fw.content
                    {
                        if tab.kind == WorkspaceCustomTabKind::Terminal {
                            if let Some(handle) = self.bot_fusion.side_terminal_sessions.get(&tab.id)
                            {
                                if handle.view.read(cx).is_focused {
                                    return Some(tab.id.clone());
                                }
                            }
                        }
                    }
                }
            }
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
        let saved_cwd = self
            .bot_fusion
            .side_panel
            .custom_tabs
            .iter()
            .find(|t| t.id == tab_id)
            .map(|t| t.terminal_cwd.as_str())
            .or_else(|| {
                self.floating_tabs.windows.iter().find_map(|fw| match &fw.content {
                    crate::views::app_shell::shell_floating_tabs::FloatingTabContent::CustomTab(
                        t,
                    ) if t.id == tab_id => Some(t.terminal_cwd.as_str()),
                    _ => None,
                })
            })
            .map(str::trim)
            .filter(|p| !p.is_empty() && std::path::Path::new(p).is_dir())
            .map(str::to_string);
        let cwd = saved_cwd.unwrap_or_else(resolve_user_home_dir);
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
                        subtitle: tr_str(lang, "在共享文件中查找", "Search shared files")
                            .to_string(),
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
                SidePanelNewTabRoute::OpenBotMarkdownDoc(doc_kind) => {
                    let (title, subtitle) = match doc_kind {
                        fabushi_harness::BotMarkdownDocKind::Soul => (
                            "SOUL.md".to_string(),
                            tr_str(lang, "打开当前助手的人设文档", "Open active bot Persona document")
                                .to_string(),
                        ),
                        fabushi_harness::BotMarkdownDocKind::Memory => (
                            "MEMORY.md".to_string(),
                            tr_str(lang, "打开当前助手的长期记忆文档", "Open active bot Memory document")
                                .to_string(),
                        ),
                    };
                    items.push(SidePanelOmniboxItem {
                        id: format!("nt-bot-doc-{}", doc_kind.slug()),
                        title,
                        subtitle,
                        badge: tr_str(lang, "打开", "Open").to_string(),
                        kind: SidePanelOmniboxItemKind::WorkspaceTool(WorkspaceCustomTabKind::Page),
                        forget_history_url: None,
                        action: SidePanelOmniboxAction::OpenBotMarkdownDoc(doc_kind),
                    });
                }
                SidePanelNewTabRoute::OpenPane(pane) => {
                    let (title, subtitle, kind) = match pane {
                        SidePanelPaneKind::Feed => (
                            tr_str(lang, "动态", "Feed").to_string(),
                            tr_str(lang, "打开个人精选动态", "Open personal editorial feed")
                                .to_string(),
                            SidePanelOmniboxItemKind::FeedPane,
                        ),
                        SidePanelPaneKind::MiniApps => (
                            tr_str(lang, "小程序", "Mini Apps").to_string(),
                            tr_str(lang, "打开在线小程序列表", "Open online Mini Apps").to_string(),
                            SidePanelOmniboxItemKind::MiniAppsPane,
                        ),
                        SidePanelPaneKind::Plugins => (
                            tr_str(lang, "插件", "Plugins").to_string(),
                            tr_str(lang, "打开离线 .fapp 插件列表", "Open offline .fapp Plugins")
                                .to_string(),
                            SidePanelOmniboxItemKind::PluginsPane,
                        ),
                        SidePanelPaneKind::Browser => (
                            tr_str(lang, "浏览器", "Browser").to_string(),
                            tr_str(lang, "打开内置浏览器", "Open built-in browser").to_string(),
                            SidePanelOmniboxItemKind::BrowserPane,
                        ),
                        _ => (
                            pane.localized_tab_label(SidePanelSettingsTarget::Assistant, is_zh)
                                .to_string(),
                            tr_str(lang, "打开右侧面板", "Open side panel").to_string(),
                            SidePanelOmniboxItemKind::BrowserPane,
                        ),
                    };
                    items.push(SidePanelOmniboxItem {
                        id: "nt-primary-pane".to_string(),
                        title,
                        subtitle,
                        badge: tr_str(lang, "打开", "Open").to_string(),
                        kind,
                        forget_history_url: None,
                        action: SidePanelOmniboxAction::OpenPane(pane),
                    });
                }
            }
        }

        // Matching open browser tabs belonging STRICTLY to this chat's right sidebar (up to 2)
        if let Some(ref bw) = self.browser_workspace {
            let ws = bw.read(cx);
            let detached_ids = self.floating_tabs.detached_browser_tab_ids();
            let owned_ids: std::collections::HashSet<&str> = self
                .bot_fusion
                .side_panel
                .browser_tab_ids
                .iter()
                .map(String::as_str)
                .collect();
            let mut tab_hits = 0usize;
            for (idx, tab) in ws.session.tabs.iter().enumerate() {
                if !owned_ids.contains(tab.id.as_str()) || detached_ids.contains(&tab.id) {
                    continue;
                }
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
        let active_cid = self.ensure_active_side_panel_chat_bound(cx);
        self.bot_fusion.side_panel.new_tab_search_query.clear();
        self.bot_fusion.side_panel.new_tab_search_focused = false;
        self.bot_fusion.side_panel.new_tab_selected_suggestion_idx = 0;
        self.clear_all_ime_preedits(cx);

        match action {
            SidePanelOmniboxAction::OpenUrl(url)
            | SidePanelOmniboxAction::WebSearch { url, .. } => {
                let bw = self.ensure_browser_workspace_background(cx);
                let created_tid = bw.update(cx, |w, wcx| {
                    w.open_new_tab(Some(url.as_str()), None, false, None, wcx).ok()
                });
                if let Some(tid) = created_tid {
                    self.register_browser_tab_for_chat(active_cid, tid, true, false, cx);
                }
                if self.bot_fusion.side_panel.browser_tab_ids.len() > 1 {
                    self.bot_fusion.side_panel.browser_page_tabs_shown = true;
                    bw.update(cx, |w, _| {
                        w.session.page_tabs_shown = true;
                    });
                }
                self.sync_side_browser_pane_from_workspace(cx);
                self.open_unified_side_panel_pane(SidePanelPaneKind::Browser, cx);
            }
            SidePanelOmniboxAction::SwitchBrowserTab(tab_id) => {
                self.bot_fusion.side_panel.active_browser_tab_id = Some(tab_id.clone());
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
            SidePanelOmniboxAction::OpenBotMarkdownDoc(doc_kind) => {
                self.open_bot_markdown_doc_in_side_panel(0, doc_kind, cx);
            }
            SidePanelOmniboxAction::OpenPane(pane) => {
                self.open_unified_side_panel_pane(pane, cx);
            }
        }
        cx.notify();
    }

    pub fn submit_side_panel_new_tab_search(&mut self, cx: &mut Context<Self>) {
        let q = self
            .bot_fusion
            .side_panel
            .new_tab_search_query
            .trim()
            .to_string();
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
            SidePanelNewTabRoute::OpenBotMarkdownDoc(doc_kind) => {
                SidePanelOmniboxAction::OpenBotMarkdownDoc(doc_kind)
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
            && sp.active_miniapp_tab_id.is_none()
            && (sp.active_top_tab == Some(SidePanelPaneKind::Browser)
                || sp.split_bottom_pane == Some(SidePanelPaneKind::Browser))
    }

    pub fn is_side_panel_feed_visible(&self, cx: &App) -> bool {
        let sp = &self.bot_fusion.side_panel;
        let docked = sp.state.open
            && !(sp.state.maximized && sp.full_view_showing_bot)
            && sp.active_custom_tab_id.is_none()
            && sp.active_miniapp_tab_id.is_none()
            && (sp.active_top_tab == Some(SidePanelPaneKind::Feed)
                || sp.split_bottom_pane == Some(SidePanelPaneKind::Feed));
        if docked {
            return true;
        }
        if let Some(cid) = self.stage.read(cx).active_chat_id {
            return self.floating_tabs.windows_for_chat(cid).iter().any(|fw| {
                !fw.collapsed
                    && matches!(
                        fw.content,
                        crate::views::app_shell::shell_floating_tabs::FloatingTabContent::SidePane(
                            SidePanelPaneKind::Feed
                        )
                    )
            });
        }
        false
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
        if let Some(ref bw) = self.browser_workspace {
            bw.read(cx).blur_active_wkwebview();
        }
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
        let active_cid = self.ensure_active_side_panel_chat_bound(cx);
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
            let target_tid = self
                .bot_fusion
                .side_panel
                .active_browser_tab_id
                .clone()
                .or_else(|| self.bot_fusion.side_panel.browser_tab_ids.last().cloned());
            if let Some(tid) = target_tid {
                bw.update(cx, |w, wcx| {
                    w.activate_tab(&tid, wcx);
                    w.set_side_panel_preview_active(true, wcx);
                    w.navigate(&raw, wcx);
                });
            } else {
                let created_tid = bw.update(cx, |w, wcx| {
                    w.set_side_panel_preview_active(true, wcx);
                    w.open_new_tab(Some(raw.as_str()), None, false, None, wcx).ok()
                });
                if let Some(tid) = created_tid {
                    self.register_browser_tab_for_chat(active_cid, tid, true, false, cx);
                }
            }
            self.sync_side_browser_pane_from_workspace(cx);
        }
        cx.notify();
    }

    /// Signals to any mounted `BrowserWorkspace` live surface (`CefEngineSurface` /
    /// `CdpViewportSurface`) that its hosting container layout changed so the next paint pass
    /// forces a fresh viewport resize and convergence verification.
    pub fn notify_browser_surface_view_transition(&self, cx: &mut Context<Self>) {
        if let Some(ref bw) = self.browser_workspace {
            bw.update(cx, |w, wcx| {
                w.notify_surface_view_transition(wcx);
            });
        }
    }

    pub fn open_unified_side_panel_pane(
        &mut self,
        pane: SidePanelPaneKind,
        cx: &mut Context<Self>,
    ) {
        let active_cid = self.ensure_active_side_panel_chat_bound(cx);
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
            let live_ids: std::collections::HashSet<String> = bw
                .read(cx)
                .session
                .tabs
                .iter()
                .map(|t| t.id.clone())
                .collect();
            let detached_ids = self.floating_tabs.detached_browser_tab_ids();
            self.bot_fusion
                .side_panel
                .prune_browser_tabs(&live_ids, &detached_ids);
            // If this chat/bot currently has zero browser tabs of its own, claim an unowned
            // untouched default tab OR allocate a fresh isolated tab exclusively for this chat.
            if self.bot_fusion.side_panel.browser_tab_ids.is_empty() {
                let unowned_default = {
                    let r = bw.read(cx);
                    if r.has_only_untouched_default_tab() {
                        r.session
                            .tabs
                            .first()
                            .map(|t| t.id.clone())
                            .filter(|tid| !self.is_browser_tab_owned_anywhere(tid))
                    } else {
                        None
                    }
                };
                if let Some(tid) = unowned_default {
                    self.register_browser_tab_for_chat(active_cid, tid, true, false, cx);
                } else {
                    let created_tid = bw.update(cx, |w, wcx| {
                        w.open_new_tab(None, None, false, None, wcx).ok()
                    });
                    if let Some(tid) = created_tid {
                        self.register_browser_tab_for_chat(active_cid, tid, true, false, cx);
                    }
                }
            }
            let active_owned_tid = self
                .bot_fusion
                .side_panel
                .active_browser_tab_id
                .clone()
                .or_else(|| self.bot_fusion.side_panel.browser_tab_ids.last().cloned());
            let page_tabs_shown = self.bot_fusion.side_panel.browser_page_tabs_shown;
            bw.update(cx, |w, wcx| {
                if let Some(ref tid) = active_owned_tid {
                    w.activate_tab(tid, wcx);
                }
                w.session.page_tabs_shown = page_tabs_shown;
                w.session.mark_all_tabs_noticed();
                w.set_side_panel_preview_active(active_owned_tid.is_some(), wcx);
                w.notify_surface_view_transition(wcx);
            });
            self.sync_side_browser_pane_from_workspace(cx);
        } else {
            let browser_still_visible =
                self.bot_fusion.side_panel.split_bottom_pane == Some(SidePanelPaneKind::Browser);
            if !browser_still_visible {
                if let Some(ref bw) = self.browser_workspace {
                    bw.update(cx, |w, wcx| {
                        w.set_side_panel_preview_active(false, wcx);
                    });
                }
            }
            if pane == SidePanelPaneKind::Feed {
                if !self.bot_fusion.side_panel.user_resized_width
                    && self.bot_fusion.side_panel.state.width_px < FEED_SIDE_PANEL_DEFAULT
                {
                    self.bot_fusion.side_panel.state.width_px = FEED_SIDE_PANEL_DEFAULT;
                }
                let cw = self.ensure_community_workspace_background(cx);
                let active_cid = self
                    .bot_fusion
                    .active_side_panel_chat_id
                    .or_else(|| self.stage.read(cx).active_chat_id)
                    .or_else(|| self.sidebar.read(cx).active_chat_id);
                self.sync_moments_context_for_active_chat(active_cid, cx);
                let _ = self.apply_deferred_moments_if_present(cx);
                cw.update(cx, |w, wcx| w.sync_moments_from_server(wcx));
            } else if self.bot_fusion.side_panel.split_bottom_pane != Some(SidePanelPaneKind::Feed)
            {
                if let Some(cw) = self.community_workspace.clone() {
                    if cw.read(cx).has_focused_text_input() {
                        cw.update(cx, |w, wcx| w.blur_active_input(wcx));
                        self.community_ime_preedit_input_gen = None;
                    }
                }
            }
            if pane == SidePanelPaneKind::MiniApps || pane == SidePanelPaneKind::Plugins {
                if pane == SidePanelPaneKind::Plugins {
                    self.sync_fapp_contributions(cx);
                }
                if self.is_authenticated
                    && self.miniapps.catalog_miniapps.is_empty()
                    && self.miniapps.installed_miniapps.is_empty()
                {
                    self.refresh_miniapps_catalog(None, cx);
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
        self.sync_floating_counts_to_sidebar(cx);
        self.reclaim_on_tab_switch_or_close();
        self.persist_workspace_tab_session_now(cx);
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
        self.persist_workspace_tab_session_now(cx);
        cx.notify();
    }

    /// Opens a new OpenBot browser tab from the SidePanel `+` menu or empty state,
    /// isolated exclusively to the currently active bot/chat.
    pub fn open_new_browser_tab_from_side_panel(
        &mut self,
        launch_full_view: bool,
        cx: &mut Context<Self>,
    ) {
        let active_cid = self.ensure_active_side_panel_chat_bound(cx);
        self.bot_fusion.side_panel.add_menu_open = false;
        self.bot_fusion.side_panel.browser_page_menu_open = false;
        let bw = self.ensure_browser_workspace_background(cx);
        let new_id = bw.update(cx, |w, wcx| {
            w.open_new_tab(None, None, false, None, wcx).ok()
        });
        if let Some(ref tid) = new_id {
            self.register_browser_tab_for_chat(active_cid, tid.clone(), true, false, cx);
        }
        if self.bot_fusion.side_panel.browser_tab_ids.len() > 1 {
            self.bot_fusion.side_panel.browser_page_tabs_shown = true;
            bw.update(cx, |w, _| {
                w.session.page_tabs_shown = true;
            });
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
        self.hide_native_full_view_bot_dock_overlay();
        self.bot_fusion.side_panel.state.open = false;
        self.bot_fusion.side_panel.state.maximized = false;
        self.bot_fusion.side_panel.full_view_showing_bot = false;
        self.bot_fusion.side_panel.full_view_bot_dock_mode = FullViewBotDockMode::MinimizedIcon;
        self.bot_fusion.side_panel.full_view_btn_hovered = false;
        self.bot_fusion.side_panel.add_menu_open = false;
        self.bot_fusion.side_panel.more_menu_open = false;
        self.bot_fusion.side_panel.browser_page_menu_open = false;
        self.bot_fusion.side_panel.new_tab_search_focused = false;
        self.bot_fusion.side_panel.browser_address_focused = false;
        self.bot_fusion.side_panel.custom_tab_editor_focused = false;
        self.bot_fusion.companion_open = false;
        if let Some(cw) = self.community_workspace.clone() {
            if self.active_panel != ActiveWorkspacePanel::Community
                && cw.read(cx).has_focused_text_input()
            {
                cw.update(cx, |w, wcx| w.blur_active_input(wcx));
                self.community_ime_preedit_input_gen = None;
            }
        }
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
        self.persist_workspace_tab_session_now(cx);
        cx.notify();
    }

    pub fn toggle_unified_side_panel(&mut self, cx: &mut Context<Self>) {
        self.ensure_active_side_panel_chat_bound(cx);
        if self.bot_fusion.side_panel.state.open {
            self.close_unified_side_panel(cx);
        } else {
            self.bot_fusion.side_panel.open_new_tab_page();
            self.sync_unified_side_panel_flags(cx);
            self.persist_workspace_tab_session_now(cx);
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
            let closing_ids: Vec<String> = self
                .bot_fusion
                .side_panel
                .browser_tab_ids
                .drain(..)
                .collect();
            self.bot_fusion.side_panel.active_browser_tab_id = None;
            for tid in &closing_ids {
                self.bot_browser.browser_registry.clear_tab_visibility(tid);
            }
            if let Some(ref bw) = self.browser_workspace {
                bw.update(cx, |w, wcx| {
                    if !closing_ids.is_empty() {
                        w.close_tabs(&closing_ids, wcx);
                        for tid in &closing_ids {
                            w.tab_text_snapshots.remove(tid);
                        }
                    }
                    w.set_side_panel_preview_active(false, wcx);
                });
            }
            self.sync_side_browser_pane_from_workspace(cx);
        }
        if pane == SidePanelPaneKind::Feed
            && self.bot_fusion.side_panel.split_bottom_pane != Some(SidePanelPaneKind::Feed)
        {
            if let Some(cw) = self.community_workspace.clone() {
                if cw.read(cx).has_focused_text_input() {
                    cw.update(cx, |w, wcx| w.blur_active_input(wcx));
                    self.community_ime_preedit_input_gen = None;
                }
            }
        }
        self.sync_unified_side_panel_flags(cx);
        self.sync_floating_counts_to_sidebar(cx);
        self.reclaim_on_tab_switch_or_close();
        self.persist_workspace_tab_session_now(cx);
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
        if self.is_side_panel_browser_visible() {
            self.notify_browser_surface_view_transition(cx);
        }
        self.sync_unified_side_panel_flags(cx);
        self.persist_workspace_tab_session_now(cx);
        cx.notify();
    }

    pub fn close_unified_side_panel_split(&mut self, cx: &mut Context<Self>) {
        self.bot_fusion.side_panel.split_bottom_pane = None;
        self.bot_fusion.side_panel.sync_active_splits();
        if self.is_side_panel_browser_visible() {
            self.notify_browser_surface_view_transition(cx);
        }
        self.sync_unified_side_panel_flags(cx);
        self.persist_workspace_tab_session_now(cx);
        cx.notify();
    }

    /// Switches full-view main canvas to the full-width Bot chat while staying in Full View (`image_4.png`).
    pub fn switch_full_view_to_bot(&mut self, cx: &mut Context<Self>) {
        self.blur_side_terminals(cx);
        self.hide_native_full_view_bot_dock_overlay();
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
        self.persist_workspace_tab_session_now(cx);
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
                    w.notify_surface_view_transition(wcx);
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
        self.persist_workspace_tab_session_now(cx);
        cx.notify();
    }

    /// Exits Full View and restores Split View (Bot chat on left, right sidebar tabs preserved on right, `image_5.png`).
    pub fn exit_unified_side_panel_full_view(&mut self, cx: &mut Context<Self>) {
        self.hide_native_full_view_bot_dock_overlay();
        self.bot_fusion.side_panel.exit_full_view();
        if self.is_side_panel_browser_visible() {
            if let Some(ref bw) = self.browser_workspace {
                bw.update(cx, |w, wcx| {
                    w.set_side_panel_preview_active(true, wcx);
                    w.notify_surface_view_transition(wcx);
                });
            }
        }
        self.sync_unified_side_panel_flags(cx);
        self.persist_workspace_tab_session_now(cx);
        cx.notify();
    }

    pub fn toggle_unified_side_panel_maximize(&mut self, cx: &mut Context<Self>) {
        if !self.bot_fusion.side_panel.state.open {
            self.bot_fusion.side_panel.open_new_tab_page();
            self.bot_fusion.side_panel.enter_full_view();
            self.cancel_floating_profile_card_immediately(cx);
        } else if self.bot_fusion.side_panel.state.maximized {
            self.hide_native_full_view_bot_dock_overlay();
            self.bot_fusion.side_panel.exit_full_view();
        } else {
            self.bot_fusion.side_panel.enter_full_view();
            self.cancel_floating_profile_card_immediately(cx);
        }
        if self.is_side_panel_browser_visible() {
            if let Some(ref bw) = self.browser_workspace {
                bw.update(cx, |w, wcx| {
                    w.set_side_panel_preview_active(true, wcx);
                    w.notify_surface_view_transition(wcx);
                });
            }
        }
        self.sync_unified_side_panel_flags(cx);
        self.persist_workspace_tab_session_now(cx);
        cx.notify();
    }

    pub fn set_full_view_bot_dock_mode(
        &mut self,
        mode: FullViewBotDockMode,
        cx: &mut Context<Self>,
    ) {
        if mode == FullViewBotDockMode::ExpandedChat {
            if let Some(mtab) = self.bot_fusion.side_panel.active_miniapp_tab().cloned() {
                mtab.webview.update(cx, |w, _| {
                    let _ = w.request_native_occlusion_snapshot(true);
                });
            }
        }
        if mode != FullViewBotDockMode::MinimizedIcon {
            self.hide_native_full_view_bot_dock_overlay();
        }
        self.bot_fusion.side_panel.set_full_view_bot_dock_mode(mode);
        if self.is_side_panel_browser_visible() {
            self.notify_browser_surface_view_transition(cx);
        }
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
        self.persist_workspace_tab_session_now(cx);
        cx.notify();
    }

    /// Immediately hides the native macOS topmost bot dock overlay (if mounted) and clears any
    /// hovered state mirrored from it.
    pub fn hide_native_full_view_bot_dock_overlay(&mut self) {
        if let Some(ref key) = self.bot_fusion.native_bot_dock_hover_key {
            let _ = crate::components::bloub_avatar::set_live_avatar_group_hover(key, false);
        }
        #[cfg(target_os = "macos")]
        {
            if let Some(ref mut overlay) = self.bot_fusion.native_bot_dock_overlay {
                overlay.set_hidden(true);
            }
            self.bot_fusion.native_bot_dock_last_commit = None;
        }
        crate::components::bots::bot_dock_overlay::clear_dock_avatar_frame();
    }

    /// Drains click and hover transitions posted by the native macOS floating bot dock overlay
    /// layered above live `WKWebView` tabs.
    #[cfg(target_os = "macos")]
    pub(crate) fn drain_native_full_view_bot_dock_events(&mut self, cx: &mut Context<Self>) {
        let (clicked, hover_change) = match self.bot_fusion.native_bot_dock_overlay.as_ref() {
            Some(ov) => (ov.take_clicked(), ov.take_hover_change()),
            None => (false, None),
        };
        if let Some(hovered) = hover_change {
            if let Some(ref key) = self.bot_fusion.native_bot_dock_hover_key {
                if crate::components::bloub_avatar::set_live_avatar_group_hover(key, hovered) {
                    cx.notify();
                }
            }
        }
        if clicked {
            self.set_full_view_bot_dock_mode(FullViewBotDockMode::ComposerBar, cx);
        }
    }

    /// Synchronizes the native macOS sibling `NSView` bot dock overlay to match GPUI's exact
    /// bottom-right avatar + activity pill geometry and live animated avatar pixels over `WKWebView`.
    #[cfg(target_os = "macos")]
    #[allow(clippy::too_many_arguments)]
    fn sync_native_full_view_bot_dock_overlay(
        &mut self,
        window: &Window,
        cluster_bounds: Bounds<Pixels>,
        avatar_slot_bounds: Bounds<Pixels>,
        pill_bounds: Option<Bounds<Pixels>>,
        instance_key: &str,
        hover_key: &str,
        fallback_seed: &str,
        bot_initials: &str,
        grad_top: u32,
        grad_bot: u32,
        is_bot_chat: bool,
        is_group_chat: bool,
        group_member_seeds: &[(
            String,
            Option<fabushi_ui_specs::contracts::avatar::AvatarHue>,
            Option<String>,
        )],
        mood: fabushi_ui_specs::contracts::avatar::AvatarMood,
        pill_style: Option<&crate::components::bots::bot_dock_overlay::BotDockPillStyle>,
        cx: &mut Context<Self>,
    ) {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        use crate::components::bots::bot_dock_overlay::{
            compute_bot_dock_overlay_geometry, latest_dock_avatar_frame, premultiply_bgra8_for_cg,
            rasterize_fallback_plush_bgra, rasterize_group_plush_row_bgra,
            rasterize_peer_gradient_circle_bgra,
        };
        use crate::components::bots::macos_bot_dock_overlay::MacOsFullViewBotDockOverlay;

        if self.bot_fusion.native_bot_dock_hover_key.as_deref() != Some(hover_key) {
            if let Some(ref prev_key) = self.bot_fusion.native_bot_dock_hover_key {
                let _ = crate::components::bloub_avatar::set_live_avatar_group_hover(prev_key, false);
            }
            self.bot_fusion.native_bot_dock_hover_key = Some(hover_key.to_string());
        }

        let need_reattach = self
            .bot_fusion
            .native_bot_dock_overlay
            .as_ref()
            .is_none_or(|ov| !ov.matches_window(window));
        if need_reattach {
            self.bot_fusion.native_bot_dock_overlay = None;
            self.bot_fusion.native_bot_dock_last_commit = None;
            if let Some((ov, mut rx)) = MacOsFullViewBotDockOverlay::attach_to_window(window) {
                self.bot_fusion.native_bot_dock_overlay = Some(ov);
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    while rx.recv().await.is_some() {
                        while rx.try_recv().is_ok() {}
                        let alive = weak
                            .update(app, |this, entity_cx| {
                                this.drain_native_full_view_bot_dock_events(entity_cx);
                            })
                            .is_ok();
                        if !alive {
                            break;
                        }
                    }
                })
                .detach();
            }
        }

        let Some(ref mut overlay) = self.bot_fusion.native_bot_dock_overlay else {
            return;
        };
        let last_commit = &mut self.bot_fusion.native_bot_dock_last_commit;

        let vp = window.viewport_size();
        let viewport_size_bits = [f32::from(vp.width).to_bits(), f32::from(vp.height).to_bits()];
        let cluster_bits = bounds_to_bits(cluster_bounds);
        let avatar_slot_bits = bounds_to_bits(avatar_slot_bounds);
        let pill_bits = pill_bounds.map(bounds_to_bits);

        let scale = window.scale_factor().clamp(1.0, 3.0);
        let mut premul_owned: Option<(Vec<u8>, u32, u32)> = None;
        let mut image_sig: u64 = 0;
        let mut image_dims: Option<(u32, u32)> = None;
        let mut allow_throttle = false;
        let mut sprite_ox: f32 = 0.0;
        let mut sprite_oy: f32 = 0.0;
        let mut sprite_dw: f32 = 44.0;
        let mut sprite_dh: f32 = 44.0;
        let mut base_size: f32 = 44.0;
        let mut peer_initials_opt: Option<(&str, f32)> = None;
        let mut pending_commit: Option<NativeBotDockOverlayCommitState> = None;

        if is_group_chat {
            let h_px = ((44.0 * scale).round() as u32).clamp(44, 160);
            let fallback_row: Vec<(
                String,
                Option<fabushi_ui_specs::contracts::avatar::AvatarHue>,
                Option<String>,
            )>;
            let seeds_slice = if group_member_seeds.is_empty() {
                fallback_row = vec![(fallback_seed.to_string(), None, None)];
                fallback_row.as_slice()
            } else {
                group_member_seeds
            };
            let mut h = DefaultHasher::new();
            "group_dock_v1".hash(&mut h);
            h_px.hash(&mut h);
            mood.hash(&mut h);
            seeds_slice.hash(&mut h);
            let static_sig = h.finish();
            let candidate = NativeBotDockOverlayCommitState {
                instance_key: instance_key.to_string(),
                image_id: static_sig,
                width: h_px,
                height: h_px,
                viewport_size_bits,
                cluster_bounds_bits: cluster_bits,
                avatar_slot_bounds_bits: avatar_slot_bits,
                pill_bounds_bits: pill_bits,
                sprite_layout_bits: [0; 5],
                peer_initials: None,
                pill_style: pill_style.cloned(),
                visible: true,
            };
            if !overlay.is_hidden() && last_commit.as_ref() == Some(&candidate) {
                return;
            }
            let (buf, pw, ph, sig) = rasterize_group_plush_row_bgra(seeds_slice, mood, h_px);
            let aspect = if ph > 0 {
                (pw as f32) / (ph as f32)
            } else {
                1.0
            };
            sprite_dh = 44.0;
            sprite_dw = (44.0 * aspect).max(44.0);
            sprite_ox = (44.0 - sprite_dw) * 0.5;
            sprite_oy = 0.0;
            image_sig = sig;
            image_dims = Some((pw, ph));
            premul_owned = Some((buf, pw, ph));
            pending_commit = Some(candidate);
        } else if is_bot_chat {
            if let Some(captured) = latest_dock_avatar_frame(instance_key) {
                let sz = captured.image.size(0);
                let pw = sz.width.0.max(0) as u32;
                let ph = sz.height.0.max(0) as u32;
                if pw > 0 && ph > 0 {
                    let candidate = NativeBotDockOverlayCommitState {
                        instance_key: instance_key.to_string(),
                        image_id: captured.image_id,
                        width: pw,
                        height: ph,
                        viewport_size_bits,
                        cluster_bounds_bits: cluster_bits,
                        avatar_slot_bounds_bits: avatar_slot_bits,
                        pill_bounds_bits: pill_bits,
                        sprite_layout_bits: [
                            captured.offset_x.to_bits(),
                            captured.offset_y.to_bits(),
                            captured.draw_size.to_bits(),
                            captured.draw_size.to_bits(),
                            captured.base_size.to_bits(),
                        ],
                        peer_initials: None,
                        pill_style: pill_style.cloned(),
                        visible: true,
                    };
                    if !overlay.is_hidden() && last_commit.as_ref() == Some(&candidate) {
                        return;
                    }
                    allow_throttle =
                        crate::components::bloub_avatar::is_live_avatar_animating(instance_key);
                    sprite_ox = captured.offset_x;
                    sprite_oy = captured.offset_y;
                    sprite_dw = captured.draw_size;
                    sprite_dh = captured.draw_size;
                    base_size = captured.base_size;
                    image_sig = captured.image_id;
                    if overlay.can_skip_bitmap_prep(image_sig, pw, ph, allow_throttle) {
                        image_dims = Some((pw, ph));
                        pending_commit = Some(candidate);
                    } else if let Some(raw_bgra) = captured.image.as_bytes(0) {
                        let premul =
                            premultiply_bgra8_for_cg(raw_bgra, pw, ph, captured.clip_circle);
                        if !premul.is_empty() {
                            image_dims = Some((pw, ph));
                            premul_owned = Some((premul, pw, ph));
                            pending_commit = Some(candidate);
                        }
                    }
                }
            }
            if image_dims.is_none() {
                let plush_px: f32 = 44.0_f32 * 1.28_f32 * 1.15_f32;
                let px_sz = ((plush_px * scale).round() as u32).clamp(64, 192);
                let mut h = DefaultHasher::new();
                "fallback_plush_v1".hash(&mut h);
                fallback_seed.hash(&mut h);
                mood.hash(&mut h);
                px_sz.hash(&mut h);
                let static_sig = h.finish();
                let candidate = NativeBotDockOverlayCommitState {
                    instance_key: instance_key.to_string(),
                    image_id: static_sig,
                    width: px_sz,
                    height: px_sz,
                    viewport_size_bits,
                    cluster_bounds_bits: cluster_bits,
                    avatar_slot_bounds_bits: avatar_slot_bits,
                    pill_bounds_bits: pill_bits,
                    sprite_layout_bits: [0; 5],
                    peer_initials: None,
                    pill_style: pill_style.cloned(),
                    visible: true,
                };
                if !overlay.is_hidden() && last_commit.as_ref() == Some(&candidate) {
                    return;
                }
                let (buf, pw, ph, sig) =
                    rasterize_fallback_plush_bgra(fallback_seed, None, None, mood, px_sz);
                let off = (44.0_f32 - plush_px) * 0.5_f32;
                allow_throttle = false;
                base_size = 44.0;
                sprite_ox = off;
                sprite_oy = off;
                sprite_dw = plush_px;
                sprite_dh = plush_px;
                image_sig = sig;
                image_dims = Some((pw, ph));
                premul_owned = Some((buf, pw, ph));
                pending_commit = Some(candidate);
            }
        } else {
            let px_sz = ((44.0_f32 * scale).round() as u32).clamp(44, 160);
            if !bot_initials.trim().is_empty() {
                peer_initials_opt =
                    Some((bot_initials.trim(), (44.0_f32 * 0.44_f32).max(9.0_f32)));
            }
            let peer_initials_key =
                peer_initials_opt.map(|(s, f)| (s.to_string(), (f * 10.0).round() as u32));
            let mut h = DefaultHasher::new();
            "peer_grad_v1".hash(&mut h);
            grad_top.hash(&mut h);
            grad_bot.hash(&mut h);
            px_sz.hash(&mut h);
            let static_sig = h.finish();
            let candidate = NativeBotDockOverlayCommitState {
                instance_key: instance_key.to_string(),
                image_id: static_sig,
                width: px_sz,
                height: px_sz,
                viewport_size_bits,
                cluster_bounds_bits: cluster_bits,
                avatar_slot_bounds_bits: avatar_slot_bits,
                pill_bounds_bits: pill_bits,
                sprite_layout_bits: [0; 5],
                peer_initials: peer_initials_key,
                pill_style: pill_style.cloned(),
                visible: true,
            };
            if !overlay.is_hidden() && last_commit.as_ref() == Some(&candidate) {
                return;
            }
            let (buf, pw, ph, sig) =
                rasterize_peer_gradient_circle_bgra(grad_top, grad_bot, px_sz);
            image_sig = sig;
            image_dims = Some((pw, ph));
            premul_owned = Some((buf, pw, ph));
            pending_commit = Some(candidate);
        }

        let Some(geom) = compute_bot_dock_overlay_geometry(
            cluster_bounds,
            avatar_slot_bounds,
            pill_bounds,
            sprite_ox,
            sprite_oy,
            sprite_dw,
            sprite_dh,
            base_size,
        ) else {
            overlay.set_hidden(true);
            *last_commit = None;
            return;
        };
        let premul_ref = premul_owned
            .as_ref()
            .map(|(buf, pw, ph)| (buf.as_slice(), *pw, *ph));
        if overlay.sync(
            geom,
            image_sig,
            image_dims,
            premul_ref,
            allow_throttle,
            peer_initials_opt,
            pill_style,
        ) {
            *last_commit = pending_commit;
        }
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
                .filter(|c| c.deleted_at_ms.is_none() && c.creator_bot_user_id == Some(buid))
                .map(|c| {
                    let (kind_label, kind_code) = match c.kind {
                        CreationKind::Book => (tr_str(&lang, "图书", "Book").to_string(), "book"),
                        CreationKind::Music => {
                            (tr_str(&lang, "音乐", "Music").to_string(), "music")
                        }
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
        let Some(action) = self
            .inspector
            .update(cx, |insp, _| insp.take_openbot_action())
        else {
            return;
        };
        self.execute_openbot_inspector_action(action, cx);
    }

    /// Executes a single `OpenBotInspectorAction` from either `ContextInspector` or companion views.
    pub fn execute_openbot_inspector_action(
        &mut self,
        action: OpenBotInspectorAction,
        cx: &mut Context<Self>,
    ) {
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
                self.open_marketplace_tab(
                    crate::views::content_hub::MarketplaceNavTab::Plugins,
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
                self.active_panel =
                    ActiveWorkspacePanel::ContentHub(ContentHubSection::MyCreations);
                self.content_hub.update(cx, |hub, hcx| {
                    hub.set_section(ContentHubSection::MyCreations);
                    hcx.notify();
                });
                cx.notify();
            }
            OpenBotInspectorAction::UpdateChatInfo { title, about } => {
                if let Some(cid) = active_chat {
                    let trimmed_title = title.trim();
                    self.bot_browser
                        .group_orchestrator
                        .configs
                        .entry(cid)
                        .or_default()
                        .instructions = about.clone();
                    if !trimmed_title.is_empty() {
                        let next_title = trimmed_title.to_string();
                        let init = crate::views::app_shell::shell_truth::derive_initials(&next_title);
                        if let Some(rc) = self.session_sync.rich_chats_by_id.get_mut(&cid) {
                            rc.title = next_title.clone();
                            rc.about = Some(about.clone());
                            self.client.local_store.upsert_cached_rich_chat(rc.clone());
                        }
                        self.client
                            .local_store
                            .update_cached_dialog_title(cid, next_title.clone());
                        self.sidebar.update(cx, |sb, sbcx| {
                            if let Some(d) = sb.dialogs.iter_mut().find(|d| d.id == cid) {
                                d.peer_name = next_title.clone();
                                if !init.is_empty() {
                                    d.avatar_initials = init.clone();
                                }
                                sbcx.notify();
                            }
                        });
                        self.stage.update(cx, |st, scx| {
                            if st.active_chat_id == Some(cid) {
                                st.chat_title = next_title.clone();
                                if !init.is_empty() {
                                    st.chat_avatar_initials = init.clone();
                                }
                                scx.notify();
                            }
                        });
                        self.inspector.update(cx, |insp, icx| {
                            insp.profile.name = next_title.clone();
                            if !init.is_empty() {
                                insp.profile.avatar_initials = init.clone();
                            }
                            insp.profile.bio = about.clone();
                            icx.notify();
                        });
                    } else {
                        self.stage.update(cx, |st, scx| {
                            if st.active_chat_id == Some(cid) {
                                st.chat_title = title.clone();
                                scx.notify();
                            }
                        });
                    }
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
                                    Ok(_) => {
                                        tr_str(&lang_owned, "已保存群聊信息", "Saved channel info")
                                            .to_string()
                                    }
                                    Err(e) => format!(
                                        "{}: {e}",
                                        tr_str(&lang_owned, "保存失败", "Save failed")
                                    ),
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
                                        tr_str(
                                            &lang_owned,
                                            "已更新本群主理人",
                                            "Updated channel lead"
                                        )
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
                if let Some(cid) = active_chat {
                    let active_thread_id = {
                        let st = self.stage.read(cx);
                        if st.active_chat_id == Some(cid) && !st.draft_side_chat {
                            st.active_thread_id.clone()
                        } else {
                            None
                        }
                    };
                    if let (Some(host), Some(target)) = (
                        self.bot_browser.local_fabushi.clone(),
                        self.resolve_fabushi_bot_target(cid, cx),
                    ) {
                        let engine = if target.bot_user_id
                            == gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID
                        {
                            host.core_engine()
                        } else {
                            host.engine_for_bot(Some(target.bot_user_id))
                        };
                        let session_id = crate::views::app_shell::shell_bot_browser::local_fabushi_session_id(
                            cid,
                            target.bot_user_id,
                            active_thread_id.as_deref(),
                        );
                        let uid_str = self.session_sync.user_id.map(|u| u.to_string());
                        let bot_id_str = target.bot_user_id.to_string();
                        let bot_name = target.display_name.clone();
                        let runtime = self.client.runtime().clone();
                        let lang_owned = lang.clone();
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            let res = runtime
                                .spawn(async move {
                                    engine
                                        .compact_session_async(
                                            &session_id,
                                            uid_str.as_deref(),
                                            Some(cid as i64),
                                            Some(&bot_id_str),
                                            Some(&bot_name),
                                            None,
                                            None,
                                            None,
                                            gpui_telegram_agent::hermes::context::ContextCompactionReason::Manual,
                                        )
                                        .await
                                        .map_err(|e| e.to_string())
                                })
                                .await
                                .map_err(|e| e.to_string())
                                .and_then(|inner| inner);
                            let _ = weak.update(app, |shell, cx| {
                                shell.bot_fusion.compacting_status = None;
                                match res {
                                    Ok(state) => {
                                        shell.refresh_chat_context_usage(cid, cx);
                                        let msg = if lang_owned.starts_with("zh") {
                                            format!(
                                                "上下文已压缩（当前约 {} tokens）",
                                                state.usage.used_tokens
                                            )
                                        } else {
                                            format!(
                                                "Context compacted (~{} tokens)",
                                                state.usage.used_tokens
                                            )
                                        };
                                        shell.show_chat_toast(cid, msg, 2400, cx);
                                    }
                                    Err(err) => {
                                        let msg = if lang_owned.starts_with("zh") {
                                            format!("上下文压缩失败：{err}")
                                        } else {
                                            format!("Context compaction failed: {err}")
                                        };
                                        shell.show_chat_toast(cid, msg, 2800, cx);
                                    }
                                }
                                cx.notify();
                            });
                        })
                        .detach();
                        self.show_chat_toast(
                            cid,
                            tr_str(&lang, "正在压缩当前会话上下文…", "Compacting conversation context…")
                                .to_string(),
                            1800,
                            cx,
                        );
                    } else {
                        self.bot_fusion.compacting_status = None;
                        self.show_chat_toast(
                            cid,
                            tr_str(
                                &lang,
                                "当前对话没有活跃的本地会话可压缩",
                                "No active local session to compact",
                            )
                            .to_string(),
                            2200,
                            cx,
                        );
                    }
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
                        st.clear_side_chats_for_chat(cid);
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
                                        tr_str(
                                            &lang_owned,
                                            "聊天历史已删除",
                                            "Chat history deleted",
                                        )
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
                        Some(hex) => {
                            format!("{}: {hex}", tr_str(&lang, "气泡颜色已更新", "Chat color"))
                        }
                        None => tr_str(&lang, "已恢复默认气泡颜色", "Reset chat color").to_string(),
                    };
                    self.show_chat_toast(cid, msg, 1600, cx);
                }
            }
            OpenBotInspectorAction::SetBotBusyMode(mode) => {
                let normalized = if mode.trim().eq_ignore_ascii_case("queue") {
                    "queue".to_string()
                } else {
                    "steer".to_string()
                };
                let target_bot_id = self
                    .active_fabushi_bot_for_fusion(cx)
                    .map(|b| b.bot_user_id)
                    .or_else(|| self.effective_inspector_bot_id(cx).map(|id| id as i64));
                if let Some(bid) = target_bot_id.filter(|&id| id > 0) {
                    let mut policy = self.resolve_effective_bot_runtime_policy(bid);
                    policy.busy_mode = normalized.clone();
                    if let Ok(saved) = self
                        .ensure_fabushi_harness()
                        .bot_policies()
                        .save(bid as u64, policy)
                    {
                        self.inspector.update(cx, |insp, icx| {
                            insp.apply_bot_runtime_policy(&saved);
                            icx.notify();
                        });
                    }
                }
                if let Some(cid) = active_chat {
                    let label = if normalized == "queue" {
                        tr_str(&lang, "排队发送", "Queue while busy")
                    } else {
                        tr_str(&lang, "实时引导", "Steer live turn")
                    };
                    self.show_chat_toast(
                        cid,
                        format!("{}: {label}", tr_str(&lang, "忙碌消息策略已保存", "Busy mode saved")),
                        1800,
                        cx,
                    );
                }
            }
            OpenBotInspectorAction::SetBotAllowAutonomousMoments(allowed) => {
                let target_bot_id = self
                    .active_fabushi_bot_for_fusion(cx)
                    .map(|b| b.bot_user_id)
                    .or_else(|| self.effective_inspector_bot_id(cx).map(|id| id as i64));
                if let Some(bid) = target_bot_id.filter(|&id| id > 0) {
                    let mut policy = self.resolve_effective_bot_runtime_policy(bid);
                    policy.allow_autonomous_moments = allowed;
                    if let Ok(saved) = self
                        .ensure_fabushi_harness()
                        .bot_policies()
                        .save(bid as u64, policy)
                    {
                        self.inspector.update(cx, |insp, icx| {
                            insp.apply_bot_runtime_policy(&saved);
                            icx.notify();
                        });
                    }
                }
                if let Some(cid) = active_chat {
                    let msg = if allowed {
                        tr_str(
                            &lang,
                            "已允许该助手分享高价值自主动态",
                            "Auto Insights enabled for this assistant",
                        )
                    } else {
                        tr_str(
                            &lang,
                            "已关闭该助手的自主发动态",
                            "Auto Insights disabled for this assistant",
                        )
                    };
                    self.show_chat_toast(cid, msg.to_string(), 1800, cx);
                }
            }
            OpenBotInspectorAction::SetBotPermissions {
                access,
                computer_use,
                allow_automation,
            } => {
                let access_level = fabushi_harness::security::BotAccessLevel::parse(&access);
                let approval_mode = match access_level {
                    fabushi_harness::security::BotAccessLevel::Full => "autonomous",
                    fabushi_harness::security::BotAccessLevel::Workspace => "strict",
                    fabushi_harness::security::BotAccessLevel::Ask => "prompt",
                };
                let active_fab = self.active_fabushi_bot_for_fusion(cx);
                let target_bot_id = active_fab
                    .as_ref()
                    .map(|b| b.bot_user_id)
                    .or_else(|| self.effective_inspector_bot_id(cx).map(|id| id as i64));
                if let Some(bot_uid) = target_bot_id.filter(|&id| id > 0) {
                    let mut policy = self.resolve_effective_bot_runtime_policy(bot_uid);
                    policy.access_level = access_level;
                    policy.computer_use = computer_use;
                    policy.allow_local_scripts = allow_automation;
                    if let Ok(saved) = self
                        .ensure_fabushi_harness()
                        .bot_policies()
                        .save(bot_uid as u64, policy)
                    {
                        self.apply_bot_runtime_policy_to_local_host(bot_uid, &saved, true);
                        self.inspector.update(cx, |insp, icx| {
                            insp.apply_bot_runtime_policy(&saved);
                            icx.notify();
                        });
                    }

                    let bot_id = bot_uid as u64;
                    let viewer_owns_bot = active_fab.as_ref().is_some_and(|fab| {
                        self.session_sync
                            .user_id
                            .is_some_and(|uid| fab.owner_user_id == uid as i64)
                    });
                    if viewer_owns_bot {
                        self.handle_inspector_action(
                            InspectorAction::PatchFabushiBot {
                                bot_id,
                                req:
                                    gpui_telegram_proto::miniapp_contracts::PatchFabushiBotRequest {
                                        approval_mode: Some(approval_mode.to_string()),
                                        ..Default::default()
                                    },
                            },
                            cx,
                        );
                    }
                    let current_cua_policy = self
                        .computers
                        .bot_profiles
                        .get(&bot_id)
                        .map(|p| p.approval_mode);
                    let desired_policy = if !computer_use {
                        Some(gpui_telegram_proto::ComputerRunPolicy::Disabled)
                    } else if current_cua_policy
                        == Some(gpui_telegram_proto::ComputerRunPolicy::Disabled)
                    {
                        Some(gpui_telegram_proto::ComputerRunPolicy::AskEveryTime)
                    } else {
                        None
                    };
                    if let Some(policy) = desired_policy {
                        let req = gpui_telegram_proto::UpdateBotComputerRequest {
                            approval_mode: Some(policy),
                            ..Default::default()
                        };
                        self.persist_bot_computer_profile(bot_id, req, false, cx);
                    }
                }
                if let Some(cid) = active_chat {
                    let level_label = match access_level {
                        fabushi_harness::security::BotAccessLevel::Workspace => {
                            tr_str(&lang, "仅工作区", "Workspace only")
                        }
                        fabushi_harness::security::BotAccessLevel::Ask => {
                            tr_str(&lang, "先询问", "Ask first")
                        }
                        fabushi_harness::security::BotAccessLevel::Full => {
                            tr_str(&lang, "完全访问", "Full access")
                        }
                    };
                    let msg = if lang.starts_with("zh") {
                        format!(
                            "权限已保存并生效：{} · Computer Use {} · 本地脚本 {}",
                            level_label,
                            if computer_use { "开" } else { "关" },
                            if allow_automation { "开" } else { "关" }
                        )
                    } else {
                        format!(
                            "Permissions saved & active: {} · Computer Use {} · Scripts {}",
                            level_label,
                            if computer_use { "On" } else { "Off" },
                            if allow_automation { "On" } else { "Off" }
                        )
                    };
                    self.show_chat_toast(cid, msg, 2200, cx);
                }
            }
            OpenBotInspectorAction::SetBotBackupModels {
                auto_failover,
                models,
            } => {
                let target_bot_id = self
                    .active_fabushi_bot_for_fusion(cx)
                    .map(|b| b.bot_user_id)
                    .or_else(|| self.effective_inspector_bot_id(cx).map(|id| id as i64));
                if let Some(bid) = target_bot_id.filter(|&id| id > 0) {
                    let mut policy = self.resolve_effective_bot_runtime_policy(bid);
                    policy.backup_models_auto = auto_failover;
                    policy.backup_models = models;
                    if let Ok(saved) = self
                        .ensure_fabushi_harness()
                        .bot_policies()
                        .save(bid as u64, policy)
                    {
                        self.inspector.update(cx, |insp, icx| {
                            insp.apply_bot_runtime_policy(&saved);
                            icx.notify();
                        });
                        if let Some(cid) = active_chat {
                            let msg = if lang.starts_with("zh") {
                                format!(
                                    "备用模型已保存（自动切换：{}，已配 {} 个）",
                                    if saved.backup_models_auto { "开" } else { "关" },
                                    saved.backup_models.len()
                                )
                            } else {
                                format!(
                                    "Backup models saved (auto: {}, {} configured)",
                                    if saved.backup_models_auto { "on" } else { "off" },
                                    saved.backup_models.len()
                                )
                            };
                            self.show_chat_toast(cid, msg, 2000, cx);
                        }
                    }
                }
            }
            OpenBotInspectorAction::SetBotFolders {
                additional_folders,
                excluded_folders,
            } => {
                let target_bot_id = self
                    .active_fabushi_bot_for_fusion(cx)
                    .map(|b| b.bot_user_id)
                    .or_else(|| self.effective_inspector_bot_id(cx).map(|id| id as i64));
                if let Some(bid) = target_bot_id.filter(|&id| id > 0) {
                    let mut policy = self.resolve_effective_bot_runtime_policy(bid);
                    policy.additional_folders = additional_folders;
                    policy.excluded_folders = excluded_folders;
                    if let Ok(saved) = self
                        .ensure_fabushi_harness()
                        .bot_policies()
                        .save(bid as u64, policy)
                    {
                        self.apply_bot_runtime_policy_to_local_host(bid, &saved, false);
                        self.inspector.update(cx, |insp, icx| {
                            insp.apply_bot_runtime_policy(&saved);
                            icx.notify();
                        });
                        if let Some(cid) = active_chat {
                            let msg = if lang.starts_with("zh") {
                                format!(
                                    "目录权限已生效（额外目录 {} 个，排除目录 {} 个）",
                                    saved.additional_folders.len(),
                                    saved.excluded_folders.len()
                                )
                            } else {
                                format!(
                                    "Folder rules active ({} additional, {} excluded)",
                                    saved.additional_folders.len(),
                                    saved.excluded_folders.len()
                                )
                            };
                            self.show_chat_toast(cid, msg, 2000, cx);
                        }
                    }
                }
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
                        format!(
                            "{}: {policy}",
                            tr_str(&lang, "浏览器权限", "Browser access")
                        ),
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
                            tr_str(
                                &lang,
                                "已开启频道记忆隔离",
                                "Channel memory isolation enabled",
                            )
                        } else {
                            tr_str(
                                &lang,
                                "已关闭频道记忆隔离",
                                "Channel memory isolation disabled",
                            )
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
                        None => tr_str(&lang, "已恢复成员头像拼贴", "Reset to member cluster")
                            .to_string(),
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
            OpenBotInspectorAction::OpenBotMarkdownDoc {
                bot_user_id,
                doc_kind,
            } => {
                self.open_bot_markdown_doc_in_side_panel(bot_user_id, doc_kind, cx);
            }
            OpenBotInspectorAction::FollowUpActivityTopic { title, summary: _ } => {
                if self.inspector.read(cx).floating_card_mode {
                    self.set_floating_profile_card_open(false, cx);
                }
                let is_zh = lang.starts_with("zh");
                let prefix = if is_zh {
                    format!("关于「{}」：", title.trim())
                } else {
                    format!("Regarding \"{}\": ", title.trim())
                };
                self.composer.update(cx, |c, ccx| {
                    let existing = c.text();
                    let merged = if existing.trim().is_empty() {
                        prefix.clone()
                    } else {
                        format!("{existing}\n{prefix}")
                    };
                    c.set_text(merged);
                    ccx.notify();
                });
                if let Some(cid) = active_chat {
                    self.show_chat_toast(
                        cid,
                        tr_str(&lang, "已在输入框填入跟进主题", "Prefilled follow-up topic")
                            .to_string(),
                        1600,
                        cx,
                    );
                }
            }
            OpenBotInspectorAction::DeleteActivityTopic {
                topic_id,
                event_ids,
            } => {
                if let Some(fab) = self.active_fabushi_bot_for_fusion(cx) {
                    let bid_str = canonical_bot_key(&fab);
                    let store = self.ensure_fabushi_harness().activity_store();
                    let _ = store.delete_topic(&bid_str, &topic_id);
                    if !event_ids.is_empty() {
                        let _ = store.delete_events_for_bot(&bid_str, &event_ids);
                    }
                    if self
                        .bot_fusion
                        .selected_companion_activity_topic_id
                        .as_deref()
                        == Some(topic_id.as_str())
                    {
                        self.bot_fusion.selected_companion_activity_topic_id = None;
                    }
                    self.refresh_active_bot_fusion_snapshot(cx);
                    if let Some(cid) = active_chat {
                        self.show_chat_toast(
                            cid,
                            tr_str(&lang, "已删除活动记录", "Deleted activity record").to_string(),
                            1800,
                            cx,
                        );
                    }
                }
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
        let ob = pal.openbot_palette();
        let lang = self.active_lang_id().to_string();
        let is_zh = lang.starts_with("zh");
        let target = self.side_panel_settings_target(cx);
        let hdr_layout = self
            .bot_fusion
            .side_panel
            .compute_header_layout(target, width_px, is_zh);
        let open_tabs = self.bot_fusion.side_panel.open_tabs.clone();
        let miniapp_tabs: Vec<(String, String, String, bool)> = self
            .bot_fusion
            .side_panel
            .miniapp_tabs
            .iter()
            .map(|t| {
                (
                    t.instance_id.clone(),
                    t.app_title.clone(),
                    t.bot_username.clone(),
                    t.is_plugin_tab(cx),
                )
            })
            .collect();
        let active_miniapp_id = self.bot_fusion.side_panel.active_miniapp_tab_id.clone();
        let custom_tabs: Vec<(String, WorkspaceCustomTabKind, String)> = self
            .bot_fusion
            .side_panel
            .custom_tabs
            .iter()
            .map(|t| (t.id.clone(), t.kind, t.title.clone()))
            .collect();
        let active_custom_id = self.bot_fusion.side_panel.active_custom_tab_id.clone();
        let is_on_new_tab = self.bot_fusion.side_panel.is_on_new_tab();
        let active_top = self.bot_fusion.side_panel.active_top_tab;
        let has_split = self.bot_fusion.side_panel.split_bottom_pane.is_some();
        let add_open = self.bot_fusion.side_panel.add_menu_open;
        let more_open = self.bot_fusion.side_panel.more_menu_open;
        let has_tabs = hdr_layout.more_btn_visible || !miniapp_tabs.is_empty();
        let full_view_hovered = self.bot_fusion.side_panel.full_view_btn_hovered;
        let detached_browser_ids = self.floating_tabs.detached_browser_tab_ids();
        let browser_pane_open = open_tabs.contains(&SidePanelPaneKind::Browser)
            || active_top == Some(SidePanelPaneKind::Browser)
            || self.bot_fusion.side_panel.split_bottom_pane == Some(SidePanelPaneKind::Browser);
        let page_tabs_shown = self.bot_fusion.side_panel.browser_page_tabs_shown;
        let owned_browser_ids = self.bot_fusion.side_panel.browser_tab_ids.clone();
        let owned_active_browser_id = self
            .bot_fusion
            .side_panel
            .active_browser_tab_id
            .clone()
            .filter(|id| owned_browser_ids.contains(id) && !detached_browser_ids.contains(id))
            .or_else(|| {
                owned_browser_ids
                    .iter()
                    .find(|id| !detached_browser_ids.contains(*id))
                    .cloned()
            });
        let browser_header_tabs: Vec<(String, String, bool, bool, String)> = if browser_pane_open {
            self.browser_workspace
                .as_ref()
                .map(|bw| {
                    let r = bw.read(cx);
                    owned_browser_ids
                        .iter()
                        .filter(|id| !detached_browser_ids.contains(*id))
                        .filter_map(|id| r.session.tab_by_id(id))
                        .map(|t| {
                            (
                                t.id.clone(),
                                t.display_title(is_zh),
                                owned_active_browser_id.as_deref() == Some(t.id.as_str()),
                                t.loading,
                                t.url.clone(),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        let showing_bot = maximized && self.bot_fusion.side_panel.full_view_showing_bot;

        let mut tabs_row = div()
            .id("openbot-sidepanel-header-tabs")
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .flex()
            .items_end()
            .gap(px(2.0))
            .overflow_hidden()
            .drag_over::<TabDragPayload>(move |style, payload: &TabDragPayload, _, _| {
                if matches!(payload.source, TabDragSource::FloatingWindow { .. }) {
                    style
                        .bg(rgba(0x4C8DFF24))
                        .rounded(px(6.0))
                } else {
                    style
                }
            })
            .on_drop::<TabDragPayload>(cx.listener(|this, payload: &TabDragPayload, _, cx| {
                this.handle_drop_tab_to_side_panel(payload.clone(), cx);
            }));

        // Render docked Mini App & Plugin (.fapp) tabs side-by-side (draggable into chat or left contacts)
        for (midx, (mid, mtitle, mbot, is_plugin)) in miniapp_tabs.iter().enumerate() {
            let is_active = !showing_bot && active_miniapp_id.as_deref() == Some(mid.as_str());
            let is_plugin = *is_plugin;
            let mid_sel = mid.clone();
            let mid_close = mid.clone();
            let tab_badge = if is_plugin {
                tr_str(&lang, "插件", "Plugin")
            } else {
                tr_str(&lang, "小程序", "Mini App")
            };
            let drag_payload = TabDragPayload {
                source: TabDragSource::SidePanelMiniApp {
                    instance_id: mid.clone(),
                },
                title: mtitle.clone(),
                subtitle: crate::views::content_hub::app_store_view::sanitize_miniapp_bot_username(
                    mbot,
                )
                .map(|h| format!("@{h}"))
                .unwrap_or_default(),
                badge: tab_badge.to_string(),
            };
            let tab_icon = if is_plugin {
                IconName::MarketplacePlug
            } else {
                IconName::HubAppStore
            };
            let tab_icon_color = if is_plugin {
                if is_active {
                    rgba(0x16A34AFF)
                } else {
                    rgba(0x16A34ABB)
                }
            } else if is_active {
                ob.accent()
            } else {
                ob.text_muted()
            };
            let mtab_el = div()
                .id(("openbot-sp-miniapp-tab", midx))
                .cursor_pointer()
                .h(px(if is_active { 32.0 } else { 28.0 }))
                .max_w(px(196.0))
                .min_w(px(92.0))
                .px(px(8.0))
                .mb(px(if is_active { 0.0 } else { 5.0 }))
                .when(is_active, |el| {
                    el.rounded_t(px(8.0))
                        .bg(ob.bg_canvas())
                        .border_t_1()
                        .border_l_1()
                        .border_r_1()
                        .border_color(ob.border_hairline())
                })
                .when(!is_active, |el| {
                    el.rounded(px(8.0)).hover(|s| s.bg(ob.bg_control_hover()))
                })
                .flex()
                .items_center()
                .justify_between()
                .gap(px(5.0))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.select_side_panel_miniapp_tab(mid_sel.clone(), cx);
                }))
                .on_drag(drag_payload, |payload: &TabDragPayload, _offset, _, cx| {
                    cx.new(|_| TabDragGhostView::from_payload(payload))
                })
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .child(tg_icon_rgba(tab_icon, 13.0, tab_icon_color))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.5))
                                .font_weight(if is_active {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if is_active {
                                    ob.text_primary()
                                } else {
                                    ob.text_secondary()
                                })
                                .child(mtitle.clone()),
                        )
                        .when(is_plugin, |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(4.5))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(rgba(0x16A34A22))
                                    .text_size(px(9.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0x16A34A))
                                    .child(tr_str(&lang, "插件", "Plugin")),
                            )
                        }),
                )
                .child(
                    div()
                        .id(("openbot-sp-miniapp-tab-close", midx))
                        .cursor_pointer()
                        .w(px(16.0))
                        .h(px(16.0))
                        .rounded_full()
                        .hover(|s| s.bg(ob.hover()))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.close_side_panel_miniapp_tab(mid_close.clone(), cx);
                            }),
                        )
                        .child(openbot_stage_icon(
                            OpenBotStageIcon::Close,
                            10.0,
                            ob.text_muted(),
                        )),
                );

            if is_active {
                tabs_row = tabs_row.child(
                    div()
                        .h_full()
                        .flex()
                        .items_end()
                        .child(render_tab_concave_fillet(
                            true,
                            8.0,
                            ob.bg_canvas(),
                            ob.border_hairline(),
                        ))
                        .child(mtab_el)
                        .child(render_tab_concave_fillet(
                            false,
                            8.0,
                            ob.bg_canvas(),
                            ob.border_hairline(),
                        )),
                );
            } else {
                tabs_row = tabs_row.child(mtab_el);
            }
        }

        // Render custom workspace tabs (Page / Terminal / Presentation)
        for (cidx, (cid, ckind, ctitle)) in custom_tabs.iter().enumerate() {
            let is_active = !showing_bot && active_custom_id.as_deref() == Some(cid.as_str());
            let cid_sel = cid.clone();
            let cid_close = cid.clone();
            let ctab_badge = match ckind {
                WorkspaceCustomTabKind::Page => tr_str(&lang, "页面", "Page"),
                WorkspaceCustomTabKind::Terminal => tr_str(&lang, "终端", "Terminal"),
                WorkspaceCustomTabKind::Presentation => tr_str(&lang, "演示", "Deck"),
            };
            let drag_payload = TabDragPayload {
                source: TabDragSource::SidePanelCustomTab {
                    tab_id: cid.clone(),
                },
                title: ctitle.clone(),
                subtitle: String::new(),
                badge: ctab_badge.to_string(),
            };
            let ctab_el = div()
                .id(("openbot-sp-custom-tab", cidx))
                .cursor_pointer()
                .h(px(if is_active { 32.0 } else { 28.0 }))
                .max_w(px(154.0))
                .min_w(px(84.0))
                .px(px(8.0))
                .mb(px(if is_active { 0.0 } else { 5.0 }))
                .when(is_active, |el| {
                    el.rounded_t(px(8.0))
                        .bg(ob.bg_canvas())
                        .border_t_1()
                        .border_l_1()
                        .border_r_1()
                        .border_color(ob.border_hairline())
                })
                .when(!is_active, |el| {
                    el.rounded(px(8.0)).hover(|s| s.bg(ob.bg_control_hover()))
                })
                .flex()
                .items_center()
                .justify_between()
                .gap(px(5.0))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.select_side_panel_custom_tab(cid_sel.clone(), cx);
                }))
                .on_drag(drag_payload, |payload: &TabDragPayload, _offset, _, cx| {
                    cx.new(|_| TabDragGhostView::from_payload(payload))
                })
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .child(openbot_stage_icon(
                            ckind.stage_icon(),
                            13.0,
                            if is_active {
                                ob.text_primary()
                            } else {
                                ob.text_muted()
                            },
                        ))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.5))
                                .font_weight(if is_active {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if is_active {
                                    ob.text_primary()
                                } else {
                                    ob.text_secondary()
                                })
                                .child(ctitle.clone()),
                        ),
                )
                .child(
                    div()
                        .id(("openbot-sp-custom-tab-close", cidx))
                        .cursor_pointer()
                        .w(px(16.0))
                        .h(px(16.0))
                        .rounded_full()
                        .hover(|s| s.bg(ob.hover()))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.close_side_panel_custom_tab(cid_close.clone(), cx);
                            }),
                        )
                        .child(openbot_stage_icon(
                            OpenBotStageIcon::Close,
                            10.0,
                            ob.text_muted(),
                        )),
                );

            if is_active {
                tabs_row = tabs_row.child(
                    div()
                        .h_full()
                        .flex()
                        .items_end()
                        .child(render_tab_concave_fillet(
                            true,
                            8.0,
                            ob.bg_canvas(),
                            ob.border_hairline(),
                        ))
                        .child(ctab_el)
                        .child(render_tab_concave_fillet(
                            false,
                            8.0,
                            ob.bg_canvas(),
                            ob.border_hairline(),
                        )),
                );
            } else {
                tabs_row = tabs_row.child(ctab_el);
            }
        }

        for (idx, pane) in open_tabs
            .iter()
            .copied()
            .take(hdr_layout.visible_tabs_count)
            .enumerate()
        {
            if pane == SidePanelPaneKind::Browser && !browser_header_tabs.is_empty() {
                let browser_tab_max_w = if maximized { 210.0 } else { 196.0 };
                let rendered_tabs: Vec<(String, String, bool, bool, usize, String)> =
                    if page_tabs_shown {
                        browser_header_tabs
                            .iter()
                            .map(|(id, title, sel, loading, url)| {
                                (id.clone(), title.clone(), *sel, *loading, 1, url.clone())
                            })
                            .collect()
                    } else {
                        let active_entry = browser_header_tabs
                            .iter()
                            .find(|(_, _, sel, _, _)| *sel)
                            .or_else(|| browser_header_tabs.first());
                        active_entry
                            .map(|(id, title, _, loading, url)| {
                                vec![(
                                    id.clone(),
                                    title.clone(),
                                    true,
                                    *loading,
                                    browser_header_tabs.len(),
                                    url.clone(),
                                )]
                            })
                            .unwrap_or_default()
                    };
                for (bidx, (btab_id, btitle, bis_selected, bloading, grouped_count, burl)) in
                    rendered_tabs.into_iter().enumerate()
                {
                    let is_active = !showing_bot
                        && active_top == Some(SidePanelPaneKind::Browser)
                        && bis_selected;
                    let tid_open = btab_id.clone();
                    let tid_close = btab_id.clone();
                    let close_whole_pane = !page_tabs_shown;
                    let drag_payload = TabDragPayload {
                        source: TabDragSource::SidePanelBrowserTab {
                            tab_id: btab_id.clone(),
                        },
                        title: btitle.clone(),
                        subtitle: browser_compact_host_label(&burl),
                        badge: tr_str(&lang, "网页", "Web").to_string(),
                    };
                    let btab_el = div()
                        .id(("openbot-sp-browser-page-tab", bidx))
                        .cursor_pointer()
                        .h(px(if is_active { 32.0 } else { 28.0 }))
                        .max_w(px(browser_tab_max_w))
                        .min_w(px(92.0))
                        .px(px(9.0))
                        .mb(px(if is_active { 0.0 } else { 5.0 }))
                        .when(is_active, |el| {
                            el.rounded_t(px(8.0))
                                .bg(ob.bg_canvas())
                                .border_t_1()
                                .border_l_1()
                                .border_r_1()
                                .border_color(ob.border_hairline())
                        })
                        .when(!is_active, |el| {
                            el.rounded(px(8.0)).hover(|s| s.bg(ob.bg_control_hover()))
                        })
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.bot_fusion.side_panel.active_browser_tab_id =
                                Some(tid_open.clone());
                            this.open_unified_side_panel_pane(SidePanelPaneKind::Browser, cx);
                            let bw = this.ensure_browser_workspace_background(cx);
                            bw.update(cx, |w, wcx| {
                                w.activate_tab(&tid_open, wcx);
                            });
                            this.sync_side_browser_pane_from_workspace(cx);
                        }))
                        .on_drag(drag_payload, |payload: &TabDragPayload, _offset, _, cx| {
                            cx.new(|_| TabDragGhostView::from_payload(payload))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(crate::views::browser::openbot_browser_icon(
                                    if bloading {
                                        crate::views::browser::OpenBotBrowserIcon::LoaderSpin
                                    } else {
                                        crate::views::browser::OpenBotBrowserIcon::Globe2
                                    },
                                    13.0,
                                    if is_active {
                                        ob.text_primary()
                                    } else {
                                        ob.text_muted()
                                    },
                                ))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.5))
                                        .font_weight(if is_active {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(if is_active {
                                            ob.text_primary()
                                        } else {
                                            ob.text_secondary()
                                        })
                                        .child(btitle),
                                )
                                .when(grouped_count > 1, |el| {
                                    el.child(
                                        div()
                                            .flex_shrink_0()
                                            .px(px(4.5))
                                            .h(px(16.0))
                                            .rounded_full()
                                            .bg(ob.bg_control())
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(10.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(ob.text_muted())
                                            .child(format!("{grouped_count}")),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .id(("openbot-sp-browser-page-tab-close", bidx))
                                .cursor_pointer()
                                .w(px(16.0))
                                .h(px(16.0))
                                .rounded_full()
                                .hover(|s| s.bg(ob.hover()))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        if close_whole_pane {
                                            this.close_unified_side_panel_tab(
                                                SidePanelPaneKind::Browser,
                                                cx,
                                            );
                                            return;
                                        }
                                        this.close_side_panel_browser_tab(&tid_close, cx);
                                    }),
                                )
                                .child(openbot_stage_icon(
                                    OpenBotStageIcon::Close,
                                    10.0,
                                    ob.text_muted(),
                                )),
                        );

                    if is_active {
                        tabs_row = tabs_row.child(
                            div()
                                .h_full()
                                .flex()
                                .items_end()
                                .child(render_tab_concave_fillet(
                                    true,
                                    8.0,
                                    ob.bg_canvas(),
                                    ob.border_hairline(),
                                ))
                                .child(btab_el)
                                .child(render_tab_concave_fillet(
                                    false,
                                    8.0,
                                    ob.bg_canvas(),
                                    ob.border_hairline(),
                                )),
                        );
                    } else {
                        tabs_row = tabs_row.child(btab_el);
                    }
                }
                continue;
            }
            let is_active = !showing_bot && active_top == Some(pane);
            let tab_unavailable = self.bot_fusion.side_panel.is_tab_unavailable(pane.as_str())
                || (pane == SidePanelPaneKind::Files && hdr_layout.unavailable_tab_flagged);
            let label: String = if pane == SidePanelPaneKind::Tasks {
                self.selected_background_watch_task()
                    .map(|t| t.title.clone())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| pane.localized_tab_label(target, is_zh).to_string())
            } else {
                pane.localized_tab_label(target, is_zh).to_string()
            };
            let tab_max_w = if pane == SidePanelPaneKind::Tasks {
                210.0
            } else {
                140.0
            };
            let pane_drag_payload = TabDragPayload {
                source: TabDragSource::SidePanelPane { pane },
                title: label.clone(),
                subtitle: String::new(),
                badge: pane.localized_tab_label(target, is_zh).to_string(),
            };
            let tab_el = div()
                .id(("openbot-sp-tab", idx))
                .cursor_pointer()
                .h(px(if is_active { 32.0 } else { 28.0 }))
                .max_w(px(tab_max_w))
                .min_w(px(76.0))
                .px(px(8.0))
                .mb(px(if is_active { 0.0 } else { 5.0 }))
                .when(tab_unavailable, |el| el.opacity(0.55))
                .when(is_active, |el| {
                    el.rounded_t(px(8.0))
                        .bg(ob.bg_canvas())
                        .border_t_1()
                        .border_l_1()
                        .border_r_1()
                        .border_color(ob.border_hairline())
                })
                .when(!is_active, |el| {
                    el.rounded(px(8.0)).hover(|s| s.bg(ob.bg_control_hover()))
                })
                .flex()
                .items_center()
                .justify_between()
                .gap(px(5.0))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_unified_side_panel_pane(pane, cx);
                }))
                .on_drag(pane_drag_payload, |payload: &TabDragPayload, _offset, _, cx| {
                    cx.new(|_| TabDragGhostView::from_payload(payload))
                })
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .child(tg_icon_rgba(
                            pane.icon(),
                            13.0,
                            if is_active {
                                ob.text_primary()
                            } else {
                                ob.text_muted()
                            },
                        ))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.5))
                                .font_weight(if is_active {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if is_active {
                                    ob.text_primary()
                                } else {
                                    ob.text_secondary()
                                })
                                .child(label),
                        )
                        .when(tab_unavailable, |el| {
                            el.child(
                                div()
                                    .px(px(4.0))
                                    .rounded(px(4.0))
                                    .bg(ob.bg_control())
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.warning())
                                    .child("!"),
                            )
                        }),
                )
                .child(
                    div()
                        .id(("openbot-sp-tab-close", idx))
                        .cursor_pointer()
                        .w(px(16.0))
                        .h(px(16.0))
                        .rounded_full()
                        .hover(|s| s.bg(ob.hover()))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.close_unified_side_panel_tab(pane, cx);
                            }),
                        )
                        .child(openbot_stage_icon(
                            OpenBotStageIcon::Close,
                            10.0,
                            ob.text_muted(),
                        )),
                );

            if is_active {
                tabs_row = tabs_row.child(
                    div()
                        .h_full()
                        .flex()
                        .items_end()
                        .child(render_tab_concave_fillet(
                            true,
                            8.0,
                            ob.bg_canvas(),
                            ob.border_hairline(),
                        ))
                        .child(tab_el)
                        .child(render_tab_concave_fillet(
                            false,
                            8.0,
                            ob.bg_canvas(),
                            ob.border_hairline(),
                        )),
                );
            } else {
                tabs_row = tabs_row.child(tab_el);
            }
        }

        // "+ 新标签页" tab when on New Tab page (clickable to switch back from Bot in Full View, image_4.png)
        if is_on_new_tab {
            let new_tab_active = !showing_bot;
            let new_tab_el = div()
                .id("openbot-sp-new-tab-pill")
                .cursor_pointer()
                .h(px(if new_tab_active { 32.0 } else { 28.0 }))
                .min_w(px(110.0))
                .max_w(px(156.0))
                .px(px(9.0))
                .mb(px(if new_tab_active { 0.0 } else { 5.0 }))
                .when(new_tab_active, |el| {
                    el.rounded_t(px(8.0))
                        .bg(ob.bg_canvas())
                        .border_t_1()
                        .border_l_1()
                        .border_r_1()
                        .border_color(ob.border_hairline())
                })
                .when(!new_tab_active, |el| {
                    el.rounded(px(8.0))
                        .bg(ob.bg_control())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                })
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.switch_full_view_to_tabs(cx);
                    }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .child(openbot_stage_icon(
                            OpenBotStageIcon::Plus,
                            12.5,
                            if new_tab_active {
                                ob.text_secondary()
                            } else {
                                ob.text_muted()
                            },
                        ))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.5))
                                .font_weight(if new_tab_active {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if new_tab_active {
                                    ob.text_primary()
                                } else {
                                    ob.text_secondary()
                                })
                                .child(tr_str(&lang, "新标签页", "New Tab")),
                        ),
                )
                .child(
                    div()
                        .id("openbot-sp-new-tab-close")
                        .cursor_pointer()
                        .w(px(16.0))
                        .h(px(16.0))
                        .rounded_full()
                        .hover(|s| s.bg(ob.hover()))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                if let Some(last_m) = this
                                    .bot_fusion
                                    .side_panel
                                    .miniapp_tabs
                                    .last()
                                    .map(|t| t.instance_id.clone())
                                {
                                    this.select_side_panel_miniapp_tab(last_m, cx);
                                } else if let Some(last_c) = this
                                    .bot_fusion
                                    .side_panel
                                    .custom_tabs
                                    .last()
                                    .map(|t| t.id.clone())
                                {
                                    this.select_side_panel_custom_tab(last_c, cx);
                                } else if let Some(last_p) =
                                    this.bot_fusion.side_panel.open_tabs.last().copied()
                                {
                                    this.open_unified_side_panel_pane(last_p, cx);
                                } else {
                                    this.close_unified_side_panel(cx);
                                }
                            }),
                        )
                        .child(openbot_stage_icon(
                            OpenBotStageIcon::Close,
                            10.0,
                            ob.text_muted(),
                        )),
                );
            if new_tab_active {
                tabs_row = tabs_row.child(
                    div()
                        .h_full()
                        .flex()
                        .items_end()
                        .child(render_tab_concave_fillet(
                            true,
                            8.0,
                            ob.bg_canvas(),
                            ob.border_hairline(),
                        ))
                        .child(new_tab_el)
                        .child(render_tab_concave_fillet(
                            false,
                            8.0,
                            ob.bg_canvas(),
                            ob.border_hairline(),
                        )),
                );
            } else {
                tabs_row = tabs_row.child(new_tab_el);
            }
        }

        if hdr_layout.overflow_chevron_visible {
            tabs_row = tabs_row.child(
                div()
                    .id("openbot-sp-hdr-overflow-chevron")
                    .h(px(24.0))
                    .px(px(6.0))
                    .mb(px(6.0))
                    .rounded(px(6.0))
                    .bg(ob.bg_control())
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .text_size(px(11.0))
                    .text_color(ob.text_muted())
                    .child(format!("▾ +{}", hdr_layout.hidden_tabs_count)),
            );
        }

        // Native browser `+` button sits immediately next to the last tab (图1 & 图3)
        tabs_row = tabs_row.child(
            div()
                .id("openbot-sp-hdr-add")
                .cursor_pointer()
                .w(px(26.0))
                .h(px(26.0))
                .mb(px(6.0))
                .ml(px(2.0))
                .rounded(px(7.0))
                .flex_shrink_0()
                .bg(if add_open {
                    ob.bg_control_hover()
                } else {
                    Rgba::default()
                })
                .hover(|s| s.bg(ob.bg_control_hover()))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        if this.bot_fusion.side_panel.full_view_showing_bot {
                            this.open_unified_side_panel_new_tab(cx);
                        } else if this.bot_fusion.side_panel.is_on_new_tab() {
                            this.bot_fusion.side_panel.add_menu_open =
                                !this.bot_fusion.side_panel.add_menu_open;
                            this.bot_fusion.side_panel.more_menu_open = false;
                            this.bot_fusion.side_panel.browser_page_menu_open = false;
                            cx.notify();
                        } else {
                            this.open_unified_side_panel_new_tab(cx);
                        }
                    }),
                )
                .child(openbot_stage_icon(
                    OpenBotStageIcon::Plus,
                    14.0,
                    ob.text_muted(),
                )),
        );

        // Fill remaining space with window drag region
        tabs_row = tabs_row.child(
            div()
                .flex_1()
                .h_full()
                .window_control_area(WindowControlArea::Drag),
        );

        let add_menu_popover = add_open.then(|| {
            let mut menu = div()
                .id("openbot-sp-add-menu")
                .w(px(196.0))
                .p(px(4.0))
                .rounded(px(10.0))
                .bg(ob.bg_surface())
                .border_1()
                .border_color(ob.border_strong_hairline())
                .shadow_lg()
                .flex()
                .flex_col()
                .gap(px(2.0));
            if browser_pane_open {
                menu = menu
                    .child(
                        div()
                            .id("openbot-sp-add-new-browser-tab")
                            .cursor_pointer()
                            .h(px(30.0))
                            .px(px(8.0))
                            .rounded(px(6.0))
                            .hover(|s| s.bg(ob.hover()))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.open_new_browser_tab_from_side_panel(false, cx);
                                }),
                            )
                            .child(crate::views::browser::openbot_browser_icon(
                                crate::views::browser::OpenBotBrowserIcon::Plus,
                                13.5,
                                ob.text_primary(),
                            ))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_primary())
                                    .child(if is_zh {
                                        "新建浏览器标签页"
                                    } else {
                                        "New browser tab"
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(1.0))
                            .my(px(3.0))
                            .bg(ob.border_hairline()),
                    );
            }
            for (idx, pane) in SidePanelPaneKind::ALL.iter().copied().enumerate() {
                menu = menu.child(
                    div()
                        .id(("openbot-sp-add-item", idx))
                        .cursor_pointer()
                        .h(px(30.0))
                        .px(px(8.0))
                        .rounded(px(6.0))
                        .hover(|s| s.bg(ob.hover()))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.open_unified_side_panel_pane(pane, cx);
                            }),
                        )
                        .child(tg_icon_rgba(pane.icon(), 13.5, ob.text_muted()))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(ob.text_primary())
                                .child(pane.launcher_label(target, is_zh)),
                        ),
                );
            }
            deferred(
                div()
                    .absolute()
                    .top(px(36.0))
                    .right(px(44.0))
                    .occlude()
                    .child(menu),
            )
            .with_priority(90)
        });

        let more_menu_popover = more_open.then(|| {
            let split_pane = match active_top {
                Some(SidePanelPaneKind::Files) => SidePanelPaneKind::Threads,
                _ => SidePanelPaneKind::Files,
            };
            let mut menu = div()
                .id("openbot-sp-more-menu")
                .w(px(210.0))
                .p(px(4.0))
                .rounded(px(10.0))
                .bg(ob.bg_surface())
                .border_1()
                .border_color(ob.border_strong_hairline())
                .shadow_lg()
                .flex()
                .flex_col()
                .gap(px(2.0));
            if browser_pane_open {
                menu = menu
                    .child(
                        div()
                            .id("openbot-sp-more-open-browser-full")
                            .cursor_pointer()
                            .h(px(30.0))
                            .px(px(8.0))
                            .rounded(px(6.0))
                            .hover(|s| s.bg(ob.hover()))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .text_size(px(12.5))
                            .text_color(ob.text_primary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.bot_fusion.side_panel.more_menu_open = false;
                                    this.open_browser_full_view_for_tab(None, cx);
                                }),
                            )
                            .child(crate::views::browser::openbot_browser_icon(
                                crate::views::browser::OpenBotBrowserIcon::Maximize2,
                                13.0,
                                ob.text_muted(),
                            ))
                            .child(if is_zh {
                                "在完整视图中打开"
                            } else {
                                "Open in full view"
                            }),
                    )
                    .child(
                        div()
                            .id("openbot-sp-more-toggle-page-tabs")
                            .cursor_pointer()
                            .h(px(30.0))
                            .px(px(8.0))
                            .rounded(px(6.0))
                            .hover(|s| s.bg(ob.hover()))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .text_size(px(12.5))
                            .text_color(ob.text_primary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_side_panel_browser_page_tabs(cx);
                                }),
                            )
                            .child(crate::views::browser::openbot_browser_icon(
                                if page_tabs_shown {
                                    crate::views::browser::OpenBotBrowserIcon::Group
                                } else {
                                    crate::views::browser::OpenBotBrowserIcon::Ungroup
                                },
                                13.0,
                                ob.text_muted(),
                            ))
                            .child(if page_tabs_shown {
                                if is_zh {
                                    "将页面合并在一个标签页中"
                                } else {
                                    "Combine pages in one tab"
                                }
                            } else if is_zh {
                                "以标签页显示页面"
                            } else {
                                "Show pages as tabs"
                            }),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(1.0))
                            .my(px(3.0))
                            .bg(ob.border_hairline()),
                    );
            }
            if !has_split {
                menu = menu.child(
                    div()
                        .id("openbot-sp-more-split-down")
                        .cursor_pointer()
                        .h(px(30.0))
                        .px(px(8.0))
                        .rounded(px(6.0))
                        .hover(|s| s.bg(ob.hover()))
                        .flex()
                        .items_center()
                        .text_size(px(12.5))
                        .text_color(ob.text_primary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.split_unified_side_panel_down(split_pane, cx);
                            }),
                        )
                        .child(tr_str(&lang, "向下拆分", "Split down")),
                );
            } else {
                menu = menu
                    .child(
                        div()
                            .id("openbot-sp-more-swap-split")
                            .cursor_pointer()
                            .h(px(30.0))
                            .px(px(8.0))
                            .rounded(px(6.0))
                            .hover(|s| s.bg(ob.hover()))
                            .flex()
                            .items_center()
                            .text_size(px(12.5))
                            .text_color(ob.text_primary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.bot_fusion.side_panel.swap_split_panes();
                                    this.bot_fusion.side_panel.more_menu_open = false;
                                    if this.is_side_panel_browser_visible() {
                                        this.notify_browser_surface_view_transition(cx);
                                    }
                                    this.sync_unified_side_panel_flags(cx);
                                    this.persist_workspace_tab_session_now(cx);
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(&lang, "上下互换分组", "Swap split panes")),
                    )
                    .child(
                        div()
                            .id("openbot-sp-more-close-split")
                            .cursor_pointer()
                            .h(px(30.0))
                            .px(px(8.0))
                            .rounded(px(6.0))
                            .hover(|s| s.bg(ob.hover()))
                            .flex()
                            .items_center()
                            .text_size(px(12.5))
                            .text_color(ob.text_primary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.bot_fusion.side_panel.more_menu_open = false;
                                    this.close_unified_side_panel_split(cx);
                                }),
                            )
                            .child(tr_str(&lang, "关闭下方拆分", "Close lower split")),
                    );
            }
            if has_tabs {
                menu = menu.child(
                    div()
                        .id("openbot-sp-more-launcher")
                        .cursor_pointer()
                        .h(px(30.0))
                        .px(px(8.0))
                        .rounded(px(6.0))
                        .hover(|s| s.bg(ob.hover()))
                        .flex()
                        .items_center()
                        .text_size(px(12.5))
                        .text_color(ob.text_secondary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.open_unified_side_panel_launcher(cx);
                            }),
                        )
                        .child(tr_str(&lang, "返回启动页", "Show launcher")),
                );
            }
            deferred(
                div()
                    .absolute()
                    .top(px(36.0))
                    .right(px(24.0))
                    .occlude()
                    .child(menu),
            )
            .with_priority(90)
        });

        let (
            bot_name_crumb,
            bot_initials_crumb,
            bot_fab_crumb,
            bot_chat_id_crumb,
            bot_is_bot_crumb,
            bot_activity_state_crumb,
        ) = {
            let st = self.stage.read(cx);
            (
                if st.chat_title.trim().is_empty() {
                    tr_str(&lang, "对话", "Chat").to_string()
                } else {
                    st.chat_title.clone()
                },
                st.chat_avatar_initials.clone(),
                st.active_fabushi_bot.clone(),
                st.active_chat_id.unwrap_or(0),
                st.is_bot_chat || st.active_fabushi_bot.is_some(),
                st.bot_activity_state.clone(),
            )
        };
        let full_view_tooltip = (!maximized && full_view_hovered).then(|| {
            deferred(
                div()
                    .id("openbot-sp-fullview-tooltip")
                    .absolute()
                    .top(px(36.0))
                    .right(px(36.0))
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(8.0))
                    .bg(ob.bg_surface())
                    .border_1()
                    .border_color(ob.border_strong_hairline())
                    .shadow(pal.popover_shadows())
                    .occlude()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .whitespace_nowrap()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_primary())
                            .child(tr_str(&lang, "进入全屏视图", "Enter full view")),
                    )
                    .child(
                        div()
                            .whitespace_nowrap()
                            .text_size(px(11.0))
                            .text_color(ob.text_muted())
                            .child("⇧⌘F"),
                    ),
            )
            .with_priority(95)
        });

        let tab_drop_border = rgb(pal.accent);
        let tab_drop_tint = TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.16);
        let mut slot = div()
            .id("openbot-right-panel-top-slot")
            .relative()
            .h(px(hdr_layout.height_px))
            .bg(ob.bg_frame())
            .px(px(8.0))
            .flex()
            .items_center()
            .gap(px(4.0))
            .drag_over::<TabDragPayload>(move |style, payload: &TabDragPayload, _, _| {
                if matches!(payload.source, TabDragSource::FloatingWindow { .. }) {
                    style
                        .rounded(px(8.0))
                        .bg(tab_drop_tint)
                        .border_2()
                        .border_color(tab_drop_border)
                } else {
                    style
                }
            })
            .on_drop::<TabDragPayload>(cx.listener(|this, payload: &TabDragPayload, _, cx| {
                this.handle_drop_tab_to_side_panel(payload.clone(), cx);
            }));

        if maximized {
            slot = slot.flex_1().min_w(px(0.0));
        } else {
            slot = slot.w(px(width_px)).flex_shrink_0();
        }

        if maximized {
            let (crumb_mood, crumb_act) =
                crate::views::stage::openbot_stage_chrome::activity_str_to_openbot_mood(
                    &bot_activity_state_crumb,
                );
            let crumb_working = !bot_activity_state_crumb.trim().is_empty()
                && !bot_activity_state_crumb.eq_ignore_ascii_case("idle");
            let crumb_avatar: AnyElement = if bot_is_bot_crumb {
                let seed = format!("bot_{}_{}", bot_chat_id_crumb, bot_name_crumb);
                crate::views::stage::openbot_stage_chrome::render_fabushi_plush_avatar_interactive(
                    format!("fullview-crumb-bot:{bot_chat_id_crumb}"),
                    None,
                    bot_fab_crumb.as_ref(),
                    &seed,
                    18.0,
                    crumb_mood,
                    crumb_act,
                    crumb_working,
                    crate::components::bloub_avatar::AvatarMotionMode::Hover,
                    false,
                    pal.mode.is_dark(),
                )
                .into_any_element()
            } else {
                div()
                    .w(px(18.0))
                    .h(px(18.0))
                    .rounded_full()
                    .bg(rgb(0x0A84FF))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(9.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0xFFFFFF))
                    .child(bot_initials_crumb)
                    .into_any_element()
            };
            let bot_pill = div()
                .id("openbot-sp-fullview-breadcrumb")
                .cursor_pointer()
                .h(px(if showing_bot { 32.0 } else { 28.0 }))
                .px(px(9.0))
                .mb(px(if showing_bot { 0.0 } else { 0.0 }))
                .when(showing_bot, |el| {
                    el.rounded_t(px(8.0))
                        .bg(ob.bg_canvas())
                        .border_t_1()
                        .border_l_1()
                        .border_r_1()
                        .border_color(ob.border_hairline())
                })
                .when(!showing_bot, |el| {
                    el.rounded(px(8.0)).hover(|s| s.bg(ob.bg_control_hover()))
                })
                .flex()
                .items_center()
                .gap(px(6.0))
                .flex_shrink_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.switch_full_view_to_bot(cx);
                    }),
                )
                .child(crumb_avatar)
                .child(
                    div()
                        .max_w(px(120.0))
                        .truncate()
                        .text_size(px(12.5))
                        .font_weight(if showing_bot {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if showing_bot {
                            ob.text_primary()
                        } else {
                            ob.text_secondary()
                        })
                        .child(bot_name_crumb),
                );
            slot = slot
                .child(if showing_bot {
                    div()
                        .h_full()
                        .flex()
                        .items_end()
                        .flex_shrink_0()
                        .child(render_tab_concave_fillet(
                            true,
                            8.0,
                            ob.bg_canvas(),
                            ob.border_hairline(),
                        ))
                        .child(bot_pill)
                        .child(render_tab_concave_fillet(
                            false,
                            8.0,
                            ob.bg_canvas(),
                            ob.border_hairline(),
                        ))
                        .into_any_element()
                } else {
                    bot_pill.into_any_element()
                })
                .child(
                    div()
                        .flex_shrink_0()
                        .px(px(2.0))
                        .flex()
                        .items_center()
                        .child(openbot_stage_icon(
                            OpenBotStageIcon::ChevronRight,
                            12.0,
                            ob.text_muted(),
                        )),
                );
        } else {
            slot = slot.child(
                div()
                    .w(px(1.0))
                    .h(px(18.0))
                    .mr(px(2.0))
                    .bg(ob.border_strong_hairline()),
            );
        }

        let show_hdr_more = has_tabs
            && !maximized
            && !(active_top == Some(SidePanelPaneKind::Browser)
                && active_custom_id.is_none()
                && !is_on_new_tab);
        let feed_is_active_top = !showing_bot
            && active_top == Some(SidePanelPaneKind::Feed)
            && active_custom_id.is_none()
            && self.bot_fusion.side_panel.active_miniapp_tab_id.is_none();
        let show_hdr_feed_quick = !feed_is_active_top;
        let feed_unread_count = self.apple_sidebar.read(cx).community_unread_count;

        slot.child(tabs_row)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(3.0))
                    .flex_shrink_0()
                    .when(show_hdr_feed_quick, |acts| {
                        acts.child(
                            div()
                                .id("openbot-sp-hdr-feed-quick")
                                .relative()
                                .cursor_pointer()
                                .h(px(26.0))
                                .px(px(7.0))
                                .rounded(px(7.0))
                                .bg(ob.bg_control())
                                .border_1()
                                .border_color(ob.border_hairline())
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.open_unified_side_panel_pane(
                                            SidePanelPaneKind::Feed,
                                            cx,
                                        );
                                    }),
                                )
                                .child(openbot_stage_icon(
                                    OpenBotStageIcon::Sparkles,
                                    12.5,
                                    ob.text_secondary(),
                                ))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_primary())
                                        .child(tr_str(&lang, "动态", "Feed")),
                                )
                                .when(feed_unread_count > 0, |pill| {
                                    pill.child(
                                        div()
                                            .w(px(5.0))
                                            .h(px(5.0))
                                            .rounded_full()
                                            .bg(ob.accent()),
                                    )
                                }),
                        )
                    })
                    .when(show_hdr_more, |acts| {
                        acts.child(
                            div()
                                .id("openbot-sp-hdr-more")
                                .cursor_pointer()
                                .w(px(28.0))
                                .h(px(28.0))
                                .rounded(px(7.0))
                                .bg(if more_open {
                                    ob.bg_control_hover()
                                } else {
                                    Rgba::default()
                                })
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.bot_fusion.side_panel.more_menu_open =
                                            !this.bot_fusion.side_panel.more_menu_open;
                                        this.bot_fusion.side_panel.add_menu_open = false;
                                        cx.notify();
                                    }),
                                )
                                .child(openbot_stage_icon(
                                    OpenBotStageIcon::MoreHorizontal,
                                    14.0,
                                    ob.text_muted(),
                                )),
                        )
                    })
                    .when(!maximized, |acts| {
                        acts.child(
                            div()
                                .id("openbot-sp-hdr-maximize")
                                .cursor_pointer()
                                .w(px(28.0))
                                .h(px(28.0))
                                .rounded(px(7.0))
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                                    if this.bot_fusion.side_panel.full_view_btn_hovered != *hovered
                                    {
                                        this.bot_fusion.side_panel.full_view_btn_hovered = *hovered;
                                        cx.notify();
                                    }
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_unified_side_panel_maximize(cx);
                                    }),
                                )
                                .child(openbot_stage_icon(
                                    OpenBotStageIcon::MaximizeDiagonal,
                                    14.0,
                                    ob.text_secondary(),
                                )),
                        )
                        .child(
                            div()
                                .id("hdr-side-panel-toggle-right")
                                .cursor_pointer()
                                .w(px(28.0))
                                .h(px(28.0))
                                .rounded(px(7.0))
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_unified_side_panel(cx);
                                    }),
                                )
                                .child(openbot_stage_icon(
                                    OpenBotStageIcon::PanelRight,
                                    15.0,
                                    ob.text_primary(),
                                )),
                        )
                    })
                    .when(maximized, |acts| {
                        acts.child(
                            div()
                                .id("openbot-sp-hdr-maximize")
                                .cursor_pointer()
                                .h(px(28.0))
                                .px(px(11.0))
                                .rounded_full()
                                .bg(ob.bg_control())
                                .border_1()
                                .border_color(ob.border_strong_hairline())
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap(px(6.0))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_primary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.exit_unified_side_panel_full_view(cx);
                                    }),
                                )
                                .child(openbot_stage_icon(
                                    OpenBotStageIcon::MaximizeDiagonal,
                                    12.5,
                                    ob.text_secondary(),
                                ))
                                .child(tr_str(&lang, "退出全屏视图", "Exit full view")),
                        )
                    }),
            )
            .when_some(full_view_tooltip, |el, tip| el.child(tip))
            .when_some(add_menu_popover, |el, pop| el.child(pop))
            .when_some(more_menu_popover, |el, pop| el.child(pop))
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
        self.render_unified_openbot_side_panel_with_occlusion(
            pal,
            workspace_avail_px,
            resolved_panel_width_px,
            effective_maximized,
            panel_height_px,
            false,
            false,
            cx,
        )
    }

    /// Renders the single unified dockable OpenBot Right `SidePanel` while accounting for
    /// shell-level occlusion so the native macOS fullscreen bot avatar overlay hides immediately
    /// behind modals, dropdowns, or drags.
    #[allow(clippy::too_many_arguments)]
    pub fn render_unified_openbot_side_panel_with_occlusion(
        &mut self,
        pal: &TdesktopThemePalette,
        workspace_avail_px: f32,
        resolved_panel_width_px: f32,
        effective_maximized: bool,
        panel_height_px: f32,
        native_bot_dock_occluded: bool,
        mount_floating_dock: bool,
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
            workspace_avail_px
                .max(resolved_panel_width_px)
                .max(SIDE_PANEL_ADAPTIVE_MIN_WIDTH_PX)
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
                            let default_w = match this.bot_fusion.side_panel.active_top_tab {
                                Some(SidePanelPaneKind::Browser) => BROWSER_SIDE_PANEL_DEFAULT,
                                Some(SidePanelPaneKind::Feed) => FEED_SIDE_PANEL_DEFAULT,
                                _ => SETTINGS_PANEL_DEFAULT,
                            };
                            this.bot_fusion.side_panel.state.width_px = default_w;
                            this.bot_fusion.side_panel.user_resized_width = false;
                            this.bot_fusion.side_panel.is_resizing_width = false;
                            this.bot_fusion.side_panel.resize_drag_start_x = None;
                            this.bot_fusion.side_panel.resize_pull_overshoot_px = 0.0;
                            this.persist_workspace_tab_session_now(cx);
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
        let pull_fullscreen_hint =
            (!maximized && is_resizing_now && pull_overshoot > 6.0).then(|| {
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
                                    tr_str(
                                        &lang,
                                        "继续左拉进入全屏视图",
                                        "Keep dragging left for Full View",
                                    )
                                }),
                        ),
                )
                .with_priority(90)
            });

        let active_miniapp_tab = self.bot_fusion.side_panel.active_miniapp_tab().cloned();
        let active_custom_tab = self.bot_fusion.side_panel.active_custom_tab().cloned();
        let is_macos_live = cfg!(target_os = "macos")
            && !crate::views::browser::BrowserWorkspace::is_headless_or_offline_env();
        let active_surface_is_live_wkwebview = if !is_macos_live {
            false
        } else if let Some(ref mtab) = active_miniapp_tab {
            mtab.webview
                .read(cx)
                .is_native_webview_actively_visible_for_overlay()
        } else if active_custom_tab.is_none()
            && (active_top == Some(SidePanelPaneKind::Browser)
                || bottom_pane == Some(SidePanelPaneKind::Browser))
        {
            let detached_browser_ids = self.floating_tabs.detached_browser_tab_ids();
            let owned_browser_ids = &self.bot_fusion.side_panel.browser_tab_ids;
            let has_owned_live_tab = self.browser_workspace.as_ref().is_some_and(|bw| {
                let r = bw.read(cx);
                let is_wk = r.active_engine == crate::views::browser::BrowserEngineKind::WkWebView;
                let not_occluded = !r.is_side_panel_occluded();
                let has_tab = owned_browser_ids.iter().any(|id| {
                    !detached_browser_ids.contains(id) && r.session.tab_by_id(id).is_some()
                });
                is_wk && not_occluded && has_tab
            });
            has_owned_live_tab
                && !self.bot_fusion.side_panel.browser_page_menu_open
                && !self.bot_fusion.side_panel.add_menu_open
                && !self.bot_fusion.side_panel.more_menu_open
        } else {
            false
        };
        let need_native_bot_dock_overlay =
            crate::components::bots::bot_dock_overlay::should_show_native_bot_dock_overlay(
                crate::components::bots::bot_dock_overlay::BotDockOverlayVisibilityInput {
                    is_macos_live,
                    is_authenticated: self.is_authenticated,
                    in_chats_panel: self.active_panel == ActiveWorkspacePanel::Chats,
                    side_panel_open: self.bot_fusion.side_panel.state.open,
                    maximized,
                    full_view_showing_bot: self.bot_fusion.side_panel.full_view_showing_bot,
                    dock_mode: self.bot_fusion.side_panel.full_view_bot_dock_mode,
                    active_surface_is_live_wkwebview,
                    occluded_by_shell: native_bot_dock_occluded
                        || self.bot_fusion.side_panel.add_menu_open
                        || self.bot_fusion.side_panel.more_menu_open
                        || self.bot_fusion.side_panel.browser_page_menu_open
                        || cx.has_active_drag()
                        || self.floating_tabs.resizing_window.is_some(),
                },
            );
        if !need_native_bot_dock_overlay {
            self.hide_native_full_view_bot_dock_overlay();
        }
        let reserve_miniapp_bottom_composer = maximized
            && is_macos_live
            && self.bot_fusion.side_panel.full_view_bot_dock_mode
                == FullViewBotDockMode::ComposerBar;
        let content_area: AnyElement = if let Some(mtab) = active_miniapp_tab {
            if reserve_miniapp_bottom_composer {
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .h_full()
                    .pb(px(76.0))
                    .bg(ob.bg_canvas())
                    .flex()
                    .flex_col()
                    .child(mtab.webview.clone())
                    .into_any_element()
            } else {
                mtab.webview.clone().into_any_element()
            }
        } else if let Some(ctab) = active_custom_tab {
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
                                                            if this.is_side_panel_browser_visible()
                                                            {
                                                                this.notify_browser_surface_view_transition(cx);
                                                            }
                                                            this.sync_unified_side_panel_flags(cx);
                                                            this.persist_workspace_tab_session_now(cx);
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

        let floating_bot_dock = maximized.then(|| {
            self.render_full_view_floating_bot_dock(pal, &lang, need_native_bot_dock_overlay, cx)
        });
        let floating_dock_overlay = mount_floating_dock
            .then(|| {
                let metrics =
                    crate::views::app_shell::shell_floating_dock::compute_floating_dock_layout_metrics(
                        clamped_w,
                        maximized,
                    );
                self.render_global_floating_dock_overlay_in_host(metrics, cx)
            })
            .flatten();

        let side_drop_border = rgb(pal.accent);
        let side_drop_tint = TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.08);
        let mut panel = div()
            .id("app-shell-unified-openbot-sidepanel")
            .relative()
            .h_full()
            .bg(ob.bg_canvas())
            .when(!maximized, |el| {
                el.border_l_1().border_color(ob.border_hairline())
            })
            .flex()
            .flex_row()
            .overflow_hidden()
            .drag_over::<TabDragPayload>(move |style, payload: &TabDragPayload, _, _| {
                if matches!(payload.source, TabDragSource::FloatingWindow { .. }) {
                    style
                        .border_2()
                        .border_color(side_drop_border)
                        .bg(side_drop_tint)
                } else {
                    style
                }
            })
            .on_drop::<TabDragPayload>(cx.listener(|this, payload: &TabDragPayload, _, cx| {
                this.handle_drop_tab_to_side_panel(payload.clone(), cx);
            }));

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
            .when_some(floating_dock_overlay, |p, dock_ov| p.child(dock_ov))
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
        let ob = pal.openbot_palette();
        let query = self.bot_fusion.side_panel.new_tab_search_query.clone();
        let focused = self.bot_fusion.side_panel.new_tab_search_focused;
        let q_trimmed = query.trim();
        let q_lower = q_trimmed.to_ascii_lowercase();
        let is_zh = lang.starts_with("zh");

        let shared_names = self.current_shared_file_names(cx);
        let search_engine = self.active_browser_search_engine();
        let primary_route =
            classify_side_panel_new_tab_query(q_trimmed, search_engine, &shared_names);
        let cta_label = match primary_route {
            Some(SidePanelNewTabRoute::OpenUrl(_)) => tr_str(lang, "访问", "Open"),
            Some(SidePanelNewTabRoute::WebSearch { .. }) => tr_str(lang, "搜索", "Search"),
            Some(SidePanelNewTabRoute::OpenFiles { .. })
            | Some(SidePanelNewTabRoute::OpenCustomTab(_))
            | Some(SidePanelNewTabRoute::OpenBotMarkdownDoc(_))
            | Some(SidePanelNewTabRoute::OpenPane(_)) => tr_str(lang, "打开", "Open"),
            None => tr_str(lang, "搜索", "Search"),
        };

        let search_placeholder = tr_str(
            lang,
            "搜索网页、文件或输入 URL",
            "Search web, files, or enter URL",
        );

        let suggestions = self.build_side_panel_new_tab_suggestions(lang, cx);
        let selected_idx = if suggestions.is_empty() {
            0
        } else {
            self.bot_fusion
                .side_panel
                .new_tab_selected_suggestion_idx
                .min(suggestions.len().saturating_sub(1))
        };

        let suggestions_card = (!suggestions.is_empty()).then(|| {
            let mut list = div()
                .id("sidepanel-new-tab-suggestions")
                .w_full()
                .py(px(4.0))
                .rounded(px(12.0))
                .bg(ob.bg_surface())
                .border_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_col();

            for (idx, item) in suggestions.into_iter().enumerate() {
                let is_selected = !q_trimmed.is_empty() && idx == selected_idx;
                let row_icon = match item.kind {
                    SidePanelOmniboxItemKind::WebSearch => OpenBotStageIcon::Search,
                    SidePanelOmniboxItemKind::DirectUrl
                    | SidePanelOmniboxItemKind::OpenTab
                    | SidePanelOmniboxItemKind::History
                    | SidePanelOmniboxItemKind::BrowserPane => OpenBotStageIcon::Globe,
                    SidePanelOmniboxItemKind::SharedFile | SidePanelOmniboxItemKind::FilesPane => {
                        OpenBotStageIcon::FileText
                    }
                    SidePanelOmniboxItemKind::WorkspaceTool(WorkspaceCustomTabKind::Page) => {
                        OpenBotStageIcon::FileText
                    }
                    SidePanelOmniboxItemKind::WorkspaceTool(WorkspaceCustomTabKind::Terminal) => {
                        OpenBotStageIcon::Terminal
                    }
                    SidePanelOmniboxItemKind::WorkspaceTool(
                        WorkspaceCustomTabKind::Presentation,
                    ) => OpenBotStageIcon::Presentation,
                    SidePanelOmniboxItemKind::FeedPane => OpenBotStageIcon::Sparkles,
                    SidePanelOmniboxItemKind::MiniAppsPane => OpenBotStageIcon::Blocks,
                    SidePanelOmniboxItemKind::PluginsPane => OpenBotStageIcon::Puzzle,
                };
                let icon_color = if is_selected
                    || matches!(
                        item.kind,
                        SidePanelOmniboxItemKind::WebSearch | SidePanelOmniboxItemKind::DirectUrl
                    ) {
                    ob.accent()
                } else {
                    ob.text_muted()
                };
                let action_for_click = item.action.clone();
                let forget_url = item.forget_history_url.clone();
                let row_id = SharedString::from(item.id.clone());

                list = list.child(
                    div()
                        .id(row_id)
                        .mx(px(4.0))
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .bg(if is_selected {
                            ob.bg_control_hover()
                        } else {
                            Rgba::default()
                        })
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(9.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.execute_side_panel_omnibox_action(
                                    action_for_click.clone(),
                                    cx,
                                );
                            }),
                        )
                        .child(
                            div()
                                .w(px(22.0))
                                .h(px(22.0))
                                .rounded(px(6.0))
                                .bg(ob.bg_control())
                                .flex()
                                .items_center()
                                .justify_center()
                                .flex_shrink_0()
                                .child(openbot_stage_icon(row_icon, 13.0, icon_color)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .items_baseline()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_size(px(13.0))
                                        .font_weight(if is_selected {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(ob.text_primary())
                                        .child(item.title),
                                )
                                .when(!item.subtitle.is_empty(), |r| {
                                    r.child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .truncate()
                                            .text_size(px(11.5))
                                            .text_color(ob.text_muted())
                                            .child(item.subtitle),
                                    )
                                }),
                        )
                        .when(!item.badge.is_empty(), |r| {
                            r.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(5.0))
                                    .bg(ob.bg_control())
                                    .text_size(px(10.5))
                                    .text_color(ob.text_secondary())
                                    .child(item.badge),
                            )
                        })
                        .when_some(forget_url, |r, url_to_forget| {
                            let forget_id = SharedString::from(format!("nt-forget-{idx}"));
                            r.child(
                                div()
                                    .id(forget_id)
                                    .flex_shrink_0()
                                    .w(px(20.0))
                                    .h(px(20.0))
                                    .rounded(px(5.0))
                                    .hover(|s| s.bg(ob.bg_control()))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            if let Some(ref host) = this.bot_browser.cef_host {
                                                let _ = host.forget_history(&url_to_forget);
                                            }
                                            if let Some(ref bw) = this.browser_workspace {
                                                bw.update(cx, |w, wcx| {
                                                    let _ =
                                                        w.cef_host().forget_history(&url_to_forget);
                                                    w.session
                                                        .history
                                                        .retain(|h| h.url != url_to_forget);
                                                    wcx.notify();
                                                });
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .child(openbot_stage_icon(
                                        OpenBotStageIcon::Close,
                                        11.0,
                                        ob.text_muted(),
                                    )),
                            )
                        }),
                );
            }
            list
        });

        #[derive(Clone, Copy)]
        enum NewTabAction {
            Feed,
            Page,
            Terminal,
            Presentation,
            Browser,
            Files,
            MiniApps,
            Plugins,
        }

        let all_cards: &[(
            &'static str,
            OpenBotStageIcon,
            &'static str,
            &'static str,
            NewTabAction,
        )] = &[
            (
                "newtab-open-feed",
                OpenBotStageIcon::Sparkles,
                "动态",
                "Feed",
                NewTabAction::Feed,
            ),
            (
                "newtab-open-page",
                OpenBotStageIcon::FileText,
                "新建页面",
                "New Page",
                NewTabAction::Page,
            ),
            (
                "newtab-open-terminal",
                OpenBotStageIcon::Terminal,
                "终端",
                "Terminal",
                NewTabAction::Terminal,
            ),
            (
                "newtab-open-presentation",
                OpenBotStageIcon::Presentation,
                "新建演示文稿",
                "New Deck",
                NewTabAction::Presentation,
            ),
            (
                "newtab-open-browser",
                OpenBotStageIcon::Globe,
                "浏览器",
                "Browser",
                NewTabAction::Browser,
            ),
            (
                "newtab-open-files",
                OpenBotStageIcon::FileText,
                "文件",
                "Files",
                NewTabAction::Files,
            ),
            (
                "newtab-open-miniapps",
                OpenBotStageIcon::Blocks,
                "小程序",
                "Mini Apps",
                NewTabAction::MiniApps,
            ),
            (
                "newtab-open-plugins",
                OpenBotStageIcon::Puzzle,
                "插件",
                "Plugins",
                NewTabAction::Plugins,
            ),
        ];
        let filtered: Vec<_> = all_cards
            .iter()
            .copied()
            .filter(|(_, _, zh, en, act)| {
                q_lower.is_empty()
                    || zh.to_ascii_lowercase().contains(&q_lower)
                    || en.to_ascii_lowercase().contains(&q_lower)
                    || (matches!(act, NewTabAction::Feed)
                        && ("moments".contains(&q_lower)
                            || "社区".contains(&q_lower)
                            || "信息流".contains(&q_lower)))
                    || (matches!(act, NewTabAction::Plugins)
                        && ("fapp".contains(&q_lower)
                            || ".fapp".contains(&q_lower)
                            || "离线".contains(&q_lower)))
            })
            .collect();

        let cols = if maximized || panel_width_px >= 600.0 {
            3
        } else if panel_width_px >= 340.0 {
            2
        } else {
            1
        };
        let is_compact_panel = panel_width_px < 360.0 && !maximized;
        let mut grid = div().w_full().flex().flex_col().gap(px(10.0));
        for chunk in filtered.chunks(cols) {
            let mut row = div().w_full().flex().items_center().gap(px(10.0));
            for &(id, icon, zh_lbl, en_lbl, act) in chunk {
                let lbl = if is_zh { zh_lbl } else { en_lbl };
                row = row.child(
                    div()
                        .id(id)
                        .flex_1()
                        .min_w(px(0.0))
                        .h(px(if is_compact_panel { 56.0 } else { 64.0 }))
                        .px(px(if is_compact_panel { 12.0 } else { 14.0 }))
                        .rounded(px(12.0))
                        .bg(ob.bg_surface())
                        .border_1()
                        .border_color(ob.border_hairline())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.bot_fusion.side_panel.new_tab_search_focused = false;
                                match act {
                                    NewTabAction::Feed => {
                                        this.open_unified_side_panel_pane(
                                            SidePanelPaneKind::Feed,
                                            cx,
                                        );
                                    }
                                    NewTabAction::Page => {
                                        this.open_side_panel_custom_tab(
                                            WorkspaceCustomTabKind::Page,
                                            cx,
                                        );
                                    }
                                    NewTabAction::Terminal => {
                                        this.open_side_panel_custom_tab(
                                            WorkspaceCustomTabKind::Terminal,
                                            cx,
                                        );
                                    }
                                    NewTabAction::Presentation => {
                                        this.open_side_panel_custom_tab(
                                            WorkspaceCustomTabKind::Presentation,
                                            cx,
                                        );
                                    }
                                    NewTabAction::Browser => {
                                        this.open_unified_side_panel_pane(
                                            SidePanelPaneKind::Browser,
                                            cx,
                                        );
                                    }
                                    NewTabAction::Files => {
                                        this.open_unified_side_panel_pane(
                                            SidePanelPaneKind::Files,
                                            cx,
                                        );
                                    }
                                    NewTabAction::MiniApps => {
                                        this.open_unified_side_panel_pane(
                                            SidePanelPaneKind::MiniApps,
                                            cx,
                                        );
                                    }
                                    NewTabAction::Plugins => {
                                        this.open_unified_side_panel_pane(
                                            SidePanelPaneKind::Plugins,
                                            cx,
                                        );
                                    }
                                }
                            }),
                        )
                        .child(
                            div()
                                .w(px(34.0))
                                .h(px(34.0))
                                .rounded(px(9.0))
                                .bg(ob.bg_control())
                                .flex()
                                .items_center()
                                .justify_center()
                                .flex_shrink_0()
                                .child(openbot_stage_icon(icon, 16.0, ob.text_secondary())),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_primary())
                                .child(lbl),
                        ),
                );
            }
            for _ in chunk.len()..cols {
                row = row.child(div().flex_1().min_w(px(0.0)).h(px(if is_compact_panel {
                    56.0
                } else {
                    64.0
                })));
            }
            grid = grid.child(row);
        }

        let card_col = div()
            .id("openbot-side-panel-launcher")
            .w_full()
            .max_w(px(if maximized || panel_width_px >= 600.0 {
                580.0
            } else {
                440.0
            }))
            .mx_auto()
            .px(px(if is_compact_panel { 16.0 } else { 24.0 }))
            .pt(px(if maximized { 72.0 } else { 28.0 }))
            .pb(px(if maximized { 110.0 } else { 28.0 }))
            .flex()
            .flex_col()
            .gap(px(14.0))
            // Pill Smart-Routing Search / URL omnibox
            .child(
                div()
                    .id("sidepanel-new-tab-search")
                    .w_full()
                    .h(px(44.0))
                    .px(px(14.0))
                    .rounded_full()
                    .bg(ob.bg_surface())
                    .border_1()
                    .border_color(if focused {
                        ob.accent()
                    } else {
                        ob.border_strong_hairline()
                    })
                    .cursor_text()
                    .flex()
                    .items_center()
                    .gap(px(9.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            crate::components::ui::notify_caret_activity();
                            this.blur_side_terminals(cx);
                            this.bot_fusion.side_panel.new_tab_search_focused = true;
                            this.composer.update(cx, |c, ccx| {
                                c.is_input_focused = false;
                                ccx.notify();
                            });
                            cx.notify();
                        }),
                    )
                    .child(openbot_stage_icon(
                        OpenBotStageIcon::Search,
                        15.0,
                        if focused {
                            ob.accent()
                        } else {
                            ob.text_muted()
                        },
                    ))
                    .child(crate::components::ui::render_unified_single_line_input(
                        &query,
                        None,
                        search_placeholder,
                        focused,
                        false,
                        false,
                        13.5,
                        crate::components::ui::ImeAnchorKey::SidePanelSearch,
                        pal,
                    ))
                    .when(!q_trimmed.is_empty(), |box_el| {
                        box_el.child(
                            div()
                                .id("sidepanel-new-tab-search-go")
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(3.5))
                                .rounded_full()
                                .bg(rgb(0x0A84FF))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xFFFFFF))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.submit_side_panel_new_tab_search(cx);
                                    }),
                                )
                                .child(cta_label),
                        )
                    }),
            )
            // Codex-style live suggestions (web search, URL, tabs, history, shared files)
            .when_some(suggestions_card, |col, card| col.child(card))
            .when(!filtered.is_empty(), |col| {
                col.child(
                    div()
                        .w_full()
                        .pt(px(4.0))
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .child(
                            div()
                                .px(px(2.0))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_muted())
                                .child(tr_str(lang, "打开", "Open")),
                        )
                        .child(grid),
                )
            })
            .when(!maximized, |col| {
                col.child(
                    div().pt(px(6.0)).flex().justify_center().child(
                        div()
                            .id("newtab-enter-fullview-cta")
                            .cursor_pointer()
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded_full()
                            .bg(ob.bg_surface())
                            .border_1()
                            .border_color(ob.border_hairline())
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_unified_side_panel_maximize(cx);
                                }),
                            )
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::MaximizeDiagonal,
                                12.5,
                                ob.text_secondary(),
                            ))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(ob.text_secondary())
                                    .child(tr_str(lang, "进入全屏视图", "Enter full view")),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(ob.text_dim())
                                    .child("⇧⌘F"),
                            ),
                    ),
                )
            });

        div()
            .id("sidepanel-new-tab-scroll")
            .flex_1()
            .w_full()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .items_center()
            .child(card_col)
            .into_any_element()
    }

    /// Renders interactive Markdown Page / SOUL.md / MEMORY.md, real OS PTY Terminal, and Presentation custom workspace tabs.
    pub(crate) fn render_side_panel_custom_tab_body(
        &mut self,
        tab: &WorkspaceCustomTab,
        panel_w_px: f32,
        panel_h_px: f32,
        pal: &TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if tab.kind == WorkspaceCustomTabKind::Page {
            return self.render_side_panel_markdown_page_tab(tab, pal, lang, cx);
        }
        let ob = pal.openbot_palette();
        let focused = self.bot_fusion.side_panel.custom_tab_editor_focused;
        let tab_id = tab.id.clone();

        let toolbar = div()
            .h(px(40.0))
            .px(px(14.0))
            .flex_shrink_0()
            .border_b_1()
            .border_color(ob.border_hairline())
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .child(openbot_stage_icon(
                        tab.kind.stage_icon(),
                        14.0,
                        ob.text_secondary(),
                    ))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .child(tab.title.clone()),
                    ),
            )
            .child(
                div()
                    .id("custom-tab-send-to-chat")
                    .cursor_pointer()
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(px(7.0))
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .hover(|s| s.bg(ob.bg_control_hover()))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ob.text_primary())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.send_active_custom_tab_to_chat(cx);
                        }),
                    )
                    .child(tr_str(lang, "发送到对话", "Send to Chat")),
            );

        match tab.kind {
            WorkspaceCustomTabKind::Page => unreachable!("handled above"),
            WorkspaceCustomTabKind::Terminal => {
                if !self.bot_fusion.side_terminal_sessions.contains_key(&tab.id) {
                    self.spawn_side_panel_pty_terminal(&tab.id, &tab.title, cx);
                }
                self.sync_side_terminal_size(&tab.id, panel_w_px, panel_h_px, cx);
                let (term_view_opt, shell_name, cwd_display, is_alive) = self
                    .bot_fusion
                    .side_terminal_sessions
                    .get(&tab.id)
                    .map(|h| {
                        let sh = std::path::Path::new(&h.shell)
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or(&h.shell)
                            .to_string();
                        let alive = h.pty.as_ref().is_some_and(|p| p.is_alive());
                        (Some(h.view.clone()), sh, h.cwd.clone(), alive)
                    })
                    .unwrap_or_else(|| (None, "sh".to_string(), tab.terminal_cwd.clone(), false));
                let home = resolve_user_home_dir();
                let short_cwd = if cwd_display == home {
                    "~".to_string()
                } else if let Some(rest) = cwd_display.strip_prefix(&format!("{home}/")) {
                    format!("~/{rest}")
                } else {
                    cwd_display
                };
                let tid_clear = tab_id.clone();
                let tid_restart = tab_id.clone();
                let tid_focus = tab_id.clone();
                let reserve_term_composer_spacer = self.bot_fusion.side_panel.state.maximized
                    && self.bot_fusion.side_panel.full_view_bot_dock_mode
                        == FullViewBotDockMode::ComposerBar;

                let term_toolbar = div()
                    .h(px(40.0))
                    .px(px(14.0))
                    .flex_shrink_0()
                    .bg(ob.bg_canvas())
                    .border_b_1()
                    .border_color(ob.border_hairline())
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap(px(7.0))
                            .child(
                                div()
                                    .w(px(7.0))
                                    .h(px(7.0))
                                    .rounded_full()
                                    .flex_shrink_0()
                                    .bg(rgb(if is_alive { 0x22C55E } else { 0xF59E0B })),
                            )
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::Terminal,
                                14.0,
                                ob.text_secondary(),
                            ))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.text_primary())
                                    .child(format!("{shell_name} · {short_cwd}")),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .flex_shrink_0()
                            .child(
                                div()
                                    .id("custom-terminal-clear-btn")
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(4.0))
                                    .rounded(px(7.0))
                                    .bg(ob.bg_control())
                                    .border_1()
                                    .border_color(ob.border_hairline())
                                    .hover(|s| s.bg(ob.bg_control_hover()))
                                    .text_size(px(11.5))
                                    .text_color(ob.text_secondary())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            if let Some(h) = this
                                                .bot_fusion
                                                .side_terminal_sessions
                                                .get(&tid_clear)
                                            {
                                                let v = h.view.clone();
                                                let pty = h.pty.clone();
                                                v.update(cx, |tv, tvcx| {
                                                    tv.clear_active_screen();
                                                    tv.is_focused = true;
                                                    tvcx.notify();
                                                });
                                                if let Some(p) = pty {
                                                    let _ = p.write_all(b"\x0c");
                                                }
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "清屏", "Clear")),
                            )
                            .child(
                                div()
                                    .id("custom-terminal-restart-btn")
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(4.0))
                                    .rounded(px(7.0))
                                    .bg(ob.bg_control())
                                    .border_1()
                                    .border_color(ob.border_hairline())
                                    .hover(|s| s.bg(ob.bg_control_hover()))
                                    .text_size(px(11.5))
                                    .text_color(ob.text_secondary())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.restart_side_panel_pty_terminal(&tid_restart, cx);
                                        }),
                                    )
                                    .child(tr_str(lang, "重启", "Restart")),
                            )
                            .child(
                                div()
                                    .id("custom-tab-send-to-chat")
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .rounded(px(7.0))
                                    .bg(ob.bg_control())
                                    .border_1()
                                    .border_color(ob.border_hairline())
                                    .hover(|s| s.bg(ob.bg_control_hover()))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_primary())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.send_active_custom_tab_to_chat(cx);
                                        }),
                                    )
                                    .child(tr_str(lang, "发送到对话", "Send to Chat")),
                            ),
                    );

                let term_bg = match pal.mode {
                    crate::views::tdesktop_theme::TdesktopThemeMode::Day => 0x0F172A,
                    _ => 0x0B1120,
                };
                div()
                    .id("custom-terminal-pty-root")
                    .flex_1()
                    .w_full()
                    .min_h(px(0.0))
                    .flex()
                    .flex_col()
                    .bg(rgb(term_bg))
                    .child(term_toolbar)
                    .child(
                        div()
                            .id("custom-terminal-pty-surface")
                            .flex_1()
                            .w_full()
                            .min_h(px(0.0))
                            .overflow_hidden()
                            .capture_any_mouse_down(cx.listener(move |this, _, _, cx| {
                                this.bot_fusion.side_panel.new_tab_search_focused = false;
                                this.bot_fusion.side_panel.custom_tab_editor_focused = false;
                                this.composer.update(cx, |c, ccx| {
                                    if c.is_input_focused {
                                        c.is_input_focused = false;
                                        ccx.notify();
                                    }
                                });
                                this.sidebar.update(cx, |sb, scx| {
                                    if sb.search_focused {
                                        sb.search_focused = false;
                                        scx.notify();
                                    }
                                });
                                if let Some(h) =
                                    this.bot_fusion.side_terminal_sessions.get(&tid_focus)
                                {
                                    h.view.update(cx, |tv, tvcx| {
                                        tv.is_focused = true;
                                        tvcx.notify();
                                    });
                                }
                                cx.notify();
                            }))
                            .when_some(term_view_opt, |el, tv| el.child(tv)),
                    )
                    .when(reserve_term_composer_spacer, |el| {
                        el.child(div().h(px(76.0)).w_full().flex_shrink_0().bg(rgb(0x0F172A)))
                    })
                    .into_any_element()
            }
            WorkspaceCustomTabKind::Presentation => {
                let slide_idx = tab.active_slide_idx.min(tab.slides.len().saturating_sub(1));
                let (slide_title, slide_body) = tab
                    .slides
                    .get(slide_idx)
                    .cloned()
                    .unwrap_or_else(|| (tab.title.clone(), String::new()));
                let slide_strip = div()
                    .w(px(132.0))
                    .h_full()
                    .flex_shrink_0()
                    .border_r_1()
                    .border_color(ob.border_hairline())
                    .p(px(8.0))
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .children(tab.slides.iter().enumerate().map(|(sidx, (stitle, _))| {
                        let sel = sidx == slide_idx;
                        let tid = tab_id.clone();
                        div()
                            .id(("custom-pres-slide-thumb", sidx))
                            .cursor_pointer()
                            .w_full()
                            .p(px(8.0))
                            .rounded(px(8.0))
                            .bg(if sel {
                                ob.bg_control_active()
                            } else {
                                ob.bg_surface()
                            })
                            .border_1()
                            .border_color(if sel {
                                rgb(0x0A84FF).into()
                            } else {
                                ob.border_hairline()
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if let Some(t) = this
                                        .bot_fusion
                                        .side_panel
                                        .custom_tabs
                                        .iter_mut()
                                        .find(|t| t.id == tid)
                                    {
                                        t.active_slide_idx = sidx;
                                    }
                                    this.schedule_workspace_tab_session_save(cx);
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(ob.text_muted())
                                    .child(format!("#{}", sidx + 1)),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_primary())
                                    .child(stitle.clone()),
                            )
                    }))
                    .child({
                        let tid = tab_id.clone();
                        let is_zh = lang.starts_with("zh");
                        div()
                            .id("custom-pres-add-slide")
                            .cursor_pointer()
                            .w_full()
                            .h(px(30.0))
                            .rounded(px(7.0))
                            .bg(ob.bg_control())
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.5))
                            .text_color(ob.text_secondary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if let Some(t) = this
                                        .bot_fusion
                                        .side_panel
                                        .custom_tabs
                                        .iter_mut()
                                        .find(|t| t.id == tid)
                                    {
                                        let n = t.slides.len() + 1;
                                        t.slides.push((
                                            if is_zh {
                                                format!("幻灯片 {n}")
                                            } else {
                                                format!("Slide {n}")
                                            },
                                            String::new(),
                                        ));
                                        t.active_slide_idx = t.slides.len() - 1;
                                    }
                                    this.persist_workspace_tab_session_now(cx);
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "+ 新建幻灯片", "+ New Slide"))
                    });

                div()
                    .flex_1()
                    .w_full()
                    .min_h(px(0.0))
                    .flex()
                    .flex_col()
                    .child(toolbar)
                    .child(
                        div()
                            .flex_1()
                            .w_full()
                            .min_h(px(0.0))
                            .flex()
                            .flex_row()
                            .child(slide_strip)
                            .child(
                                div()
                                    .id("custom-pres-slide-canvas")
                                    .flex_1()
                                    .h_full()
                                    .p(px(24.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_text()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            crate::components::ui::notify_caret_activity();
                                            this.blur_side_terminals(cx);
                                            this.bot_fusion.side_panel.custom_tab_editor_focused = true;
                                            this.bot_fusion.side_panel.new_tab_search_focused = false;
                                            this.composer.update(cx, |c, ccx| {
                                                c.is_input_focused = false;
                                                ccx.notify();
                                            });
                                            cx.notify();
                                        }),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .max_w(px(620.0))
                                            .min_h(px(320.0))
                                            .p(px(28.0))
                                            .rounded(px(16.0))
                                            .bg(ob.bg_surface())
                                            .border_1()
                                            .border_color(if focused {
                                                ob.accent()
                                            } else {
                                                ob.border_strong_hairline()
                                            })
                                            .shadow(pal.popover_shadows())
                                            .flex()
                                            .flex_col()
                                            .gap(px(16.0))
                                            .child(
                                                div()
                                                    .text_size(px(24.0))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(ob.text_primary())
                                                    .child(slide_title),
                                            )
                                            .child(crate::components::ui::render_unified_multiline_input(
                                                &slide_body,
                                                None,
                                                tr_str(lang, "输入幻灯片内容…", "Type slide content…"),
                                                focused,
                                                false,
                                                15.0,
                                                crate::components::ui::ImeAnchorKey::SidePanelEditor,
                                                pal,
                                            )),
                                    ),
                            ),
                    )
                    .into_any_element()
            }
        }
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
        need_native_bot_dock_overlay: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ob = pal.openbot_palette();
        let is_dark = pal.mode.is_dark();
        let mode = self.bot_fusion.side_panel.full_view_bot_dock_mode;
        let (
            bot_name,
            bot_initials,
            bot_fab,
            bot_chat_id,
            chat_avatar_url,
            is_bot_chat,
            is_group_chat,
            group_member_tiles,
            group_member_briefs,
            bot_activity_state,
            activity_label,
            is_working,
        ) = {
            let st = self.stage.read(cx);
            let working = !st.bot_activity_state.trim().is_empty()
                && !st.bot_activity_state.eq_ignore_ascii_case("idle");
            let label = working.then(|| st.format_bot_activity_label());
            (
                if st.chat_title.trim().is_empty() {
                    tr_str(lang, "AI 助手", "Assistant").to_string()
                } else {
                    st.chat_title.clone()
                },
                st.chat_avatar_initials.clone(),
                st.active_fabushi_bot.clone(),
                st.active_chat_id.unwrap_or(0),
                st.chat_avatar_url.clone(),
                st.is_bot_chat || st.active_fabushi_bot.is_some(),
                st.is_effective_group_chat(),
                st.group_member_tiles.clone(),
                st.group_member_briefs.clone(),
                st.bot_activity_state.clone(),
                label,
                working,
            )
        };
        let (mood, activity) =
            crate::views::stage::openbot_stage_chrome::activity_str_to_openbot_mood(
                &bot_activity_state,
            );
        let (model_lbl, effort_lbl) = {
            let c = self.composer.read(cx);
            (
                c.active_model_label.clone(),
                c.active_thinking_effort.clone(),
            )
        };

        let make_live_avatar = |slot_prefix: &str,
                                size: f32,
                                hover_key: Option<&str>,
                                follow_pointer: bool|
         -> AnyElement {
            if is_group_chat {
                let tiles_opt =
                    (!group_member_tiles.is_empty()).then_some(group_member_tiles.as_slice());
                let (members, agents) =
                    crate::views::stage::openbot_stage_chrome::build_channel_avatar_inputs(
                        bot_chat_id,
                        tiles_opt,
                        &group_member_briefs,
                    );
                let img_url = chat_avatar_url.as_deref().filter(|u| !u.trim().is_empty());
                crate::components::avatar::render_channel_avatar_with_hover(
                    &members,
                    &agents,
                    crate::components::bloub_avatar::ChannelAvatarLayout::Row,
                    None,
                    img_url,
                    false,
                    size,
                    None,
                    is_dark,
                    0.0,
                    hover_key,
                )
                .into_any_element()
            } else if is_bot_chat {
                let fallback_seed = format!("bot_{}_{}", bot_chat_id, bot_name);
                crate::views::stage::openbot_stage_chrome::render_fabushi_plush_avatar_interactive(
                    format!("{slot_prefix}:{bot_chat_id}"),
                    hover_key,
                    bot_fab.as_ref(),
                    &fallback_seed,
                    size,
                    mood,
                    activity,
                    is_working,
                    crate::components::bloub_avatar::AvatarMotionMode::Hover,
                    follow_pointer,
                    is_dark,
                )
                .into_any_element()
            } else {
                let pid = bot_chat_id as i64;
                let (grad_top, grad_bot) = pal.peer_avatar_gradient(pid);
                let img_src = chat_avatar_url
                    .as_deref()
                    .and_then(|u| crate::views::stage::rich_meta::resolve_image_source(u, None));
                div()
                    .w(px(size))
                    .h(px(size))
                    .rounded_full()
                    .overflow_hidden()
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
                        chat_avatar_url
                            .as_deref()
                            .map_or(true, |u| u.trim().is_empty()),
                        |el| {
                            el.text_size(px((size * 0.44).max(9.0)))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(0xFFFFFF))
                                .child(bot_initials.clone())
                        },
                    )
                    .into_any_element()
            }
        };

        match mode {
            // State 3: Bottom-right floating bot avatar button with live activity animation & pill
            FullViewBotDockMode::MinimizedIcon => {
                let fab_hover_key = format!("fullview-dock-fab-avatar:{bot_chat_id}");
                let fab_hover_key_cb = fab_hover_key.clone();
                let fab_avatar = make_live_avatar(
                    "fullview-dock-fab-bot",
                    44.0,
                    Some(&fab_hover_key),
                    !need_native_bot_dock_overlay,
                );
                let active_status_txt = activity_label.clone();
                let dot_rgb = match mood {
                    fabushi_ui_specs::contracts::avatar::AvatarMood::Waiting => 0xFF9F0A,
                    fabushi_ui_specs::contracts::avatar::AvatarMood::Failed => 0xFF453A,
                    _ => 0x0A84FF,
                };
                let pill_bounds_cell =
                    std::rc::Rc::new(std::cell::Cell::new(None::<Bounds<Pixels>>));
                let avatar_bounds_cell =
                    std::rc::Rc::new(std::cell::Cell::new(None::<Bounds<Pixels>>));
                let pill_bounds_writer = std::rc::Rc::clone(&pill_bounds_cell);
                let avatar_bounds_writer = std::rc::Rc::clone(&avatar_bounds_cell);

                #[cfg(target_os = "macos")]
                let native_dock_sync_canvas = need_native_bot_dock_overlay.then(|| {
                    let shell_entity = cx.entity().clone();
                    let instance_key = format!("fullview-dock-fab-bot:{bot_chat_id}");
                    let hover_key_sync = fab_hover_key.clone();
                    let fallback_seed = format!("bot_{}_{}", bot_chat_id, bot_name);
                    let initials_sync = bot_initials.clone();
                    let (grad_top, grad_bot) = pal.peer_avatar_gradient(bot_chat_id as i64);
                    let group_member_seeds: Vec<(
                        String,
                        Option<fabushi_ui_specs::contracts::avatar::AvatarHue>,
                        Option<String>,
                    )> = if is_group_chat {
                        let tiles_opt = (!group_member_tiles.is_empty())
                            .then_some(group_member_tiles.as_slice());
                        let (_, agents) =
                            crate::views::stage::openbot_stage_chrome::build_channel_avatar_inputs(
                                bot_chat_id,
                                tiles_opt,
                                &group_member_briefs,
                            );
                        agents
                            .into_iter()
                            .take(3)
                            .map(|a| {
                                let seed = a
                                    .avatar_seed
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or(a.id);
                                (seed, a.avatar_hue, a.avatar_color)
                            })
                            .collect()
                    } else {
                        Vec::new()
                    };
                    let pill_style_opt = active_status_txt.as_ref().map(|label| {
                        let bg = ob.bg_surface();
                        let bd = ob.border_strong_hairline();
                        let txt = ob.text_primary();
                        crate::components::bots::bot_dock_overlay::BotDockPillStyle {
                            label: label.clone(),
                            bg_rgba: [
                                f64::from(bg.r),
                                f64::from(bg.g),
                                f64::from(bg.b),
                                f64::from(bg.a),
                            ],
                            border_rgba: [
                                f64::from(bd.r),
                                f64::from(bd.g),
                                f64::from(bd.b),
                                f64::from(bd.a),
                            ],
                            text_rgba: [
                                f64::from(txt.r),
                                f64::from(txt.g),
                                f64::from(txt.b),
                                f64::from(txt.a),
                            ],
                            dot_rgb,
                        }
                    });
                    let pill_reader = std::rc::Rc::clone(&pill_bounds_cell);
                    let avatar_reader = std::rc::Rc::clone(&avatar_bounds_cell);
                    canvas(
                        |bounds, _, _| bounds,
                        move |cluster_bounds, _, window, cx| {
                            let avatar_slot = avatar_reader.get().unwrap_or(cluster_bounds);
                            let pill_rect = pill_reader.get();
                            let _ = shell_entity.update(cx, |this, entity_cx| {
                                this.sync_native_full_view_bot_dock_overlay(
                                    window,
                                    cluster_bounds,
                                    avatar_slot,
                                    pill_rect,
                                    &instance_key,
                                    &hover_key_sync,
                                    &fallback_seed,
                                    &initials_sync,
                                    grad_top,
                                    grad_bot,
                                    is_bot_chat,
                                    is_group_chat,
                                    &group_member_seeds,
                                    mood,
                                    pill_style_opt.as_ref(),
                                    entity_cx,
                                );
                            });
                        },
                    )
                    .absolute()
                    .inset_0()
                });
                #[cfg(not(target_os = "macos"))]
                let native_dock_sync_canvas: Option<AnyElement> = {
                    let _ = need_native_bot_dock_overlay;
                    let _ = (&pill_bounds_cell, &avatar_bounds_cell);
                    None
                };

                let dock_cluster = div()
                    .relative()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .when_some(active_status_txt, |row, status_txt| {
                        let pill_writer = std::rc::Rc::clone(&pill_bounds_writer);
                        row.child(
                            div()
                                .id("fullview-bot-dock-activity-pill")
                                .relative()
                                .cursor_pointer()
                                .max_w(px(220.0))
                                .px(px(11.0))
                                .py(px(6.0))
                                .rounded_full()
                                .bg(ob.bg_surface())
                                .border_1()
                                .border_color(ob.border_strong_hairline())
                                .shadow(pal.popover_shadows())
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .occlude()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.set_full_view_bot_dock_mode(
                                            FullViewBotDockMode::ComposerBar,
                                            cx,
                                        );
                                    }),
                                )
                                .child(
                                    div()
                                        .w(px(6.0))
                                        .h(px(6.0))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .bg(rgb(dot_rgb)),
                                )
                                .child(
                                    div()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_primary())
                                        .child(status_txt),
                                )
                                .when(need_native_bot_dock_overlay, |pill| {
                                    pill.child(
                                        canvas(
                                            |bounds, _, _| bounds,
                                            move |bounds, _, _, _| {
                                                pill_writer.set(Some(bounds));
                                            },
                                        )
                                        .absolute()
                                        .inset_0(),
                                    )
                                }),
                        )
                    })
                    .child(
                        div()
                            .id("fullview-bot-dock-minimized-icon")
                            .relative()
                            .cursor_pointer()
                            .min_w(px(52.0))
                            .h(px(52.0))
                            .flex_shrink_0()
                            .occlude()
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_hover(cx.listener(move |_this, hovered: &bool, _w, cx| {
                                if crate::components::bloub_avatar::set_live_avatar_group_hover(
                                    &fab_hover_key_cb,
                                    *hovered,
                                ) {
                                    cx.notify();
                                }
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.set_full_view_bot_dock_mode(
                                        FullViewBotDockMode::ComposerBar,
                                        cx,
                                    );
                                }),
                            )
                            .child(fab_avatar)
                            .when(need_native_bot_dock_overlay, |slot| {
                                slot.child(
                                    canvas(
                                        |bounds, _, _| bounds,
                                        move |bounds, _, _, _| {
                                            avatar_bounds_writer.set(Some(bounds));
                                        },
                                    )
                                    .absolute()
                                    .inset_0(),
                                )
                            }),
                    )
                    .when_some(native_dock_sync_canvas, |cluster, sync_c| {
                        cluster.child(sync_c)
                    });

                div()
                    .absolute()
                    .right(px(20.0))
                    .bottom(px(20.0))
                    .child(deferred(dock_cluster).with_priority(60))
                    .into_any_element()
            }
            // State 1: Bottom-center floating Bot input pill (`image_8.png`)
            FullViewBotDockMode::ComposerBar => {
                let placeholder = if lang.starts_with("zh") {
                    format!("发消息给 {bot_name}…")
                } else {
                    format!("Message {bot_name}…")
                };
                let bar = div()
                    .id("fullview-bot-dock-composer-bar")
                    .w(px(540.0))
                    .max_w(px(620.0))
                    .h(px(50.0))
                    .px(px(12.0))
                    .rounded_full()
                    .bg(ob.bg_surface())
                    .border_1()
                    .border_color(ob.border_strong_hairline())
                    .shadow(pal.popover_shadows())
                    .hover(|s| s.bg(ob.bg_control()))
                    .cursor_pointer()
                    .occlude()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.set_full_view_bot_dock_mode(FullViewBotDockMode::ExpandedChat, cx);
                        }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(make_live_avatar("fullview-dock-bar-bot", 26.0, None, false))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(px(14.0))
                                    .text_color(ob.text_dim())
                                    .child(placeholder),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .flex_shrink_0()
                            .when(!model_lbl.trim().is_empty(), |row| {
                                let short = model_lbl
                                    .trim()
                                    .rsplit('/')
                                    .next()
                                    .unwrap_or(model_lbl.trim())
                                    .to_string();
                                let eff =
                                    crate::views::stage::stage_bars::format_thinking_effort_pill(
                                        &effort_lbl,
                                        lang,
                                    );
                                row.child(
                                    div()
                                        .px(px(8.0))
                                        .py(px(3.0))
                                        .rounded_full()
                                        .bg(ob.bg_control())
                                        .flex()
                                        .items_center()
                                        .gap(px(4.0))
                                        .child(openbot_stage_icon(
                                            OpenBotStageIcon::Sparkles,
                                            11.5,
                                            ob.text_muted(),
                                        ))
                                        .child(
                                            div()
                                                .max_w(px(110.0))
                                                .truncate()
                                                .text_size(px(11.5))
                                                .text_color(ob.text_secondary())
                                                .child(short),
                                        )
                                        .when_some(eff, |pill, e| {
                                            pill.child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(ob.text_muted())
                                                    .child(e),
                                            )
                                        }),
                                )
                            })
                            .child(
                                div()
                                    .id("fullview-bot-dock-collapse-btn")
                                    .cursor_pointer()
                                    .w(px(28.0))
                                    .h(px(28.0))
                                    .rounded_full()
                                    .hover(|s| s.bg(ob.bg_control_hover()))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.set_full_view_bot_dock_mode(
                                                FullViewBotDockMode::MinimizedIcon,
                                                cx,
                                            );
                                        }),
                                    )
                                    .child(openbot_stage_icon(
                                        OpenBotStageIcon::MinimizeBar,
                                        14.0,
                                        ob.text_muted(),
                                    )),
                            ),
                    );

                div()
                    .absolute()
                    .left(px(0.0))
                    .right(px(0.0))
                    .bottom(px(18.0))
                    .flex()
                    .justify_center()
                    .child(deferred(bar).with_priority(60))
                    .into_any_element()
            }
            // State 2: Expanded floating Bot chat panel (`image_9.png`)
            FullViewBotDockMode::ExpandedChat => {
                let chat_card = div()
                    .id("fullview-bot-dock-expanded-chat")
                    .w(px(620.0))
                    .h(px(520.0))
                    .rounded(px(18.0))
                    .bg(ob.bg_canvas())
                    .border_1()
                    .border_color(ob.border_strong_hairline())
                    .shadow(pal.popover_shadows())
                    .overflow_hidden()
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id("fullview-bot-dock-expanded-header")
                            .h(px(42.0))
                            .px(px(14.0))
                            .flex_shrink_0()
                            .border_b_1()
                            .border_color(ob.border_hairline())
                            .bg(ob.bg_surface())
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(make_live_avatar(
                                        "fullview-dock-exp-bot",
                                        24.0,
                                        None,
                                        false,
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ob.text_primary())
                                            .child(bot_name),
                                    )
                                    .when_some(activity_label, |row, status_txt| {
                                        row.child(
                                            div()
                                                .max_w(px(260.0))
                                                .truncate()
                                                .px(px(7.0))
                                                .py(px(1.5))
                                                .rounded_full()
                                                .bg(ob.bg_control())
                                                .text_size(px(10.5))
                                                .text_color(ob.text_muted())
                                                .child(status_txt),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .id("fullview-bot-dock-shrink-bar-btn")
                                            .cursor_pointer()
                                            .w(px(26.0))
                                            .h(px(26.0))
                                            .rounded_full()
                                            .hover(|s| s.bg(ob.bg_control_hover()))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.set_full_view_bot_dock_mode(
                                                        FullViewBotDockMode::ComposerBar,
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child(openbot_stage_icon(
                                                OpenBotStageIcon::ChevronDown,
                                                14.0,
                                                ob.text_muted(),
                                            )),
                                    )
                                    .child(
                                        div()
                                            .id("fullview-bot-dock-minimize-btn")
                                            .cursor_pointer()
                                            .w(px(26.0))
                                            .h(px(26.0))
                                            .rounded_full()
                                            .hover(|s| s.bg(ob.bg_control_hover()))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.set_full_view_bot_dock_mode(
                                                        FullViewBotDockMode::MinimizedIcon,
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child(openbot_stage_icon(
                                                OpenBotStageIcon::MinimizeBar,
                                                14.0,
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
                            .child(self.stage.clone()),
                    )
                    .child(self.composer.clone());

                div()
                    .id("fullview-bot-dock-expanded-backdrop")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.set_full_view_bot_dock_mode(
                                FullViewBotDockMode::MinimizedIcon,
                                cx,
                            );
                        }),
                    )
                    // Never wrap `chat_card` (which mounts `self.stage` and `self.composer`) inside
                    // `deferred(...)`: hovering any message or opening any stage header popover
                    // calls `deferred(...)`, which panics GPUI 0.2.2 inside an outer deferred draw.
                    // `#fullview-bot-dock-expanded-backdrop` is already the final child of
                    // `#app-shell-unified-openbot-sidepanel`, so it paints cleanly on top.
                    .child(
                        div()
                            .absolute()
                            .left(px(0.0))
                            .right(px(0.0))
                            .bottom(px(18.0))
                            .flex()
                            .justify_center()
                            .child(chat_card),
                    )
                    .into_any_element()
            }
        }
    }

    pub(crate) fn render_unified_side_pane_body(
        &mut self,
        pane: SidePanelPaneKind,
        maximized: bool,
        pal: &TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ob = pal.openbot_palette();
        let snap = self.bot_fusion.snapshot.clone();
        match pane {
            SidePanelPaneKind::Feed => self.render_docked_feed_side_pane(pal, lang, cx),
            SidePanelPaneKind::Settings => self.inspector.clone().into_any_element(),
            SidePanelPaneKind::Browser => {
                let is_zh = lang.starts_with("zh");
                let miniapp_url = self.inspector.read(cx).profile.miniapp_url.clone();
                let bot_ask_name = {
                    let t = self.stage.read(cx).chat_title.trim().to_string();
                    if t.is_empty() {
                        if is_zh {
                            "助手".to_string()
                        } else {
                            "Assistant".to_string()
                        }
                    } else {
                        t
                    }
                };
                let detached_browser_ids = self.floating_tabs.detached_browser_tab_ids();
                let owned_browser_ids = self.bot_fusion.side_panel.browser_tab_ids.clone();
                let owned_active_browser_id = self
                    .bot_fusion
                    .side_panel
                    .active_browser_tab_id
                    .clone();
                let bw = self.ensure_browser_workspace_background(cx);
                let (
                    tabs,
                    active_tab_id,
                    can_back,
                    can_fwd,
                    is_loading,
                    control_mode,
                    active_engine,
                    cef_surface_opt,
                    cdp_surface_opt,
                    ws_current_url,
                    cef_tab_snap,
                    active_zoom,
                ) = {
                    let r = bw.read(cx);
                    let owned_tabs: Vec<crate::views::browser::BrowserTabEntry> = owned_browser_ids
                        .iter()
                        .filter(|id| !detached_browser_ids.contains(*id))
                        .filter_map(|id| r.session.tab_by_id(id).cloned())
                        .collect();
                    let resolved_active_id = owned_active_browser_id
                        .filter(|id| owned_tabs.iter().any(|t| &t.id == id))
                        .or_else(|| owned_tabs.first().map(|t| t.id.clone()));
                    let ws_matches_owned = resolved_active_id.is_some()
                        && r.session.active_tab_id == resolved_active_id;
                    let is_cef =
                        r.active_engine == crate::views::browser::BrowserEngineKind::CefEngine;
                    (
                        owned_tabs,
                        resolved_active_id,
                        if ws_matches_owned { r.can_go_back } else { false },
                        if ws_matches_owned { r.can_go_forward } else { false },
                        if ws_matches_owned { r.is_loading } else { false },
                        if ws_matches_owned {
                            r.control_mode()
                        } else {
                            bot_browser::BrowserControlMode::Idle
                        },
                        r.active_engine,
                        r.cef_surface().cloned(),
                        r.cdp_surface().cloned(),
                        if ws_matches_owned {
                            r.current_url.clone()
                        } else {
                            String::new()
                        },
                        if is_cef && ws_matches_owned {
                            r.active_cef_tab_state()
                        } else {
                            None
                        },
                        r.active_zoom_level(),
                    )
                };

                // Empty state when all browser tabs have been closed
                if tabs.is_empty() {
                    return div()
                        .id("openbot-sp-pane-browser-empty")
                        .flex_1()
                        .min_h(px(0.0))
                        .w_full()
                        .bg(ob.bg_canvas())
                        .p(px(24.0))
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(10.0))
                        .child(crate::views::browser::openbot_browser_icon(
                            crate::views::browser::OpenBotBrowserIcon::Globe2,
                            28.0,
                            ob.text_muted(),
                        ))
                        .child(div().text_size(px(13.0)).text_color(ob.text_muted()).child(
                            if is_zh {
                                "没有打开的浏览器标签页"
                            } else {
                                "No browser tabs open"
                            },
                        ))
                        .child(
                            div()
                                .id("openbot-sp-br-open-first-page")
                                .mt(px(4.0))
                                .h(px(32.0))
                                .px(px(14.0))
                                .rounded_full()
                                .bg(ob.bg_control_hover())
                                .border_1()
                                .border_color(ob.border_strong_hairline())
                                .hover(|s| s.bg(ob.bg_control_active()))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_primary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.open_new_browser_tab_from_side_panel(false, cx);
                                    }),
                                )
                                .child(if is_zh {
                                    "打开一个页面"
                                } else {
                                    "Open a page"
                                }),
                        )
                        .into_any_element();
                }

                let active_tab = active_tab_id
                    .as_deref()
                    .and_then(|aid| tabs.iter().find(|t| t.id == aid))
                    .or_else(|| tabs.first());
                let effective_can_back = cef_tab_snap
                    .as_ref()
                    .map(|t| t.can_go_back)
                    .unwrap_or(false)
                    || can_back
                    || active_tab.is_some_and(|t| t.can_go_back);
                let effective_can_fwd = cef_tab_snap
                    .as_ref()
                    .map(|t| t.can_go_forward)
                    .unwrap_or(false)
                    || can_fwd
                    || active_tab.is_some_and(|t| t.can_go_forward);
                let effective_is_loading = if let Some(ref ct) = cef_tab_snap {
                    ct.loading
                } else {
                    is_loading || active_tab.is_some_and(|t| t.loading)
                };
                let effective_url = cef_tab_snap
                    .as_ref()
                    .map(|t| t.url.as_str())
                    .filter(|u| !u.trim().is_empty() && !u.eq_ignore_ascii_case("about:blank"))
                    .map(ToString::to_string)
                    .or_else(|| {
                        (!ws_current_url.trim().is_empty()
                            && !ws_current_url.eq_ignore_ascii_case("about:blank"))
                        .then_some(ws_current_url.clone())
                    })
                    .or_else(|| {
                        active_tab
                            .map(|t| t.url.clone())
                            .filter(|u| !u.trim().is_empty())
                    })
                    .unwrap_or_default();
                let zoom = active_zoom;
                let zoom_pct = (zoom * 100.0).round() as i32;
                let compact_host = browser_compact_host_label(&effective_url);
                let addr_focused = self.bot_fusion.side_panel.browser_address_focused;
                let url_draft = self.bot_fusion.side_panel.browser_url_draft.clone();
                let page_menu_open = self.bot_fusion.side_panel.browser_page_menu_open;
                let page_tabs_shown = self.bot_fusion.side_panel.browser_page_tabs_shown;
                let has_split = self.bot_fusion.side_panel.split_bottom_pane.is_some();
                let is_cef_active =
                    active_engine == crate::views::browser::BrowserEngineKind::CefEngine;
                let is_live_side_wkwebview =
                    active_engine == crate::views::browser::BrowserEngineKind::WkWebView
                        && cfg!(target_os = "macos")
                        && !crate::views::browser::BrowserWorkspace::is_headless_or_offline_env();
                let url_placeholder = if is_zh {
                    "输入网址或搜索"
                } else {
                    "Search or enter URL"
                };

                let nav_btn = |id: &'static str,
                               icon: crate::views::browser::OpenBotBrowserIcon,
                               enabled: bool| {
                    div()
                        .id(id)
                        .w(px(28.0))
                        .h(px(28.0))
                        .rounded_full()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(enabled, |el| {
                            el.cursor_pointer().hover(|s| s.bg(ob.hover()))
                        })
                        .child(crate::views::browser::openbot_browser_icon(
                            icon,
                            14.5,
                            if enabled {
                                ob.text_secondary()
                            } else {
                                ob.text_dim()
                            },
                        ))
                };

                let active_tid_for_back = active_tab_id.clone();
                let active_tid_for_fwd = active_tab_id.clone();
                let active_tid_for_reload = active_tab_id.clone();
                let mut left_controls = div()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .flex_shrink_0()
                    .child(
                        nav_btn(
                            "openbot-sp-br-back",
                            crate::views::browser::OpenBotBrowserIcon::ArrowLeft,
                            effective_can_back,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.bot_fusion.side_panel.browser_page_menu_open = false;
                                if let Some(ref bw) = this.browser_workspace {
                                    let target_tid = active_tid_for_back.clone();
                                    bw.update(cx, |w, wcx| {
                                        if let Some(ref tid) = target_tid {
                                            if w.session.active_tab_id.as_deref()
                                                != Some(tid.as_str())
                                            {
                                                let _ = w.activate_tab(tid, wcx);
                                            }
                                        }
                                        w.go_back(wcx);
                                    });
                                }
                            }),
                        ),
                    )
                    .child(
                        nav_btn(
                            "openbot-sp-br-fwd",
                            crate::views::browser::OpenBotBrowserIcon::ArrowRight,
                            effective_can_fwd,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.bot_fusion.side_panel.browser_page_menu_open = false;
                                if let Some(ref bw) = this.browser_workspace {
                                    let target_tid = active_tid_for_fwd.clone();
                                    bw.update(cx, |w, wcx| {
                                        if let Some(ref tid) = target_tid {
                                            if w.session.active_tab_id.as_deref()
                                                != Some(tid.as_str())
                                            {
                                                let _ = w.activate_tab(tid, wcx);
                                            }
                                        }
                                        w.go_forward(wcx);
                                    });
                                }
                            }),
                        ),
                    )
                    .child(
                        nav_btn(
                            "openbot-sp-br-reload",
                            if effective_is_loading {
                                crate::views::browser::OpenBotBrowserIcon::StopX
                            } else {
                                crate::views::browser::OpenBotBrowserIcon::Reload
                            },
                            true,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                this.bot_fusion.side_panel.browser_page_menu_open = false;
                                let force_recreate = ev.modifiers.shift;
                                if let Some(ref bw) = this.browser_workspace {
                                    let target_tid = active_tid_for_reload.clone();
                                    bw.update(cx, |w, wcx| {
                                        if let Some(ref tid) = target_tid {
                                            if w.session.active_tab_id.as_deref()
                                                != Some(tid.as_str())
                                            {
                                                let _ = w.activate_tab(tid, wcx);
                                            }
                                        }
                                        if force_recreate {
                                            w.hard_reload(wcx);
                                        } else {
                                            let currently_loading = if w.active_engine
                                                == crate::views::browser::BrowserEngineKind::CefEngine
                                            {
                                                if let Some(ct) = w.active_cef_tab_state() {
                                                    ct.loading
                                                } else {
                                                    w.is_loading
                                                        || w.session
                                                            .active_tab()
                                                            .is_some_and(|t| t.loading)
                                                }
                                            } else {
                                                w.is_loading
                                                    || w.session
                                                        .active_tab()
                                                        .is_some_and(|t| t.loading)
                                            };
                                            if currently_loading {
                                                w.stop_loading(wcx);
                                            } else {
                                                w.reload(wcx);
                                            }
                                        }
                                    });
                                    this.sync_side_browser_pane_from_workspace(cx);
                                }
                                cx.notify();
                            }),
                        ),
                    );

                if maximized {
                    let ask_label = if is_zh {
                        format!("询问 {bot_ask_name}…")
                    } else {
                        format!("Ask {bot_ask_name}…")
                    };
                    left_controls = left_controls.child(
                        div()
                            .id("openbot-sp-br-ask-bot")
                            .ml(px(4.0))
                            .h(px(30.0))
                            .max_w(px(156.0))
                            .px(px(11.0))
                            .rounded_full()
                            .bg(ob.bg_control())
                            .border_1()
                            .border_color(ob.border_hairline())
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.bot_fusion.side_panel.browser_page_menu_open = false;
                                    let next = if this.bot_fusion.side_panel.full_view_bot_dock_mode
                                        == FullViewBotDockMode::ExpandedChat
                                    {
                                        FullViewBotDockMode::MinimizedIcon
                                    } else {
                                        FullViewBotDockMode::ExpandedChat
                                    };
                                    this.set_full_view_bot_dock_mode(next, cx);
                                }),
                            )
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::Sparkles,
                                13.0,
                                ob.text_secondary(),
                            ))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_primary())
                                    .child(ask_label),
                            ),
                    );
                }

                let url_for_edit = effective_url.clone();
                let mut address_pill = div()
                    .id("openbot-sp-br-inline-capsule")
                    .w_full()
                    .when(maximized, |el| el.max_w(px(620.0)))
                    .h(px(30.0))
                    .px(px(14.0))
                    .rounded_full()
                    .bg(if addr_focused {
                        ob.bg_surface()
                    } else {
                        ob.bg_control()
                    })
                    .border_1()
                    .border_color(if addr_focused {
                        ob.accent()
                    } else {
                        ob.border_hairline()
                    })
                    .when(!addr_focused, |el| {
                        el.hover(|s| s.bg(ob.bg_control_hover()))
                    })
                    .cursor_text()
                    .flex()
                    .items_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if !this.bot_fusion.side_panel.browser_address_focused {
                                this.focus_side_panel_browser_address(&url_for_edit, cx);
                            } else {
                                crate::components::ui::notify_caret_activity();
                            }
                        }),
                    );

                if addr_focused {
                    address_pill = address_pill.child(
                        crate::components::ui::render_unified_single_line_input(
                            &url_draft,
                            None,
                            url_placeholder,
                            true,
                            false,
                            false,
                            12.5,
                            crate::components::ui::ImeAnchorKey::BrowserInput,
                            pal,
                        ),
                    );
                } else {
                    let is_empty_host = compact_host.is_empty();
                    let rest_label = if is_empty_host {
                        url_placeholder.to_string()
                    } else {
                        compact_host
                    };
                    address_pill = address_pill.child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .text_color(if is_empty_host {
                                        ob.text_muted()
                                    } else {
                                        ob.text_primary()
                                    })
                                    .child(rest_label),
                            ),
                    );
                }

                let mut right_controls = div().flex().items_center().gap(px(6.0)).flex_shrink_0();

                match &control_mode {
                    bot_browser::BrowserControlMode::AiControlling { .. } => {
                        right_controls = right_controls.child(
                            div()
                                .id("openbot-sp-br-stop-ai")
                                .h(px(26.0))
                                .px(px(9.0))
                                .rounded_full()
                                .bg(TdesktopThemePalette::rgba_with_alpha(0xEF4444, 0.14))
                                .border_1()
                                .border_color(TdesktopThemePalette::rgba_with_alpha(0xEF4444, 0.32))
                                .hover(|s| s.opacity(0.85))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        if let Some(ref bw) = this.browser_workspace {
                                            bw.update(cx, |w, wcx| w.user_cancel_ai(wcx));
                                            this.sync_side_browser_pane_from_workspace(cx);
                                        }
                                        if let Some(cid) = this.stage.read(cx).active_chat_id {
                                            if this.stop_active_local_turn(cid, cx) {
                                                this.stage.update(cx, |st, st_cx| {
                                                    st.set_bot_activity("idle", None);
                                                    st_cx.notify();
                                                });
                                                this.sidebar.update(cx, |sb, sb_cx| {
                                                    sb.set_typing(cid, None);
                                                    sb.set_bot_execution_state(cid, "idle");
                                                    sb_cx.notify();
                                                });
                                                this.composer.update(cx, |c, ccx| {
                                                    c.set_agent_busy(false);
                                                    ccx.notify();
                                                });
                                            }
                                        }
                                        cx.notify();
                                    }),
                                )
                                .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(rgb(0xEF4444)))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(0xEF4444))
                                        .child(if is_zh { "停止" } else { "Stop" }),
                                ),
                        );
                    }
                    bot_browser::BrowserControlMode::WaitingForTakeover { .. }
                    | bot_browser::BrowserControlMode::UserTakeover { .. } => {
                        right_controls = right_controls.child(
                            div()
                                .id("openbot-sp-br-resume-ai")
                                .h(px(26.0))
                                .px(px(10.0))
                                .rounded_full()
                                .bg(ob.accent())
                                .hover(|s| s.opacity(0.9))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xFFFFFF))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        let active_sid = this
                                            .browser_workspace
                                            .as_ref()
                                            .map(|bw| bw.read(cx).active_session_id.clone())
                                            .unwrap_or_default();
                                        this.complete_browser_takeover_and_resume(
                                            None, active_sid, None, cx,
                                        );
                                    }),
                                )
                                .child(if is_zh { "继续执行" } else { "Resume" }),
                        );
                    }
                    bot_browser::BrowserControlMode::Idle => {}
                }

                let (cef_has_dl, cef_has_dl_pending) = self
                    .browser_workspace
                    .as_ref()
                    .map(|bw| {
                        let dls = bw.read(cx).cef_host.recent_downloads();
                        let pending = dls
                            .iter()
                            .any(|d| d.state == bot_browser::engine::DownloadState::Pending);
                        (!dls.is_empty(), pending)
                    })
                    .unwrap_or((false, false));
                let (dm_has_dl, dm_has_dl_pending) = {
                    let dm = self.downloads_manager.read(cx);
                    let mut any = false;
                    let mut pending = false;
                    for item in &dm.items {
                        if item.transfer_id.starts_with("browser:") {
                            any = true;
                            if item.status
                                == crate::views::drawer::downloads_manager::ManagedTransferStatus::Active
                            {
                                pending = true;
                            }
                        }
                    }
                    (any, pending)
                };
                let has_sp_dl = cef_has_dl || dm_has_dl;
                let has_sp_dl_pending = cef_has_dl_pending || dm_has_dl_pending;

                right_controls = right_controls.child(
                    div()
                        .id("openbot-sp-br-downloads")
                        .relative()
                        .w(px(28.0))
                        .h(px(28.0))
                        .rounded_full()
                        .bg(ob.bg_control())
                        .border_1()
                        .border_color(if has_sp_dl_pending {
                            ob.accent()
                        } else {
                            ob.border_hairline()
                        })
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.bot_fusion.side_panel.browser_page_menu_open = false;
                                this.downloads_manager.update(cx, |dm, dcx| {
                                    dm.is_open = true;
                                    dcx.notify();
                                });
                                cx.notify();
                            }),
                        )
                        .child(crate::views::browser::openbot_browser_icon(
                            crate::views::browser::OpenBotBrowserIcon::Download,
                            13.5,
                            if has_sp_dl_pending {
                                ob.accent()
                            } else {
                                ob.text_secondary()
                            },
                        ))
                        .when(has_sp_dl, |btn| {
                            btn.child(
                                div()
                                    .absolute()
                                    .top(px(3.0))
                                    .right(px(3.0))
                                    .w(px(6.0))
                                    .h(px(6.0))
                                    .rounded_full()
                                    .bg(if has_sp_dl_pending {
                                        ob.accent()
                                    } else {
                                        ob.success()
                                    }),
                            )
                        }),
                );

                right_controls = right_controls.child(
                    div()
                        .id("openbot-sp-br-more")
                        .w(px(28.0))
                        .h(px(28.0))
                        .rounded_full()
                        .bg(if page_menu_open {
                            ob.bg_control_active()
                        } else {
                            ob.bg_control()
                        })
                        .border_1()
                        .border_color(ob.border_hairline())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.bot_fusion.side_panel.browser_page_menu_open =
                                    !this.bot_fusion.side_panel.browser_page_menu_open;
                                this.bot_fusion.side_panel.add_menu_open = false;
                                this.bot_fusion.side_panel.more_menu_open = false;
                                cx.notify();
                            }),
                        )
                        .child(crate::views::browser::openbot_browser_icon(
                            crate::views::browser::OpenBotBrowserIcon::Ellipsis,
                            14.0,
                            ob.text_secondary(),
                        )),
                );

                let toolbar_h = if maximized { 44.0 } else { 42.0 };
                let toolbar = div()
                    .id("openbot-sp-br-toolbar")
                    .relative()
                    .h(px(toolbar_h))
                    .w_full()
                    .flex_shrink_0()
                    .px(px(if maximized { 12.0 } else { 10.0 }))
                    .bg(ob.bg_canvas())
                    .border_b_1()
                    .border_color(ob.border_hairline())
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(left_controls)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(address_pill),
                    )
                    .child(right_controls)
                    .when(effective_is_loading, |bar| {
                        bar.child(
                            div()
                                .id("openbot-sp-br-loading-bar")
                                .absolute()
                                .left_0()
                                .right_0()
                                .bottom_0()
                                .h(px(2.0))
                                .bg(ob.accent()),
                        )
                    });

                let pending_domain_apr: Option<(
                    crate::views::stage::cards::BrowserDomainApprovalCard,
                    bool,
                )> = {
                    let r = bw.read(cx);
                    r.pending_domain_approval.as_ref().map(|apr| {
                        let unlocked = r
                            .pending_domain_approval_guard
                            .as_ref()
                            .is_some_and(|g| g.is_unlocked(std::time::Instant::now()));
                        (apr.clone(), unlocked)
                    })
                };
                let active_tab_is_blank = effective_url.trim().is_empty()
                    || effective_url.trim().eq_ignore_ascii_case("about:blank");
                let waiting_for_domain_approval_blank =
                    pending_domain_apr.as_ref().is_some_and(|(apr, _)| {
                        active_tab_is_blank
                            && (active_tab_id.as_deref() == Some(apr.browser_session_id.as_str())
                                || active_tab_id.is_none())
                    });

                // Live native browser viewport filling 100% edge-to-edge (no letterboxing, no VNC bars)
                let viewport_body: AnyElement = if is_live_side_wkwebview {
                    #[cfg(target_os = "macos")]
                    {
                        let side_panel_occluded = bw.read(cx).is_side_panel_occluded();
                        let wk_last_error = bw.read(cx).last_error.clone();
                        let side_popover_covering = page_menu_open
                            || self.bot_fusion.side_panel.add_menu_open
                            || self.bot_fusion.side_panel.more_menu_open
                            || side_panel_occluded
                            || cx.has_active_drag()
                            || self.floating_tabs.resizing_window.is_some()
                            || (maximized
                                && self.bot_fusion.side_panel.full_view_bot_dock_mode
                                    == FullViewBotDockMode::ExpandedChat);
                        let reserve_bottom_composer = maximized
                            && self.bot_fusion.side_panel.full_view_bot_dock_mode
                                == FullViewBotDockMode::ComposerBar;
                        let show_native = !side_popover_covering
                            && wk_last_error.is_none()
                            && !waiting_for_domain_approval_blank;
                        let cached_preview = active_tab.and_then(|t| t.preview.image.clone());
                        let bw_for_canvas = bw.clone();
                        let active_tid_for_wk = active_tab_id.clone();
                        div()
                            .id("openbot-sp-br-wkwebview-host")
                            .relative()
                            .flex_1()
                            .size_full()
                            .bg(ob.bg_canvas())
                            .when(reserve_bottom_composer, |el| el.pb(px(76.0)))
                            .child(
                                div()
                                    .relative()
                                    .size_full()
                                    .when(side_popover_covering, |host| {
                                        host.when_some(cached_preview, |h, preview_img| {
                                            h.child(
                                                img(preview_img)
                                                    .w_full()
                                                    .h_full()
                                                    .object_fit(ObjectFit::Cover),
                                            )
                                        })
                                    })
                                    .child(
                                        canvas(
                                            |bounds, _, _| bounds,
                                            move |bounds, _, window, cx| {
                                                let desired_tid = active_tid_for_wk.clone();
                                                bw_for_canvas.update(cx, |this, wcx| {
                                                    if let Some(ref tid) = desired_tid {
                                                        if this.session.active_tab_id.as_deref()
                                                            != Some(tid.as_str())
                                                            && this.session.tab_by_id(tid).is_some()
                                                        {
                                                            let _ = this.activate_tab(tid, wcx);
                                                        }
                                                    }
                                                    this.sync_native_wkwebview(
                                                        window,
                                                        bounds,
                                                        show_native,
                                                        wcx,
                                                    );
                                                });
                                            },
                                        )
                                        .absolute()
                                        .inset_0(),
                                    )
                                    .when_some(wk_last_error, |host, err_msg| {
                                        host.child(
                                            div()
                                                .id("openbot-sp-br-wk-error-overlay")
                                                .absolute()
                                                .inset_0()
                                                .bg(ob.bg_canvas())
                                                .p(px(20.0))
                                                .flex()
                                                .flex_col()
                                                .items_center()
                                                .justify_center()
                                                .gap(px(10.0))
                                                .child(crate::views::browser::openbot_browser_icon(
                                                    crate::views::browser::OpenBotBrowserIcon::TriangleAlert,
                                                    26.0,
                                                    ob.warning(),
                                                ))
                                                .child(
                                                    div()
                                                        .text_size(px(13.0))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(ob.text_primary())
                                                        .child(if is_zh {
                                                            "页面加载失败"
                                                        } else {
                                                            "Page failed to load"
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .max_w(px(320.0))
                                                        .text_size(px(11.5))
                                                        .text_color(ob.text_muted())
                                                        .child(err_msg),
                                                )
                                                .child(
                                                    div()
                                                        .id("openbot-sp-br-wk-error-retry")
                                                        .mt(px(4.0))
                                                        .h(px(30.0))
                                                        .px(px(14.0))
                                                        .rounded_full()
                                                        .bg(ob.accent())
                                                        .hover(|s| s.bg(ob.accent_hover()))
                                                        .cursor_pointer()
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .text_size(px(12.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(rgb(0xffffff))
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            cx.listener(|this, _, _, cx| {
                                                                cx.stop_propagation();
                                                                if let Some(ref bw) =
                                                                    this.browser_workspace
                                                                {
                                                                    bw.update(cx, |w, wcx| {
                                                                        w.reload(wcx);
                                                                    });
                                                                }
                                                                cx.notify();
                                                            }),
                                                        )
                                                        .child(if is_zh {
                                                            "重新加载"
                                                        } else {
                                                            "Reload"
                                                        }),
                                                ),
                                        )
                                    }),
                            )
                            .into_any_element()
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        div().size_full().bg(ob.bg_canvas()).into_any_element()
                    }
                } else if is_cef_active {
                    if let Some(surface) = cef_surface_opt {
                        surface.into_any_element()
                    } else if let Some(surface) = cdp_surface_opt {
                        surface.into_any_element()
                    } else {
                        div()
                            .size_full()
                            .bg(ob.bg_canvas())
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.5))
                            .text_color(ob.text_muted())
                            .child(if is_zh {
                                "正在启动内置浏览器…"
                            } else {
                                "Starting browser…"
                            })
                            .into_any_element()
                    }
                } else if let Some(surface) = cdp_surface_opt {
                    surface.into_any_element()
                } else if let Some(surface) = cef_surface_opt {
                    surface.into_any_element()
                } else {
                    div()
                        .size_full()
                        .bg(ob.bg_canvas())
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.5))
                        .text_color(ob.text_muted())
                        .child(if is_zh {
                            "正在连接浏览器…"
                        } else {
                            "Connecting browser…"
                        })
                        .into_any_element()
                };

                let page_menu_popover = page_menu_open.then(|| {
                    let url_ext = effective_url.clone();
                    let url_copy = effective_url.clone();
                    let has_url = !effective_url.trim().is_empty()
                        && !effective_url.eq_ignore_ascii_case("about:blank");
                    let mut menu = div()
                        .id("openbot-sp-br-page-menu")
                        .w(px(216.0))
                        .p(px(4.0))
                        .rounded(px(10.0))
                        .bg(ob.bg_surface())
                        .border_1()
                        .border_color(ob.border_strong_hairline())
                        .shadow_lg()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .id("openbot-sp-br-menu-new-tab")
                                .cursor_pointer()
                                .h(px(30.0))
                                .px(px(8.0))
                                .rounded(px(6.0))
                                .hover(|s| s.bg(ob.hover()))
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .text_size(px(12.5))
                                .text_color(ob.text_primary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.open_new_browser_tab_from_side_panel(false, cx);
                                    }),
                                )
                                .child(crate::views::browser::openbot_browser_icon(
                                    crate::views::browser::OpenBotBrowserIcon::Plus,
                                    13.5,
                                    ob.text_muted(),
                                ))
                                .child(if is_zh {
                                    "新建浏览器标签页"
                                } else {
                                    "New browser tab"
                                }),
                        )
                        .child(
                            div()
                                .id("openbot-sp-br-menu-hard-reload")
                                .cursor_pointer()
                                .h(px(30.0))
                                .px(px(8.0))
                                .rounded(px(6.0))
                                .hover(|s| s.bg(ob.hover()))
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .text_size(px(12.5))
                                .text_color(ob.text_primary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.bot_fusion.side_panel.browser_page_menu_open = false;
                                        if let Some(ref bw) = this.browser_workspace {
                                            bw.update(cx, |w, wcx| w.hard_reload(wcx));
                                        }
                                        cx.notify();
                                    }),
                                )
                                .child(crate::views::browser::openbot_browser_icon(
                                    crate::views::browser::OpenBotBrowserIcon::Reload,
                                    13.0,
                                    ob.text_muted(),
                                ))
                                .child(if is_zh {
                                    "强制重建刷新"
                                } else {
                                    "Hard reload tab"
                                }),
                        );

                    if has_url {
                        menu = menu
                            .child(
                                div()
                                    .id("openbot-sp-br-menu-open-external")
                                    .cursor_pointer()
                                    .h(px(30.0))
                                    .px(px(8.0))
                                    .rounded(px(6.0))
                                    .hover(|s| s.bg(ob.hover()))
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .text_size(px(12.5))
                                    .text_color(ob.text_primary())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.bot_fusion.side_panel.browser_page_menu_open =
                                                false;
                                            let _ = crate::views::app_shell::provider_reauth::open_external_url_in_system_browser(&url_ext);
                                            cx.notify();
                                        }),
                                    )
                                    .child(crate::views::browser::openbot_browser_icon(
                                        crate::views::browser::OpenBotBrowserIcon::ExternalLink,
                                        13.0,
                                        ob.text_muted(),
                                    ))
                                    .child(if is_zh {
                                        "在系统浏览器中打开"
                                    } else {
                                        "Open in system browser"
                                    }),
                            )
                            .child(
                                div()
                                    .id("openbot-sp-br-menu-copy-url")
                                    .cursor_pointer()
                                    .h(px(30.0))
                                    .px(px(8.0))
                                    .rounded(px(6.0))
                                    .hover(|s| s.bg(ob.hover()))
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .text_size(px(12.5))
                                    .text_color(ob.text_primary())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.bot_fusion.side_panel.browser_page_menu_open =
                                                false;
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                url_copy.clone(),
                                            ));
                                            this.enqueue_localized_toast(
                                                "已复制链接",
                                                "Link copied",
                                                1500,
                                                cx,
                                            );
                                            cx.notify();
                                        }),
                                    )
                                    .child(crate::views::browser::openbot_browser_icon(
                                        crate::views::browser::OpenBotBrowserIcon::Copy,
                                        13.0,
                                        ob.text_muted(),
                                    ))
                                    .child(if is_zh { "复制链接" } else { "Copy link" }),
                            );
                    }

                    menu = menu.child(
                        div()
                            .id("openbot-sp-br-menu-open-dl-dir")
                            .cursor_pointer()
                            .h(px(30.0))
                            .px(px(8.0))
                            .rounded(px(6.0))
                            .hover(|s| s.bg(ob.hover()))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .text_size(px(12.5))
                            .text_color(ob.text_primary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.bot_fusion.side_panel.browser_page_menu_open = false;
                                    let dir = this
                                        .browser_workspace
                                        .as_ref()
                                        .map(|bw| bw.read(cx).cef_host.downloads_dir())
                                        .unwrap_or_else(|| {
                                            crate::views::drawer::downloads_manager::resolve_default_downloads_dir(
                                                &this.app_root_dir,
                                            )
                                        });
                                    let _ = std::fs::create_dir_all(&dir);
                                    crate::views::app_shell::shell_stage_actions::open_path_with_os(
                                        &dir, false,
                                    );
                                    cx.notify();
                                }),
                            )
                            .child(crate::views::browser::openbot_browser_icon(
                                crate::views::browser::OpenBotBrowserIcon::Folder,
                                13.0,
                                ob.text_muted(),
                            ))
                            .child(if is_zh {
                                "打开下载文件夹"
                            } else {
                                "Open Downloads folder"
                            }),
                    );

                    if is_cef_active || is_live_side_wkwebview {
                        menu = menu
                            .child(div().w_full().h(px(1.0)).my(px(2.0)).bg(ob.border_hairline()))
                            .child(
                                div()
                                    .h(px(30.0))
                                    .px(px(8.0))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(ob.text_secondary())
                                            .child(if is_zh { "缩放" } else { "Zoom" }),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(4.0))
                                            .child(
                                                div()
                                                    .id("openbot-sp-br-zoom-out")
                                                    .w(px(24.0))
                                                    .h(px(24.0))
                                                    .rounded(px(5.0))
                                                    .bg(ob.bg_control())
                                                    .hover(|s| s.bg(ob.bg_control_hover()))
                                                    .cursor_pointer()
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            if let Some(ref bw) =
                                                                this.browser_workspace
                                                            {
                                                                bw.update(cx, |w, wcx| {
                                                                    w.zoom_out(wcx)
                                                                });
                                                            }
                                                        }),
                                                    )
                                                    .child(
                                                        crate::views::browser::openbot_browser_icon(
                                                            crate::views::browser::OpenBotBrowserIcon::Minus,
                                                            12.0,
                                                            ob.text_primary(),
                                                        ),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .id("openbot-sp-br-zoom-reset")
                                                    .h(px(24.0))
                                                    .px(px(6.0))
                                                    .rounded(px(5.0))
                                                    .hover(|s| s.bg(ob.hover()))
                                                    .cursor_pointer()
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .text_size(px(11.5))
                                                    .text_color(ob.text_primary())
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            if let Some(ref bw) =
                                                                this.browser_workspace
                                                            {
                                                                bw.update(cx, |w, wcx| {
                                                                    w.zoom_reset(wcx)
                                                                });
                                                            }
                                                        }),
                                                    )
                                                    .child(format!("{zoom_pct}%")),
                                            )
                                            .child(
                                                div()
                                                    .id("openbot-sp-br-zoom-in")
                                                    .w(px(24.0))
                                                    .h(px(24.0))
                                                    .rounded(px(5.0))
                                                    .bg(ob.bg_control())
                                                    .hover(|s| s.bg(ob.bg_control_hover()))
                                                    .cursor_pointer()
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            if let Some(ref bw) =
                                                                this.browser_workspace
                                                            {
                                                                bw.update(cx, |w, wcx| {
                                                                    w.zoom_in(wcx)
                                                                });
                                                            }
                                                        }),
                                                    )
                                                    .child(
                                                        crate::views::browser::openbot_browser_icon(
                                                            crate::views::browser::OpenBotBrowserIcon::Plus,
                                                            12.0,
                                                            ob.text_primary(),
                                                        ),
                                                    ),
                                            ),
                                    ),
                            );
                    }

                    menu = menu
                        .child(div().w_full().h(px(1.0)).my(px(2.0)).bg(ob.border_hairline()))
                        .child(
                            div()
                                .id("openbot-sp-br-menu-toggle-tabs")
                                .cursor_pointer()
                                .h(px(30.0))
                                .px(px(8.0))
                                .rounded(px(6.0))
                                .hover(|s| s.bg(ob.hover()))
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .text_size(px(12.5))
                                .text_color(ob.text_primary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_side_panel_browser_page_tabs(cx);
                                    }),
                                )
                                .child(crate::views::browser::openbot_browser_icon(
                                    if page_tabs_shown {
                                        crate::views::browser::OpenBotBrowserIcon::Group
                                    } else {
                                        crate::views::browser::OpenBotBrowserIcon::Ungroup
                                    },
                                    13.0,
                                    ob.text_muted(),
                                ))
                                .child(if page_tabs_shown {
                                    if is_zh {
                                        "将页面合并在一个标签页中"
                                    } else {
                                        "Combine pages in one tab"
                                    }
                                } else if is_zh {
                                    "以标签页显示页面"
                                } else {
                                    "Show pages as tabs"
                                }),
                        );

                    if !maximized && !has_split {
                        menu = menu.child(
                            div()
                                .id("openbot-sp-br-menu-split-down")
                                .cursor_pointer()
                                .h(px(30.0))
                                .px(px(8.0))
                                .rounded(px(6.0))
                                .hover(|s| s.bg(ob.hover()))
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .text_size(px(12.5))
                                .text_color(ob.text_primary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.bot_fusion.side_panel.browser_page_menu_open = false;
                                        this.split_unified_side_panel_down(
                                            SidePanelPaneKind::Files,
                                            cx,
                                        );
                                    }),
                                )
                                .child(crate::views::browser::openbot_browser_icon(
                                    crate::views::browser::OpenBotBrowserIcon::Maximize2,
                                    13.0,
                                    ob.text_muted(),
                                ))
                                .child(tr_str(lang, "向下拆分", "Split down")),
                        );
                    }

                    if let Some(url) = miniapp_url {
                        let u_launch = url.clone();
                        menu = menu.child(
                            div()
                                .id("openbot-sp-br-launch-miniapp")
                                .cursor_pointer()
                                .h(px(30.0))
                                .px(px(8.0))
                                .rounded(px(6.0))
                                .hover(|s| s.bg(ob.hover()))
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .text_size(px(12.5))
                                .text_color(ob.text_primary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.bot_fusion.side_panel.browser_page_menu_open = false;
                                        this.handle_inspector_action(
                                            InspectorAction::LaunchMiniApp(u_launch.clone()),
                                            cx,
                                        );
                                    }),
                                )
                                .child(openbot_stage_icon(
                                    OpenBotStageIcon::Sparkles,
                                    13.0,
                                    ob.text_muted(),
                                ))
                                .child(tr_str(lang, "启动当前助手 MiniApp", "Launch MiniApp")),
                        );
                    }

                    menu = menu
                        .child(div().w_full().h(px(1.0)).my(px(2.0)).bg(ob.border_hairline()))
                        .child(
                            div()
                                .id("openbot-sp-br-menu-settings")
                                .cursor_pointer()
                                .h(px(30.0))
                                .px(px(8.0))
                                .rounded(px(6.0))
                                .hover(|s| s.bg(ob.hover()))
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .text_size(px(12.5))
                                .text_color(ob.text_primary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.bot_fusion.side_panel.browser_page_menu_open = false;
                                        this.navigate_settings_to(
                                            crate::views::settings::settings_type::SettingsSectionType::Browser,
                                            cx,
                                        );
                                        this.refresh_browser_settings_async(cx);
                                    }),
                                )
                                .child(crate::views::browser::openbot_browser_icon(
                                    crate::views::browser::OpenBotBrowserIcon::SlidersHorizontal,
                                    13.0,
                                    ob.text_muted(),
                                ))
                                .child(if is_zh {
                                    "浏览器设置"
                                } else {
                                    "Browser settings"
                                }),
                        );

                    div()
                        .absolute()
                        .top(px(toolbar_h + 4.0))
                        .right(px(10.0))
                        .occlude()
                        .child(menu)
                });

                let domain_approval_banner: Option<AnyElement> =
                    pending_domain_apr.as_ref().map(|(apr, unlocked)| {
                        let disp = apr.display_info();
                        let accent_hex = if disp.has_spoof_warning {
                            0xEF4444
                        } else {
                            0x3B82F6
                        };
                        let mut allow_once = div()
                            .id("openbot-sp-br-domain-allow-once")
                            .h(px(26.0))
                            .px(px(10.0))
                            .rounded(px(7.0))
                            .bg(ob.bg_control())
                            .border_1()
                            .border_color(ob.border_strong_hairline())
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_primary())
                            .child(if is_zh { "同意（本次）" } else { "Allow Once" });

                        let mut allow_always = div()
                            .id("openbot-sp-br-domain-allow-always")
                            .h(px(26.0))
                            .px(px(10.0))
                            .rounded(px(7.0))
                            .bg(ob.accent())
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xFFFFFF))
                            .child(if is_zh {
                                "永久加入白名单"
                            } else {
                                "Allow Always"
                            });

                        let mut deny_btn = div()
                            .id("openbot-sp-br-domain-deny")
                            .h(px(26.0))
                            .px(px(10.0))
                            .rounded(px(7.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(0xEF4444, 0.14))
                            .border_1()
                            .border_color(TdesktopThemePalette::rgba_with_alpha(0xEF4444, 0.42))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xEF4444))
                            .child(if is_zh { "拒绝" } else { "Deny" });

                        if *unlocked {
                            let bw_once = bw.clone();
                            allow_once = allow_once
                                .cursor_pointer()
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        bw_once.update(cx, |w, wcx| {
                                            let _ = w.resolve_pending_domain_approval_from_bar(
                                                gpui_telegram_agent::hermes::browser_session::OriginApprovalDecision::AllowOnce,
                                                wcx,
                                            );
                                        });
                                        this.sync_side_browser_pane_from_workspace(cx);
                                        cx.notify();
                                    }),
                                );
                            let bw_always = bw.clone();
                            allow_always = allow_always
                                .cursor_pointer()
                                .hover(|s| s.bg(ob.accent_hover()))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        bw_always.update(cx, |w, wcx| {
                                            let _ = w.resolve_pending_domain_approval_from_bar(
                                                gpui_telegram_agent::hermes::browser_session::OriginApprovalDecision::AllowAlways,
                                                wcx,
                                            );
                                        });
                                        this.sync_side_browser_pane_from_workspace(cx);
                                        cx.notify();
                                    }),
                                );
                            let bw_deny = bw.clone();
                            deny_btn = deny_btn
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.85))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        bw_deny.update(cx, |w, wcx| {
                                            let _ = w.resolve_pending_domain_approval_from_bar(
                                                gpui_telegram_agent::hermes::browser_session::OriginApprovalDecision::Deny { note: None },
                                                wcx,
                                            );
                                        });
                                        this.sync_side_browser_pane_from_workspace(cx);
                                        cx.notify();
                                    }),
                                );
                        } else {
                            allow_once = allow_once.opacity(0.45);
                            allow_always = allow_always.opacity(0.45);
                            deny_btn = deny_btn.opacity(0.45);
                        }

                        let mut banner = div()
                            .id("openbot-sp-br-domain-approval-banner")
                            .w_full()
                            .flex_shrink_0()
                            .px(px(12.0))
                            .py(px(10.0))
                            .bg(ob.bg_surface())
                            .border_b_1()
                            .border_color(rgb(accent_hex))
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(if disp.has_spoof_warning {
                                                rgb(0xEF4444)
                                            } else {
                                                ob.text_primary()
                                            })
                                            .child(if disp.has_spoof_warning {
                                                if is_zh {
                                                    "高风险域名白名单审批"
                                                } else {
                                                    "Suspicious domain approval"
                                                }
                                            } else if is_zh {
                                                "域名白名单审批"
                                            } else {
                                                "Domain allowlist approval"
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .text_color(ob.text_muted())
                                            .child(if *unlocked {
                                                if is_zh {
                                                    "允许后才开始加载"
                                                } else {
                                                    "Loads only after approval"
                                                }
                                            } else if is_zh {
                                                "请核对域名…"
                                            } else {
                                                "Verify domain…"
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap(px(2.0))
                                    .text_size(px(12.0))
                                    .child(
                                        div()
                                            .text_color(ob.text_muted())
                                            .child(disp.host_prefix.clone()),
                                    )
                                    .child(
                                        div()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(ob.text_primary())
                                            .child(disp.registrable.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_color(ob.text_muted())
                                            .child(disp.host_suffix.clone()),
                                    ),
                            );

                        if let Some(ref warn) = disp.warning_text {
                            banner = banner.child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(0xEF4444))
                                    .child(warn.clone()),
                            );
                        }

                        banner
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap(px(6.0))
                                    .pt(px(2.0))
                                    .child(allow_always)
                                    .child(allow_once)
                                    .child(deny_btn),
                            )
                            .into_any_element()
                    });

                let waiting_approval_overlay: Option<AnyElement> =
                    if waiting_for_domain_approval_blank {
                        pending_domain_apr.as_ref().map(|(apr, _)| {
                            let host_label = if apr.host.trim().is_empty() {
                                apr.origin.clone()
                            } else {
                                apr.host.clone()
                            };
                            div()
                                .id("openbot-sp-br-domain-waiting-overlay")
                                .absolute()
                                .inset_0()
                                .bg(ob.bg_canvas())
                                .p(px(24.0))
                                .flex()
                                .flex_col()
                                .items_center()
                                .justify_center()
                                .gap(px(8.0))
                                .child(crate::views::browser::openbot_browser_icon(
                                    crate::views::browser::OpenBotBrowserIcon::Globe2,
                                    28.0,
                                    ob.accent(),
                                ))
                                .child(
                                    div()
                                        .text_size(px(13.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(if is_zh {
                                            format!("等待白名单授权：{host_label}")
                                        } else {
                                            format!("Awaiting allowlist approval: {host_label}")
                                        }),
                                )
                                .child(
                                    div()
                                        .max_w(px(320.0))
                                        .text_size(px(11.5))
                                        .text_color(ob.text_muted())
                                        .child(if is_zh {
                                            "在你点击「同意（本次）」或「永久加入白名单」之前，目标网页不会开始加载。"
                                        } else {
                                            "The target website will not begin loading until you click Allow Once or Allow Always."
                                        }),
                                )
                                .into_any_element()
                        })
                    } else {
                        None
                    };

                div()
                    .id("openbot-sp-pane-browser-inline")
                    .relative()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .bg(ob.bg_canvas())
                    .child(toolbar)
                    .when_some(domain_approval_banner, |el, banner| el.child(banner))
                    .child(
                        div()
                            .id("openbot-sp-br-live-viewport")
                            .relative()
                            .flex_1()
                            .min_h(px(0.0))
                            .w_full()
                            .overflow_hidden()
                            .bg(ob.bg_canvas())
                            .flex()
                            .flex_col()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    // Do NOT stop propagation: allow the embedded CefEngineSurface /
                                    // CdpViewportSurface to receive the click and claim GPUI focus.
                                    let mut changed = false;
                                    if this.bot_fusion.side_panel.browser_address_focused {
                                        this.bot_fusion.side_panel.browser_address_focused = false;
                                        this.clear_all_ime_preedits(cx);
                                        changed = true;
                                    }
                                    if this.bot_fusion.side_panel.browser_page_menu_open {
                                        this.bot_fusion.side_panel.browser_page_menu_open = false;
                                        changed = true;
                                    }
                                    this.composer.update(cx, |c, ccx| {
                                        if c.is_input_focused {
                                            c.is_input_focused = false;
                                            ccx.notify();
                                        }
                                    });
                                    if changed {
                                        cx.notify();
                                    }
                                }),
                            )
                            .child(viewport_body)
                            .when_some(waiting_approval_overlay, |el, ov| el.child(ov)),
                    )
                    .when_some(page_menu_popover, |el, pop| el.child(pop))
                    .into_any_element()
            }
            SidePanelPaneKind::MiniApps => {
                let active_chat_id = self.stage.read(cx).active_chat_id;
                let active_chat_miniapp: Option<(String, String)> = active_chat_id.and_then(|cid| {
                    let sb = self.sidebar.read(cx);
                    let uri = sb.bot_main_app_uris.get(&cid)?.clone();
                    if crate::components::bots::fapp_host::is_fabushi_app_uri(&uri) {
                        return None;
                    }
                    let name = sb
                        .dialogs
                        .iter()
                        .find(|d| d.id == cid)
                        .map(|d| d.peer_name.clone())
                        .unwrap_or_else(|| tr_str(lang, "当前对话小程序", "Chat Mini App").to_string());
                    Some((name, uri))
                });

                let mut seen_keys: HashSet<String> = HashSet::new();
                let mut rows: Vec<(String, String, String, String, String, bool)> = Vec::new();
                let mut push_entry = |entry: &gpui_telegram_proto::miniapp_contracts::MiniAppEntry,
                                      is_recent: bool| {
                    if crate::components::bots::fapp_host::is_fabushi_app_uri(&entry.web_url) {
                        return;
                    }
                    let Some(clean_bot_un) =
                        crate::views::content_hub::app_store_view::sanitize_miniapp_bot_username(
                            &entry.bot_username,
                        )
                    else {
                        return;
                    };
                    let key = format!(
                        "{}:{}",
                        clean_bot_un.to_ascii_lowercase(),
                        entry.short_name.trim().to_ascii_lowercase()
                    );
                    if entry.short_name.trim().is_empty() || !seen_keys.insert(key) {
                        return;
                    }
                    rows.push((
                        clean_bot_un.to_string(),
                        entry.short_name.trim().to_string(),
                        if entry.title.trim().is_empty() {
                            entry.short_name.clone()
                        } else {
                            entry.title.clone()
                        },
                        entry.description.clone(),
                        entry.web_url.clone(),
                        is_recent,
                    ));
                };
                for a in &self.miniapps.recent_mini_apps {
                    push_entry(a, true);
                }
                for a in &self.miniapps.installed_miniapps {
                    push_entry(a, false);
                }
                for a in &self.miniapps.catalog_miniapps {
                    push_entry(a, false);
                }

                let mut list = div()
                    .id("openbot-sp-miniapps-list")
                    .flex_1()
                    .w_full()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .p(px(14.0))
                    .flex()
                    .flex_col()
                    .gap(px(10.0));

                list = list.child(
                    div()
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(9.0))
                        .bg(ob.bg_surface())
                        .border_1()
                        .border_color(ob.border_hairline())
                        .text_size(px(11.5))
                        .text_color(ob.text_secondary())
                        .child(tr_str(
                            lang,
                            "在线 Web App 小程序在独立标签页运行，可与「插件」中的离线 .fapp 同时打开互不覆盖；拖动任意标签页到聊天窗口可转为悬浮窗。",
                            "Online Web App Mini Apps run in independent tabs alongside offline .fapp Plugins without overwriting. Drag any tab into a chat to float it.",
                        )),
                );

                if let Some((chat_name, uri)) = active_chat_miniapp {
                    let uri_open = uri.clone();
                    list = list.child(
                        div()
                            .id("openbot-sp-miniapps-active-chat-card")
                            .cursor_pointer()
                            .w_full()
                            .p(px(12.0))
                            .rounded(px(12.0))
                            .bg(ob.bg_surface())
                            .border_1()
                            .border_color(ob.accent())
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    let cid = this.stage.read(cx).active_chat_id;
                                    this.launch_miniapp_from_uri(
                                        &uri_open,
                                        cid,
                                        gpui_telegram_proto::miniapp_contracts::MiniAppLaunchMode::MainMiniApp,
                                        cx,
                                    );
                                }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .w(px(34.0))
                                            .h(px(34.0))
                                            .rounded(px(9.0))
                                            .bg(rgba(0x4C8DFF24))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(tg_icon_rgba(
                                                IconName::HubAppStore,
                                                16.0,
                                                ob.accent(),
                                            )),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(13.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(ob.text_primary())
                                                    .child(chat_name),
                                            )
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(11.0))
                                                    .text_color(ob.text_muted())
                                                    .child(tr_str(
                                                        lang,
                                                        "当前对话关联在线小程序",
                                                        "Linked online Mini App",
                                                    )),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(8.0))
                                    .bg(ob.accent())
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xFFFFFF))
                                    .child(tr_str(lang, "打开", "Open")),
                            ),
                    );
                }

                if rows.is_empty() {
                    list = list.child(
                        div()
                            .w_full()
                            .py(px(28.0))
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(8.0))
                            .child(tg_icon_rgba(IconName::HubAppStore, 28.0, ob.text_muted()))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(ob.text_secondary())
                                    .child(tr_str(
                                        lang,
                                        "暂无可用在线小程序，可点击刷新或前往应用市场发现",
                                        "No online Mini Apps cached yet. Refresh or browse Marketplace.",
                                    )),
                            ),
                    );
                } else {
                    for (idx, (bot_un, short_name, title, desc, web_url, is_recent)) in
                        rows.into_iter().enumerate()
                    {
                        let b_open = bot_un.clone();
                        let s_open = short_name.clone();
                        let u_open = (!web_url.trim().is_empty()).then_some(web_url.clone());
                        let b_new = bot_un.clone();
                        let s_new = short_name.clone();
                        let sub =
                            crate::views::content_hub::app_store_view::format_miniapp_subtitle(
                                &bot_un, &web_url, &desc,
                            );
                        let u_new = (!web_url.trim().is_empty()).then_some(web_url);
                        list = list.child(
                            div()
                                .id(("openbot-sp-miniapp-item", idx))
                                .cursor_pointer()
                                .w_full()
                                .px(px(12.0))
                                .py(px(10.0))
                                .rounded(px(11.0))
                                .bg(ob.bg_surface())
                                .border_1()
                                .border_color(ob.border_hairline())
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(10.0))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        let cid = this.stage.read(cx).active_chat_id;
                                        this.launch_miniapp_online_explicit(
                                            &b_open,
                                            &s_open,
                                            cid,
                                            gpui_telegram_proto::miniapp_contracts::MiniAppLaunchMode::DirectLink,
                                            None,
                                            u_open.clone(),
                                            cx,
                                        );
                                    }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .items_center()
                                        .gap(px(10.0))
                                        .child(
                                            div()
                                                .w(px(32.0))
                                                .h(px(32.0))
                                                .rounded(px(8.0))
                                                .bg(ob.bg_control())
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .child(tg_icon_rgba(
                                                    IconName::HubAppStore,
                                                    15.0,
                                                    ob.text_secondary(),
                                                )),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .flex()
                                                .flex_col()
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(6.0))
                                                        .child(
                                                            div()
                                                                .truncate()
                                                                .text_size(px(13.0))
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(ob.text_primary())
                                                                .child(title),
                                                        )
                                                        .when(is_recent, |el| {
                                                            el.child(
                                                                div()
                                                                    .px(px(5.0))
                                                                    .py(px(1.0))
                                                                    .rounded(px(4.0))
                                                                    .bg(ob.bg_control())
                                                                    .text_size(px(9.5))
                                                                    .text_color(ob.text_muted())
                                                                    .child(tr_str(
                                                                        lang, "最近", "Recent",
                                                                    )),
                                                            )
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .truncate()
                                                        .text_size(px(11.0))
                                                        .text_color(ob.text_muted())
                                                        .child(sub),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(5.0))
                                        .child(
                                            div()
                                                .id(("openbot-sp-miniapp-newtab", idx))
                                                .cursor_pointer()
                                                .px(px(8.0))
                                                .py(px(4.0))
                                                .rounded(px(7.0))
                                                .bg(ob.bg_control())
                                                .hover(|s| s.bg(ob.hover()))
                                                .text_size(px(10.5))
                                                .text_color(ob.text_secondary())
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        let cid = this.stage.read(cx).active_chat_id;
                                                        this.launch_miniapp_online_new_tab(
                                                            &b_new,
                                                            &s_new,
                                                            cid,
                                                            gpui_telegram_proto::miniapp_contracts::MiniAppLaunchMode::DirectLink,
                                                            None,
                                                            u_new.clone(),
                                                            cx,
                                                        );
                                                    }),
                                                )
                                                .child(tr_str(lang, "新标签", "New Tab")),
                                        )
                                        .child(
                                            div()
                                                .px(px(9.0))
                                                .py(px(4.0))
                                                .rounded(px(7.0))
                                                .bg(ob.accent())
                                                .text_size(px(11.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(0xFFFFFF))
                                                .child(tr_str(lang, "打开", "Open")),
                                        ),
                                ),
                        );
                    }
                }

                div()
                    .flex_1()
                    .w_full()
                    .min_h(px(0.0))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .h(px(42.0))
                            .px(px(14.0))
                            .flex_shrink_0()
                            .border_b_1()
                            .border_color(ob.border_hairline())
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(7.0))
                                    .child(tg_icon_rgba(
                                        IconName::HubAppStore,
                                        15.0,
                                        ob.text_primary(),
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ob.text_primary())
                                            .child(tr_str(lang, "小程序", "Mini Apps")),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id("openbot-sp-miniapps-refresh")
                                            .cursor_pointer()
                                            .px(px(8.0))
                                            .py(px(4.0))
                                            .rounded(px(7.0))
                                            .bg(ob.bg_control())
                                            .hover(|s| s.bg(ob.bg_control_hover()))
                                            .text_size(px(11.5))
                                            .text_color(ob.text_secondary())
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.refresh_miniapps_catalog(None, cx);
                                                }),
                                            )
                                            .child(tr_str(lang, "刷新", "Refresh")),
                                    )
                                    .child(
                                        div()
                                            .id("openbot-sp-miniapps-center")
                                            .cursor_pointer()
                                            .px(px(8.0))
                                            .py(px(4.0))
                                            .rounded(px(7.0))
                                            .bg(ob.bg_control())
                                            .hover(|s| s.bg(ob.bg_control_hover()))
                                            .text_size(px(11.5))
                                            .text_color(ob.text_secondary())
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.open_marketplace_tab(
                                                        crate::views::content_hub::MarketplaceNavTab::MiniApps,
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child(tr_str(lang, "发现更多", "Explore")),
                                    ),
                            ),
                    )
                    .child(list)
                    .into_any_element()
            }
            SidePanelPaneKind::Plugins => {
                let mut plugins = self.miniapps.fapp_installed_records.clone();
                plugins.sort_by_key(|r| {
                    (
                        r.status != fabushi_harness::apps::InstalledAppStatus::Active,
                        r.name.to_ascii_lowercase(),
                    )
                });

                let mut list = div()
                    .id("openbot-sp-plugins-list")
                    .flex_1()
                    .w_full()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .p(px(14.0))
                    .flex()
                    .flex_col()
                    .gap(px(10.0));

                list = list.child(
                    div()
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(9.0))
                        .bg(ob.bg_surface())
                        .border_1()
                        .border_color(ob.border_hairline())
                        .text_size(px(11.5))
                        .text_color(ob.text_secondary())
                        .child(tr_str(
                            lang,
                            "本地离线 .fapp 插件在独立标签页运行，可与在线「小程序」同时打开并排使用，绝不会互相覆盖；Bot 也可以自由选择在哪个标签页打开或切换。",
                            "Local offline .fapp Plugins run in independent tabs side-by-side with online Mini Apps without overwriting. Bots can also pick or switch tabs freely.",
                        )),
                );

                if plugins.is_empty() {
                    list = list.child(
                        div()
                            .w_full()
                            .py(px(32.0))
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(10.0))
                            .child(tg_icon_rgba(
                                IconName::MarketplacePlug,
                                28.0,
                                rgba(0x16A34ACC),
                            ))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(ob.text_secondary())
                                    .child(tr_str(
                                        lang,
                                        "尚未安装本地离线插件 (.fapp)",
                                        "No local offline plugins (.fapp) installed yet",
                                    )),
                            )
                            .child(
                                div()
                                    .id("openbot-sp-plugins-empty-store")
                                    .cursor_pointer()
                                    .px(px(14.0))
                                    .py(px(7.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(0x16A34A))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xFFFFFF))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.open_marketplace_tab(
                                                crate::views::content_hub::MarketplaceNavTab::Plugins,
                                                cx,
                                            );
                                        }),
                                    )
                                    .child(tr_str(lang, "前往插件市场安装", "Browse Plugin Store")),
                            ),
                    );
                } else {
                    for (idx, rec) in plugins.iter().enumerate() {
                        let is_active =
                            rec.status == fabushi_harness::apps::InstalledAppStatus::Active;
                        let aid_open = rec.app_id.clone();
                        let aid_new = rec.app_id.clone();
                        let online_target =
                            crate::components::bots::fapp_host::fapp_record_online_target(rec);
                        let title = if rec.name.trim().is_empty() {
                            rec.app_id.clone()
                        } else {
                            rec.name.clone()
                        };
                        let subtitle = format!("{} · v{}", rec.app_id, rec.version);
                        list = list.child(
                            div()
                                .id(("openbot-sp-plugin-item", idx))
                                .cursor_pointer()
                                .w_full()
                                .px(px(12.0))
                                .py(px(10.0))
                                .rounded(px(11.0))
                                .bg(ob.bg_surface())
                                .border_1()
                                .border_color(ob.border_hairline())
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(10.0))
                                .when(is_active, |el| {
                                    let aid_click = aid_open.clone();
                                    el.on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.launch_installed_fapp_offline(&aid_click, cx);
                                        }),
                                    )
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .items_center()
                                        .gap(px(10.0))
                                        .child(
                                            div()
                                                .w(px(32.0))
                                                .h(px(32.0))
                                                .rounded(px(8.0))
                                                .bg(rgba(0x16A34A1F))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .child(tg_icon_rgba(
                                                    IconName::MarketplacePlug,
                                                    15.0,
                                                    rgba(0x16A34AFF),
                                                )),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .flex()
                                                .flex_col()
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(6.0))
                                                        .child(
                                                            div()
                                                                .truncate()
                                                                .text_size(px(13.0))
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(ob.text_primary())
                                                                .child(title),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_shrink_0()
                                                                .px(px(5.0))
                                                                .py(px(1.0))
                                                                .rounded(px(4.0))
                                                                .bg(if is_active {
                                                                    rgba(0x16A34A22)
                                                                } else {
                                                                    rgba(0xEF444422)
                                                                })
                                                                .text_size(px(9.5))
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(if is_active {
                                                                    rgb(0x16A34A)
                                                                } else {
                                                                    rgb(0xEF4444)
                                                                })
                                                                .child(if is_active {
                                                                    tr_str(lang, "离线 .fapp", "Offline .fapp")
                                                                } else {
                                                                    tr_str(lang, "已隔离", "Disabled")
                                                                }),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .truncate()
                                                        .text_size(px(11.0))
                                                        .text_color(ob.text_muted())
                                                        .child(subtitle),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(5.0))
                                        .when_some(online_target, |row, (ob_bot, ob_short, ob_url)| {
                                            row.child(
                                                div()
                                                    .id(("openbot-sp-plugin-online", idx))
                                                    .cursor_pointer()
                                                    .px(px(7.0))
                                                    .py(px(4.0))
                                                    .rounded(px(7.0))
                                                    .bg(ob.bg_control())
                                                    .hover(|s| s.bg(ob.hover()))
                                                    .text_size(px(10.5))
                                                    .text_color(ob.text_secondary())
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            let cid =
                                                                this.stage.read(cx).active_chat_id;
                                                            this.launch_miniapp_online_explicit(
                                                                &ob_bot,
                                                                &ob_short,
                                                                cid,
                                                                gpui_telegram_proto::miniapp_contracts::MiniAppLaunchMode::DirectLink,
                                                                None,
                                                                ob_url.clone(),
                                                                cx,
                                                            );
                                                        }),
                                                    )
                                                    .child(tr_str(lang, "在线版", "Online")),
                                            )
                                        })
                                        .when(is_active, |row| {
                                            row.child(
                                                div()
                                                    .id(("openbot-sp-plugin-newtab", idx))
                                                    .cursor_pointer()
                                                    .px(px(7.0))
                                                    .py(px(4.0))
                                                    .rounded(px(7.0))
                                                    .bg(ob.bg_control())
                                                    .hover(|s| s.bg(ob.hover()))
                                                    .text_size(px(10.5))
                                                    .text_color(ob.text_secondary())
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.launch_installed_fapp_offline_new_tab(
                                                                &aid_new, cx,
                                                            );
                                                        }),
                                                    )
                                                    .child(tr_str(lang, "新标签", "New Tab")),
                                            )
                                            .child(
                                                div()
                                                    .px(px(9.0))
                                                    .py(px(4.0))
                                                    .rounded(px(7.0))
                                                    .bg(rgb(0x16A34A))
                                                    .text_size(px(11.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(0xFFFFFF))
                                                    .child(tr_str(lang, "打开", "Open")),
                                            )
                                        }),
                                ),
                        );
                    }
                }

                div()
                    .flex_1()
                    .w_full()
                    .min_h(px(0.0))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .h(px(42.0))
                            .px(px(14.0))
                            .flex_shrink_0()
                            .border_b_1()
                            .border_color(ob.border_hairline())
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(7.0))
                                    .child(tg_icon_rgba(
                                        IconName::MarketplacePlug,
                                        15.0,
                                        rgba(0x16A34AFF),
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ob.text_primary())
                                            .child(tr_str(lang, "插件", "Plugins")),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id("openbot-sp-plugins-refresh")
                                            .cursor_pointer()
                                            .px(px(8.0))
                                            .py(px(4.0))
                                            .rounded(px(7.0))
                                            .bg(ob.bg_control())
                                            .hover(|s| s.bg(ob.bg_control_hover()))
                                            .text_size(px(11.5))
                                            .text_color(ob.text_secondary())
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.sync_fapp_contributions(cx);
                                                    this.refresh_miniapps_catalog(None, cx);
                                                }),
                                            )
                                            .child(tr_str(lang, "刷新", "Refresh")),
                                    )
                                    .child(
                                        div()
                                            .id("openbot-sp-plugins-store")
                                            .cursor_pointer()
                                            .px(px(8.0))
                                            .py(px(4.0))
                                            .rounded(px(7.0))
                                            .bg(ob.bg_control())
                                            .hover(|s| s.bg(ob.bg_control_hover()))
                                            .text_size(px(11.5))
                                            .text_color(ob.text_secondary())
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.open_marketplace_tab(
                                                        crate::views::content_hub::MarketplaceNavTab::Plugins,
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child(tr_str(lang, "插件市场", "Plugin Store")),
                                    ),
                            ),
                    )
                    .child(list)
                    .into_any_element()
            }
            SidePanelPaneKind::Files => {
                let (all_files, media_items) = {
                    let insp = self.inspector.read(cx);
                    (
                        insp.shared_media.files.clone(),
                        insp.shared_media.media_items.clone(),
                    )
                };
                let filter_raw = self
                    .bot_fusion
                    .side_panel
                    .files_filter_draft
                    .trim()
                    .to_string();
                let filter_lower = filter_raw.to_ascii_lowercase();
                let files: Vec<_> = if filter_lower.is_empty() {
                    all_files
                } else {
                    all_files
                        .into_iter()
                        .filter(|f| f.name.to_ascii_lowercase().contains(&filter_lower))
                        .collect()
                };
                let mut col = div()
                    .id("openbot-sp-pane-files")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .p(px(14.0))
                    .flex()
                    .flex_col()
                    .gap(px(12.0));

                if !filter_raw.is_empty() {
                    col = col.child(
                        div()
                            .w_full()
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .bg(ob.bg_surface())
                            .border_1()
                            .border_color(ob.border_hairline())
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(px(12.0))
                                    .text_color(ob.text_secondary())
                                    .child(format!(
                                        "{}: {}",
                                        tr_str(lang, "筛选", "Filter"),
                                        filter_raw
                                    )),
                            )
                            .child(
                                div()
                                    .id("openbot-sp-files-clear-filter")
                                    .cursor_pointer()
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .rounded(px(5.0))
                                    .bg(ob.bg_control())
                                    .hover(|s| s.bg(ob.bg_control_hover()))
                                    .text_size(px(11.0))
                                    .text_color(ob.text_secondary())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.bot_fusion.side_panel.files_filter_draft.clear();
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "清除", "Clear")),
                            ),
                    );
                }

                // Shared Files & Media
                let mut files_card = div()
                    .w_full()
                    .rounded(px(8.0))
                    .bg(ob.bg_surface())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .overflow_hidden()
                    .flex()
                    .flex_col();
                if files.is_empty() && (media_items.is_empty() || !filter_lower.is_empty()) {
                    files_card = files_card.child(
                        div()
                            .px(px(12.0))
                            .py(px(12.0))
                            .text_size(px(12.5))
                            .text_color(ob.text_muted())
                            .child(if filter_lower.is_empty() {
                                tr_str(
                                    lang,
                                    "当前会话暂无共享文件或媒体。",
                                    "No shared files or media yet.",
                                )
                            } else {
                                tr_str(lang, "没有匹配的共享文件。", "No matching shared files.")
                            }),
                    );
                } else {
                    for (idx, f) in files.iter().enumerate() {
                        let fname = f.name.clone();
                        files_card = files_card.child(
                            div()
                                .id(("openbot-sp-file-row", idx))
                                .cursor_pointer()
                                .w_full()
                                .min_h(px(40.0))
                                .px(px(12.0))
                                .hover(|s| s.bg(ob.hover()))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        let fpath = std::path::Path::new(&fname);
                                        if fpath.is_absolute()
                                            && this
                                                .bot_fusion
                                                .side_panel
                                                .sync_file_tab_path_availability(
                                                    SidePanelPaneKind::Files.as_str(),
                                                    fpath,
                                                )
                                        {
                                            this.show_non_chat_toast(
                                                "File is no longer available on disk.",
                                                2400,
                                                cx,
                                            );
                                            return;
                                        }
                                        let chat_no_forwards = this.stage.read(cx).no_forwards;
                                        this.show_media_viewer_with_no_forwards(
                                            fname.clone(),
                                            false,
                                            chat_no_forwards,
                                            cx,
                                        );
                                    }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_size(px(13.0))
                                        .text_color(ob.text_primary())
                                        .child(f.name.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(ob.text_muted())
                                        .child(f.size_text.clone()),
                                ),
                        );
                    }
                    for (idx, m) in media_items.iter().take(6).enumerate() {
                        let url = m.url.clone();
                        let is_vid = m.is_video;
                        files_card = files_card.child(
                            div()
                                .id(("openbot-sp-media-row", idx))
                                .cursor_pointer()
                                .w_full()
                                .min_h(px(40.0))
                                .px(px(12.0))
                                .hover(|s| s.bg(ob.hover()))
                                .flex()
                                .items_center()
                                .justify_between()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        let chat_no_forwards = this.stage.read(cx).no_forwards;
                                        this.show_media_viewer_with_no_forwards(
                                            url.clone(),
                                            is_vid,
                                            chat_no_forwards,
                                            cx,
                                        );
                                    }),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(13.0))
                                        .text_color(ob.text_primary())
                                        .child(if m.caption.is_empty() {
                                            format!("Media #{}", m.id)
                                        } else {
                                            m.caption.clone()
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(ob.text_muted())
                                        .child(if is_vid { "Video" } else { "Photo" }),
                                ),
                        );
                    }
                }
                col = col
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_muted())
                            .child(format!(
                                "{} ({})",
                                tr_str(lang, "共享文件与媒体", "Shared Files & Media"),
                                files.len() + media_items.len()
                            )),
                    )
                    .child(files_card);

                // Bot Knowledge: Memories + Skills
                col = col.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_muted())
                                .child(format!(
                                    "{} ({}) · {} ({})",
                                    tr_str(lang, "记忆", "Memories"),
                                    snap.memories.len(),
                                    tr_str(lang, "技能", "Skills"),
                                    snap.skills.len()
                                )),
                        )
                        .child(
                            div()
                                .id("openbot-sp-files-tidy")
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .bg(ob.bg_surface())
                                .border_1()
                                .border_color(ob.border_hairline())
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .text_size(px(11.5))
                                .text_color(ob.text_secondary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.bot_fusion_tidy_memories(cx);
                                    }),
                                )
                                .child(tr_str(lang, "整理去重", "Tidy")),
                        ),
                );
                for (idx, m) in snap.memories.iter().take(6).enumerate() {
                    let mid = m.id.clone();
                    col = col.child(
                        div()
                            .id(("openbot-sp-mem", idx))
                            .w_full()
                            .px(px(10.0))
                            .py(px(8.0))
                            .rounded(px(8.0))
                            .bg(ob.bg_surface())
                            .border_1()
                            .border_color(ob.border_hairline())
                            .flex()
                            .items_start()
                            .justify_between()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(12.0))
                                    .text_color(ob.text_primary())
                                    .child(m.content.clone()),
                            )
                            .child(
                                div()
                                    .id(("openbot-sp-mem-del", idx))
                                    .cursor_pointer()
                                    .text_size(px(11.5))
                                    .text_color(ob.text_muted())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.bot_fusion_delete_memory(mid.clone(), cx);
                                        }),
                                    )
                                    .child("×"),
                            ),
                    );
                }
                for (idx, sk) in snap.skills.iter().enumerate() {
                    let sid = sk.skill_id.clone();
                    let next_en = !sk.enabled;
                    col = col.child(
                        div()
                            .id(("openbot-sp-skill", idx))
                            .w_full()
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(8.0))
                            .bg(ob.bg_surface())
                            .border_1()
                            .border_color(ob.border_hairline())
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(ob.text_primary())
                                    .child(format!("${} · {}", sk.slug, sk.name)),
                            )
                            .child(
                                div()
                                    .id(("openbot-sp-skill-tgl", idx))
                                    .cursor_pointer()
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .rounded(px(5.0))
                                    .bg(if sk.enabled {
                                        ob.bg_control_active()
                                    } else {
                                        ob.bg_canvas()
                                    })
                                    .text_size(px(10.5))
                                    .text_color(if sk.enabled {
                                        ob.success()
                                    } else {
                                        ob.text_muted()
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.bot_fusion_toggle_skill(sid.clone(), next_en, cx);
                                        }),
                                    )
                                    .child(if sk.enabled { "ON" } else { "OFF" }),
                            ),
                    );
                }
                col.into_any_element()
            }
            SidePanelPaneKind::Threads => {
                let (threads, active_tid, chat_title) = {
                    let st = self.stage.read(cx);
                    (
                        st.thread_tabs.clone(),
                        st.active_thread_id.clone(),
                        st.chat_title.clone(),
                    )
                };
                let is_zh = lang.starts_with("zh");
                let main_selected = active_tid.is_none();
                let main_label = if chat_title.trim().is_empty() {
                    tr_str(lang, "主对话", "Main conversation").to_string()
                } else {
                    format!("{} ({})", chat_title, tr_str(lang, "主对话", "Main"))
                };
                let thread_row_hover = ob.bg_control_hover();
                let mut col = div()
                    .id("openbot-sp-pane-threads")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .p(px(14.0))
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
                                    .text_color(ob.text_muted())
                                    .child(format!(
                                        "{} ({})",
                                        tr_str(lang, "对话话题", "Threads"),
                                        threads.len()
                                    )),
                            )
                            .child(
                                div()
                                    .id("openbot-sp-new-branch")
                                    .cursor_pointer()
                                    .px(px(9.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .bg(ob.bg_control_hover())
                                    .border_1()
                                    .border_color(ob.border_strong_hairline())
                                    .text_size(px(11.5))
                                    .text_color(ob.text_primary())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            let next_idx =
                                                this.stage.read(cx).next_thread_tab_number();
                                            let lbl = if is_zh {
                                                format!("新对话 #{next_idx}")
                                            } else {
                                                format!("Thread #{next_idx}")
                                            };
                                            let (cid_opt, created_tid) =
                                                this.stage.update(cx, |st, scx| {
                                                    let tid = st
                                                        .append_and_focus_thread_tab(lbl.clone());
                                                    scx.notify();
                                                    (st.active_chat_id, tid)
                                                });
                                            if let Some(cid) = cid_opt {
                                                this.on_stage_thread_changed(
                                                    cid,
                                                    Some(created_tid),
                                                    cx,
                                                );
                                            }
                                            this.bot_fusion_branch_from_active_message(
                                                format!("m-{next_idx}"),
                                                Some(lbl),
                                                cx,
                                            );
                                        }),
                                    )
                                    .child(tr_str(lang, "+ 新建对话", "+ New Thread")),
                            ),
                    )
                    .child(
                        div()
                            .id("openbot-sp-thread-main")
                            .cursor_pointer()
                            .w_full()
                            .px(px(10.0))
                            .py(px(8.0))
                            .rounded(px(8.0))
                            .bg(if main_selected {
                                ob.bg_control_active()
                            } else {
                                ob.bg_surface()
                            })
                            .border_1()
                            .border_color(ob.border_hairline())
                            .hover(move |s| s.bg(thread_row_hover))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    let cid_opt = this.stage.update(cx, |st, scx| {
                                        st.select_thread_with_messages(None);
                                        st.thread_tab_menu_id = None;
                                        scx.notify();
                                        st.active_chat_id
                                    });
                                    if let Some(cid) = cid_opt {
                                        this.on_stage_thread_changed(cid, None, cx);
                                    }
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(px(12.5))
                                    .font_weight(if main_selected {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(ob.text_primary())
                                    .child(main_label),
                            ),
                    );

                if threads.is_empty() {
                    col = col.child(
                        div()
                            .p(px(12.0))
                            .rounded(px(8.0))
                            .bg(ob.bg_surface())
                            .border_1()
                            .border_color(ob.border_hairline())
                            .text_size(px(12.0))
                            .text_color(ob.text_muted())
                            .child(tr_str(
                                lang,
                                "暂无其他话题，点击「+ 新建对话」或顶部「+」开启并行讨论。",
                                "No side threads yet. Click '+ New Thread' or '+' in the header to start one.",
                            )),
                    );
                } else {
                    for (idx, (tid, lbl)) in threads.into_iter().enumerate() {
                        let is_sel = active_tid.as_deref() == Some(tid.as_str());
                        let tid_click = tid.clone();
                        let tid_del = tid.clone();
                        let lbl_del = lbl.clone();
                        let del_hover = ob.bg_control_hover();
                        let del_color = ob.danger();
                        let muted_col = ob.text_muted();
                        col = col.child(
                            div()
                                .id(("openbot-sp-thread-row", idx))
                                .cursor_pointer()
                                .w_full()
                                .px(px(10.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .bg(if is_sel {
                                    ob.bg_control_active()
                                } else {
                                    ob.bg_surface()
                                })
                                .border_1()
                                .border_color(ob.border_hairline())
                                .hover(move |s| s.bg(thread_row_hover))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        let cid_opt = this.stage.update(cx, |st, scx| {
                                            st.select_thread_with_messages(Some(tid_click.clone()));
                                            st.thread_tab_menu_id = None;
                                            scx.notify();
                                            st.active_chat_id
                                        });
                                        if let Some(cid) = cid_opt {
                                            this.on_stage_thread_changed(
                                                cid,
                                                Some(tid_click.clone()),
                                                cx,
                                            );
                                        }
                                        cx.notify();
                                    }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_size(px(12.5))
                                        .font_weight(if is_sel {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(ob.text_primary())
                                        .child(lbl),
                                )
                                .child(
                                    div()
                                        .id(("openbot-sp-thread-delete", idx))
                                        .flex_shrink_0()
                                        .w(px(22.0))
                                        .h(px(22.0))
                                        .rounded(px(6.0))
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .hover(move |s| s.bg(del_hover))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                let (removed, next_tid) =
                                                    this.stage.update(cx, |st, scx| {
                                                        let res = st.remove_thread_tab(&tid_del);
                                                        let next = st.active_thread_id.clone();
                                                        scx.notify();
                                                        (res, next)
                                                    });
                                                if removed.is_some() {
                                                    let msg = if is_zh {
                                                        format!("已删除对话：{lbl_del}")
                                                    } else {
                                                        format!("Deleted conversation: {lbl_del}")
                                                    };
                                                    if let Some(cid) =
                                                        this.stage.read(cx).active_chat_id.or_else(
                                                            || this.sidebar.read(cx).active_chat_id,
                                                        )
                                                    {
                                                        this.stop_active_local_turn_in_thread(
                                                            cid,
                                                            Some(&tid_del),
                                                            cx,
                                                        );
                                                        this.client
                                                            .local_store
                                                            .delete_side_chat_thread(cid, &tid_del);
                                                        this.on_stage_thread_changed(
                                                            cid,
                                                            next_tid,
                                                            cx,
                                                        );
                                                        this.show_chat_toast(cid, msg, 1800, cx);
                                                    }
                                                }
                                                cx.notify();
                                            }),
                                        )
                                        .child(tg_icon_rgba(
                                            IconName::DeleteTrash,
                                            13.0,
                                            if is_sel { del_color } else { muted_col },
                                        )),
                                ),
                        );
                    }
                }

                // Queue controls
                col = col.child(
                    div()
                        .mt(px(4.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_muted())
                                .child(format!(
                                    "{} ({})",
                                    tr_str(lang, "排队消息", "Queue"),
                                    snap.queue_items.len()
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .id("openbot-sp-q-pause")
                                        .cursor_pointer()
                                        .px(px(8.0))
                                        .py(px(3.0))
                                        .rounded(px(6.0))
                                        .bg(ob.bg_surface())
                                        .border_1()
                                        .border_color(ob.border_hairline())
                                        .text_size(px(11.5))
                                        .text_color(ob.text_secondary())
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.bot_fusion_queue_toggle_pause(cx);
                                            }),
                                        )
                                        .child(if snap.queue_paused {
                                            tr_str(lang, "恢复队列", "Resume")
                                        } else {
                                            tr_str(lang, "暂停队列", "Pause")
                                        }),
                                )
                                .when(snap.queue_items.len() > 1, |row| {
                                    row.child(
                                        div()
                                            .id("openbot-sp-q-clear")
                                            .cursor_pointer()
                                            .px(px(7.0))
                                            .py(px(3.0))
                                            .rounded(px(6.0))
                                            .bg(ob.bg_surface())
                                            .border_1()
                                            .border_color(ob.border_hairline())
                                            .text_size(px(11.5))
                                            .text_color(ob.text_muted())
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    this.bot_fusion_queue_clear_all(cx);
                                                }),
                                            )
                                            .child(tr_str(lang, "清空", "Clear")),
                                    )
                                }),
                        ),
                );
                for (idx, q) in snap.queue_items.iter().enumerate() {
                    let sid = q.delivery_id.clone();
                    let cid = q.delivery_id.clone();
                    let presented = present_bot_fusion_queue_item(q, is_zh);
                    col = col.child(
                        div()
                            .id(("openbot-sp-q-row", idx))
                            .w_full()
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(8.0))
                            .bg(ob.bg_surface())
                            .border_1()
                            .border_color(ob.border_hairline())
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .overflow_hidden()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .w_full()
                                            .overflow_hidden()
                                            .flex()
                                            .items_center()
                                            .gap(px(5.0))
                                            .when_some(presented.badge_label.clone(), |r, lbl| {
                                                r.child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .px(px(5.0))
                                                        .py(px(1.0))
                                                        .rounded(px(4.0))
                                                        .bg(ob.bg_control_hover())
                                                        .text_size(px(10.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(ob.text_secondary())
                                                        .child(lbl),
                                                )
                                            })
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .text_size(px(12.0))
                                                    .text_color(ob.text_primary())
                                                    .child(presented.primary_line),
                                            ),
                                    )
                                    .when_some(presented.subtitle_line, |c, sub| {
                                        c.child(
                                            div()
                                                .w_full()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .text_size(px(11.0))
                                                .text_color(ob.text_muted())
                                                .child(sub),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .id(("openbot-sp-q-steer", idx))
                                            .cursor_pointer()
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded(px(5.0))
                                            .bg(ob.bg_control_hover())
                                            .text_size(px(10.5))
                                            .text_color(ob.text_primary())
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.bot_fusion_queue_steer(sid.clone(), cx);
                                                }),
                                            )
                                            .child("⚡"),
                                    )
                                    .child(
                                        div()
                                            .id(("openbot-sp-q-cancel", idx))
                                            .cursor_pointer()
                                            .text_size(px(11.5))
                                            .text_color(ob.text_muted())
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.bot_fusion_queue_cancel(cid.clone(), cx);
                                                }),
                                            )
                                            .child("×"),
                                    ),
                            ),
                    );
                }
                col.into_any_element()
            }
            SidePanelPaneKind::Question => {
                let turns = self.bot_fusion.side_panel.state.question.turns.clone();
                let last_err = self.bot_fusion.side_panel.side_question_last_error.clone();
                let last_q = turns.last().map(|t| t.question.clone());
                let mut col = div()
                    .id("openbot-sp-pane-question")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .p(px(14.0))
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
                                    .text_color(ob.text_muted())
                                    .child(format!(
                                        "{} ({}/20)",
                                        tr_str(lang, "无痕旁问", "Side Question"),
                                        turns.len()
                                    )),
                            )
                            .when(!turns.is_empty(), |r| {
                                r.child(
                                    div()
                                        .id("openbot-sp-q-clear")
                                        .cursor_pointer()
                                        .text_size(px(11.5))
                                        .text_color(ob.text_muted())
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.bot_fusion
                                                    .side_panel
                                                    .state
                                                    .question
                                                    .turns
                                                    .clear();
                                                this.bot_fusion.side_question_last = None;
                                                this.bot_fusion
                                                    .side_panel
                                                    .side_question_last_error = None;
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "清空", "Clear")),
                                )
                            }),
                    );

                if turns.is_empty() {
                    col = col.child(
                        div()
                            .p(px(12.0))
                            .rounded(px(8.0))
                            .bg(ob.bg_surface())
                            .border_1()
                            .border_color(ob.border_hairline())
                            .text_size(px(12.0))
                            .text_color(ob.text_muted())
                            .child(tr_str(
                                lang,
                                "在输入框使用 `$side 问题` 或点击下方快捷提问发起无痕旁问，不污染主对话历史。",
                                "Use `$side question` or quick prompts below to ask without polluting main history.",
                            )),
                    );
                } else {
                    for (idx, t) in turns.iter().enumerate() {
                        col = col.child(
                            div()
                                .id(("openbot-sp-sideq-turn", idx))
                                .p(px(10.0))
                                .rounded(px(8.0))
                                .bg(ob.bg_surface())
                                .border_1()
                                .border_color(ob.border_hairline())
                                .flex()
                                .flex_col()
                                .gap(px(5.0))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_primary())
                                        .child(format!("Q: {}", t.question)),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(ob.text_secondary())
                                        .child(t.answer.clone()),
                                ),
                        );
                    }
                }

                if let (Some(_err), Some(retry_q)) = (last_err, last_q) {
                    col = col.child(
                        div()
                            .id("openbot-sp-sideq-retry")
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .bg(ob.bg_control_hover())
                            .text_size(px(12.0))
                            .text_color(ob.text_primary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.bot_fusion_ask_side_question(retry_q.clone(), cx);
                                }),
                            )
                            .child(tr_str(lang, "↻ 重试上次旁问", "↻ Retry last question")),
                    );
                }

                let quick_prompts = [
                    tr_str(lang, "总结当前对话要点", "Summarize this conversation"),
                    tr_str(lang, "列出下一步行动项", "List next action items"),
                ];
                let mut quick = div().flex().flex_wrap().gap(px(6.0));
                for (idx, prompt) in quick_prompts.into_iter().enumerate() {
                    let p_owned = prompt.to_string();
                    quick = quick.child(
                        div()
                            .id(("openbot-sp-sideq-quick", idx))
                            .cursor_pointer()
                            .px(px(9.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(ob.bg_surface())
                            .border_1()
                            .border_color(ob.border_hairline())
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .text_size(px(11.5))
                            .text_color(ob.text_secondary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.bot_fusion_ask_side_question(p_owned.clone(), cx);
                                }),
                            )
                            .child(prompt),
                    );
                }
                col.child(quick).into_any_element()
            }
            SidePanelPaneKind::Subagent => {
                let awaiting = self.bot_fusion.awaiting_replies.clone();
                let mut col = div()
                    .id("openbot-sp-pane-subagent")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .p(px(14.0))
                    .flex()
                    .flex_col()
                    .gap(px(10.0));

                if !awaiting.is_empty() {
                    col = col.child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_muted())
                            .child(format!(
                                "{} ({})",
                                tr_str(lang, "等待子任务", "Subtasks"),
                                awaiting.len()
                            )),
                    );
                    for (idx, aw) in awaiting.iter().enumerate() {
                        col = col.child(
                            div()
                                .id(("openbot-sp-sub-await", idx))
                                .p(px(9.0))
                                .rounded(px(8.0))
                                .bg(ob.bg_surface())
                                .border_1()
                                .border_color(ob.border_hairline())
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .text_color(ob.text_primary())
                                        .child(aw.agent_name.clone()),
                                )
                                .child(
                                    div().text_size(px(11.0)).text_color(ob.text_muted()).child(
                                        aw.preview
                                            .clone()
                                            .or_else(|| aw.waiting_reason.clone())
                                            .unwrap_or_else(|| format!("{:?}", aw.state)),
                                    ),
                                ),
                        );
                    }
                }
                col = col.child(self.render_companion_activity_topics_widget(
                    &snap.activity_topics,
                    pal,
                    lang,
                    "openbot-sp-act",
                    cx,
                ));
                col.into_any_element()
            }
            SidePanelPaneKind::Tasks => {
                let is_dark = pal.mode.is_dark();
                let is_zh = lang.starts_with("zh");
                self.render_background_tasks_side_panel_pane(&ob, is_dark, is_zh, lang, cx)
            }
            SidePanelPaneKind::Review => {
                let is_zh = lang.starts_with("zh");
                let review_state = self.bot_fusion.side_panel.state.review.clone();
                crate::views::openbot::render_diff_panel_interactive(
                    &review_state,
                    pal,
                    is_zh,
                    cx,
                    |this, action, cx| {
                        match action {
                            crate::views::openbot::DiffPanelAction::SelectScope(scope) => {
                                this.bot_fusion.side_panel.state.review.select_scope(scope);
                            }
                            crate::views::openbot::DiffPanelAction::SelectFile(path) => {
                                this.bot_fusion.side_panel.state.review.select_file(&path);
                            }
                            crate::views::openbot::DiffPanelAction::SetViewMode(mode) => {
                                this.bot_fusion.side_panel.state.review.set_view_mode(mode);
                            }
                            crate::views::openbot::DiffPanelAction::SendCommentToComposer {
                                formatted_prompt,
                                ..
                            } => {
                                this.composer.update(cx, |c, ccx| {
                                    let existing = c.text();
                                    let merged = if existing.trim().is_empty() {
                                        formatted_prompt.clone()
                                    } else {
                                        format!("{existing}\n{formatted_prompt}")
                                    };
                                    c.set_text(merged);
                                    ccx.notify();
                                });
                            }
                            crate::views::openbot::DiffPanelAction::Refresh => {
                                this.bot_fusion.side_panel.state.review.begin_refresh();
                            }
                            crate::views::openbot::DiffPanelAction::RevertTurn { .. } => {
                                this.enqueue_localized_toast(
                                    "已请求回退本轮变更",
                                    "Requested turn revert",
                                    1800,
                                    cx,
                                );
                            }
                            crate::views::openbot::DiffPanelAction::UnrevertTurn => {
                                this.enqueue_localized_toast(
                                    "已请求恢复回退变更",
                                    "Requested unrevert",
                                    1800,
                                    cx,
                                );
                            }
                            crate::views::openbot::DiffPanelAction::ForkFromTurn { .. } => {
                                this.enqueue_localized_toast(
                                    "已请求从当前节点分叉会话",
                                    "Requested session fork from turn",
                                    1800,
                                    cx,
                                );
                            }
                        }
                        cx.notify();
                    },
                )
            }
        }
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
        let tasks = self.visible_background_watch_tasks(cx);
        if tasks.is_empty() {
            return None;
        }
        let active_count = tasks.iter().filter(|t| t.is_active()).count();
        let has_anomaly = tasks
            .iter()
            .any(|t| t.status == WatchTaskStatus::AnomalyDetected);
        let popover_open = self.bot_browser.tasks_popover_open;

        let card_bg: Rgba = if is_dark {
            rgb(0x18191D).into()
        } else {
            rgb(0xFFFFFF).into()
        };
        let card_border: Rgba = if is_dark {
            rgb(0x2B2D35).into()
        } else {
            rgb(0xE2E4EA).into()
        };
        let row_hover: Rgba = if is_dark {
            rgb(0x23252C).into()
        } else {
            rgb(0xF2F4F8).into()
        };

        let dot_color = if has_anomaly {
            ob.warning()
        } else if active_count > 0 {
            ob.success()
        } else {
            ob.text_muted()
        };

        let summary_text = if active_count > 0 {
            if is_zh {
                format!("{active_count} 个后台任务运行中")
            } else if active_count == 1 {
                "1 task running".to_string()
            } else {
                format!("{active_count} tasks running")
            }
        } else if is_zh {
            format!("{} 个后台任务已完成", tasks.len())
        } else if tasks.len() == 1 {
            "1 background task completed".to_string()
        } else {
            format!("{} background tasks", tasks.len())
        };

        let primary_task = tasks.first().cloned();

        let mut wrapper = div()
            .id("bg-tasks-composer-wrapper")
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.0));

        // Expandable Antigravity-style "Background Tasks" popover card above the trigger bar
        if popover_open {
            let mut list_col = div()
                .id("bg-tasks-popover-list")
                .w_full()
                .max_h(px(220.0))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(2.0));

            for (idx, task) in tasks.iter().enumerate() {
                let wid_open = task.watch_id.clone();
                let wid_wake = task.watch_id.clone();
                let wid_stop = task.watch_id.clone();
                let glyph = Self::watch_kind_glyph(task.kind);
                let elapsed = Self::format_watch_elapsed(task);
                let (st_label, st_color) =
                    Self::watch_status_label_and_color(task.status, ob, is_zh);
                let is_active = task.is_active();
                let title_text = task.title.clone();

                list_col = list_col.child(
                    div()
                        .id(("bg-task-popover-row", idx))
                        .w_full()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(7.0))
                        .cursor_pointer()
                        .hover(move |s| s.bg(row_hover))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.open_background_watch_task(wid_open.clone(), cx);
                            }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .font_family("monospace")
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_muted())
                                        .child(glyph),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_primary())
                                        .child(title_text),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(10.5))
                                        .text_color(st_color)
                                        .child(format!("{st_label} · {elapsed}")),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .when(is_active, |row| {
                                    row.child(
                                        div()
                                            .id(("bg-task-popover-wake", idx))
                                            .px(px(7.0))
                                            .py(px(2.0))
                                            .rounded(px(5.0))
                                            .bg(ob.bg_control())
                                            .hover(|s| s.bg(ob.bg_control_hover()))
                                            .cursor_pointer()
                                            .text_size(px(10.5))
                                            .text_color(ob.text_primary())
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.wake_background_watch_task(
                                                        wid_wake.clone(),
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child(if is_zh { "唤醒" } else { "Wake" }),
                                    )
                                    .child(
                                        div()
                                            .id(("bg-task-popover-stop", idx))
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded(px(5.0))
                                            .hover(|s| s.bg(ob.bg_control_hover()))
                                            .cursor_pointer()
                                            .text_size(px(11.0))
                                            .text_color(ob.text_muted())
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.cancel_background_watch_task(
                                                        wid_stop.clone(),
                                                        true,
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child("×"),
                                    )
                                }),
                        ),
                );
            }

            let popover_card = div()
                .id("bg-tasks-popover-card")
                .w_full()
                .max_w(px(440.0))
                .rounded(px(10.0))
                .bg(card_bg)
                .border_1()
                .border_color(card_border)
                .shadow_md()
                .p(px(8.0))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .px(px(6.0))
                        .pt(px(2.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_muted())
                                .child(if is_zh {
                                    "后台任务 · Background Tasks"
                                } else {
                                    "Background Tasks"
                                }),
                        )
                        .child(
                            div()
                                .id("bg-tasks-popover-close")
                                .px(px(5.0))
                                .rounded(px(4.0))
                                .cursor_pointer()
                                .hover(move |s| s.bg(row_hover))
                                .text_size(px(12.0))
                                .text_color(ob.text_muted())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.bot_browser.tasks_popover_open = false;
                                        cx.notify();
                                    }),
                                )
                                .child("×"),
                        ),
                )
                .child(list_col);

            wrapper = wrapper.child(popover_card);
        }

        // Bottom clickable trigger row ("1 task running  ▾" + quick jump chip)
        let trigger_bar = div()
            .id("bg-tasks-trigger-row")
            .w_full()
            .px(px(4.0))
            .py(px(2.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .id("bg-tasks-trigger-pill")
                    .px(px(9.0))
                    .py(px(4.0))
                    .rounded(px(7.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(row_hover))
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.bot_browser.tasks_popover_open =
                                !this.bot_browser.tasks_popover_open;
                            cx.notify();
                        }),
                    )
                    .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(dot_color))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_secondary())
                            .child(summary_text),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(ob.text_muted())
                            .child(if popover_open { "▴" } else { "▾" }),
                    ),
            )
            .when_some(primary_task, |row, first_task| {
                let open_id = first_task.watch_id.clone();
                let glyph = Self::watch_kind_glyph(first_task.kind);
                let preview_title = first_task.title.clone();
                row.child(
                    div()
                        .id("bg-tasks-quick-open")
                        .max_w(px(280.0))
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .bg(ob.bg_surface())
                        .border_1()
                        .border_color(ob.border_hairline())
                        .hover(move |s| s.bg(row_hover))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.open_background_watch_task(open_id.clone(), cx);
                            }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_family("monospace")
                                .text_size(px(10.5))
                                .text_color(ob.text_muted())
                                .child(glyph),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(11.0))
                                .text_color(ob.text_secondary())
                                .child(preview_title),
                        ),
                )
            });

        wrapper = wrapper.child(trigger_bar);
        Some(wrapper.into_any_element())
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
        let tasks = self.visible_background_watch_tasks(cx);
        let selected = self
            .selected_background_watch_task()
            .cloned()
            .or_else(|| tasks.first().cloned());

        let term_bg: Rgba = if is_dark {
            rgb(0x0D0E11).into()
        } else {
            rgb(0xF6F7FA).into()
        };
        let cmd_bg: Rgba = if is_dark {
            rgb(0x15171C).into()
        } else {
            rgb(0xEEF0F5).into()
        };
        let sidebar_bg: Rgba = if is_dark {
            rgb(0x111216).into()
        } else {
            rgb(0xF9FAFC).into()
        };
        let active_item_bg: Rgba = if is_dark {
            rgb(0x1F222A).into()
        } else {
            rgb(0xE6EAF2).into()
        };

        let Some(task) = selected else {
            return div()
                .id("openbot-sp-pane-tasks-empty")
                .flex_1()
                .size_full()
                .bg(ob.bg_canvas())
                .p(px(24.0))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .child(tg_icon_rgba(IconName::TerminalMcp, 22.0, ob.text_muted()))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_primary())
                        .child(tr_str(lang, "暂无后台任务", "No background tasks")),
                )
                .child(
                    div()
                        .max_w(px(300.0))
                        .text_center()
                        .text_size(px(11.5))
                        .text_color(ob.text_muted())
                        .child(tr_str(
                            lang,
                            "当助手在后台等待终端命令、浏览器任务或文件变化时，会在此处实时显示输出并在完成或异常时自动唤醒。",
                            "When the assistant watches background terminal commands, browser pages, or files, live output appears here and wakes the assistant automatically.",
                        )),
                )
                .into_any_element();
        };

        let (status_label, status_color) =
            Self::watch_status_label_and_color(task.status, ob, is_zh);
        let elapsed = Self::format_watch_elapsed(&task);
        let is_active = task.is_active();
        let wid_wake = task.watch_id.clone();
        let wid_stop = task.watch_id.clone();
        let command_display = task
            .command
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| task.browser_url.clone().filter(|s| !s.trim().is_empty()))
            .unwrap_or_else(|| task.target_summary.clone());
        let command_for_copy = command_display.clone();
        let full_output_for_copy = task.output_lines.join("\n");
        let cwd_label = task.cwd.clone().filter(|s| !s.trim().is_empty());
        let resume_goal = task.resume_goal.clone();
        let last_note = task.last_status_note.clone();
        let wakeup_summary = task.wakeup_summary.clone();
        let selected_id = task.watch_id.clone();

        // Top "Background Task Output" bar
        let header_bar = div()
            .id("bg-task-output-header")
            .h(px(38.0))
            .px(px(14.0))
            .flex_shrink_0()
            .border_b_1()
            .border_color(ob.border_hairline())
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .min_w(px(0.0))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .child(tr_str(lang, "后台任务输出", "Background Task Output")),
                    )
                    .child(
                        div()
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded(px(999.0))
                            .bg(ob.bg_surface())
                            .border_1()
                            .border_color(ob.border_hairline())
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(status_color))
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(status_color)
                                    .child(format!("{status_label} · {elapsed}")),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .when(is_active, |row| {
                        row.child(
                            div()
                                .id("bg-task-pane-wake-btn")
                                .h(px(24.0))
                                .px(px(9.0))
                                .rounded(px(6.0))
                                .bg(ob.accent())
                                .hover(|s| s.bg(ob.accent_hover()))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xffffff))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.wake_background_watch_task(wid_wake.clone(), cx);
                                    }),
                                )
                                .child(tr_str(lang, "立即唤醒", "Wake Now")),
                        )
                        .child(
                            div()
                                .id("bg-task-pane-stop-btn")
                                .h(px(24.0))
                                .px(px(8.0))
                                .rounded(px(6.0))
                                .bg(ob.bg_control())
                                .border_1()
                                .border_color(ob.border_hairline())
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .text_size(px(11.0))
                                .text_color(ob.danger())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.cancel_background_watch_task(
                                            wid_stop.clone(),
                                            true,
                                            cx,
                                        );
                                    }),
                                )
                                .child(tr_str(lang, "停止", "Stop")),
                        )
                    })
                    .child(
                        div()
                            .id("bg-task-pane-copy-output-btn")
                            .h(px(24.0))
                            .px(px(8.0))
                            .rounded(px(6.0))
                            .bg(ob.bg_control())
                            .border_1()
                            .border_color(ob.border_hairline())
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .text_size(px(11.0))
                            .text_color(ob.text_secondary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        full_output_for_copy.clone(),
                                    ));
                                    this.show_toast(
                                        tr_str(
                                            this.active_lang_id(),
                                            "已复制任务输出",
                                            "Copied task output",
                                        ),
                                        1600,
                                        cx,
                                    );
                                }),
                            )
                            .child(tg_icon_rgba(IconName::Copy, 11.5, ob.text_secondary()))
                            .child(tr_str(lang, "复制", "Copy")),
                    ),
            );

        // Command / Target banner (matching image_3.png monospace command box + copy icon)
        let cmd_block = div()
            .id("bg-task-command-banner")
            .w_full()
            .flex_shrink_0()
            .px(px(14.0))
            .py(px(10.0))
            .bg(cmd_bg)
            .border_b_1()
            .border_color(ob.border_hairline())
            .flex()
            .flex_col()
            .gap(px(5.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .font_family("monospace")
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .child(command_display),
                    )
                    .child(
                        div()
                            .id("bg-task-copy-cmd-btn")
                            .p(px(4.0))
                            .rounded(px(5.0))
                            .cursor_pointer()
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        command_for_copy.clone(),
                                    ));
                                    this.show_toast(
                                        tr_str(
                                            this.active_lang_id(),
                                            "已复制命令",
                                            "Copied command",
                                        ),
                                        1500,
                                        cx,
                                    );
                                }),
                            )
                            .child(tg_icon_rgba(IconName::Copy, 13.0, ob.text_muted())),
                    ),
            )
            .when_some(cwd_label, |col, cwd| {
                col.child(
                    div()
                        .font_family("monospace")
                        .text_size(px(10.5))
                        .text_color(ob.text_muted())
                        .truncate()
                        .child(format!("cwd: {cwd}")),
                )
            })
            .when(!resume_goal.trim().is_empty(), |col| {
                col.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(ob.text_secondary())
                        .truncate()
                        .child(if is_zh {
                            format!("唤醒后续目标：{resume_goal}")
                        } else {
                            format!("Wake goal: {resume_goal}")
                        }),
                )
            });

        // Numbered monospace output viewer (matching image_3.png line gutter + terminal lines)
        let mut lines_col = div()
            .id("bg-task-output-lines")
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .overflow_y_scroll()
            .bg(term_bg)
            .py(px(10.0))
            .flex()
            .flex_col()
            .gap(px(2.0));

        if task.output_lines.is_empty() {
            lines_col = lines_col.child(
                div()
                    .px(px(14.0))
                    .py(px(10.0))
                    .font_family("monospace")
                    .text_size(px(11.5))
                    .text_color(ob.text_muted())
                    .child(if !last_note.trim().is_empty() {
                        last_note.clone()
                    } else {
                        tr_str(
                            lang,
                            "正在后台监听中，完成后将自动唤醒助手继续工作…",
                            "Watching in background; assistant will wake automatically on completion or issue…",
                        )
                        .to_string()
                    }),
            );
        } else {
            let total_lines = task.output_lines.len();
            let start_idx = total_lines.saturating_sub(400);
            if start_idx > 0 {
                lines_col = lines_col.child(
                    div()
                        .px(px(14.0))
                        .pb(px(4.0))
                        .font_family("monospace")
                        .text_size(px(10.5))
                        .text_color(ob.text_muted())
                        .child(if is_zh {
                            format!("… 已折叠前 {start_idx} 行（点击右上角「复制」获取完整输出）")
                        } else {
                            format!(
                                "… {start_idx} earlier lines folded (click Copy for full output)"
                            )
                        }),
                );
            }
            for (offset, line) in task.output_lines[start_idx..].iter().enumerate() {
                let line_no = start_idx + offset + 1;
                lines_col = lines_col.child(
                    div()
                        .w_full()
                        .px(px(10.0))
                        .flex()
                        .items_start()
                        .gap(px(10.0))
                        .child(
                            div()
                                .w(px(34.0))
                                .flex_shrink_0()
                                .text_right()
                                .font_family("monospace")
                                .text_size(px(11.0))
                                .text_color(ob.text_dim())
                                .child(line_no.to_string()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .font_family("monospace")
                                .text_size(px(11.5))
                                .text_color(ob.text_primary())
                                .child(line.clone()),
                        ),
                );
            }
        }

        if let Some(ref wsum) = wakeup_summary {
            lines_col = lines_col.child(
                div()
                    .mx(px(12.0))
                    .mt(px(8.0))
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(ob.bg_surface())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .text_size(px(11.0))
                    .text_color(status_color)
                    .child(if is_zh {
                        format!("已触发唤醒 · {wsum}")
                    } else {
                        format!("Wake triggered · {wsum}")
                    }),
            );
        }

        // Right-hand "Background Tasks" switcher sidebar (matching image_3.png)
        let mut switcher_list = div()
            .id("bg-task-pane-switcher-list")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .p(px(6.0))
            .flex()
            .flex_col()
            .gap(px(3.0));

        for (idx, item) in tasks.iter().enumerate() {
            let item_wid = item.watch_id.clone();
            let is_sel = item.watch_id == selected_id;
            let glyph = Self::watch_kind_glyph(item.kind);
            let (_, dot_c) = Self::watch_status_label_and_color(item.status, ob, is_zh);
            let title_str = item.title.clone();
            switcher_list = switcher_list.child(
                div()
                    .id(("bg-task-switcher-item", idx))
                    .w_full()
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .when(is_sel, |el| el.bg(active_item_bg))
                    .when(!is_sel, |el| el.hover(move |s| s.bg(active_item_bg)))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_background_watch_task(item_wid.clone(), cx);
                        }),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family("monospace")
                            .text_size(px(10.5))
                            .text_color(if is_sel {
                                ob.text_primary()
                            } else {
                                ob.text_muted()
                            })
                            .child(glyph),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(11.5))
                            .font_weight(if is_sel {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if is_sel {
                                ob.text_primary()
                            } else {
                                ob.text_secondary()
                            })
                            .child(title_str),
                    )
                    .child(
                        div()
                            .w(px(6.0))
                            .h(px(6.0))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(dot_c),
                    ),
            );
        }

        let switcher_sidebar = div()
            .id("bg-task-pane-switcher")
            .w(px(172.0))
            .flex_shrink_0()
            .h_full()
            .bg(sidebar_bg)
            .border_l_1()
            .border_color(ob.border_hairline())
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(34.0))
                    .px(px(10.0))
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(ob.border_hairline())
                    .flex()
                    .items_center()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ob.text_muted())
                    .child(tr_str(lang, "后台任务", "Background Tasks")),
            )
            .child(switcher_list);

        let show_switcher = tasks.len() > 1 || self.bot_fusion.side_panel.state.width_px >= 520.0;

        div()
            .id("openbot-sp-pane-tasks")
            .flex_1()
            .size_full()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .bg(ob.bg_canvas())
            .child(header_bar)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .min_h(px(0.0))
                    .flex()
                    .flex_row()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .min_h(px(0.0))
                            .flex()
                            .flex_col()
                            .child(cmd_block)
                            .child(lines_col),
                    )
                    .when(show_switcher, |row| row.child(switcher_sidebar)),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn openbot_right_side_panel_state_tabs_split_swap_and_clamp() {
        let mut sp = OpenBotRightSidePanelState::default();
        assert!(!sp.state.open);
        assert!(sp.open_tabs.is_empty());

        sp.return_to_launcher();
        assert!(sp.state.open);
        assert!(sp.open_tabs.is_empty());
        assert!(!sp.is_settings_visible());

        sp.open_pane(SidePanelPaneKind::Settings);
        assert!(sp.is_settings_visible());
        assert_eq!(sp.active_top_tab, Some(SidePanelPaneKind::Settings));
        assert_eq!(sp.state.active_splits, vec![SidePanelPaneKind::Settings]);

        sp.split_down(SidePanelPaneKind::Files);
        assert_eq!(sp.split_bottom_pane, Some(SidePanelPaneKind::Files));
        assert_eq!(
            sp.state.active_splits,
            vec![SidePanelPaneKind::Settings, SidePanelPaneKind::Files]
        );

        assert!(sp.swap_split_panes());
        assert_eq!(sp.active_top_tab, Some(SidePanelPaneKind::Files));
        assert_eq!(sp.split_bottom_pane, Some(SidePanelPaneKind::Settings));
        assert!(sp.is_settings_visible());

        assert_eq!(
            sp.clamp_width_for_workspace(200.0, 1000.0),
            SETTINGS_PANEL_DEFAULT
        );
        assert_eq!(
            sp.clamp_width_for_workspace(1500.0, 1000.0),
            1000.0 - THREE_COL_STAGE_MIN_WIDTH_PX
        );

        assert!(sp.close_tab(SidePanelPaneKind::Settings));
        assert!(sp.close_tab(SidePanelPaneKind::Files));
        assert!(sp.state.open);
        assert!(sp.open_tabs.is_empty());
        assert!(!sp.state.maximized);
    }

    #[std::prelude::v1::test]
    fn openbot_m3_followup_plush_spec_normalization() {
        let (shape, hue, color_hex) = normalize_fabushi_plush_spec("plush:poulpe", "violet");
        assert!(shape.is_some());
        assert!(hue.is_some() || color_hex.is_some());
    }

    #[std::prelude::v1::test]
    fn side_panel_clamp_width_and_layout_guard_non_finite_inputs() {
        let mut sp = OpenBotRightSidePanelState::default();
        sp.open_pane(SidePanelPaneKind::Settings);
        assert_eq!(sp.clamp_width_for_workspace(520.0, 1200.0), 520.0);

        // Non-finite requested_px preserves prior finite width clamped to workspace
        assert_eq!(sp.clamp_width_for_workspace(f32::NAN, 1200.0), 520.0);
        assert_eq!(sp.clamp_width_for_workspace(f32::INFINITY, 1200.0), 520.0);
        assert_eq!(
            sp.clamp_width_for_workspace(f32::NEG_INFINITY, 1200.0),
            520.0
        );

        // Non-finite or <= 0 workspace_avail_px clamps upper bound to SETTINGS_PANEL_DEFAULT
        assert_eq!(
            sp.clamp_width_for_workspace(600.0, f32::NAN),
            SETTINGS_PANEL_DEFAULT
        );
        assert_eq!(
            sp.clamp_width_for_workspace(600.0, f32::INFINITY),
            SETTINGS_PANEL_DEFAULT
        );
        assert_eq!(
            sp.clamp_width_for_workspace(600.0, 0.0),
            SETTINGS_PANEL_DEFAULT
        );
        assert_eq!(
            sp.clamp_width_for_workspace(600.0, -200.0),
            SETTINGS_PANEL_DEFAULT
        );

        // Poisoned internal state fields never produce NaN/Inf layout geometry
        sp.state.width_px = f32::NAN;
        sp.state.lower_share = f64::NAN;
        assert_eq!(
            sp.clamp_width_for_workspace(f32::NAN, 1200.0),
            SETTINGS_PANEL_DEFAULT
        );

        sp.state.width_px = f32::INFINITY;
        sp.state.lower_share = f64::INFINITY;
        sp.split_bottom_pane = Some(SidePanelPaneKind::Files);
        let snap = sp.compute_layout(1200.0, 720.0);
        assert!(snap.width_px.is_finite());
        assert!(snap.persisted_width_px.is_finite());
        assert!(snap.lower_share.is_finite());
        assert!(snap.main_group_height_px.is_finite());
        assert!(snap.lower_split_height_px.is_finite());
        let hdr =
            sp.compute_header_layout(SidePanelSettingsTarget::Assistant, f32::INFINITY, false);
        assert!(hdr.visible_tabs_count <= sp.open_tabs.len());
    }

    #[std::prelude::v1::test]
    fn smart_routing_new_tab_search_routes_queries_to_web_urls_files_and_tools() {
        use bot_browser::engine::SearchEngine;

        let shared = vec!["2026_Q1_roadmap.pdf".to_string(), "design_spec".to_string()];

        // 1. Natural language queries (Chinese & English) route directly to web search (Codex-aligned)
        let wx = classify_side_panel_new_tab_query("微信", SearchEngine::Google, &shared);
        assert!(matches!(
            wx,
            Some(SidePanelNewTabRoute::WebSearch { ref query, ref url })
                if query == "微信" && url.starts_with("https://www.google.com/search?q=")
        ));
        let wx_baidu =
            classify_side_panel_new_tab_query("微信公众号", SearchEngine::Baidu, &shared);
        assert!(matches!(
            wx_baidu,
            Some(SidePanelNewTabRoute::WebSearch { ref url, .. })
                if url.starts_with("https://www.baidu.com/s?wd=")
        ));
        // Natural queries containing words like "page" or "terminal" MUST go to web search, not hijack tools
        assert!(matches!(
            classify_side_panel_new_tab_query(
                "web page design tutorial",
                SearchEngine::Google,
                &shared
            ),
            Some(SidePanelNewTabRoute::WebSearch { .. })
        ));
        assert!(matches!(
            classify_side_panel_new_tab_query(
                "terminal velocity formula",
                SearchEngine::Google,
                &shared
            ),
            Some(SidePanelNewTabRoute::WebSearch { .. })
        ));

        // 2. Direct URLs, domains, localhost, and :port shorthand route to OpenUrl
        assert_eq!(
            classify_side_panel_new_tab_query(
                "https://mp.weixin.qq.com/",
                SearchEngine::Google,
                &shared
            ),
            Some(SidePanelNewTabRoute::OpenUrl(
                "https://mp.weixin.qq.com/".to_string()
            ))
        );
        assert_eq!(
            classify_side_panel_new_tab_query(
                "github.com/nightly-labs/openbot",
                SearchEngine::Google,
                &shared
            ),
            Some(SidePanelNewTabRoute::OpenUrl(
                "https://github.com/nightly-labs/openbot".to_string()
            ))
        );
        assert_eq!(
            classify_side_panel_new_tab_query("localhost:3000", SearchEngine::Google, &shared),
            Some(SidePanelNewTabRoute::OpenUrl(
                "http://localhost:3000".to_string()
            ))
        );
        assert_eq!(
            classify_side_panel_new_tab_query(":8080", SearchEngine::Google, &shared),
            Some(SidePanelNewTabRoute::OpenUrl(
                "http://localhost:8080".to_string()
            ))
        );

        // 3. Explicit file prefixes, local paths, document filenames, and exact shared files route to OpenFiles
        assert_eq!(
            classify_side_panel_new_tab_query("file:合同", SearchEngine::Google, &shared),
            Some(SidePanelNewTabRoute::OpenFiles {
                filter: "合同".to_string()
            })
        );
        assert_eq!(
            classify_side_panel_new_tab_query("文件:季度报告", SearchEngine::Google, &shared),
            Some(SidePanelNewTabRoute::OpenFiles {
                filter: "季度报告".to_string()
            })
        );
        assert_eq!(
            classify_side_panel_new_tab_query(
                "~/Downloads/notes.md",
                SearchEngine::Google,
                &shared
            ),
            Some(SidePanelNewTabRoute::OpenFiles {
                filter: "~/Downloads/notes.md".to_string()
            })
        );
        assert_eq!(
            classify_side_panel_new_tab_query("report.pdf", SearchEngine::Google, &shared),
            Some(SidePanelNewTabRoute::OpenFiles {
                filter: "report.pdf".to_string()
            })
        );
        assert_eq!(
            classify_side_panel_new_tab_query("design_spec", SearchEngine::Google, &shared),
            Some(SidePanelNewTabRoute::OpenFiles {
                filter: "design_spec".to_string()
            })
        );

        // 4. Exact workspace commands route to their respective panes/custom tabs
        assert_eq!(
            classify_side_panel_new_tab_query("终端", SearchEngine::Google, &shared),
            Some(SidePanelNewTabRoute::OpenCustomTab(
                WorkspaceCustomTabKind::Terminal
            ))
        );
        assert_eq!(
            classify_side_panel_new_tab_query("新建页面", SearchEngine::Google, &shared),
            Some(SidePanelNewTabRoute::OpenCustomTab(
                WorkspaceCustomTabKind::Page
            ))
        );
        assert_eq!(
            classify_side_panel_new_tab_query("浏览器", SearchEngine::Google, &shared),
            Some(SidePanelNewTabRoute::OpenPane(SidePanelPaneKind::Browser))
        );
        for feed_kw in ["动态", "feed", "moments", "社区"] {
            assert_eq!(
                classify_side_panel_new_tab_query(feed_kw, SearchEngine::Google, &shared),
                Some(SidePanelNewTabRoute::OpenPane(SidePanelPaneKind::Feed))
            );
        }
        assert_eq!(
            classify_side_panel_new_tab_query("   ", SearchEngine::Google, &shared),
            None
        );
    }

    #[std::prelude::v1::test]
    fn bot_fusion_helpers_canonicalize_keys_classify_activity_and_format_schedules() {
        let with_uid = FabushiBotSummaryDto {
            bot_user_id: 9001,
            agent_id: "bot-alpha".to_string(),
            ..Default::default()
        };
        assert_eq!(canonical_bot_key(&with_uid), "9001");

        let fallback = FabushiBotSummaryDto {
            bot_user_id: 0,
            agent_id: "bot-draft".to_string(),
            ..Default::default()
        };
        assert_eq!(canonical_bot_key(&fallback), "bot-draft");

        assert_eq!(
            infer_bot_activity_kind("Memory Tidy"),
            fabushi_harness::BotActivityKind::Memory
        );
        assert_eq!(
            infer_bot_activity_kind("Skill"),
            fabushi_harness::BotActivityKind::Skill
        );
        assert_eq!(
            infer_bot_activity_kind("Routine Run"),
            fabushi_harness::BotActivityKind::Routine
        );
        assert_eq!(
            infer_bot_activity_kind("Approval · n-1"),
            fabushi_harness::BotActivityKind::Workflow
        );
        assert_eq!(
            infer_bot_activity_kind("Checkpoint"),
            fabushi_harness::BotActivityKind::Checkpoint
        );
        assert_eq!(
            infer_bot_activity_kind("Queue"),
            fabushi_harness::BotActivityKind::Tool
        );

        assert_eq!(
            infer_bot_activity_status("unavailable"),
            fabushi_harness::BotActivityStatus::Failed
        );
        assert_eq!(
            infer_bot_activity_status("approval"),
            fabushi_harness::BotActivityStatus::Paused
        );
        assert_eq!(
            infer_bot_activity_status("queued"),
            fabushi_harness::BotActivityStatus::Running
        );
        assert_eq!(
            infer_bot_activity_status("saved"),
            fabushi_harness::BotActivityStatus::Completed
        );

        assert_eq!(
            format_harness_schedule_label(
                &fabushi_harness::ScheduleSpec::Cron {
                    expression: "0 * * * *".to_string(),
                    timezone: Some("Asia/Shanghai".to_string()),
                },
                true,
            ),
            "每小时 :00"
        );
        assert_eq!(
            format_harness_schedule_label(
                &fabushi_harness::ScheduleSpec::Cron {
                    expression: "0 9 * * *".to_string(),
                    timezone: Some("Asia/Shanghai".to_string()),
                },
                false,
            ),
            "Daily 09:00"
        );
        assert_eq!(
            format_harness_schedule_label(
                &fabushi_harness::ScheduleSpec::Interval {
                    every_ms: 45_000,
                    first_run_at_ms: 0,
                },
                true,
            ),
            "每 45s"
        );
        assert_eq!(
            normalize_memory_dedup_key("  Prefers   Rust\tAnd\nGPUI  "),
            "prefers rust and gpui"
        );
    }
}
