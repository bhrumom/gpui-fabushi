//! Left 52px Primary Navigation Rail (`SPEC-02-GPUI-COMPONENT-HIERARCHY` § 2.2).
//!
//! Provides navigation between main application destinations:
//! - Chats & Folders with unread badges
//! - Calls
//! - Global Task Center (CAP-02)
//! - MCP Tools Dock (CAP-03)
//! - Talk Mode Full-Duplex Orb (CAP-05)
//! - Remote Computer Workbench (CAP-04)
//! - Saved Messages & Settings
//! - Connection Status indicator

use gpui::*;
use serde::{Deserialize, Serialize};

use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NavDestination {
    Chats,
    Folders,
    Calls,
    TaskCenter,
    McpTools,
    TalkMode,
    RemoteComputer,
    Browser,
    Community,
    Scenes,
    OrcaBots,
    OrcaIde,
    SavedMessages,
    Settings,
    OpenBot,
}

impl NavDestination {
    pub fn icon_name(&self) -> IconName {
        match self {
            Self::Chats => IconName::FolderAll,
            Self::Folders => IconName::FolderChat,
            Self::Calls => IconName::PhoneCall,
            Self::TaskCenter => IconName::Poll,
            Self::McpTools => IconName::TerminalMcp,
            Self::TalkMode => IconName::Mic,
            Self::RemoteComputer => IconName::ComputerDesktop,
            Self::Browser => IconName::ScreenShare,
            Self::Community => IconName::CommunityGlobe,
            Self::Scenes => IconName::HubScenes,
            Self::OrcaBots => IconName::FolderBots,
            Self::OrcaIde => IconName::TerminalMcp,
            Self::SavedMessages => IconName::SavedMessages,
            Self::Settings => IconName::SettingsGear,
            Self::OpenBot => IconName::BotRobot,
        }
    }

    pub fn localized_label<'a>(&self, lang_id: &str) -> &'a str {
        match self {
            Self::Chats => tr_str(lang_id, "全部会话", "All Chats"),
            Self::Folders => tr_str(lang_id, "会话分组", "Folders"),
            Self::Calls => tr_str(lang_id, "通话", "Calls"),
            Self::TaskCenter => tr_str(lang_id, "任务中心", "Task Center"),
            Self::McpTools => tr_str(lang_id, "MCP 工具", "MCP Tools"),
            Self::TalkMode => tr_str(lang_id, "语音对话", "Talk Mode"),
            Self::RemoteComputer => tr_str(lang_id, "远程电脑", "Remote Computer"),
            Self::Browser => tr_str(lang_id, "浏览器", "Browser"),
            Self::Community => tr_str(lang_id, "社区", "Community"),
            Self::Scenes => tr_str(lang_id, "视界", "Scenes"),
            Self::OrcaBots => tr_str(lang_id, "Fabushi 智能体", "Fabushi Agents"),
            Self::OrcaIde => tr_str(lang_id, "Fabushi 工作台", "Fabushi Workspace"),
            Self::SavedMessages => tr_str(lang_id, "收藏夹", "Saved Messages"),
            Self::Settings => tr_str(lang_id, "设置", "Settings"),
            Self::OpenBot => tr_str(lang_id, "法布施工作台", "Fabushi"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NavFolderItem {
    pub folder_id: i32,
    pub title: String,
    pub icon_hint: String,
    pub unread_badge: u32,
    pub is_muted: bool,
}

impl NavFolderItem {
    pub fn icon_name(&self) -> IconName {
        match self.icon_hint.to_ascii_lowercase().as_str() {
            "all" => IconName::FolderAll,
            "bots" | "bot" => IconName::FolderBots,
            "work" | "briefcase" | "folder_work" => IconName::FolderWork,
            "groups" | "group" => IconName::GroupUsers,
            "channels" | "channel" => IconName::ChannelMegaphone,
            "contacts" | "private" => IconName::ContactsUsers,
            _ => IconName::FolderChat,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavItem {
    pub destination: NavDestination,
    pub icon_label: String,
    pub tooltip: String,
    pub unread_badge: u32,
}

pub struct NavRail {
    pub active_destination: NavDestination,
    pub items: Vec<NavItem>,
    pub custom_folders: Vec<NavFolderItem>,
    pub active_folder_id: Option<i32>,
    pub archive_unread_count: u32,
    pub show_archive_in_rail: bool,
    pub account_initials: String,
    pub account_name: String,
    pub is_connected: bool,
    pub selected_index: usize,
    pub logout_requested: bool,
    pub menu_open_requested: bool,
    pub archive_open_requested: bool,
    pub theme_toggle_requested: bool,
    pub selected_folder_requested: Option<i32>,
    pub trigger_counter: u64,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    /// Installed `.fapp` NavRail contribution projections (`contributions.navRail`).
    pub fapp_nav_items: Vec<crate::components::bots::fapp_host::ProjectedNavRailApp>,
    /// Pending installed `.fapp` `app_id` requested for direct offline launch from the NavRail.
    pub pending_fapp_launch_id: Option<String>,
}

impl NavRail {
    pub fn new() -> Self {
        let items = vec![
            NavItem {
                destination: NavDestination::Chats,
                icon_label: "chats".to_string(),
                tooltip: "All Chats".to_string(),
                unread_badge: 0,
            },
            NavItem {
                destination: NavDestination::Folders,
                icon_label: "folders".to_string(),
                tooltip: "Chat Folders".to_string(),
                unread_badge: 0,
            },
            NavItem {
                destination: NavDestination::Calls,
                icon_label: "calls".to_string(),
                tooltip: "Calls".to_string(),
                unread_badge: 0,
            },
            NavItem {
                destination: NavDestination::TaskCenter,
                icon_label: "tasks".to_string(),
                tooltip: "Task Center".to_string(),
                unread_badge: 0,
            },
            NavItem {
                destination: NavDestination::McpTools,
                icon_label: "mcp".to_string(),
                tooltip: "MCP Tools".to_string(),
                unread_badge: 0,
            },
            NavItem {
                destination: NavDestination::TalkMode,
                icon_label: "talk".to_string(),
                tooltip: "Talk Mode".to_string(),
                unread_badge: 0,
            },
            NavItem {
                destination: NavDestination::RemoteComputer,
                icon_label: "remote".to_string(),
                tooltip: "Remote Computer".to_string(),
                unread_badge: 0,
            },
            NavItem {
                destination: NavDestination::Browser,
                icon_label: "browser".to_string(),
                tooltip: "Browser".to_string(),
                unread_badge: 0,
            },
            NavItem {
                destination: NavDestination::Community,
                icon_label: "community".to_string(),
                tooltip: "Community".to_string(),
                unread_badge: 0,
            },
            NavItem {
                destination: NavDestination::SavedMessages,
                icon_label: "saved".to_string(),
                tooltip: "Saved Messages".to_string(),
                unread_badge: 0,
            },
            NavItem {
                destination: NavDestination::Settings,
                icon_label: "settings".to_string(),
                tooltip: "Settings".to_string(),
                unread_badge: 0,
            },
            NavItem {
                destination: NavDestination::OrcaBots,
                icon_label: "fabushi_agents".to_string(),
                tooltip: "Fabushi Agents".to_string(),
                unread_badge: 0,
            },
            NavItem {
                destination: NavDestination::OrcaIde,
                icon_label: "fabushi_workspace".to_string(),
                tooltip: "Fabushi Workspace".to_string(),
                unread_badge: 0,
            },
        ];

        Self {
            active_destination: NavDestination::Chats,
            items,
            custom_folders: Vec::new(),
            active_folder_id: None,
            archive_unread_count: 0,
            show_archive_in_rail: false,
            account_initials: "TG".to_string(),
            account_name: String::new(),
            is_connected: false,
            selected_index: 0,
            logout_requested: false,
            menu_open_requested: false,
            archive_open_requested: false,
            theme_toggle_requested: false,
            selected_folder_requested: None,
            trigger_counter: 0,
            palette: TdesktopThemePalette::default(),
            language_id: "en".to_string(),
            fapp_nav_items: Vec::new(),
            pending_fapp_launch_id: None,
        }
    }

    pub fn select(&mut self, dest: NavDestination) {
        self.active_destination = dest;
        if dest == NavDestination::Chats {
            self.active_folder_id = None;
        }
        self.trigger_counter = self.trigger_counter.wrapping_add(1);
        if let Some(idx) = self.items.iter().position(|it| it.destination == dest) {
            self.selected_index = idx;
        }
    }

    /// Programmatically synchronize the active destination without incrementing `trigger_counter`.
    /// This prevents spurious observer re-triggers when returning to previous panels or closing overlays.
    pub fn set_active_destination(&mut self, dest: NavDestination) {
        self.active_destination = dest;
        if let Some(idx) = self.items.iter().position(|it| it.destination == dest) {
            self.selected_index = idx;
        }
    }

    pub fn set_unread(&mut self, dest: NavDestination, count: u32) {
        if let Some(it) = self.items.iter_mut().find(|it| it.destination == dest) {
            it.unread_badge = count;
        }
    }

    pub fn unread_total(&self) -> u32 {
        self.items
            .iter()
            .fold(0u32, |acc, it| acc.saturating_add(it.unread_badge))
    }

    pub fn set_connected(&mut self, connected: bool) {
        self.is_connected = connected;
    }

    pub fn is_active(&self, dest: NavDestination) -> bool {
        self.active_destination == dest
    }

    pub fn set_folders(&mut self, folders: Vec<NavFolderItem>) {
        self.custom_folders = folders;
        if let Some(active_id) = self.active_folder_id {
            if !self.custom_folders.iter().any(|f| f.folder_id == active_id) {
                self.active_folder_id = None;
            }
        }
    }

    pub fn select_folder(&mut self, folder_id: Option<i32>) {
        self.active_destination = NavDestination::Chats;
        self.active_folder_id = folder_id;
        self.selected_folder_requested = folder_id;
        self.selected_index = 0;
        self.trigger_counter = self.trigger_counter.wrapping_add(1);
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) {
        self.palette = palette;
    }

    pub fn set_language(&mut self, lang_id: impl Into<String>) {
        self.language_id = lang_id.into();
    }

    pub fn set_account(&mut self, initials: impl Into<String>, name: impl Into<String>) {
        let init = initials.into();
        if !init.trim().is_empty() {
            self.account_initials = init;
        }
        self.account_name = name.into();
    }

    /// Updates projected `.fapp` NavRail items from installed packages.
    pub fn set_fapp_nav_items(
        &mut self,
        items: Vec<crate::components::bots::fapp_host::ProjectedNavRailApp>,
    ) {
        self.fapp_nav_items = items;
    }

    /// Requests direct offline launch of an installed `.fapp` pinned in the NavRail.
    pub fn request_launch_fapp(&mut self, app_id: impl Into<String>) {
        self.pending_fapp_launch_id = Some(app_id.into());
        self.trigger_counter = self.trigger_counter.wrapping_add(1);
    }

    pub fn take_pending_fapp_launch_id(&mut self) -> Option<String> {
        self.pending_fapp_launch_id.take()
    }
}

pub const NAV_RAIL_WIDTH: f32 = 52.0;
pub const USERPIC_DIAMETER: f32 = 36.0;
pub const NAV_AVATAR_SIZE: f32 = USERPIC_DIAMETER;
pub const ONLINE_DOT_DIAMETER: f32 = 9.0;
pub const NAV_ONLINE_DOT_SIZE: f32 = ONLINE_DOT_DIAMETER;
pub const BUTTON_SIZE: f32 = 40.0;
pub const NAV_BUTTON_SIZE: f32 = BUTTON_SIZE;
pub const NAV_DIVIDER_WIDTH: f32 = 32.0;
pub const NAV_DIVIDER_HEIGHT: f32 = 1.0;

impl Default for NavRail {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for NavRail {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.palette;
        div()
            .id("nav-rail-compat")
            .w(px(NAV_RAIL_WIDTH))
            .h_full()
            .flex_shrink_0()
            .bg(rgb(pal.nav_rail_bg))
            .flex()
            .flex_col()
            .items_center()
            .py(px(8.0))
            .gap(px(6.0))
            .children(self.fapp_nav_items.iter().map(|item| {
                let app_id = item.app_id.clone();
                let is_quarantined = matches!(
                    item.status,
                    fabushi_harness::apps::InstalledAppStatus::Quarantined
                        | fabushi_harness::apps::InstalledAppStatus::SafeDisabled
                );
                let dot_color = if is_quarantined {
                    0xEF4444
                } else if item.offline_ready {
                    0x22C55E
                } else {
                    pal.accent
                };
                div()
                    .id(SharedString::from(format!(
                        "nav-rail-fapp-{}-{}",
                        item.slug, item.item_id
                    )))
                    .relative()
                    .cursor_pointer()
                    .w(px(BUTTON_SIZE))
                    .h(px(BUTTON_SIZE))
                    .rounded(px(10.0))
                    .bg(rgb(pal.card_bg))
                    .border_1()
                    .border_color(rgb(pal.border_fg))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(15.0))
                    .text_color(rgb(pal.text_primary))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.request_launch_fapp(app_id.clone());
                            cx.notify();
                        }),
                    )
                    .child(item.icon.clone())
                    .child(
                        div()
                            .absolute()
                            .bottom(px(3.0))
                            .right(px(3.0))
                            .w(px(7.0))
                            .h(px(7.0))
                            .rounded_full()
                            .bg(rgb(dot_color)),
                    )
            }))
    }
}
