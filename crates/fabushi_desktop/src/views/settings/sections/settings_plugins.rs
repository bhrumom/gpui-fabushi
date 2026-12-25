//! Codex Desktop-inspired Settings -> Integrations -> Plugins management page.
//!
//! Unifies lifecycle management across five tabs (`Plugins`, `Apps`, `Assistants`, `MCP`, `Skills`)
//! with instant search, macOS blue/slate toggle switches, inline expandable detail drawers,
//! and a floating `+ Add` action menu.

use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, BoxShadow, Context, EventEmitter, FontWeight, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Render, Rgba, SharedString, Styled, Window, div, hsla, point, px,
    rgb, rgba,
};

use crate::components::ui::{
    ImeAnchorKey, notify_caret_activity, render_unified_single_line_input,
};
use crate::i18n::tr_str;
use crate::theme::assets::{IconName, tg_icon_rgba};
use crate::theme::palette::TdesktopThemePalette;
use crate::views::settings::settings_type::SettingsPluginsTab;

/// Installed `.zip` / `.fapp` plugin item displayed in Settings -> Plugins -> Plugins.
#[derive(Debug, Clone, Default)]
pub struct SettingsPluginItem {
    pub app_id: String,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub version: String,
    pub enabled: bool,
    pub status_label: String,
    pub has_ui: bool,
    pub has_rollback: bool,
    pub automation_ids: Vec<String>,
    pub companion_bot_username: Option<String>,
    pub companion_bot_user_id: Option<i64>,
    pub granted_capabilities: Vec<String>,
}

/// Installed Mini-App or hosted web app item displayed in Settings -> Plugins -> Apps.
#[derive(Debug, Clone, Default)]
pub struct SettingsAppItem {
    pub id: String,
    pub title: String,
    pub description: String,
    pub category: String,
    pub bot_username: String,
    pub short_name: String,
    pub web_url: String,
    pub is_hosted_fapp: bool,
    pub enabled: bool,
}

/// Managed assistant / bot item displayed in Settings -> Plugins -> Assistants.
#[derive(Debug, Clone, Default)]
pub struct SettingsAssistantItem {
    pub bot_user_id: i64,
    pub agent_id: String,
    pub username: String,
    pub display_name: String,
    pub description: String,
    pub preferred_model: String,
    pub enabled: bool,
    pub companion_chat_id: Option<i64>,
    pub has_main_app: bool,
    pub skills_count: u32,
    pub avatar_shape: String,
    pub avatar_color: String,
}

/// Connected or configured MCP server item displayed in Settings -> Plugins -> MCP.
#[derive(Debug, Clone, Default)]
pub struct SettingsMcpItem {
    pub id: String,
    pub name: String,
    pub subtitle: String,
    pub transport: String,
    pub endpoint: String,
    pub enabled: bool,
    pub connected: bool,
    pub tool_count: usize,
    pub removable: bool,
}

/// Installed or system skill item displayed in Settings -> Plugins -> Skills.
#[derive(Debug, Clone, Default)]
pub struct SettingsSkillItem {
    pub name: String,
    pub description: String,
    pub category: String,
    pub is_system: bool,
    pub enabled: bool,
    pub approved: bool,
}

/// Live management snapshot pushed from `AppShell` into `SettingsPluginsSections`.
#[derive(Debug, Clone, Default)]
pub struct SettingsPluginsSnapshot {
    pub plugins: Vec<SettingsPluginItem>,
    pub apps: Vec<SettingsAppItem>,
    pub assistants: Vec<SettingsAssistantItem>,
    pub mcp_servers: Vec<SettingsMcpItem>,
    pub skills: Vec<SettingsSkillItem>,
}

/// Typed user actions emitted by `SettingsPluginsSections` up through `SettingsRouter` to `AppShell`.
#[derive(Debug, Clone)]
pub enum SettingsPluginsEvent {
    BrowseDirectory { tab: SettingsPluginsTab },
    ImportPluginArchive,
    AddCustomMcp,
    CreateAssistant,
    OpenPublishStudio,
    RefreshAll,
    TogglePluginEnabled { app_id: String, enabled: bool },
    OpenPluginApp { app_id: String },
    RunPluginAutomation { app_id: String, automation_id: String },
    RollbackPlugin { app_id: String },
    UninstallPlugin { app_id: String, purge_data: bool },
    OpenApp {
        id: String,
        bot_username: String,
        short_name: String,
        web_url: String,
        is_hosted_fapp: bool,
        new_tab: bool,
    },
    RemoveApp {
        id: String,
        bot_username: String,
        short_name: String,
        is_hosted_fapp: bool,
    },
    ToggleAssistantEnabled { bot_user_id: i64, enabled: bool },
    OpenAssistantChat {
        bot_user_id: i64,
        username: String,
        chat_id: Option<i64>,
    },
    OpenAssistantProfile {
        bot_user_id: i64,
        username: String,
    },
    ToggleMcpServerEnabled { server_id: String, enabled: bool },
    ProbeMcpServer { server_id: String },
    EditMcpServer { server_id: String },
    RemoveMcpServer { server_id: String },
    ToggleSkillEnabled {
        name: String,
        enabled: bool,
        is_system: bool,
    },
    ApproveSkill { name: String },
    DeleteSkill { name: String },
    OpenCompanionBotChat {
        bot_user_id: Option<i64>,
        username: String,
    },
}

/// Unified Codex-style Settings -> Plugins management view.
pub struct SettingsPluginsSections {
    pub palette: TdesktopThemePalette,
    pub lang_id: String,
    pub active_tab: SettingsPluginsTab,
    pub search_query: String,
    pub search_focused: bool,
    pub ime_preedit: Option<String>,
    pub add_menu_open: bool,
    pub expanded_row_key: Option<String>,
    pub snapshot: SettingsPluginsSnapshot,
}

impl EventEmitter<SettingsPluginsEvent> for SettingsPluginsSections {}

impl SettingsPluginsSections {
    pub fn new(palette: TdesktopThemePalette, lang_id: impl Into<String>) -> Self {
        Self {
            palette,
            lang_id: lang_id.into(),
            active_tab: SettingsPluginsTab::default(),
            search_query: String::new(),
            search_focused: false,
            ime_preedit: None,
            add_menu_open: false,
            expanded_row_key: None,
            snapshot: SettingsPluginsSnapshot::default(),
        }
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) {
        self.palette = palette;
    }

    pub fn set_language(&mut self, lang_id: impl Into<String>) {
        self.lang_id = lang_id.into();
    }

    pub fn set_active_tab(&mut self, tab: SettingsPluginsTab) {
        if self.active_tab != tab {
            self.active_tab = tab;
            self.expanded_row_key = None;
            self.add_menu_open = false;
        }
    }

    pub fn set_snapshot(&mut self, snapshot: SettingsPluginsSnapshot) {
        self.snapshot = snapshot;
    }

    pub fn push_search_text(&mut self, text: &str) {
        self.search_query.push_str(text);
    }

    pub fn backspace_search(&mut self) {
        self.search_query.pop();
    }

    pub fn clear_search(&mut self) {
        self.search_query.clear();
        self.ime_preedit = None;
    }

    pub fn is_search_focused(&self) -> bool {
        self.search_focused
    }

    pub fn blur_search(&mut self) {
        self.search_focused = false;
        self.ime_preedit = None;
    }

    /// Progressive Escape unwinding for floating menus, search, or expanded rows.
    pub fn handle_escape_key(&mut self) -> bool {
        if self.add_menu_open {
            self.add_menu_open = false;
            return true;
        }
        if !self.search_query.is_empty() || self.ime_preedit.is_some() {
            self.clear_search();
            return true;
        }
        if self.search_focused {
            self.blur_search();
            return true;
        }
        if self.expanded_row_key.is_some() {
            self.expanded_row_key = None;
            return true;
        }
        false
    }

    fn toggle_expanded(&mut self, row_key: String) {
        if self.expanded_row_key.as_deref() == Some(row_key.as_str()) {
            self.expanded_row_key = None;
        } else {
            self.expanded_row_key = Some(row_key);
        }
    }

    fn tab_count(&self, tab: SettingsPluginsTab) -> usize {
        match tab {
            SettingsPluginsTab::Plugins => self.snapshot.plugins.len(),
            SettingsPluginsTab::Apps => self.snapshot.apps.len(),
            SettingsPluginsTab::Assistants => self.snapshot.assistants.len(),
            SettingsPluginsTab::Mcp => self.snapshot.mcp_servers.len(),
            SettingsPluginsTab::Skills => self.snapshot.skills.len(),
        }
    }

    fn tab_label(&self, tab: SettingsPluginsTab) -> &'static str {
        let lang = self.lang_id.as_str();
        match tab {
            SettingsPluginsTab::Plugins => tr_str(lang, "插件", "Plugins"),
            SettingsPluginsTab::Apps => tr_str(lang, "应用", "Apps"),
            SettingsPluginsTab::Assistants => tr_str(lang, "助手", "Assistants"),
            SettingsPluginsTab::Mcp => "MCP",
            SettingsPluginsTab::Skills => tr_str(lang, "技能", "Skills"),
        }
    }

    fn search_placeholder(&self) -> &'static str {
        let lang = self.lang_id.as_str();
        match self.active_tab {
            SettingsPluginsTab::Plugins => tr_str(lang, "搜索插件...", "Search plugins..."),
            SettingsPluginsTab::Apps => tr_str(lang, "搜索应用...", "Search apps..."),
            SettingsPluginsTab::Assistants => tr_str(lang, "搜索助手...", "Search assistants..."),
            SettingsPluginsTab::Mcp => tr_str(lang, "搜索 MCP...", "Search MCP..."),
            SettingsPluginsTab::Skills => tr_str(lang, "搜索技能...", "Search skills..."),
        }
    }

    fn matches_query(needle: &str, fields: &[&str]) -> bool {
        if needle.is_empty() {
            return true;
        }
        fields
            .iter()
            .any(|field| !field.is_empty() && field.to_lowercase().contains(needle))
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = self.lang_id.as_str();
        let active_tab = self.active_tab;
        let hover_ctrl = ob.bg_control_hover();
        let hover_row = ob.hover();
        let text_pri = ob.text_primary();
        let text_muted = ob.text_muted();

        div()
            .w_full()
            .flex()
            .items_start()
            .justify_between()
            .gap(px(16.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(pal.scaled_px(24.0)))
                            .font_weight(FontWeight::BOLD)
                            .text_color(text_pri)
                            .child(tr_str(lang, "插件", "Plugins")),
                    )
                    .child(
                        div()
                            .text_size(px(pal.scaled_px(13.0)))
                            .text_color(text_muted)
                            .child(tr_str(
                                lang,
                                "管理插件、应用、助手、MCP 和技能",
                                "Manage plugins, apps, assistants, MCP, and skills",
                            )),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .pt(px(2.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("settings-plugins-refresh-btn")
                            .cursor_pointer()
                            .w(px(32.0))
                            .h(px(32.0))
                            .rounded_full()
                            .hover(move |s| s.bg(hover_row))
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.add_menu_open = false;
                                    cx.emit(SettingsPluginsEvent::RefreshAll);
                                    cx.notify();
                                }),
                            )
                            .child(tg_icon_rgba(IconName::WorkflowHistory, 14.0, text_muted)),
                    )
                    .child(
                        div()
                            .id("settings-plugins-browse-dir-btn")
                            .cursor_pointer()
                            .h(px(32.0))
                            .px(px(14.0))
                            .rounded_full()
                            .bg(ob.bg_control())
                            .border_1()
                            .border_color(ob.border_strong_hairline())
                            .hover(move |s| s.bg(hover_ctrl))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(pal.scaled_px(12.5)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(text_pri)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.add_menu_open = false;
                                    cx.emit(SettingsPluginsEvent::BrowseDirectory {
                                        tab: active_tab,
                                    });
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "浏览目录", "Browse directory")),
                    )
                    .child(
                        div()
                            .id("settings-plugins-add-menu-btn")
                            .cursor_pointer()
                            .h(px(32.0))
                            .px(px(14.0))
                            .rounded_full()
                            .bg(ob.surface_light())
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap(px(5.0))
                            .text_size(px(pal.scaled_px(12.5)))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_on_light())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.add_menu_open = !this.add_menu_open;
                                    this.blur_search();
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "添加", "Add"))
                            .child(tg_icon_rgba(
                                IconName::ChevronDown,
                                12.0,
                                ob.text_on_light(),
                            )),
                    ),
            )
            .into_any_element()
    }

    fn render_add_dropdown(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = self.lang_id.as_str();
        let hover_bg = ob.hover();
        let text_pri = ob.text_primary();
        let text_muted = ob.text_muted();

        let items: [(
            &'static str,
            IconName,
            &'static str,
            SettingsPluginsEvent,
        ); 4] = [
            (
                "settings-plugins-add-import-zip",
                IconName::WorkflowUpload,
                tr_str(lang, "上传插件压缩包 (.zip)", "Upload plugin archive (.zip)"),
                SettingsPluginsEvent::ImportPluginArchive,
            ),
            (
                "settings-plugins-add-custom-mcp",
                IconName::TerminalMcp,
                tr_str(lang, "添加自定义 MCP 服务器", "Add custom MCP server"),
                SettingsPluginsEvent::AddCustomMcp,
            ),
            (
                "settings-plugins-add-assistant",
                IconName::BotRobot,
                tr_str(lang, "创建助手", "Create assistant"),
                SettingsPluginsEvent::CreateAssistant,
            ),
            (
                "settings-plugins-add-publish",
                IconName::HubPublish,
                tr_str(lang, "发布小程序 / 应用", "Publish Mini-App / App"),
                SettingsPluginsEvent::OpenPublishStudio,
            ),
        ];

        div()
            .id("settings-plugins-add-dropdown")
            .absolute()
            .top(px(40.0))
            .right(px(0.0))
            .w(px(232.0))
            .p(px(6.0))
            .rounded(px(12.0))
            .bg(ob.bg_surface_raised())
            .border_1()
            .border_color(ob.border_strong_hairline())
            .occlude()
            .shadow(vec![BoxShadow {
                color: hsla(0.0, 0.0, 0.0, 0.36),
                offset: point(px(0.0), px(8.0)),
                blur_radius: px(24.0),
                spread_radius: px(0.0),
            }])
            .flex()
            .flex_col()
            .gap(px(2.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .children(items.into_iter().map(|(id, icon, label, event)| {
                div()
                    .id(id)
                    .cursor_pointer()
                    .w_full()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .hover(move |s| s.bg(hover_bg))
                    .flex()
                    .items_center()
                    .gap(px(9.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.add_menu_open = false;
                            cx.emit(event.clone());
                            cx.notify();
                        }),
                    )
                    .child(tg_icon_rgba(icon, 14.0, text_muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(pal.scaled_px(12.5)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(text_pri)
                            .child(label),
                    )
            }))
            .into_any_element()
    }

    fn render_tabs_and_search(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let is_dark = ob.scheme.is_dark();
        let active_tab_bg = if is_dark {
            rgba(0xFFFFFF1A)
        } else {
            rgba(0x00000012)
        };
        let hover_bg = ob.hover();
        let hover_ctrl = ob.bg_control_hover();
        let text_pri = ob.text_primary();
        let text_muted = ob.text_muted();
        let text_dim = ob.text_dim();

        let tabs = [
            SettingsPluginsTab::Plugins,
            SettingsPluginsTab::Apps,
            SettingsPluginsTab::Assistants,
            SettingsPluginsTab::Mcp,
            SettingsPluginsTab::Skills,
        ];

        let search_focused = self.search_focused;
        let search_preedit = if search_focused {
            self.ime_preedit.as_deref()
        } else {
            None
        };
        let has_query = !self.search_query.is_empty()
            || search_preedit.is_some_and(|pre| !pre.is_empty());

        div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(4.0))
                    .children(tabs.into_iter().map(|tab| {
                        let is_active = self.active_tab == tab;
                        let label = self.tab_label(tab);
                        let count = self.tab_count(tab);
                        div()
                            .id(SharedString::from(format!("settings-plugins-tab-{tab:?}")))
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(px(8.0))
                            .when(is_active, |el| el.bg(active_tab_bg))
                            .hover(move |s| {
                                s.bg(if is_active { active_tab_bg } else { hover_bg })
                            })
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.set_active_tab(tab);
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .text_size(px(pal.scaled_px(13.0)))
                                    .font_weight(if is_active {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if is_active { text_pri } else { text_muted })
                                    .child(label),
                            )
                            .child(
                                div()
                                    .text_size(px(pal.scaled_px(12.5)))
                                    .text_color(if is_active { text_muted } else { text_dim })
                                    .child(count.to_string()),
                            )
                    })),
            )
            .child(
                div()
                    .id("settings-plugins-search-box")
                    .cursor_text()
                    .w(px(220.0))
                    .h(px(34.0))
                    .flex_shrink_0()
                    .px(px(11.0))
                    .rounded(px(10.0))
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(if search_focused {
                        text_muted
                    } else {
                        ob.border_strong_hairline()
                    })
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.add_menu_open = false;
                            this.search_focused = true;
                            notify_caret_activity();
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap(px(7.0))
                            .child(tg_icon_rgba(IconName::Search, 13.0, text_muted))
                            .child(render_unified_single_line_input(
                                &self.search_query,
                                search_preedit,
                                self.search_placeholder(),
                                search_focused,
                                false,
                                false,
                                12.5,
                                ImeAnchorKey::SettingsField,
                                &pal,
                            )),
                    )
                    .when(has_query, |el| {
                        el.child(
                            div()
                                .id("settings-plugins-search-clear")
                                .cursor_pointer()
                                .w(px(18.0))
                                .h(px(18.0))
                                .flex_shrink_0()
                                .rounded_full()
                                .hover(move |s| s.bg(hover_ctrl))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.clear_search();
                                        notify_caret_activity();
                                        cx.notify();
                                    }),
                                )
                                .child(tg_icon_rgba(IconName::Close, 11.0, text_muted)),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_macos_toggle(
        &self,
        id: String,
        enabled: bool,
        on_toggle: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_dark = self.palette.openbot_palette().scheme.is_dark();
        let track_bg = if enabled {
            rgb(0x0A84FF)
        } else if is_dark {
            rgb(0x3A3A3C)
        } else {
            rgb(0xD1D1D6)
        };

        div()
            .id(SharedString::from(id))
            .cursor_pointer()
            .w(px(38.0))
            .h(px(22.0))
            .flex_shrink_0()
            .rounded_full()
            .bg(track_bg)
            .px(px(2.0))
            .flex()
            .items_center()
            .when(enabled, |el| el.justify_end())
            .when(!enabled, |el| el.justify_start())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.add_menu_open = false;
                    on_toggle(this, cx);
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w(px(18.0))
                    .h(px(18.0))
                    .rounded_full()
                    .bg(rgb(0xFFFFFF))
                    .shadow(vec![BoxShadow {
                        color: hsla(0.0, 0.0, 0.0, 0.25),
                        offset: point(px(0.0), px(1.0)),
                        blur_radius: px(2.0),
                        spread_radius: px(0.0),
                    }]),
            )
            .into_any_element()
    }

    fn render_icon_tile(
        &self,
        icon: IconName,
        tint_hex: u32,
        letter_fallback: Option<String>,
    ) -> AnyElement {
        let is_dark = self.palette.openbot_palette().scheme.is_dark();
        let tile_bg = if is_dark {
            Rgba {
                r: ((tint_hex >> 16) & 0xFF) as f32 / 255.0,
                g: ((tint_hex >> 8) & 0xFF) as f32 / 255.0,
                b: (tint_hex & 0xFF) as f32 / 255.0,
                a: 0.18,
            }
        } else {
            Rgba {
                r: ((tint_hex >> 16) & 0xFF) as f32 / 255.0,
                g: ((tint_hex >> 8) & 0xFF) as f32 / 255.0,
                b: (tint_hex & 0xFF) as f32 / 255.0,
                a: 0.14,
            }
        };
        let border_col = Rgba {
            r: ((tint_hex >> 16) & 0xFF) as f32 / 255.0,
            g: ((tint_hex >> 8) & 0xFF) as f32 / 255.0,
            b: (tint_hex & 0xFF) as f32 / 255.0,
            a: if is_dark { 0.30 } else { 0.22 },
        };

        let mut tile = div()
            .w(px(34.0))
            .h(px(34.0))
            .flex_shrink_0()
            .rounded(px(9.0))
            .bg(tile_bg)
            .border_1()
            .border_color(border_col)
            .flex()
            .items_center()
            .justify_center();

        if let Some(letter) = letter_fallback.filter(|s| !s.is_empty()) {
            tile = tile.child(
                div()
                    .text_size(px(14.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(tint_hex))
                    .child(letter),
            );
        } else {
            tile = tile.child(tg_icon_rgba(icon, 16.0, rgb(tint_hex)));
        }
        tile.into_any_element()
    }

    fn render_meta_chip(&self, label: String, accent: Option<Rgba>) -> AnyElement {
        let ob = self.palette.openbot_palette();
        let fg = accent.unwrap_or_else(|| ob.text_muted());
        div()
            .px(px(8.0))
            .py(px(2.5))
            .rounded(px(6.0))
            .bg(ob.bg_control())
            .border_1()
            .border_color(ob.border_hairline())
            .text_size(px(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(fg)
            .child(label)
            .into_any_element()
    }

    fn render_detail_action_btn(
        &self,
        id: String,
        icon: Option<IconName>,
        label: String,
        tone: DetailButtonTone,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let (bg, border, fg, hover_bg) = match tone {
            DetailButtonTone::Primary => (
                ob.surface_light(),
                ob.surface_light(),
                ob.text_on_light(),
                ob.surface_light(),
            ),
            DetailButtonTone::Neutral => (
                ob.bg_control(),
                ob.border_strong_hairline(),
                ob.text_primary(),
                ob.bg_control_hover(),
            ),
            DetailButtonTone::Danger => (
                rgba(0xEF44441A),
                rgba(0xEF444444),
                ob.danger(),
                rgba(0xEF44442A),
            ),
        };

        div()
            .id(SharedString::from(id))
            .cursor_pointer()
            .h(px(28.0))
            .px(px(10.0))
            .rounded(px(7.0))
            .bg(bg)
            .border_1()
            .border_color(border)
            .hover(move |s| s.bg(hover_bg))
            .flex()
            .items_center()
            .gap(px(5.0))
            .text_size(px(pal.scaled_px(12.0)))
            .font_weight(FontWeight::MEDIUM)
            .text_color(fg)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    on_click(this, cx);
                    cx.notify();
                }),
            )
            .when_some(icon, |el, ic| el.child(tg_icon_rgba(ic, 12.5, fg)))
            .child(label)
            .into_any_element()
    }

    fn render_list_row_shell(
        &self,
        row_key: String,
        icon_tile: AnyElement,
        title: String,
        inline_badge: Option<(String, Rgba)>,
        subtitle: String,
        right_control: AnyElement,
        expanded_detail: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let is_dark = ob.scheme.is_dark();
        let hairline = if is_dark {
            rgba(0xFFFFFF12)
        } else {
            rgba(0x00000012)
        };
        let is_expanded = expanded_detail.is_some();
        let hover_bg = ob.hover();
        let text_pri = ob.text_primary();
        let text_muted = ob.text_muted();
        let toggle_key = row_key.clone();

        div()
            .id(SharedString::from(format!("settings-plugins-row-{row_key}")))
            .w_full()
            .py(px(14.0))
            .border_b_1()
            .border_color(hairline)
            .flex()
            .flex_col()
            .child(
                div()
                    .id(SharedString::from(format!(
                        "settings-plugins-row-hdr-{row_key}"
                    )))
                    .cursor_pointer()
                    .w_full()
                    .px(px(6.0))
                    .py(px(4.0))
                    .rounded(px(10.0))
                    .hover(move |s| s.bg(hover_bg))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(14.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.add_menu_open = false;
                            this.toggle_expanded(toggle_key.clone());
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap(px(12.0))
                            .child(icon_tile)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(7.0))
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(pal.scaled_px(13.5)))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(text_pri)
                                                    .child(title),
                                            )
                                            .when_some(inline_badge, |el, (b_label, b_color)| {
                                                el.child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .px(px(6.0))
                                                        .py(px(1.5))
                                                        .rounded(px(5.0))
                                                        .bg(ob.bg_control())
                                                        .text_size(px(10.5))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(b_color)
                                                        .child(b_label),
                                                )
                                            }),
                                    )
                                    .when(!subtitle.trim().is_empty(), |el| {
                                        el.child(
                                            div()
                                                .truncate()
                                                .text_size(px(pal.scaled_px(12.0)))
                                                .text_color(text_muted)
                                                .child(subtitle),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(12.0))
                            .child(right_control)
                            .child(tg_icon_rgba(
                                if is_expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                },
                                13.0,
                                text_muted,
                            )),
                    ),
            )
            .when_some(expanded_detail, |col, detail| col.child(detail))
            .into_any_element()
    }

    fn render_plugins_list(&self, needle: &str, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let lang = self.lang_id.as_str();
        let ob = self.palette.openbot_palette();
        let mut rows = Vec::new();
        for item in &self.snapshot.plugins {
            if !Self::matches_query(
                needle,
                &[
                    &item.name,
                    &item.description,
                    &item.app_id,
                    &item.slug,
                    item.companion_bot_username.as_deref().unwrap_or(""),
                ],
            ) {
                continue;
            }
            let row_key = format!("plugin:{}", item.app_id);
            let is_expanded = self.expanded_row_key.as_deref() == Some(row_key.as_str());
            let tint = stable_accent_for_key(&item.app_id);
            let icon_tile = self.render_icon_tile(IconName::MarketplacePlug, tint, None);
            let subtitle = if !item.description.trim().is_empty() {
                item.description.clone()
            } else {
                item.app_id.clone()
            };
            let badge = if !item.status_label.trim().is_empty() && !item.enabled {
                Some((item.status_label.clone(), ob.warning()))
            } else if !item.version.trim().is_empty() {
                Some((format!("v{}", item.version), ob.text_muted()))
            } else {
                None
            };

            let app_id_toggle = item.app_id.clone();
            let next_enabled = !item.enabled;
            let toggle = self.render_macos_toggle(
                format!("settings-plugin-toggle-{}", item.app_id),
                item.enabled,
                move |this, cx| {
                    if let Some(p) = this
                        .snapshot
                        .plugins
                        .iter_mut()
                        .find(|p| p.app_id == app_id_toggle)
                    {
                        p.enabled = next_enabled;
                    }
                    cx.emit(SettingsPluginsEvent::TogglePluginEnabled {
                        app_id: app_id_toggle.clone(),
                        enabled: next_enabled,
                    });
                },
                cx,
            );

            let detail = is_expanded.then(|| {
                let mut chips = vec![
                    self.render_meta_chip(format!("ID: {}", item.app_id), None),
                ];
                if !item.version.trim().is_empty() {
                    chips.push(self.render_meta_chip(format!("v{}", item.version), None));
                }
                if !item.status_label.trim().is_empty() {
                    chips.push(self.render_meta_chip(
                        item.status_label.clone(),
                        Some(if item.enabled {
                            ob.success()
                        } else {
                            ob.warning()
                        }),
                    ));
                }
                if let Some(ref bot_un) = item
                    .companion_bot_username
                    .as_ref()
                    .filter(|s| !s.trim().is_empty())
                {
                    chips.push(self.render_meta_chip(
                        format!("@{}", bot_un.trim_start_matches('@')),
                        Some(ob.accent_text()),
                    ));
                }
                for cap in item.granted_capabilities.iter().take(5) {
                    chips.push(self.render_meta_chip(cap.clone(), None));
                }
                if item.granted_capabilities.len() > 5 {
                    chips.push(self.render_meta_chip(
                        format!("+{}", item.granted_capabilities.len() - 5),
                        None,
                    ));
                }

                let mut actions: Vec<AnyElement> = Vec::new();
                if item.has_ui {
                    let aid = item.app_id.clone();
                    actions.push(self.render_detail_action_btn(
                        format!("plugin-open-ui-{}", item.app_id),
                        Some(IconName::HubAppStore),
                        tr_str(lang, "打开小程序页面", "Open Mini-App").to_string(),
                        DetailButtonTone::Primary,
                        move |_this, cx| {
                            cx.emit(SettingsPluginsEvent::OpenPluginApp {
                                app_id: aid.clone(),
                            });
                        },
                        cx,
                    ));
                }
                for (auto_idx, auto_id) in item.automation_ids.iter().enumerate() {
                    let aid = item.app_id.clone();
                    let autoid = auto_id.clone();
                    let run_label = if lang.starts_with("zh") {
                        format!("运行自动化: {auto_id}")
                    } else {
                        format!("Run automation: {auto_id}")
                    };
                    actions.push(self.render_detail_action_btn(
                        format!("plugin-run-auto-{}-{auto_idx}-{auto_id}", item.app_id),
                        Some(IconName::Play),
                        run_label,
                        DetailButtonTone::Neutral,
                        move |_this, cx| {
                            cx.emit(SettingsPluginsEvent::RunPluginAutomation {
                                app_id: aid.clone(),
                                automation_id: autoid.clone(),
                            });
                        },
                        cx,
                    ));
                }
                if let Some(ref bot_un) = item
                    .companion_bot_username
                    .as_ref()
                    .filter(|s| !s.trim().is_empty())
                {
                    let bot_uid = item.companion_bot_user_id;
                    let uname = bot_un.trim_start_matches('@').to_string();
                    actions.push(self.render_detail_action_btn(
                        format!("plugin-bot-chat-{}", item.app_id),
                        Some(IconName::FolderChat),
                        tr_str(lang, "伴生 Bot 对话", "Companion Bot Chat").to_string(),
                        DetailButtonTone::Neutral,
                        move |_this, cx| {
                            cx.emit(SettingsPluginsEvent::OpenCompanionBotChat {
                                bot_user_id: bot_uid,
                                username: uname.clone(),
                            });
                        },
                        cx,
                    ));
                }
                if item.has_rollback {
                    let aid = item.app_id.clone();
                    actions.push(self.render_detail_action_btn(
                        format!("plugin-rollback-{}", item.app_id),
                        Some(IconName::WorkflowHistory),
                        tr_str(lang, "回滚上一版本", "Rollback").to_string(),
                        DetailButtonTone::Neutral,
                        move |_this, cx| {
                            cx.emit(SettingsPluginsEvent::RollbackPlugin {
                                app_id: aid.clone(),
                            });
                        },
                        cx,
                    ));
                }
                {
                    let aid = item.app_id.clone();
                    actions.push(self.render_detail_action_btn(
                        format!("plugin-uninstall-{}", item.app_id),
                        Some(IconName::DeleteTrash),
                        tr_str(lang, "卸载", "Uninstall").to_string(),
                        DetailButtonTone::Neutral,
                        move |_this, cx| {
                            cx.emit(SettingsPluginsEvent::UninstallPlugin {
                                app_id: aid.clone(),
                                purge_data: false,
                            });
                        },
                        cx,
                    ));
                }
                {
                    let aid = item.app_id.clone();
                    actions.push(self.render_detail_action_btn(
                        format!("plugin-purge-{}", item.app_id),
                        Some(IconName::DeleteTrash),
                        tr_str(lang, "卸载并清除数据", "Uninstall & Purge Data").to_string(),
                        DetailButtonTone::Danger,
                        move |_this, cx| {
                            cx.emit(SettingsPluginsEvent::UninstallPlugin {
                                app_id: aid.clone(),
                                purge_data: true,
                            });
                        },
                        cx,
                    ));
                }

                self.render_detail_drawer(chips, actions)
            });

            rows.push(self.render_list_row_shell(
                row_key,
                icon_tile,
                if item.name.trim().is_empty() {
                    item.slug.clone()
                } else {
                    item.name.clone()
                },
                badge,
                subtitle,
                toggle,
                detail,
                cx,
            ));
        }
        rows
    }

    fn render_apps_list(&self, needle: &str, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let lang = self.lang_id.as_str();
        let ob = self.palette.openbot_palette();
        let mut rows = Vec::new();
        for item in &self.snapshot.apps {
            if !Self::matches_query(
                needle,
                &[
                    &item.title,
                    &item.description,
                    &item.category,
                    &item.bot_username,
                    &item.web_url,
                ],
            ) {
                continue;
            }
            let row_key = format!("app:{}", item.id);
            let is_expanded = self.expanded_row_key.as_deref() == Some(row_key.as_str());
            let tint = stable_accent_for_key(&item.id);
            let icon = if item.is_hosted_fapp {
                IconName::CommunityGlobe
            } else {
                IconName::HubAppStore
            };
            let icon_tile = self.render_icon_tile(icon, tint, None);
            let subtitle = if !item.description.trim().is_empty() {
                item.description.clone()
            } else if !item.web_url.trim().is_empty() {
                item.web_url.clone()
            } else if !item.bot_username.trim().is_empty() {
                format!("@{}", item.bot_username.trim_start_matches('@'))
            } else {
                item.category.clone()
            };
            let badge = if !item.category.trim().is_empty() {
                Some((item.category.clone(), ob.text_muted()))
            } else if !item.enabled {
                Some((tr_str(lang, "已停用", "Disabled").to_string(), ob.warning()))
            } else {
                None
            };

            let open_id = item.id.clone();
            let open_bot = item.bot_username.clone();
            let open_short = item.short_name.clone();
            let open_url = item.web_url.clone();
            let open_hosted = item.is_hosted_fapp;
            let quick_open = self.render_detail_action_btn(
                format!("settings-app-quick-open-{}", item.id),
                None,
                tr_str(lang, "打开", "Open").to_string(),
                DetailButtonTone::Neutral,
                move |_this, cx| {
                    cx.emit(SettingsPluginsEvent::OpenApp {
                        id: open_id.clone(),
                        bot_username: open_bot.clone(),
                        short_name: open_short.clone(),
                        web_url: open_url.clone(),
                        is_hosted_fapp: open_hosted,
                        new_tab: false,
                    });
                },
                cx,
            );

            let detail = is_expanded.then(|| {
                let mut chips = Vec::new();
                if !item.category.trim().is_empty() {
                    chips.push(self.render_meta_chip(item.category.clone(), None));
                }
                if !item.bot_username.trim().is_empty() {
                    chips.push(self.render_meta_chip(
                        format!("@{}", item.bot_username.trim_start_matches('@')),
                        Some(ob.accent_text()),
                    ));
                }
                if !item.web_url.trim().is_empty() {
                    chips.push(self.render_meta_chip(
                        truncate_label(&item.web_url, 56),
                        None,
                    ));
                }
                chips.push(self.render_meta_chip(
                    if item.enabled {
                        tr_str(lang, "已启用", "Enabled").to_string()
                    } else {
                        tr_str(lang, "已停用", "Disabled").to_string()
                    },
                    Some(if item.enabled {
                        ob.success()
                    } else {
                        ob.warning()
                    }),
                ));

                let mut actions: Vec<AnyElement> = Vec::new();
                {
                    let id = item.id.clone();
                    let bot = item.bot_username.clone();
                    let short = item.short_name.clone();
                    let url = item.web_url.clone();
                    let hosted = item.is_hosted_fapp;
                    actions.push(self.render_detail_action_btn(
                        format!("app-open-{}", item.id),
                        Some(IconName::HubAppStore),
                        tr_str(lang, "打开应用", "Open App").to_string(),
                        DetailButtonTone::Primary,
                        move |_this, cx| {
                            cx.emit(SettingsPluginsEvent::OpenApp {
                                id: id.clone(),
                                bot_username: bot.clone(),
                                short_name: short.clone(),
                                web_url: url.clone(),
                                is_hosted_fapp: hosted,
                                new_tab: false,
                            });
                        },
                        cx,
                    ));
                }
                {
                    let id = item.id.clone();
                    let bot = item.bot_username.clone();
                    let short = item.short_name.clone();
                    let url = item.web_url.clone();
                    let hosted = item.is_hosted_fapp;
                    actions.push(self.render_detail_action_btn(
                        format!("app-open-new-tab-{}", item.id),
                        Some(IconName::CommunityGlobe),
                        tr_str(lang, "新标签页打开", "Open in New Tab").to_string(),
                        DetailButtonTone::Neutral,
                        move |_this, cx| {
                            cx.emit(SettingsPluginsEvent::OpenApp {
                                id: id.clone(),
                                bot_username: bot.clone(),
                                short_name: short.clone(),
                                web_url: url.clone(),
                                is_hosted_fapp: hosted,
                                new_tab: true,
                            });
                        },
                        cx,
                    ));
                }
                if !item.bot_username.trim().is_empty() {
                    let uname = item.bot_username.trim_start_matches('@').to_string();
                    actions.push(self.render_detail_action_btn(
                        format!("app-bot-chat-{}", item.id),
                        Some(IconName::FolderChat),
                        tr_str(lang, "伴生 Bot 对话", "Companion Bot Chat").to_string(),
                        DetailButtonTone::Neutral,
                        move |_this, cx| {
                            cx.emit(SettingsPluginsEvent::OpenCompanionBotChat {
                                bot_user_id: None,
                                username: uname.clone(),
                            });
                        },
                        cx,
                    ));
                }
                {
                    let id = item.id.clone();
                    let bot = item.bot_username.clone();
                    let short = item.short_name.clone();
                    let hosted = item.is_hosted_fapp;
                    actions.push(self.render_detail_action_btn(
                        format!("app-remove-{}", item.id),
                        Some(IconName::DeleteTrash),
                        tr_str(lang, "移除应用", "Remove App").to_string(),
                        DetailButtonTone::Danger,
                        move |_this, cx| {
                            cx.emit(SettingsPluginsEvent::RemoveApp {
                                id: id.clone(),
                                bot_username: bot.clone(),
                                short_name: short.clone(),
                                is_hosted_fapp: hosted,
                            });
                        },
                        cx,
                    ));
                }

                self.render_detail_drawer(chips, actions)
            });

            rows.push(self.render_list_row_shell(
                row_key,
                icon_tile,
                item.title.clone(),
                badge,
                subtitle,
                quick_open,
                detail,
                cx,
            ));
        }
        rows
    }

    fn render_assistants_list(&self, needle: &str, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let lang = self.lang_id.as_str();
        let ob = self.palette.openbot_palette();
        let mut rows = Vec::new();
        for item in &self.snapshot.assistants {
            if !Self::matches_query(
                needle,
                &[
                    &item.display_name,
                    &item.username,
                    &item.description,
                    &item.preferred_model,
                    &item.agent_id,
                ],
            ) {
                continue;
            }
            let row_key = format!("assistant:{}", item.bot_user_id);
            let is_expanded = self.expanded_row_key.as_deref() == Some(row_key.as_str());
            let fallback_bot_seed = format!("bot-{}", item.bot_user_id);
            let seed = if !item.agent_id.trim().is_empty() {
                item.agent_id.as_str()
            } else if !item.username.trim().is_empty() {
                item.username.as_str()
            } else {
                fallback_bot_seed.as_str()
            };
            let shape_opt = (!item.avatar_shape.trim().is_empty()).then_some(item.avatar_shape.as_str());
            let color_opt = (!item.avatar_color.trim().is_empty()).then_some(item.avatar_color.as_str());
            let icon_tile = div()
                .w(px(34.0))
                .h(px(34.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(crate::components::avatar::render_canonical_bot_avatar(
                    seed,
                    shape_opt,
                    color_opt,
                    34.0,
                    fabushi_ui_specs::contracts::avatar::AvatarMood::Idle,
                    None,
                    self.palette.mode.is_dark(),
                ))
                .into_any_element();
            let subtitle = if !item.description.trim().is_empty() {
                item.description.clone()
            } else {
                format!("@{}", item.username.trim_start_matches('@'))
            };
            let badge = (!item.username.trim().is_empty()).then(|| {
                (
                    format!("@{}", item.username.trim_start_matches('@')),
                    ob.text_muted(),
                )
            });

            let bot_uid = item.bot_user_id;
            let next_enabled = !item.enabled;
            let toggle = self.render_macos_toggle(
                format!("settings-assistant-toggle-{}", item.bot_user_id),
                item.enabled,
                move |this, cx| {
                    if let Some(a) = this
                        .snapshot
                        .assistants
                        .iter_mut()
                        .find(|a| a.bot_user_id == bot_uid)
                    {
                        a.enabled = next_enabled;
                    }
                    cx.emit(SettingsPluginsEvent::ToggleAssistantEnabled {
                        bot_user_id: bot_uid,
                        enabled: next_enabled,
                    });
                },
                cx,
            );

            let detail = is_expanded.then(|| {
                let mut chips = Vec::new();
                if !item.username.trim().is_empty() {
                    chips.push(self.render_meta_chip(
                        format!("@{}", item.username.trim_start_matches('@')),
                        Some(ob.accent_text()),
                    ));
                }
                if !item.preferred_model.trim().is_empty() {
                    chips.push(self.render_meta_chip(item.preferred_model.clone(), None));
                }
                if !item.agent_id.trim().is_empty() {
                    chips.push(self.render_meta_chip(format!("Agent: {}", item.agent_id), None));
                }
                let skills_label = if lang.starts_with("zh") {
                    format!("{} 个技能", item.skills_count)
                } else {
                    format!("{} skills", item.skills_count)
                };
                chips.push(self.render_meta_chip(skills_label, None));

                let mut actions: Vec<AnyElement> = Vec::new();
                {
                    let uid = item.bot_user_id;
                    let uname = item.username.clone();
                    let cid = item.companion_chat_id;
                    actions.push(self.render_detail_action_btn(
                        format!("assistant-open-chat-{}", item.bot_user_id),
                        Some(IconName::FolderChat),
                        tr_str(lang, "打开对话", "Open Chat").to_string(),
                        DetailButtonTone::Primary,
                        move |_this, cx| {
                            cx.emit(SettingsPluginsEvent::OpenAssistantChat {
                                bot_user_id: uid,
                                username: uname.clone(),
                                chat_id: cid,
                            });
                        },
                        cx,
                    ));
                }
                {
                    let uid = item.bot_user_id;
                    let uname = item.username.clone();
                    actions.push(self.render_detail_action_btn(
                        format!("assistant-open-profile-{}", item.bot_user_id),
                        Some(IconName::ContactsUsers),
                        tr_str(lang, "查看资料", "View Profile").to_string(),
                        DetailButtonTone::Neutral,
                        move |_this, cx| {
                            cx.emit(SettingsPluginsEvent::OpenAssistantProfile {
                                bot_user_id: uid,
                                username: uname.clone(),
                            });
                        },
                        cx,
                    ));
                }
                if item.has_main_app {
                    let uname = item.username.trim_start_matches('@').to_string();
                    actions.push(self.render_detail_action_btn(
                        format!("assistant-open-app-{}", item.bot_user_id),
                        Some(IconName::HubAppStore),
                        tr_str(lang, "打开伴生小程序", "Open Companion Mini-App").to_string(),
                        DetailButtonTone::Neutral,
                        move |_this, cx| {
                            cx.emit(SettingsPluginsEvent::OpenApp {
                                id: format!("bot:{uname}"),
                                bot_username: uname.clone(),
                                short_name: String::new(),
                                web_url: String::new(),
                                is_hosted_fapp: false,
                                new_tab: false,
                            });
                        },
                        cx,
                    ));
                }

                self.render_detail_drawer(chips, actions)
            });

            rows.push(self.render_list_row_shell(
                row_key,
                icon_tile,
                if item.display_name.trim().is_empty() {
                    item.username.clone()
                } else {
                    item.display_name.clone()
                },
                badge,
                subtitle,
                toggle,
                detail,
                cx,
            ));
        }
        rows
    }

    fn render_mcp_list(&self, needle: &str, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let lang = self.lang_id.as_str();
        let ob = self.palette.openbot_palette();
        let mut rows = Vec::new();
        for item in &self.snapshot.mcp_servers {
            if !Self::matches_query(
                needle,
                &[
                    &item.name,
                    &item.subtitle,
                    &item.transport,
                    &item.endpoint,
                    &item.id,
                ],
            ) {
                continue;
            }
            let row_key = format!("mcp:{}", item.id);
            let is_expanded = self.expanded_row_key.as_deref() == Some(row_key.as_str());
            let tint = stable_accent_for_key(&item.id);
            let icon_tile = self.render_icon_tile(IconName::TerminalMcp, tint, None);
            let subtitle = if !item.subtitle.trim().is_empty() {
                item.subtitle.clone()
            } else {
                item.endpoint.clone()
            };
            let status_badge = if item.connected {
                let txt = if lang.starts_with("zh") {
                    format!("已连接 · {} 工具", item.tool_count)
                } else {
                    format!("Connected · {} tools", item.tool_count)
                };
                Some((txt, ob.success()))
            } else if !item.transport.trim().is_empty() {
                Some((item.transport.to_uppercase(), ob.text_muted()))
            } else {
                None
            };

            let sid_toggle = item.id.clone();
            let next_enabled = !item.enabled;
            let toggle = self.render_macos_toggle(
                format!("settings-mcp-toggle-{}", item.id),
                item.enabled,
                move |this, cx| {
                    if let Some(m) = this
                        .snapshot
                        .mcp_servers
                        .iter_mut()
                        .find(|m| m.id == sid_toggle)
                    {
                        m.enabled = next_enabled;
                    }
                    cx.emit(SettingsPluginsEvent::ToggleMcpServerEnabled {
                        server_id: sid_toggle.clone(),
                        enabled: next_enabled,
                    });
                },
                cx,
            );

            let detail = is_expanded.then(|| {
                let mut chips = Vec::new();
                if !item.transport.trim().is_empty() {
                    chips.push(self.render_meta_chip(item.transport.to_uppercase(), None));
                }
                chips.push(self.render_meta_chip(
                    if item.connected {
                        tr_str(lang, "在线", "Connected").to_string()
                    } else {
                        tr_str(lang, "未连接", "Disconnected").to_string()
                    },
                    Some(if item.connected {
                        ob.success()
                    } else {
                        ob.text_muted()
                    }),
                ));
                let tools_label = if lang.starts_with("zh") {
                    format!("{} 个工具", item.tool_count)
                } else {
                    format!("{} tools", item.tool_count)
                };
                chips.push(self.render_meta_chip(tools_label, None));
                if !item.endpoint.trim().is_empty() {
                    chips.push(self.render_meta_chip(truncate_label(&item.endpoint, 56), None));
                }

                let mut actions: Vec<AnyElement> = Vec::new();
                {
                    let sid = item.id.clone();
                    actions.push(self.render_detail_action_btn(
                        format!("mcp-probe-{}", item.id),
                        Some(IconName::MarketplacePlug),
                        tr_str(lang, "测试连接", "Test Connection").to_string(),
                        DetailButtonTone::Primary,
                        move |_this, cx| {
                            cx.emit(SettingsPluginsEvent::ProbeMcpServer {
                                server_id: sid.clone(),
                            });
                        },
                        cx,
                    ));
                }
                {
                    let sid = item.id.clone();
                    actions.push(self.render_detail_action_btn(
                        format!("mcp-edit-{}", item.id),
                        Some(IconName::Edit),
                        tr_str(lang, "编辑", "Edit").to_string(),
                        DetailButtonTone::Neutral,
                        move |_this, cx| {
                            cx.emit(SettingsPluginsEvent::EditMcpServer {
                                server_id: sid.clone(),
                            });
                        },
                        cx,
                    ));
                }
                if item.removable {
                    let sid = item.id.clone();
                    actions.push(self.render_detail_action_btn(
                        format!("mcp-remove-{}", item.id),
                        Some(IconName::DeleteTrash),
                        tr_str(lang, "删除", "Delete").to_string(),
                        DetailButtonTone::Danger,
                        move |_this, cx| {
                            cx.emit(SettingsPluginsEvent::RemoveMcpServer {
                                server_id: sid.clone(),
                            });
                        },
                        cx,
                    ));
                }

                self.render_detail_drawer(chips, actions)
            });

            rows.push(self.render_list_row_shell(
                row_key,
                icon_tile,
                item.name.clone(),
                status_badge,
                subtitle,
                toggle,
                detail,
                cx,
            ));
        }
        rows
    }

    fn render_skills_list(&self, needle: &str, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let lang = self.lang_id.as_str();
        let ob = self.palette.openbot_palette();
        let mut rows = Vec::new();
        for item in &self.snapshot.skills {
            if !Self::matches_query(needle, &[&item.name, &item.description, &item.category]) {
                continue;
            }
            let row_key = format!("skill:{}:{}", item.is_system, item.name);
            let is_expanded = self.expanded_row_key.as_deref() == Some(row_key.as_str());
            let tint = stable_accent_for_key(&item.name);
            let icon_tile = self.render_icon_tile(IconName::HubSparkles, tint, None);
            let badge = if !item.approved {
                Some((
                    tr_str(lang, "待批准", "Pending").to_string(),
                    ob.warning(),
                ))
            } else if item.is_system {
                Some((
                    tr_str(lang, "系统", "System").to_string(),
                    ob.text_muted(),
                ))
            } else {
                Some((
                    tr_str(lang, "个人", "Personal").to_string(),
                    ob.accent_text(),
                ))
            };

            let sname_toggle = item.name.clone();
            let is_sys = item.is_system;
            let next_enabled = !item.enabled;
            let toggle = self.render_macos_toggle(
                format!("settings-skill-toggle-{}-{}", item.is_system, item.name),
                item.enabled,
                move |this, cx| {
                    if let Some(sk) = this
                        .snapshot
                        .skills
                        .iter_mut()
                        .find(|sk| sk.name == sname_toggle && sk.is_system == is_sys)
                    {
                        sk.enabled = next_enabled;
                    }
                    cx.emit(SettingsPluginsEvent::ToggleSkillEnabled {
                        name: sname_toggle.clone(),
                        enabled: next_enabled,
                        is_system: is_sys,
                    });
                },
                cx,
            );

            let detail = is_expanded.then(|| {
                let mut chips = Vec::new();
                if !item.category.trim().is_empty() {
                    chips.push(self.render_meta_chip(item.category.clone(), None));
                }
                chips.push(self.render_meta_chip(
                    if item.is_system {
                        tr_str(lang, "系统内置技能", "System Skill").to_string()
                    } else {
                        tr_str(lang, "个人技能", "Personal Skill").to_string()
                    },
                    None,
                ));
                chips.push(self.render_meta_chip(
                    if item.approved {
                        tr_str(lang, "已批准", "Approved").to_string()
                    } else {
                        tr_str(lang, "待批准", "Pending Approval").to_string()
                    },
                    Some(if item.approved {
                        ob.success()
                    } else {
                        ob.warning()
                    }),
                ));

                let mut actions: Vec<AnyElement> = Vec::new();
                if !item.approved {
                    let sname = item.name.clone();
                    actions.push(self.render_detail_action_btn(
                        format!("skill-approve-{}", item.name),
                        Some(IconName::SelectCheck),
                        tr_str(lang, "批准技能", "Approve").to_string(),
                        DetailButtonTone::Primary,
                        move |_this, cx| {
                            cx.emit(SettingsPluginsEvent::ApproveSkill {
                                name: sname.clone(),
                            });
                        },
                        cx,
                    ));
                }
                if !item.is_system {
                    let sname = item.name.clone();
                    actions.push(self.render_detail_action_btn(
                        format!("skill-delete-{}", item.name),
                        Some(IconName::DeleteTrash),
                        tr_str(lang, "删除", "Delete").to_string(),
                        DetailButtonTone::Danger,
                        move |_this, cx| {
                            cx.emit(SettingsPluginsEvent::DeleteSkill {
                                name: sname.clone(),
                            });
                        },
                        cx,
                    ));
                }

                self.render_detail_drawer(chips, actions)
            });

            rows.push(self.render_list_row_shell(
                row_key,
                icon_tile,
                item.name.clone(),
                badge,
                item.description.clone(),
                toggle,
                detail,
                cx,
            ));
        }
        rows
    }

    fn render_detail_drawer(
        &self,
        chips: Vec<AnyElement>,
        actions: Vec<AnyElement>,
    ) -> AnyElement {
        let ob = self.palette.openbot_palette();
        let lang = self.lang_id.as_str();
        div()
            .mt(px(10.0))
            .ml(px(52.0))
            .p(px(12.0))
            .rounded(px(10.0))
            .bg(ob.bg_surface())
            .border_1()
            .border_color(ob.border_hairline())
            .flex()
            .flex_col()
            .gap(px(10.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .when(!chips.is_empty(), |col| {
                col.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .children(chips),
                )
            })
            .child(if actions.is_empty() {
                div()
                    .text_size(px(12.0))
                    .text_color(ob.text_muted())
                    .child(tr_str(
                        lang,
                        "可使用右侧开关随时启用或停用此项。",
                        "Use the toggle on the right to enable or disable this item.",
                    ))
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .children(actions)
                    .into_any_element()
            })
            .into_any_element()
    }

    fn render_empty_state(&self, has_query: bool, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = self.lang_id.as_str();
        let active_tab = self.active_tab;

        let (icon, title, desc) = if has_query {
            (
                IconName::Search,
                tr_str(lang, "没有找到匹配项", "No matching items"),
                tr_str(
                    lang,
                    "请尝试更换关键词，或清除搜索条件查看全部项目。",
                    "Try a different keyword or clear the search filter to view all items.",
                ),
            )
        } else {
            match active_tab {
                SettingsPluginsTab::Plugins => (
                    IconName::MarketplacePlug,
                    tr_str(lang, "尚未安装插件", "No plugins installed yet"),
                    tr_str(
                        lang,
                        "浏览目录发现官方与社区插件，或点击右上角「添加」导入本地 .zip 压缩包。",
                        "Browse the directory to install plugins, or click Add to import a local .zip archive.",
                    ),
                ),
                SettingsPluginsTab::Apps => (
                    IconName::HubAppStore,
                    tr_str(lang, "尚未安装应用", "No apps installed yet"),
                    tr_str(
                        lang,
                        "前往目录发现小程序与网页应用，安装后可在此统一管理。",
                        "Browse the directory to discover Mini-Apps and web apps and manage them here.",
                    ),
                ),
                SettingsPluginsTab::Assistants => (
                    IconName::BotRobot,
                    tr_str(lang, "暂无已配置的助手", "No assistants configured yet"),
                    tr_str(
                        lang,
                        "在目录中添加推荐助手，或点击右上角「添加」创建新的专属助手。",
                        "Add curated assistants from the directory or click Add to create a new assistant.",
                    ),
                ),
                SettingsPluginsTab::Mcp => (
                    IconName::TerminalMcp,
                    tr_str(lang, "暂无 MCP 服务器", "No MCP servers configured"),
                    tr_str(
                        lang,
                        "连接自定义 MCP 服务器或从目录安装支持 MCP 的插件，扩展工具能力。",
                        "Add a custom MCP server or install an MCP-enabled plugin from the directory.",
                    ),
                ),
                SettingsPluginsTab::Skills => (
                    IconName::HubSparkles,
                    tr_str(lang, "暂无可用技能", "No skills available yet"),
                    tr_str(
                        lang,
                        "前往目录浏览个人与系统技能，一键启用到你的助手与工作区。",
                        "Browse personal and system skills in the directory to enable them in your workspace.",
                    ),
                ),
            }
        };

        div()
            .w_full()
            .py(px(44.0))
            .px(px(20.0))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.0))
            .child(
                div()
                    .w(px(44.0))
                    .h(px(44.0))
                    .rounded(px(12.0))
                    .bg(ob.bg_surface())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(tg_icon_rgba(icon, 20.0, ob.text_muted())),
            )
            .child(
                div()
                    .text_size(px(pal.scaled_px(14.5)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.text_primary())
                    .child(title),
            )
            .child(
                div()
                    .max_w(px(380.0))
                    .text_size(px(pal.scaled_px(12.5)))
                    .text_color(ob.text_muted())
                    .child(desc),
            )
            .child(if has_query {
                div()
                    .id("settings-plugins-empty-clear-search")
                    .cursor_pointer()
                    .mt(px(4.0))
                    .h(px(32.0))
                    .px(px(16.0))
                    .rounded_full()
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_strong_hairline())
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(pal.scaled_px(12.5)))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ob.text_primary())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.clear_search();
                            cx.notify();
                        }),
                    )
                    .child(tr_str(lang, "清除搜索", "Clear search"))
                    .into_any_element()
            } else {
                div()
                    .id("settings-plugins-empty-browse-cta")
                    .cursor_pointer()
                    .mt(px(4.0))
                    .h(px(32.0))
                    .px(px(18.0))
                    .rounded_full()
                    .bg(ob.surface_light())
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(pal.scaled_px(12.5)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.text_on_light())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |_this, _, _, cx| {
                            cx.stop_propagation();
                            cx.emit(SettingsPluginsEvent::BrowseDirectory { tab: active_tab });
                        }),
                    )
                    .child(tr_str(lang, "浏览目录", "Browse directory"))
                    .into_any_element()
            })
            .into_any_element()
    }
}

#[derive(Clone, Copy)]
enum DetailButtonTone {
    Primary,
    Neutral,
    Danger,
}

fn stable_accent_for_key(key: &str) -> u32 {
    const PALETTE: [u32; 8] = [
        0x3B82F6, // blue
        0x8B5CF6, // violet
        0x10B981, // emerald
        0xF59E0B, // amber
        0xEC4899, // pink
        0x06B6D4, // cyan
        0x6366F1, // indigo
        0x14B8A6, // teal
    ];
    let mut hash: u32 = 2166136261;
    for b in key.as_bytes() {
        hash ^= u32::from(*b);
        hash = hash.wrapping_mul(16777619);
    }
    PALETTE[(hash as usize) % PALETTE.len()]
}

fn truncate_label(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

impl Render for SettingsPluginsSections {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let needle = self.search_query.trim().to_lowercase();
        let has_query = !needle.is_empty();
        let rows = match self.active_tab {
            SettingsPluginsTab::Plugins => self.render_plugins_list(&needle, cx),
            SettingsPluginsTab::Apps => self.render_apps_list(&needle, cx),
            SettingsPluginsTab::Assistants => self.render_assistants_list(&needle, cx),
            SettingsPluginsTab::Mcp => self.render_mcp_list(&needle, cx),
            SettingsPluginsTab::Skills => self.render_skills_list(&needle, cx),
        };
        let add_menu_open = self.add_menu_open;

        div()
            .id("settings-plugins-root")
            .relative()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(18.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    let mut changed = false;
                    if this.add_menu_open {
                        this.add_menu_open = false;
                        changed = true;
                    }
                    if this.search_focused {
                        this.blur_search();
                        changed = true;
                    }
                    if changed {
                        cx.notify();
                    }
                }),
            )
            .child(self.render_header(cx))
            .child(self.render_tabs_and_search(cx))
            .child(if rows.is_empty() {
                self.render_empty_state(has_query, cx)
            } else {
                div()
                    .w_full()
                    .pt(px(4.0))
                    .flex()
                    .flex_col()
                    .children(rows)
                    .into_any_element()
            })
            .when(add_menu_open, |root| root.child(self.render_add_dropdown(cx)))
    }
}
