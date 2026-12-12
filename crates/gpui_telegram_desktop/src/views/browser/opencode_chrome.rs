//! OpenCode 1:1 Browser Chrome Panels, Popovers, Stacked Bars, Modals, Home Page,
//! Plain-Language Load Failure Page, and Right-Click Context Menu for [`BrowserWorkspace`].
//!
//! Mirrors upstream `anomalyco/opencode-rune`:
//! - `plugins/browser/panel.luau` (44px toolbar, left-elided punycode URL, inline zoom badge, new tab home, omnibox)
//! - `plugins/browser/site.luau` (261px two-view Site information popover)
//! - `plugins/browser/options.luau` (220px `...` options menu + nested "More tools" submenu)
//! - `plugins/browser/find.luau` (36px Find in page bar)
//! - `plugins/browser/device.luau` (36px Device emulation toolbar + Quick/More/Scale popovers)
//! - `plugins/browser/failure.luau` (Plain-language load failure page + notice bars)
//! - `plugins/browser/refusal.luau` (Refusal bar with 500 ms input guard)
//! - `apps/desktop/src/surfaces/browser/prompts/view.rs` (Popup bar, Permission bar, JS Dialog & HTTP Auth modals)
//! - `apps/desktop/src/surfaces/browser/context_menu.rs` (Right-click page context menu)

use bot_browser::engine::prompts::QueuedPermission;
use bot_browser::engine::{
    bare_url, elide_host_left, highlight_matches, host_display, host_of, refusal_message,
    valid_device_dimension, CefTabState, ContextMenuCommand, Device, DialogKind, DownloadState,
    EngineStatus, FindState, HistoryVisit, LoadFailureInfo, LoadFailureKind, PageContextMenu,
    PermissionDecision, PermissionKind, Profile, SiteConnectionKind, SiteInfoEvent,
    SiteInfoStatus, SiteSetting, DEVICE_SCALE_OPTIONS, MORE_DEVICE_PRESETS, QUICK_DEVICE_PRESETS,
};
use bot_browser::BrowserControlMode;
use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::theme::openbot_palette::OpenBotPalette;
use crate::views::app_shell::provider_reauth::open_external_url_in_system_browser;
use crate::views::app_shell::shell_stage_actions::open_path_with_os;
use crate::views::browser::engine_surface::{
    format_download_bytes, format_download_dir_display, format_download_error_text,
};
use crate::views::browser::openbot_browser_chrome::{
    browser_profile_hue_color, openbot_browser_icon, render_browser_owner_avatar,
    OpenBotBrowserIcon,
};
use crate::views::browser::openbot_session::{
    browser_completion, browser_display_url, browser_shortcut_glyph, BrowserShortcutName,
    BrowserShortcutPlatform, BrowserSuggestionKind, BROWSER_ADDRESS_ROW_HEIGHT_PX,
    BROWSER_FULL_TOP_HEIGHT_PX, BROWSER_MAX_TABS,
};
use crate::views::browser::recorder_panel::BrowserLogLevel;
use crate::views::browser::workspace::{
    ActiveBrowserInput, BrowserInspectorTab, BrowserWorkspace,
};
use crate::views::browser::{BrowserEngineKind, BrowserWorkspaceEvent};

/// Persistent UI overlay state for OpenCode browser panels & popovers.
#[derive(Debug, Clone, Default)]
pub struct OpenCodeBrowserUiState {
    pub site_popover_open: bool,
    pub downloads_popover_open: bool,
    pub bookmarks_popover_open: bool,
    pub saved_logins_popover_open: bool,
    pub save_login_username_draft: String,
    pub save_login_password_draft: String,
    pub options_more_tools_open: bool,
    pub device_toolbar_open: bool,
    pub device_preset_menu_open: bool,
    pub device_more_menu_open: bool,
    pub device_scale_menu_open: bool,
    pub device_width_draft: String,
    pub device_height_draft: String,
    pub find_bar_open: bool,
    pub find_query_draft: String,
    pub dialog_prompt_draft: String,
    pub dialog_stop_checked: bool,
    pub dialog_last_id: Option<u64>,
    pub auth_username_draft: String,
    pub auth_password_draft: String,
    pub auth_last_id: Option<u64>,
    pub dismissed_download_error_id: Option<String>,
    pub command_failure_notice: Option<String>,
}

impl OpenCodeBrowserUiState {
    pub fn has_open_popover(&self) -> bool {
        self.site_popover_open
            || self.downloads_popover_open
            || self.bookmarks_popover_open
            || self.saved_logins_popover_open
            || self.options_more_tools_open
            || self.device_preset_menu_open
            || self.device_more_menu_open
            || self.device_scale_menu_open
    }

    pub fn close_popovers(&mut self) -> bool {
        let had = self.has_open_popover();
        self.site_popover_open = false;
        self.downloads_popover_open = false;
        self.bookmarks_popover_open = false;
        self.saved_logins_popover_open = false;
        self.save_login_password_draft.clear();
        self.options_more_tools_open = false;
        self.device_preset_menu_open = false;
        self.device_more_menu_open = false;
        self.device_scale_menu_open = false;
        had
    }
}

fn soft_rgba(color: Rgba, alpha: f32) -> Rgba {
    Rgba {
        r: color.r,
        g: color.g,
        b: color.b,
        a: alpha,
    }
}

fn transparent() -> Rgba {
    Rgba {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    }
}

fn oc_menu_row(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    shortcut: Option<&'static str>,
    enabled: bool,
    checked: bool,
    trailing_chevron: bool,
    ob: &OpenBotPalette,
    on_click: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let fg = if enabled {
        ob.text_primary()
    } else {
        ob.text_dim()
    };
    let hover_bg = if enabled { ob.hover() } else { transparent() };
    let mut row = div()
        .id(id)
        .w_full()
        .h(px(28.0))
        .pl(px(10.0))
        .pr(px(8.0))
        .rounded(px(4.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .text_size(px(12.5))
        .text_color(fg)
        .hover(move |s| s.bg(hover_bg))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .child(label.into()),
        );

    if checked {
        row = row.child(openbot_browser_icon(
            OpenBotBrowserIcon::Check,
            13.0,
            ob.accent_text(),
        ));
    } else if trailing_chevron {
        row = row.child(openbot_browser_icon(
            OpenBotBrowserIcon::ChevronRight,
            13.0,
            ob.text_secondary(),
        ));
    } else if let Some(sc) = shortcut {
        row = row.child(
            div()
                .flex_shrink_0()
                .text_size(px(11.0))
                .text_color(ob.text_muted())
                .child(sc),
        );
    }

    if enabled {
        row = row
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, on_click);
    }
    row
}

fn oc_divider(ob: &OpenBotPalette) -> Div {
    div()
        .w_full()
        .h(px(1.0))
        .my(px(2.0))
        .bg(ob.border_hairline())
}

fn permission_label_zh_en(kinds: &[PermissionKind], is_zh: bool) -> String {
    let labels: Vec<&'static str> = kinds
        .iter()
        .map(|k| match (k, is_zh) {
            (PermissionKind::Camera, true) => "摄像头",
            (PermissionKind::Camera, false) => "camera",
            (PermissionKind::Microphone, true) => "麦克风",
            (PermissionKind::Microphone, false) => "microphone",
            (PermissionKind::Location, true) => "位置信息",
            (PermissionKind::Location, false) => "location",
            (PermissionKind::Notifications, true) => "通知",
            (PermissionKind::Notifications, false) => "notifications",
            (PermissionKind::ClipboardRead, true) => "读取剪贴板",
            (PermissionKind::ClipboardRead, false) => "read your clipboard",
        })
        .collect();
    if labels.is_empty() {
        return if is_zh {
            "设备权限".to_string()
        } else {
            "device permissions".to_string()
        };
    }
    if is_zh {
        labels.join("、")
    } else {
        labels.join(" and ")
    }
}

fn device_preset_label(preset: Option<&str>, is_zh: bool) -> String {
    match preset {
        None => {
            if is_zh {
                "自适应".to_string()
            } else {
                "Responsive".to_string()
            }
        }
        Some(id) => {
            for p in QUICK_DEVICE_PRESETS.iter().chain(MORE_DEVICE_PRESETS.iter()) {
                if p.id == id {
                    return p.label.to_string();
                }
            }
            if is_zh {
                "自定义".to_string()
            } else {
                "Custom".to_string()
            }
        }
    }
}

impl BrowserWorkspace {
    /// Renders the 1:1 OpenCode 44px Browser Toolbar (`panel.luau::bar` & `field`):
    /// Back, Forward, Reload/Stop (Shift+Click = Hard Reload), 28px Rounded Address Bar with
    /// Site Info trigger + RFC 3492 left-elided punycode display + inline Zoom `%` reset pill,
    /// Inspect / Select Element trigger, and `...` Options menu trigger.
    pub(crate) fn render_opencode_address_row(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let addr_active = self.active_input == ActiveBrowserInput::AddressBar;
        let active_tab = self.session.active_tab();
        let cef_tab = self.active_cef_tab_state();

        let can_back = cef_tab.as_ref().map(|t| t.can_go_back).unwrap_or(false)
            || self.can_go_back
            || active_tab.is_some_and(|t| t.can_go_back);
        let can_fwd = cef_tab.as_ref().map(|t| t.can_go_forward).unwrap_or(false)
            || self.can_go_forward
            || active_tab.is_some_and(|t| t.can_go_forward);
        let is_loading = cef_tab.as_ref().map(|t| t.loading).unwrap_or(false)
            || self.is_loading
            || active_tab.is_some_and(|t| t.loading);

        let effective_url = cef_tab
            .as_ref()
            .filter(|t| !t.url.is_empty())
            .map(|t| t.url.clone())
            .filter(|u| !u.eq_ignore_ascii_case("about:blank"))
            .unwrap_or_else(|| {
                if !self.current_url.is_empty() && !self.current_url.eq_ignore_ascii_case("about:blank") {
                    self.current_url.clone()
                } else {
                    self.url_input.clone()
                }
            });
        let has_page = !effective_url.is_empty() && !effective_url.eq_ignore_ascii_case("about:blank");
        let zoom = self.active_zoom_level();
        let zoomed = has_page && (zoom - 1.0).abs() > 0.001;
        let inspecting = cef_tab.as_ref().is_some_and(|t| t.inspecting) || self.design_mode.enabled;
        let has_load_error = cef_tab.as_ref().is_some_and(|t| t.load_error.is_some());
        let inspectable = has_page && !has_load_error;
        let device_active = cef_tab.as_ref().is_some_and(|t| t.device.is_some());

        let is_recording = self.recorder.is_dom_recording
            || self.teach.is_recording()
            || active_tab.is_some_and(|t| t.recording);
        let is_acting = matches!(
            self.control_mode(),
            BrowserControlMode::AiControlling { .. }
        );
        let log_error_count = self
            .recorder
            .event_logs
            .iter()
            .filter(|l| l.level == BrowserLogLevel::Error)
            .count();
        let tab_diag_count = active_tab.map(|t| t.diagnostic_error_count).unwrap_or(0);
        let total_diag_errors = tab_diag_count.max(log_error_count);

        let nav_btn = |id: &'static str, icon: OpenBotBrowserIcon, enabled: bool, active: bool, accent: bool| {
            let fg = if !enabled {
                ob.text_dim()
            } else if accent {
                ob.accent_text()
            } else {
                ob.text_secondary()
            };
            div()
                .id(id)
                .w(px(28.0))
                .h(px(28.0))
                .rounded(px(6.0))
                .flex_shrink_0()
                .bg(if active { ob.bg_control_active() } else { transparent() })
                .flex()
                .items_center()
                .justify_center()
                .when(enabled, |el| el.cursor_pointer().hover(|s| s.bg(ob.hover())))
                .child(openbot_browser_icon(icon, 15.0, fg))
        };

        let back_btn = nav_btn(
            "browser-nav-back-btn",
            OpenBotBrowserIcon::ArrowLeft,
            can_back,
            false,
            false,
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.go_back(cx);
                cx.stop_propagation();
            }),
        );

        let fwd_btn = nav_btn(
            "browser-nav-forward-btn",
            OpenBotBrowserIcon::ArrowRight,
            can_fwd,
            false,
            false,
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.go_forward(cx);
                cx.stop_propagation();
            }),
        );

        let reload_btn = nav_btn(
            "browser-nav-reload-btn",
            if is_loading {
                OpenBotBrowserIcon::StopX
            } else {
                OpenBotBrowserIcon::Reload
            },
            has_page || is_loading,
            false,
            false,
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                if this.is_loading || this.active_cef_tab_state().is_some_and(|t| t.loading) {
                    this.stop_loading(cx);
                } else if ev.modifiers.shift {
                    this.hard_reload(cx);
                } else {
                    this.reload(cx);
                }
                cx.stop_propagation();
            }),
        );

        // Leading icon inside the 28px address field: Site info sliders button at rest when URL exists,
        // or Globe / Search icon while editing (matching `panel.luau:212-240`).
        let show_site_btn = has_page && !addr_active;
        let leading_el: AnyElement = if show_site_btn {
            let site_open = self.opencode_ui.site_popover_open;
            let conn = SiteConnectionKind::classify(&effective_url);
            let icon_kind = match conn {
                Some(SiteConnectionKind::File | SiteConnectionKind::Workspace) => {
                    OpenBotBrowserIcon::Folder
                }
                Some(SiteConnectionKind::Insecure) => OpenBotBrowserIcon::ShieldAlert,
                _ => OpenBotBrowserIcon::SlidersHorizontal,
            };
            let icon_color = if conn == Some(SiteConnectionKind::Insecure) {
                ob.warning()
            } else if site_open {
                ob.text_primary()
            } else {
                ob.text_secondary()
            };
            div()
                .id("browser-site-info-btn")
                .w(px(20.0))
                .h(px(20.0))
                .rounded(px(4.0))
                .flex_shrink_0()
                .cursor_default()
                .bg(if site_open { ob.bg_control_active() } else { transparent() })
                .hover(|s| s.bg(ob.hover()))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.toggle_site_info_popover(cx);
                        cx.stop_propagation();
                    }),
                )
                .child(openbot_browser_icon(icon_kind, 14.0, icon_color))
                .into_any_element()
        } else if is_acting {
            render_browser_owner_avatar(Some(&self.dock.active_agent), true, 16.0, ob)
        } else {
            let icon_kind = if addr_active && !self.url_input.is_empty() && !self.url_input.contains('.') {
                OpenBotBrowserIcon::Search
            } else {
                OpenBotBrowserIcon::Globe2
            };
            openbot_browser_icon(icon_kind, 15.0, ob.text_secondary())
        };

        let completion_suffix = if addr_active {
            browser_completion(&self.url_input, &self.session.history).and_then(|entry| {
                let shown = browser_display_url(&entry.url);
                let typed_len = self.url_input.len();
                if shown.len() > typed_len
                    && shown
                        .to_ascii_lowercase()
                        .starts_with(&self.url_input.to_ascii_lowercase())
                {
                    Some(shown[typed_len..].to_string())
                } else {
                    None
                }
            })
        } else {
            None
        };

        let placeholder = if is_zh {
            "搜索或输入网址"
        } else {
            "Search or enter address"
        };

        // At rest: OpenCode left-elided RFC 3492 punycode authority display (`host_display` + `elide_host_left`).
        let capsule_content: AnyElement = if addr_active {
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .overflow_hidden()
                .child(crate::components::ui::render_unified_single_line_input(
                    &self.url_input,
                    None,
                    placeholder,
                    true,
                    false,
                    false,
                    13.0,
                    crate::components::ui::ImeAnchorKey::BrowserInput,
                    &self.palette,
                ))
                .when_some(completion_suffix, |row, suffix| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(13.0))
                            .text_color(ob.text_muted())
                            .truncate()
                            .child(suffix),
                    )
                })
                .into_any_element()
        } else if !has_page {
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(13.0))
                .text_color(ob.text_muted())
                .child(placeholder)
                .into_any_element()
        } else if let Some(hd) = host_display(&effective_url) {
            let shown_host = elide_host_left(&hd.host, 46);
            let elided = shown_host != hd.host;
            div()
                .id("browser-address-url")
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .overflow_hidden()
                .text_size(px(13.0))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(ob.text_muted())
                        .child(hd.scheme),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(ob.text_primary())
                        .child(shown_host),
                )
                .when(!elided && !hd.rest.is_empty(), |row| {
                    row.child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_color(ob.text_muted())
                            .child(hd.rest),
                    )
                })
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(13.0))
                .text_color(ob.text_primary())
                .child(effective_url.clone())
                .into_any_element()
        };

        // OpenCode inline Zoom `%` reset pill inside the address bar (`panel.luau:261-282`).
        let zoom_badge = zoomed.then(|| {
            let pct = format!("{}%", (zoom * 100.0).round() as i32);
            div()
                .id("browser-address-zoom")
                .h(px(18.0))
                .px(px(5.0))
                .rounded(px(3.0))
                .flex_shrink_0()
                .bg(ob.bg_control_hover())
                .border_1()
                .border_color(ob.border_strong_hairline())
                .hover(|s| s.bg(ob.hover()))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.zoom_reset(cx);
                        cx.stop_propagation();
                    }),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_secondary())
                        .child(pct),
                )
        });

        let is_bookmarked = show_site_btn && self.is_current_page_bookmarked();
        let bookmark_btn = show_site_btn.then(|| {
            div()
                .id("browser-address-bookmark-btn")
                .w(px(22.0))
                .h(px(22.0))
                .rounded_full()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .hover(|s| s.bg(ob.bg_control_hover()))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.toggle_current_page_bookmark(cx);
                        cx.stop_propagation();
                    }),
                )
                .child(openbot_browser_icon(
                    if is_bookmarked {
                        OpenBotBrowserIcon::StarFilled
                    } else {
                        OpenBotBrowserIcon::Star
                    },
                    13.0,
                    if is_bookmarked {
                        ob.accent()
                    } else {
                        ob.text_muted()
                    },
                ))
        });

        let saved_logins_btn = show_site_btn.then(|| {
            let open = self.opencode_ui.saved_logins_popover_open;
            let has_saved = !self.saved_logins_cache.is_empty();
            div()
                .id("browser-address-logins-btn")
                .w(px(22.0))
                .h(px(22.0))
                .rounded_full()
                .flex_shrink_0()
                .bg(if open {
                    ob.bg_control_active()
                } else {
                    transparent()
                })
                .flex()
                .items_center()
                .justify_center()
                .hover(|s| s.bg(ob.bg_control_hover()))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        let next = !this.opencode_ui.saved_logins_popover_open;
                        this.close_all_browser_popovers();
                        this.opencode_ui.saved_logins_popover_open = next;
                        if next {
                            this.refresh_saved_logins_for_current_origin(cx);
                        }
                        cx.notify();
                        cx.stop_propagation();
                    }),
                )
                .child(openbot_browser_icon(
                    OpenBotBrowserIcon::KeyRound,
                    13.0,
                    if open || has_saved {
                        ob.accent()
                    } else {
                        ob.text_muted()
                    },
                ))
        });

        let capsule = div()
            .id("browser-address-bar-input")
            .w_full()
            .max_w(px(640.0))
            .min_w(px(160.0))
            .h(px(30.0))
            .pl(px(if show_site_btn { 8.0 } else { 12.0 }))
            .pr(px(if show_site_btn { 6.0 } else { 12.0 }))
            .rounded_full()
            .bg(if addr_active {
                ob.bg_surface()
            } else {
                ob.bg_control()
            })
            .hover(|s| {
                if addr_active {
                    s
                } else {
                    s.bg(ob.bg_control_hover())
                }
            })
            .border_1()
            .border_color(if addr_active {
                ob.accent()
            } else {
                ob.border_hairline()
            })
            .cursor_text()
            .flex()
            .items_center()
            .gap(px(4.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.close_all_browser_popovers();
                    this.address_suggestions_open = true;
                    this.address_suggestion_active_idx = None;
                    this.set_active_input(ActiveBrowserInput::AddressBar, Some(window), cx);
                    cx.stop_propagation();
                }),
            )
            .child(leading_el)
            .child(capsule_content)
            .when_some(zoom_badge, |row, pill| row.child(pill))
            .when_some(saved_logins_btn, |row, btn| row.child(btn))
            .when_some(bookmark_btn, |row, btn| row.child(btn));

        let show_profile_pill = self.active_profile_id != "default"
            || active_tab.is_some_and(|t| t.proxy_name.is_some());
        let profile_label = if let Some(proxy) = active_tab.and_then(|t| t.proxy_name.as_deref()) {
            format!("{} · {proxy}", self.active_profile_id)
        } else {
            self.active_profile_id.clone()
        };
        let profile_dot_color = active_tab
            .and_then(|t| t.profile_hue)
            .map(|h| browser_profile_hue_color(h, ob))
            .unwrap_or_else(|| ob.accent());

        // OpenCode right-side controls: Inspect / Select Element + circular `...` Options trigger (`panel.luau:371-395`).
        let inspect_btn = nav_btn(
            "browser-inspect-btn",
            OpenBotBrowserIcon::SelectElement,
            inspectable || inspecting,
            inspecting,
            inspecting,
        )
        .rounded_full()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.toggle_opencode_inspect(cx);
                cx.stop_propagation();
            }),
        );

        let recent_dls = self.cef_host.recent_downloads();
        let has_pending_dl = recent_dls.iter().any(|d| d.state == DownloadState::Pending);
        let has_any_dl = !recent_dls.is_empty();
        let downloads_btn = div()
            .id("browser-downloads-btn")
            .relative()
            .w(px(28.0))
            .h(px(28.0))
            .rounded_full()
            .flex_shrink_0()
            .bg(if self.opencode_ui.downloads_popover_open {
                ob.bg_control_active()
            } else {
                ob.bg_control()
            })
            .border_1()
            .border_color(if has_pending_dl {
                ob.accent()
            } else {
                ob.border_hairline()
            })
            .cursor_pointer()
            .hover(|s| s.bg(ob.bg_control_hover()))
            .flex()
            .items_center()
            .justify_center()
            .child(openbot_browser_icon(
                OpenBotBrowserIcon::Download,
                13.5,
                if has_pending_dl {
                    ob.accent()
                } else {
                    ob.text_secondary()
                },
            ))
            .when(has_any_dl, |btn| {
                btn.child(
                    div()
                        .absolute()
                        .top(px(3.0))
                        .right(px(3.0))
                        .w(px(6.0))
                        .h(px(6.0))
                        .rounded_full()
                        .bg(if has_pending_dl {
                            ob.accent()
                        } else {
                            ob.success()
                        }),
                )
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    let next = !this.opencode_ui.downloads_popover_open;
                    this.close_all_browser_popovers();
                    this.opencode_ui.downloads_popover_open = next;
                    cx.notify();
                    cx.stop_propagation();
                }),
            );

        let options_btn = div()
            .id("browser-page-menu-btn")
            .w(px(28.0))
            .h(px(28.0))
            .rounded_full()
            .flex_shrink_0()
            .bg(if self.page_menu_open {
                ob.bg_control_active()
            } else {
                ob.bg_control()
            })
            .border_1()
            .border_color(ob.border_hairline())
            .cursor_pointer()
            .hover(|s| s.bg(ob.bg_control_hover()))
            .flex()
            .items_center()
            .justify_center()
            .child(openbot_browser_icon(
                OpenBotBrowserIcon::Ellipsis,
                14.0,
                ob.text_secondary(),
            ))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    let next = !this.page_menu_open;
                    this.close_all_browser_popovers();
                    this.page_menu_open = next;
                    cx.notify();
                    cx.stop_propagation();
                }),
            );

        div()
            .id("browser-full-address-row")
            .h(px(BROWSER_ADDRESS_ROW_HEIGHT_PX))
            .w_full()
            .flex_shrink_0()
            .px(px(12.0))
            .border_b_1()
            .border_color(ob.border_hairline())
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .flex_shrink_0()
                    .child(back_btn.rounded_full())
                    .child(fwd_btn.rounded_full())
                    .child(reload_btn.rounded_full()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(capsule),
            )
            .when(show_profile_pill, |row| {
                row.child(
                    div()
                        .id("browser-profile-pill")
                        .h(px(24.0))
                        .px(px(8.0))
                        .rounded_full()
                        .bg(ob.bg_control())
                        .border_1()
                        .border_color(ob.border_hairline())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.inspector_open = true;
                                this.set_inspector_tab(BrowserInspectorTab::Session, cx);
                                cx.stop_propagation();
                            }),
                        )
                        .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(profile_dot_color))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(ob.text_secondary())
                                .child(profile_label),
                        ),
                )
            })
            .when(is_recording, |row| {
                row.child(
                    div()
                        .id("browser-rec-pill")
                        .h(px(24.0))
                        .px(px(7.0))
                        .rounded_full()
                        .bg(soft_rgba(ob.danger(), 0.16))
                        .border_1()
                        .border_color(soft_rgba(ob.danger(), 0.35))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                if !this.teach.is_active() {
                                    this.inspector_open = true;
                                    this.set_inspector_tab(BrowserInspectorTab::Recorder, cx);
                                }
                                cx.stop_propagation();
                            }),
                        )
                        .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(ob.danger()))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.danger())
                                .child("REC"),
                        ),
                )
            })
            .when(device_active, |row| {
                row.child(
                    div()
                        .id("browser-device-active-pill")
                        .h(px(24.0))
                        .px(px(7.0))
                        .rounded(px(5.0))
                        .bg(ob.accent_soft())
                        .border_1()
                        .border_color(soft_rgba(ob.accent(), 0.35))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.toggle_device_toolbar(cx);
                                cx.stop_propagation();
                            }),
                        )
                        .child(openbot_browser_icon(
                            OpenBotBrowserIcon::Smartphone,
                            12.0,
                            ob.accent_text(),
                        )),
                )
            })
            .when(total_diag_errors > 0, |row| {
                row.child(
                    div()
                        .id("browser-diagnostics-pill")
                        .h(px(24.0))
                        .px(px(7.0))
                        .rounded_full()
                        .bg(soft_rgba(ob.warning(), 0.15))
                        .border_1()
                        .border_color(soft_rgba(ob.warning(), 0.30))
                        .hover(|s| s.bg(soft_rgba(ob.warning(), 0.24)))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.inspector_open = !this.inspector_open;
                                if this.inspector_open {
                                    this.set_inspector_tab(BrowserInspectorTab::Copilot, cx);
                                } else {
                                    cx.emit(BrowserWorkspaceEvent::TabsUpdated);
                                }
                                cx.notify();
                                cx.stop_propagation();
                            }),
                        )
                        .child(openbot_browser_icon(
                            OpenBotBrowserIcon::TriangleAlert,
                            12.0,
                            ob.warning(),
                        ))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.warning())
                                .child(total_diag_errors.to_string()),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(self.render_login_import_toolbar_button(ob, is_zh, cx))
                    .child(inspect_btn)
                    .child(downloads_btn)
                    .child(options_btn),
            )
    }

    /// Renders OpenCode's stacked notification, prompt, find, and device bars above the page
    /// in exact upstream order (`panel.luau:732-795` + `prompts/view.rs`):
    /// 1. Refusal notice bar (500ms activation delay)
    /// 2. Command failure bar
    /// 3. Blocked pop-up bar (500ms activation delay)
    /// 4. Site permission bar (500ms activation delay)
    /// 5. Find in page bar (36px)
    /// 6. Device emulation toolbar (36px)
    pub(crate) fn render_opencode_stacked_bars(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut bars = Vec::new();
        let cef_tab = self.active_cef_tab_state();

        if let Some(ref tab) = cef_tab {
            // 1. Refusal notice bar
            if tab.load_error.is_none() {
                if let Some(ref notice) = tab.prompts.refusal {
                    bars.push(self.render_refusal_bar(tab.id, notice, ob, is_zh, cx));
                }
            }

            // 2. Command failure bar (download status/failure bars render in CefEngineSurface so
            // both Full View and Side Browser Panel display them uniformly without duplication).
            if let Some(ref msg) = self.opencode_ui.command_failure_notice {
                bars.push(self.render_failure_bar("browser-command-failure", msg, false, ob, is_zh, cx));
            } else if self.active_engine != BrowserEngineKind::CefEngine {
                if let Some(dl) = tab.downloads.last() {
                    if dl.state == DownloadState::Failed
                        && self.opencode_ui.dismissed_download_error_id.as_deref()
                            != Some(dl.id.as_str())
                    {
                        let reason = format_download_error_text(dl.error.as_deref(), is_zh);
                        let msg = if is_zh {
                            format!("下载 \"{}\" 失败：{reason}", dl.name)
                        } else {
                            format!("Download of \"{}\" failed: {reason}", dl.name)
                        };
                        bars.push(self.render_download_failure_bar(
                            dl.id.clone(),
                            &msg,
                            ob,
                            is_zh,
                            cx,
                        ));
                    }
                }
            }

            // 3. Blocked pop-up bar (`prompts/view.rs:160-217`): renders inside `CefEngineSurface`
            //    so both Full View and Side Browser Panel display it uniformly without duplication.
            if self.cef_surface.is_none() {
                if let Some((popup_url, count, _armed)) = tab.prompts.popup.blocked() {
                    bars.push(self.render_cef_popup_bar(tab, popup_url, count, ob, is_zh, cx));
                }
            }

            // 4. Site permission bar (`prompts/view.rs:219-335`)
            if let Some(queued) = tab.prompts.permission.active() {
                bars.push(self.render_permission_bar(tab, queued, ob, is_zh, cx));
            }
        } else if let Some(ref msg) = self.opencode_ui.command_failure_notice {
            bars.push(self.render_failure_bar("browser-command-failure", msg, false, ob, is_zh, cx));
        }

        // 5. Find in page bar (`find.luau`)
        let find_open = self.opencode_ui.find_bar_open
            || cef_tab
                .as_ref()
                .is_some_and(|t| !matches!(t.find, FindState::Closed { .. }));
        if find_open && cef_tab.as_ref().is_none_or(|t| t.load_error.is_none()) {
            bars.push(self.render_find_bar(cef_tab.as_ref(), ob, is_zh, cx));
        }

        // 6. Device emulation toolbar (`device.luau`)
        let device_open = self.opencode_ui.device_toolbar_open
            || cef_tab.as_ref().is_some_and(|t| t.device.is_some());
        if device_open {
            bars.push(self.render_device_toolbar(cef_tab.as_ref(), ob, is_zh, cx));
        }

        bars
    }

    fn render_refusal_bar(
        &self,
        tab_id: u64,
        notice: &bot_browser::engine::RefusalNotice,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let msg = refusal_message(&notice.code, is_zh);
        let target_url = notice.target.clone();
        let can_open_external = target_url
            .as_deref()
            .is_some_and(|u| u.starts_with("http://") || u.starts_with("https://") || u.starts_with("mailto:"));
        let armed = notice.is_armed();

        div()
            .id("browser-refusal-bar")
            .w_full()
            .flex_shrink_0()
            .px(px(12.0))
            .py(px(8.0))
            .bg(ob.bg_surface())
            .border_b_1()
            .border_color(ob.border_hairline())
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::TriangleAlert,
                        14.0,
                        ob.warning(),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(12.5))
                            .text_color(ob.text_primary())
                            .child(msg),
                    )
                    .when(can_open_external, |row| {
                        let url_copy = target_url.clone().unwrap_or_default();
                        row.child(
                            div()
                                .id("browser-refusal-open")
                                .h(px(24.0))
                                .px(px(9.0))
                                .rounded(px(5.0))
                                .bg(ob.bg_control())
                                .border_1()
                                .border_color(ob.border_strong_hairline())
                                .when(armed, |el| el.cursor_pointer().hover(|s| s.bg(ob.hover())))
                                .flex()
                                .items_center()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        if armed {
                                            let _ = open_external_url_in_system_browser(&url_copy);
                                            this.cef_host.dismiss_refusal(tab_id);
                                            cx.notify();
                                        }
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if armed {
                                            ob.text_primary()
                                        } else {
                                            ob.text_muted()
                                        })
                                        .child(if is_zh { "外部打开" } else { "Open" }),
                                ),
                        )
                    })
                    .child(
                        div()
                            .id("browser-refusal-dismiss")
                            .w(px(22.0))
                            .h(px(22.0))
                            .rounded(px(4.0))
                            .hover(|s| s.bg(ob.hover()))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.cef_host.dismiss_refusal(tab_id);
                                    cx.notify();
                                    cx.stop_propagation();
                                }),
                            )
                            .child(openbot_browser_icon(
                                OpenBotBrowserIcon::CloseX,
                                12.0,
                                ob.text_secondary(),
                            )),
                    ),
            )
            .when_some(target_url, |col, dest| {
                col.child(
                    div()
                        .pl(px(24.0))
                        .text_size(px(11.5))
                        .text_color(ob.text_muted())
                        .truncate()
                        .child(dest),
                )
            })
            .into_any_element()
    }

    fn render_failure_bar(
        &self,
        id: &'static str,
        words: &str,
        show_retry: bool,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .w_full()
            .flex_shrink_0()
            .px(px(12.0))
            .py(px(7.0))
            .bg(ob.bg_surface())
            .border_b_1()
            .border_color(ob.border_hairline())
            .flex()
            .items_center()
            .gap(px(10.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(12.5))
                    .text_color(ob.text_primary())
                    .child(words.to_string()),
            )
            .when(show_retry, |row| {
                row.child(
                    div()
                        .id("browser-failure-retry")
                        .h(px(24.0))
                        .px(px(9.0))
                        .rounded(px(5.0))
                        .bg(ob.bg_control())
                        .border_1()
                        .border_color(ob.border_strong_hairline())
                        .hover(|s| s.bg(ob.hover()))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.opencode_ui.command_failure_notice = None;
                                this.reload(cx);
                                cx.stop_propagation();
                            }),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_primary())
                                .child(if is_zh { "重试" } else { "Retry" }),
                        ),
                )
            })
            .child(
                div()
                    .id("browser-failure-dismiss")
                    .w(px(22.0))
                    .h(px(22.0))
                    .rounded(px(4.0))
                    .hover(|s| s.bg(ob.hover()))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.opencode_ui.command_failure_notice = None;
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    )
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::CloseX,
                        12.0,
                        ob.text_secondary(),
                    )),
            )
            .into_any_element()
    }

    fn render_download_failure_bar(
        &self,
        dl_id: String,
        words: &str,
        ob: &OpenBotPalette,
        _is_zh: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id("browser-download-error")
            .w_full()
            .flex_shrink_0()
            .px(px(12.0))
            .py(px(7.0))
            .bg(ob.bg_surface())
            .border_b_1()
            .border_color(ob.border_hairline())
            .flex()
            .items_center()
            .gap(px(10.0))
            .child(openbot_browser_icon(
                OpenBotBrowserIcon::TriangleAlert,
                14.0,
                ob.warning(),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(12.5))
                    .text_color(ob.text_primary())
                    .child(words.to_string()),
            )
            .child(
                div()
                    .id("browser-download-error-dismiss")
                    .w(px(22.0))
                    .h(px(22.0))
                    .rounded(px(4.0))
                    .hover(|s| s.bg(ob.hover()))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.opencode_ui.dismissed_download_error_id = Some(dl_id.clone());
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    )
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::CloseX,
                        12.0,
                        ob.text_secondary(),
                    )),
            )
            .into_any_element()
    }

    fn render_cef_popup_bar(
        &self,
        tab: &CefTabState,
        popup_url: &str,
        count: u32,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tab_id = tab.id;
        let origin = host_of(&tab.url);
        let msg = if is_zh {
            if count > 1 {
                format!("已拦截来自 {} 的 {} 个弹出窗口", origin, count)
            } else {
                format!("已拦截来自 {} 的弹出窗口", origin)
            }
        } else if count > 1 {
            format!("Pop-up blocked from {} ({count})", origin)
        } else {
            format!("Pop-up blocked from {}", origin)
        };
        let dest = popup_url.to_string();

        div()
            .id("browser-cef-popup-bar")
            .w_full()
            .flex_shrink_0()
            .px(px(12.0))
            .py(px(8.0))
            .bg(ob.bg_surface())
            .border_b_1()
            .border_color(ob.border_hairline())
            .flex()
            .flex_col()
            .gap(px(3.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(12.5))
                            .text_color(ob.text_primary())
                            .child(msg),
                    )
                    .child(
                        div()
                            .id("browser-cef-popup-open")
                            .h(px(24.0))
                            .px(px(9.0))
                            .rounded(px(5.0))
                            .bg(ob.bg_control())
                            .border_1()
                            .border_color(ob.border_strong_hairline())
                            .hover(|s| s.bg(ob.hover()))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    if let Some(url) = this.cef_host.take_blocked_popup_url(tab_id) {
                                        let _ = this.open_new_tab(
                                            Some(&url),
                                            None,
                                            false,
                                            Some(window),
                                            cx,
                                        );
                                    }
                                    cx.stop_propagation();
                                }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_primary())
                                    .child(if is_zh { "打开" } else { "Open" }),
                            ),
                    )
                    .child(
                        div()
                            .id("browser-cef-popup-dismiss")
                            .w(px(22.0))
                            .h(px(22.0))
                            .rounded(px(4.0))
                            .hover(|s| s.bg(ob.hover()))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.cef_host.dismiss_blocked_popup(tab_id);
                                    cx.notify();
                                    cx.stop_propagation();
                                }),
                            )
                            .child(openbot_browser_icon(
                                OpenBotBrowserIcon::CloseX,
                                12.0,
                                ob.text_secondary(),
                            )),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(ob.text_muted())
                    .truncate()
                    .child(dest),
            )
            .into_any_element()
    }

    fn render_permission_bar(
        &self,
        tab: &CefTabState,
        queued: &QueuedPermission,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tab_id = tab.id;
        let req_id = queued.request.id;
        let perms = permission_label_zh_en(&queued.request.kinds, is_zh);
        let sentence = if is_zh {
            format!("{} 请求使用：{}", queued.request.origin, perms)
        } else {
            format!("{} wants to use your {}", queued.request.origin, perms)
        };
        let waiting = tab.prompts.permission.waiting_count();

        let perm_btn = |id: &'static str, label: &'static str, primary: bool, decision: PermissionDecision| {
            div()
                .id(id)
                .h(px(24.0))
                .px(px(9.0))
                .rounded(px(5.0))
                .bg(if primary { ob.accent() } else { ob.bg_control() })
                .border_1()
                .border_color(if primary {
                    ob.accent()
                } else {
                    ob.border_strong_hairline()
                })
                .hover(|s| {
                    if primary {
                        s.bg(ob.accent_hover())
                    } else {
                        s.bg(ob.hover())
                    }
                })
                .cursor_pointer()
                .flex()
                .items_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.cef_host.answer_permission(tab_id, req_id, decision);
                        cx.notify();
                        cx.stop_propagation();
                    }),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if primary {
                            rgb(0xffffff)
                        } else {
                            ob.text_primary()
                        })
                        .child(label),
                )
        };

        div()
            .id("browser-permission-bar")
            .w_full()
            .flex_shrink_0()
            .px(px(12.0))
            .py(px(8.0))
            .bg(ob.bg_surface())
            .border_b_1()
            .border_color(ob.border_hairline())
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(ob.text_primary())
                            .child(sentence),
                    )
                    .when(waiting > 0, |col| {
                        col.child(
                            div()
                                .text_size(px(11.0))
                                .text_color(ob.text_muted())
                                .child(if is_zh {
                                    format!("另有 {waiting} 项权限请求等待处理")
                                } else {
                                    format!("{waiting} more permission request(s) waiting")
                                }),
                        )
                    }),
            )
            .child(perm_btn(
                "browser-perm-never",
                if is_zh { "永不允许" } else { "Never allow" },
                false,
                PermissionDecision::BlockAlways,
            ))
            .child(perm_btn(
                "browser-perm-once",
                if is_zh { "本次允许" } else { "Allow this time" },
                false,
                PermissionDecision::AllowOnce,
            ))
            .child(perm_btn(
                "browser-perm-always",
                if is_zh { "始终允许" } else { "Always allow" },
                true,
                PermissionDecision::AllowAlways,
            ))
            .child(
                div()
                    .id("browser-perm-dismiss")
                    .w(px(22.0))
                    .h(px(22.0))
                    .rounded(px(4.0))
                    .hover(|s| s.bg(ob.hover()))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.cef_host
                                .answer_permission(tab_id, req_id, PermissionDecision::Dismiss);
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    )
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::CloseX,
                        12.0,
                        ob.text_secondary(),
                    )),
            )
            .into_any_element()
    }

    /// Renders OpenCode's 36px Find in Page bar (`find.luau`).
    fn render_find_bar(
        &self,
        cef_tab: Option<&CefTabState>,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let query = &self.opencode_ui.find_query_draft;
        let has_query = !query.is_empty();
        let active_input = self.active_input == ActiveBrowserInput::FindInPage;
        let match_label = cef_tab.and_then(|t| match &t.find {
            FindState::Found { active, total, .. } => Some(if is_zh {
                format!("{active} / {total}")
            } else {
                format!("{active} of {total}")
            }),
            _ => None,
        });

        div()
            .id("browser-find-bar")
            .w_full()
            .h(px(36.0))
            .flex_shrink_0()
            .px(px(12.0))
            .bg(ob.bg_surface())
            .border_b_1()
            .border_color(ob.border_hairline())
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(openbot_browser_icon(
                OpenBotBrowserIcon::Search,
                14.0,
                ob.text_secondary(),
            ))
            .child(
                div()
                    .id("browser-find-input")
                    .flex_1()
                    .min_w(px(80.0))
                    .h(px(24.0))
                    .px(px(6.0))
                    .rounded(px(4.0))
                    .bg(if active_input {
                        ob.bg_control_active()
                    } else {
                        transparent()
                    })
                    .border_1()
                    .border_color(if active_input {
                        ob.accent()
                    } else {
                        transparent()
                    })
                    .cursor_text()
                    .flex()
                    .items_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            crate::components::ui::notify_caret_activity();
                            this.set_active_input(ActiveBrowserInput::FindInPage, Some(window), cx);
                            cx.stop_propagation();
                        }),
                    )
                    .child(crate::components::ui::render_unified_single_line_input(
                        &query,
                        None,
                        if is_zh { "在页面中查找…" } else { "Find in page" },
                        active_input,
                        false,
                        false,
                        12.5,
                        crate::components::ui::ImeAnchorKey::BrowserInput,
                        &self.palette,
                    )),
            )
            .when_some(match_label, |row, count_str| {
                row.child(
                    div()
                        .id("browser-find-count")
                        .px(px(4.0))
                        .text_size(px(11.5))
                        .text_color(ob.text_muted())
                        .child(count_str),
                )
            })
            .child(
                div()
                    .id("browser-find-prev")
                    .w(px(24.0))
                    .h(px(24.0))
                    .rounded(px(4.0))
                    .when(has_query, |el| el.cursor_pointer().hover(|s| s.bg(ob.hover())))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            if has_query {
                                this.find_previous(cx);
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::ChevronUp,
                        13.0,
                        if has_query {
                            ob.text_secondary()
                        } else {
                            ob.text_dim()
                        },
                    )),
            )
            .child(
                div()
                    .id("browser-find-next")
                    .w(px(24.0))
                    .h(px(24.0))
                    .rounded(px(4.0))
                    .when(has_query, |el| el.cursor_pointer().hover(|s| s.bg(ob.hover())))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            if has_query {
                                this.find_next(cx);
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::ChevronDown,
                        13.0,
                        if has_query {
                            ob.text_secondary()
                        } else {
                            ob.text_dim()
                        },
                    )),
            )
            .child(
                div()
                    .id("browser-find-close")
                    .w(px(24.0))
                    .h(px(24.0))
                    .rounded(px(4.0))
                    .hover(|s| s.bg(ob.hover()))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.close_find_bar(cx);
                            cx.stop_propagation();
                        }),
                    )
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::CloseX,
                        13.0,
                        ob.text_secondary(),
                    )),
            )
            .into_any_element()
    }

    /// Renders OpenCode's 36px Device Emulation toolbar (`device.luau`).
    fn render_device_toolbar(
        &self,
        cef_tab: Option<&CefTabState>,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let device = cef_tab.and_then(|t| t.device.as_ref());
        let zoom = cef_tab.map(|t| t.zoom).unwrap_or(1.0);
        let zoom_conflict = (zoom - 1.0).abs() > 0.001;

        let preset_name = match device {
            None => device_preset_label(None, is_zh),
            Some(d) => device_preset_label(d.preset.as_deref(), is_zh),
        };
        let w_editing = self.active_input == ActiveBrowserInput::DeviceWidth;
        let h_editing = self.active_input == ActiveBrowserInput::DeviceHeight;
        let width_str = if w_editing {
            self.opencode_ui.device_width_draft.clone()
        } else {
            device
                .map(|d| d.width.to_string())
                .unwrap_or_else(|| "1280".to_string())
        };
        let height_str = if h_editing {
            self.opencode_ui.device_height_draft.clone()
        } else {
            device
                .map(|d| d.height.to_string())
                .unwrap_or_else(|| "800".to_string())
        };
        let scale_label = match device.and_then(|d| d.scale) {
            None => {
                if is_zh {
                    "自适应".to_string()
                } else {
                    "Fit".to_string()
                }
            }
            Some(s) => format!("{}%", (s * 100.0).round() as i32),
        };

        let dim_box = |id: &'static str, text: String, editing: bool, target: ActiveBrowserInput| {
            div()
                .id(id)
                .w(px(52.0))
                .h(px(24.0))
                .px(px(6.0))
                .rounded(px(4.0))
                .bg(if editing {
                    ob.bg_control_active()
                } else {
                    ob.bg_control()
                })
                .border_1()
                .border_color(if editing {
                    ob.accent()
                } else {
                    ob.border_hairline()
                })
                .cursor_text()
                .flex()
                .items_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        crate::components::ui::notify_caret_activity();
                        this.begin_edit_device_dimension(target.clone(), window, cx);
                        cx.stop_propagation();
                    }),
                )
                .child(crate::components::ui::render_unified_single_line_input(
                    &text,
                    None,
                    "",
                    editing,
                    false,
                    false,
                    11.5,
                    crate::components::ui::ImeAnchorKey::BrowserInput,
                    &self.palette,
                ))
        };

        div()
            .id("browser-device-toolbar")
            .w_full()
            .h(px(36.0))
            .flex_shrink_0()
            .px(px(12.0))
            .bg(ob.bg_surface())
            .border_b_1()
            .border_color(ob.border_hairline())
            .flex()
            .items_center()
            .gap(px(8.0))
            // Preset selector dropdown
            .child(
                div()
                    .id("browser-device-preset-btn")
                    .h(px(24.0))
                    .px(px(8.0))
                    .rounded(px(5.0))
                    .bg(if self.opencode_ui.device_preset_menu_open {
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
                    .gap(px(5.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            let next = !this.opencode_ui.device_preset_menu_open;
                            this.close_all_browser_popovers();
                            this.opencode_ui.device_preset_menu_open = next;
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    )
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::Smartphone,
                        12.5,
                        ob.text_secondary(),
                    ))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(ob.text_primary())
                            .child(preset_name),
                    )
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::ChevronDown,
                        11.0,
                        ob.text_muted(),
                    )),
            )
            // W × H editable inputs
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(dim_box(
                        "browser-device-width",
                        width_str,
                        w_editing,
                        ActiveBrowserInput::DeviceWidth,
                    ))
                    .child(div().text_size(px(11.5)).text_color(ob.text_muted()).child("×"))
                    .child(dim_box(
                        "browser-device-height",
                        height_str,
                        h_editing,
                        ActiveBrowserInput::DeviceHeight,
                    )),
            )
            // Scale selector
            .child(
                div()
                    .id("browser-device-scale-btn")
                    .h(px(24.0))
                    .px(px(8.0))
                    .rounded(px(5.0))
                    .bg(if self.opencode_ui.device_scale_menu_open {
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
                    .gap(px(4.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            let next = !this.opencode_ui.device_scale_menu_open;
                            this.close_all_browser_popovers();
                            this.opencode_ui.device_scale_menu_open = next;
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(ob.text_primary())
                            .child(scale_label),
                    )
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::ChevronDown,
                        11.0,
                        ob.text_muted(),
                    )),
            )
            // Rotate orientation button
            .child(
                div()
                    .id("browser-device-rotate-btn")
                    .w(px(24.0))
                    .h(px(24.0))
                    .rounded(px(4.0))
                    .hover(|s| s.bg(ob.hover()))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.rotate_device_emulation(cx);
                            cx.stop_propagation();
                        }),
                    )
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::RotateCw,
                        13.0,
                        ob.text_secondary(),
                    )),
            )
            // Zoom conflict notice (`device.luau`: zoom != 100% disables viewport edits until reset)
            .when(zoom_conflict, |row| {
                row.child(
                    div()
                        .id("browser-device-zoom-reset")
                        .px(px(7.0))
                        .h(px(22.0))
                        .rounded(px(4.0))
                        .bg(soft_rgba(ob.warning(), 0.14))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.zoom_reset(cx);
                                cx.stop_propagation();
                            }),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(ob.warning())
                                .child(if is_zh {
                                    "请先重置缩放至 100%"
                                } else {
                                    "Reset zoom to 100%"
                                }),
                        ),
                )
            })
            .child(div().flex_1())
            // Close device toolbar button
            .child(
                div()
                    .id("browser-device-close")
                    .w(px(24.0))
                    .h(px(24.0))
                    .rounded(px(4.0))
                    .hover(|s| s.bg(ob.hover()))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.close_device_toolbar(cx);
                            cx.stop_propagation();
                        }),
                    )
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::CloseX,
                        13.0,
                        ob.text_secondary(),
                    )),
            )
            .into_any_element()
    }

    /// Renders OpenCode's exact 261px two-view Site Information popover (`site.luau`).
    pub(crate) fn render_opencode_site_info_popover(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.opencode_ui.site_popover_open {
            return None;
        }
        let cef_tab = self.active_cef_tab_state();
        let url = cef_tab
            .as_ref()
            .filter(|t| !t.url.is_empty())
            .map(|t| t.url.clone())
            .unwrap_or_else(|| self.current_url.clone());
        let shown_host = {
            let h = host_of(&url);
            if h.is_empty() {
                url.clone()
            } else {
                h
            }
        };
        let conn = SiteConnectionKind::classify(&url);
        let is_web = conn.is_some_and(SiteConnectionKind::is_web);
        let site_state = cef_tab
            .as_ref()
            .map(|t| t.site_info.clone())
            .unwrap_or_default();
        let top_offset = BROWSER_FULL_TOP_HEIGHT_PX + BROWSER_ADDRESS_ROW_HEIGHT_PX + 2.0;

        let card_content: AnyElement = if !site_state.detailed {
            // View 1: Overview (Host + Connection Status + "Site settings >")
            let conn_icon = match conn {
                Some(SiteConnectionKind::Secure) => OpenBotBrowserIcon::Lock,
                Some(SiteConnectionKind::Insecure) => OpenBotBrowserIcon::ShieldAlert,
                Some(SiteConnectionKind::Local) => OpenBotBrowserIcon::Monitor,
                Some(SiteConnectionKind::File | SiteConnectionKind::Workspace) => {
                    OpenBotBrowserIcon::Folder
                }
                None => OpenBotBrowserIcon::Globe2,
            };
            let conn_color = if conn == Some(SiteConnectionKind::Insecure) {
                ob.warning()
            } else {
                ob.text_secondary()
            };
            div()
                .id("browser-site-overview")
                .w(px(261.0))
                .py(px(6.0))
                .rounded(px(8.0))
                .bg(ob.bg_surface())
                .border_1()
                .border_color(ob.border_strong_hairline())
                .shadow_lg()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .px(px(12.0))
                        .py(px(4.0))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(openbot_browser_icon(
                            OpenBotBrowserIcon::Globe2,
                            15.0,
                            ob.text_secondary(),
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_primary())
                                .child(shown_host),
                        ),
                )
                .child(oc_divider(ob))
                .when_some(conn, |col, kind| {
                    col.child(
                        div()
                            .px(px(12.0))
                            .py(px(5.0))
                            .flex()
                            .items_start()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .pt(px(2.0))
                                    .child(openbot_browser_icon(conn_icon, 15.0, conn_color)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .text_color(ob.text_primary())
                                            .child(kind.title(is_zh)),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(ob.text_muted())
                                            .child(kind.description(is_zh)),
                                    ),
                            ),
                    )
                })
                .child(
                    div().px(px(4.0)).child(
                        div()
                            .id("browser-site-settings-row")
                            .w_full()
                            .px(px(8.0))
                            .py(px(5.0))
                            .rounded(px(4.0))
                            .hover(|s| s.bg(ob.hover()))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.dispatch_site_info(SiteInfoEvent::SetDetailed(true), cx);
                                    cx.stop_propagation();
                                }),
                            )
                            .child(openbot_browser_icon(
                                OpenBotBrowserIcon::SlidersHorizontal,
                                14.0,
                                ob.text_secondary(),
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(12.5))
                                    .text_color(ob.text_primary())
                                    .child(if is_zh { "网站设置" } else { "Site settings" }),
                            )
                            .child(openbot_browser_icon(
                                OpenBotBrowserIcon::ChevronRight,
                                14.0,
                                ob.text_muted(),
                            )),
                    ),
                )
                .into_any_element()
        } else {
            // View 2: Site Settings (Back + Cookies Clear + Cache Clear + Site Permissions + Agent)
            let (cookie_detail, cookie_btn_label, cookie_enabled, cookie_retry) =
                match site_state.status {
                    SiteInfoStatus::Loading => (
                        Some(if is_zh { "读取中…".to_string() } else { "Loading…".to_string() }),
                        if is_zh { "清除" } else { "Clear" },
                        false,
                        false,
                    ),
                    SiteInfoStatus::Clearing => (
                        Some(if is_zh { "清除中…".to_string() } else { "Clearing…".to_string() }),
                        if is_zh { "清除" } else { "Clear" },
                        false,
                        false,
                    ),
                    SiteInfoStatus::Ready { cookies } => (
                        Some(if is_zh {
                            format!("{cookies} 个 Cookie")
                        } else if cookies == 1 {
                            "1 cookie".to_string()
                        } else {
                            format!("{cookies} cookies")
                        }),
                        if is_zh { "清除" } else { "Clear" },
                        true,
                        false,
                    ),
                    SiteInfoStatus::Failed => (
                        Some(if is_zh {
                            "无法读取 Cookie".to_string()
                        } else {
                            "Could not read cookies".to_string()
                        }),
                        if is_zh { "重试" } else { "Retry" },
                        true,
                        true,
                    ),
                    SiteInfoStatus::Closed => (None, if is_zh { "清除" } else { "Clear" }, false, false),
                };
            let cache_enabled = matches!(site_state.status, SiteInfoStatus::Ready { .. });
            let origin_key = bot_browser::engine::address::host_display(&url)
                .map(|h| format!("{}{}", h.scheme, h.host))
                .unwrap_or_default();
            let site_perms = if !origin_key.is_empty() {
                self.cef_host.site_permissions_for_origin(&origin_key)
            } else {
                Vec::new()
            };

            let mut details = div()
                .id("browser-site-details")
                .w(px(261.0))
                .py(px(6.0))
                .rounded(px(8.0))
                .bg(ob.bg_surface())
                .border_1()
                .border_color(ob.border_strong_hairline())
                .shadow_lg()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .px(px(10.0))
                        .py(px(4.0))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id("browser-site-back")
                                .w(px(22.0))
                                .h(px(22.0))
                                .rounded(px(4.0))
                                .hover(|s| s.bg(ob.hover()))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.dispatch_site_info(
                                            SiteInfoEvent::SetDetailed(false),
                                            cx,
                                        );
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(openbot_browser_icon(
                                    OpenBotBrowserIcon::ArrowLeft,
                                    13.0,
                                    ob.text_secondary(),
                                )),
                        )
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_primary())
                                .child(if is_zh { "网站设置" } else { "Site settings" }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_right()
                                .text_size(px(11.0))
                                .text_color(ob.text_muted())
                                .child(shown_host),
                        ),
                )
                .child(oc_divider(ob));

            if is_web {
                details = details
                    .child(
                        div()
                            .px(px(12.0))
                            .py(px(5.0))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(openbot_browser_icon(
                                OpenBotBrowserIcon::Cookie,
                                15.0,
                                ob.text_secondary(),
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.0))
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .text_color(ob.text_primary())
                                            .child("Cookies"),
                                    )
                                    .when_some(cookie_detail, |c, txt| {
                                        c.child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(ob.text_muted())
                                                .child(txt),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .id("browser-site-clear-cookies")
                                    .h(px(24.0))
                                    .px(px(8.0))
                                    .rounded(px(5.0))
                                    .bg(ob.bg_control())
                                    .border_1()
                                    .border_color(ob.border_strong_hairline())
                                    .when(cookie_enabled, |el| {
                                        el.cursor_pointer().hover(|s| s.bg(ob.hover()))
                                    })
                                    .flex()
                                    .items_center()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            if cookie_enabled {
                                                let ev = if cookie_retry {
                                                    SiteInfoEvent::Retry
                                                } else {
                                                    SiteInfoEvent::ClearCookiesClicked
                                                };
                                                this.dispatch_site_info(ev, cx);
                                            }
                                            cx.stop_propagation();
                                        }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(if cookie_enabled {
                                                ob.text_primary()
                                            } else {
                                                ob.text_dim()
                                            })
                                            .child(cookie_btn_label),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .px(px(12.0))
                            .py(px(5.0))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(openbot_browser_icon(
                                OpenBotBrowserIcon::Trash2,
                                15.0,
                                ob.text_secondary(),
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.0))
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .text_color(ob.text_primary())
                                            .child(if is_zh { "缓存文件" } else { "Saved files" }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(ob.text_muted())
                                            .child(if is_zh {
                                                "不会退出登录状态。"
                                            } else {
                                                "You stay signed in."
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .id("browser-site-clear-cache")
                                    .h(px(24.0))
                                    .px(px(8.0))
                                    .rounded(px(5.0))
                                    .bg(ob.bg_control())
                                    .border_1()
                                    .border_color(ob.border_strong_hairline())
                                    .when(cache_enabled, |el| {
                                        el.cursor_pointer().hover(|s| s.bg(ob.hover()))
                                    })
                                    .flex()
                                    .items_center()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            if cache_enabled {
                                                this.dispatch_site_info(
                                                    SiteInfoEvent::ClearCacheClicked,
                                                    cx,
                                                );
                                            }
                                            cx.stop_propagation();
                                        }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(if cache_enabled {
                                                ob.text_primary()
                                            } else {
                                                ob.text_dim()
                                            })
                                            .child(if is_zh { "清除" } else { "Clear" }),
                                    ),
                            ),
                    );

                // Permissions section
                if site_perms.is_empty() {
                    details = details.child(
                        div()
                            .px(px(12.0))
                            .py(px(5.0))
                            .flex()
                            .items_start()
                            .gap(px(8.0))
                            .child(openbot_browser_icon(
                                OpenBotBrowserIcon::EyeOff,
                                15.0,
                                ob.text_secondary(),
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.0))
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .text_color(ob.text_primary())
                                            .child(if is_zh { "网站权限" } else { "Permissions" }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(ob.text_muted())
                                            .child(if is_zh {
                                                "摄像头、麦克风、定位和剪贴板默认需经确认。"
                                            } else {
                                                "Camera, mic, location & clipboard ask before use."
                                            }),
                                    ),
                            ),
                    );
                } else {
                    for (idx, (kind, setting)) in site_perms.into_iter().enumerate() {
                        let perm_name = permission_label_zh_en(&[kind], is_zh);
                        let state_str = match (setting, is_zh) {
                            (SiteSetting::Allow, true) => "已允许",
                            (SiteSetting::Allow, false) => "Allowed",
                            (SiteSetting::Block, true) => "已拒绝",
                            (SiteSetting::Block, false) => "Blocked",
                        };
                        let origin_for_reset = origin_key.clone();
                        details = details.child(
                            div()
                                .id(SharedString::from(format!("browser-site-perm-{idx}")))
                                .px(px(12.0))
                                .py(px(4.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(ob.text_primary())
                                        .child(format!("{perm_name} · {state_str}")),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "browser-site-perm-reset-{idx}"
                                        )))
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(4.0))
                                        .bg(ob.bg_control())
                                        .hover(|s| s.bg(ob.hover()))
                                        .cursor_pointer()
                                        .text_size(px(11.0))
                                        .text_color(ob.text_secondary())
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.cef_host
                                                    .reset_site_permission(&origin_for_reset, kind);
                                                cx.notify();
                                                cx.stop_propagation();
                                            }),
                                        )
                                        .child(if is_zh { "重置" } else { "Reset" }),
                                ),
                        );
                    }
                }
            }

            details
                .child(
                    div()
                        .px(px(12.0))
                        .py(px(5.0))
                        .flex()
                        .items_start()
                        .gap(px(8.0))
                        .child(openbot_browser_icon(
                            OpenBotBrowserIcon::SelectElement,
                            15.0,
                            ob.text_secondary(),
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(1.0))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .text_color(ob.text_primary())
                                        .child(if is_zh { "AI 代理协作" } else { "Agent access" }),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(ob.text_muted())
                                        .child(if is_zh {
                                            format!(
                                                "当前配置：{}（支持零知识保险库与实时接管）",
                                                self.active_profile_id
                                            )
                                        } else {
                                            format!(
                                                "Profile '{}' with E2EE Vault & live takeover",
                                                self.active_profile_id
                                            )
                                        }),
                                ),
                        ),
                )
                .child(oc_divider(ob))
                .child(
                    div()
                        .id("browser-site-open-settings")
                        .px(px(12.0))
                        .py(px(7.0))
                        .rounded(px(5.0))
                        .cursor_pointer()
                        .hover(|s| s.bg(ob.bg_control()))
                        .flex()
                        .items_center()
                        .justify_between()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.close_all_browser_popovers();
                                cx.emit(BrowserWorkspaceEvent::OpenBrowserSettings);
                                cx.notify();
                                cx.stop_propagation();
                            }),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(ob.text_secondary())
                                .child(if is_zh {
                                    "管理全部浏览器设置与权限…"
                                } else {
                                    "Manage browser settings & permissions…"
                                }),
                        )
                        .child(openbot_browser_icon(
                            OpenBotBrowserIcon::ChevronRight,
                            12.0,
                            ob.text_muted(),
                        )),
                )
                .into_any_element()
        };

        Some(
            deferred(
                div()
                    .id("browser-site-popover-backdrop")
                    .absolute()
                    .inset_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.opencode_ui.site_popover_open = false;
                            this.dispatch_site_info(SiteInfoEvent::Closed, cx);
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(top_offset))
                            .left(px(100.0))
                            .child(card_content),
                    ),
            )
            .with_priority(72)
            .into_any_element(),
        )
    }

    /// Renders the built-in browser Downloads popover anchored beneath the toolbar Downloads button.
    pub(crate) fn render_opencode_downloads_popover(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.opencode_ui.downloads_popover_open {
            return None;
        }
        let top_offset = BROWSER_FULL_TOP_HEIGHT_PX + BROWSER_ADDRESS_ROW_HEIGHT_PX + 2.0;
        let downloads = self.cef_host.recent_downloads();
        let dl_dir = self.cef_host.downloads_dir();
        let dl_dir_display = format_download_dir_display("", &dl_dir);
        let dl_dir_open = dl_dir.clone();
        let has_clearable = downloads.iter().any(|d| d.state != DownloadState::Pending);

        let mut list_col = div()
            .id("browser-downloads-popover-list")
            .w_full()
            .max_h(px(300.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(4.0));

        if downloads.is_empty() {
            list_col = list_col.child(
                div()
                    .w_full()
                    .py(px(22.0))
                    .px(px(12.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(6.0))
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::Download,
                        20.0,
                        ob.text_muted(),
                    ))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(ob.text_secondary())
                            .text_center()
                            .child(if is_zh {
                                "暂无下载记录"
                            } else {
                                "No recent downloads"
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(ob.text_muted())
                            .text_center()
                            .child(if is_zh {
                                format!("下载的文件将默认保存到 {dl_dir_display}")
                            } else {
                                format!("Files save to {dl_dir_display}")
                            }),
                    ),
            );
        } else {
            let reveal_label = if cfg!(target_os = "macos") {
                if is_zh { "访达" } else { "Finder" }
            } else if is_zh {
                "文件夹"
            } else {
                "Folder"
            };
            for (idx, dl) in downloads.iter().take(30).enumerate() {
                let status_text = match dl.state {
                    DownloadState::Pending => match dl.total_bytes.filter(|&t| t > 0) {
                        Some(tot) => format!(
                            "{} / {}",
                            format_download_bytes(dl.bytes),
                            format_download_bytes(tot)
                        ),
                        None => if is_zh {
                            format!("下载中 · {}", format_download_bytes(dl.bytes))
                        } else {
                            format!("Downloading · {}", format_download_bytes(dl.bytes))
                        },
                    },
                    DownloadState::Completed => {
                        let folder = format_download_dir_display(&dl.path, &dl_dir);
                        format!("{} · {folder}", format_download_bytes(dl.bytes))
                    }
                    DownloadState::Failed => format_download_error_text(dl.error.as_deref(), is_zh),
                };
                let icon_el = match dl.state {
                    DownloadState::Pending => {
                        openbot_browser_icon(OpenBotBrowserIcon::Download, 13.5, ob.accent())
                    }
                    DownloadState::Completed => {
                        openbot_browser_icon(OpenBotBrowserIcon::Check, 13.5, ob.success())
                    }
                    DownloadState::Failed => {
                        openbot_browser_icon(OpenBotBrowserIcon::TriangleAlert, 13.5, ob.warning())
                    }
                };
                let mut row_actions = div().flex().items_center().gap(px(4.0)).flex_shrink_0();
                if dl.state == DownloadState::Completed && !dl.path.trim().is_empty() {
                    let open_p = std::path::PathBuf::from(&dl.path);
                    let reveal_p = open_p.clone();
                    row_actions = row_actions
                        .child(
                            div()
                                .id(SharedString::from(format!("browser-dl-item-open-{idx}")))
                                .h(px(22.0))
                                .px(px(7.0))
                                .rounded(px(4.0))
                                .bg(ob.accent())
                                .hover(|s| s.bg(ob.accent_hover()))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xffffff))
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    open_path_with_os(&open_p, false);
                                    cx.stop_propagation();
                                })
                                .child(if is_zh { "打开" } else { "Open" }),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("browser-dl-item-reveal-{idx}")))
                                .h(px(22.0))
                                .px(px(7.0))
                                .rounded(px(4.0))
                                .bg(ob.bg_control())
                                .border_1()
                                .border_color(ob.border_hairline())
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .text_size(px(11.0))
                                .text_color(ob.text_secondary())
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    open_path_with_os(&reveal_p, true);
                                    cx.stop_propagation();
                                })
                                .child(reveal_label),
                        );
                }

                let progress_frac = if dl.state == DownloadState::Pending {
                    Some(match dl.total_bytes.filter(|&t| t > 0) {
                        Some(tot) => ((dl.bytes as f32) / (tot as f32)).clamp(0.05, 1.0),
                        None => 0.35,
                    })
                } else {
                    None
                };

                list_col = list_col.child(
                    div()
                        .id(SharedString::from(format!("browser-dl-item-{idx}")))
                        .w_full()
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .hover(|s| s.bg(ob.hover()))
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .w_full()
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
                                        .child(icon_el)
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .flex()
                                                .flex_col()
                                                .gap(px(1.0))
                                                .child(
                                                    div()
                                                        .text_size(px(12.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(ob.text_primary())
                                                        .truncate()
                                                        .child(dl.name.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(10.5))
                                                        .text_color(ob.text_muted())
                                                        .truncate()
                                                        .child(status_text),
                                                ),
                                        ),
                                )
                                .child(row_actions),
                        )
                        .when_some(progress_frac, |row, frac| {
                            row.child(
                                div()
                                    .w_full()
                                    .h(px(3.0))
                                    .rounded(px(1.5))
                                    .overflow_hidden()
                                    .bg(ob.bg_control_hover())
                                    .child(
                                        div()
                                            .w(relative(frac))
                                            .h(px(3.0))
                                            .rounded(px(1.5))
                                            .bg(ob.accent()),
                                    ),
                            )
                        }),
                );
            }
        }

        let card = div()
            .id("browser-downloads-popover")
            .w(px(344.0))
            .p(px(8.0))
            .rounded(px(10.0))
            .bg(ob.bg_surface())
            .border_1()
            .border_color(ob.border_strong_hairline())
            .shadow_lg()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w_full()
                    .px(px(4.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.text_primary())
                                    .child(if is_zh { "下载记录" } else { "Downloads" }),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(ob.text_muted())
                                    .truncate()
                                    .child(dl_dir_display),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .flex_shrink_0()
                            .child(
                                div()
                                    .id("browser-dl-open-folder-btn")
                                    .h(px(24.0))
                                    .px(px(8.0))
                                    .rounded(px(5.0))
                                    .bg(ob.bg_control())
                                    .border_1()
                                    .border_color(ob.border_hairline())
                                    .hover(|s| s.bg(ob.bg_control_hover()))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .text_size(px(11.0))
                                    .text_color(ob.text_primary())
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        open_path_with_os(&dl_dir_open, false);
                                        cx.stop_propagation();
                                    })
                                    .child(openbot_browser_icon(
                                        OpenBotBrowserIcon::Folder,
                                        11.5,
                                        ob.text_secondary(),
                                    ))
                                    .child(if is_zh { "打开目录" } else { "Folder" }),
                            )
                            .when(has_clearable, |row| {
                                row.child(
                                    div()
                                        .id("browser-dl-clear-btn")
                                        .h(px(24.0))
                                        .px(px(7.0))
                                        .rounded(px(5.0))
                                        .hover(|s| s.bg(ob.hover()))
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .text_size(px(11.0))
                                        .text_color(ob.text_muted())
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.cef_host.clear_completed_downloads();
                                                cx.notify();
                                                cx.stop_propagation();
                                            }),
                                        )
                                        .child(if is_zh { "清空" } else { "Clear" }),
                                )
                            }),
                    ),
            )
            .child(oc_divider(ob))
            .child(list_col)
            .child(oc_divider(ob))
            .child(oc_menu_row(
                "browser-dl-open-manager",
                if is_zh {
                    "打开全部下载管理器"
                } else {
                    "Open Downloads Manager"
                },
                None,
                true,
                false,
                true,
                ob,
                cx.listener(|this, _, _, cx| {
                    this.close_all_browser_popovers();
                    cx.emit(BrowserWorkspaceEvent::OpenDownloadsManager);
                    cx.notify();
                    cx.stop_propagation();
                }),
            ));

        Some(
            deferred(
                div()
                    .id("browser-downloads-popover-backdrop")
                    .absolute()
                    .inset_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.opencode_ui.downloads_popover_open = false;
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(top_offset))
                            .right(px(44.0))
                            .child(card),
                    ),
            )
            .with_priority(74)
            .into_any_element(),
        )
    }

    /// Renders the synced Bookmarks popover (`...` -> Bookmarks) for quick access and management.
    pub(crate) fn render_opencode_bookmarks_popover(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.opencode_ui.bookmarks_popover_open {
            return None;
        }
        let top_offset = BROWSER_FULL_TOP_HEIGHT_PX + BROWSER_ADDRESS_ROW_HEIGHT_PX + 2.0;
        let bookmarks = self.cef_host.list_bookmarks();
        let current_bookmarked = self.is_current_page_bookmarked();
        let current_is_http = {
            let u = if !self.current_url.is_empty() {
                self.current_url.trim()
            } else {
                self.url_input.trim()
            };
            u.starts_with("http://") || u.starts_with("https://")
        };

        let mut list_col = div()
            .id("browser-bookmarks-popover-list")
            .w_full()
            .max_h(px(300.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(4.0));

        if bookmarks.is_empty() {
            list_col = list_col.child(
                div()
                    .w_full()
                    .py(px(22.0))
                    .px(px(12.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(6.0))
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::Star,
                        20.0,
                        ob.text_muted(),
                    ))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(ob.text_secondary())
                            .text_center()
                            .child(if is_zh {
                                "暂无书签，点击地址栏星标即可收藏并自动同步"
                            } else {
                                "No bookmarks yet. Click the star in the address bar to save & sync."
                            }),
                    ),
            );
        } else {
            for (idx, bm) in bookmarks.into_iter().take(60).enumerate() {
                let nav_url = bm.url.clone();
                let del_url = bm.url.clone();
                let shown_url = bare_url(&bm.url);
                let title = if bm.title.trim().is_empty() {
                    shown_url.clone()
                } else {
                    bm.title.clone()
                };
                list_col = list_col.child(
                    div()
                        .id(SharedString::from(format!("browser-bm-row-{idx}")))
                        .w_full()
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .hover(|s| s.bg(ob.hover()))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id(SharedString::from(format!("browser-bm-open-{idx}")))
                                .flex_1()
                                .min_w(px(0.0))
                                .cursor_pointer()
                                .flex()
                                .flex_col()
                                .gap(px(1.0))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.close_all_browser_popovers();
                                        this.navigate(&nav_url, cx);
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.5))
                                        .text_color(ob.text_primary())
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(11.0))
                                        .text_color(ob.text_muted())
                                        .child(shown_url),
                                ),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("browser-bm-del-{idx}")))
                                .w(px(22.0))
                                .h(px(22.0))
                                .rounded(px(4.0))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.remove_bookmark_url(&del_url, cx);
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(openbot_browser_icon(
                                    OpenBotBrowserIcon::Trash2,
                                    12.0,
                                    ob.text_muted(),
                                )),
                        ),
                );
            }
        }

        let card = div()
            .id("browser-bookmarks-popover-card")
            .w(px(330.0))
            .p(px(10.0))
            .rounded(px(10.0))
            .bg(ob.bg_surface())
            .border_1()
            .border_color(ob.border_strong_hairline())
            .shadow_lg()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .child(if is_zh { "书签（自动云同步）" } else { "Bookmarks (Auto-Synced)" }),
                    )
                    .when(current_is_http, |hdr| {
                        hdr.child(
                            div()
                                .id("browser-bm-toggle-current")
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(5.0))
                                .bg(ob.bg_control())
                                .border_1()
                                .border_color(ob.border_hairline())
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .cursor_pointer()
                                .text_size(px(11.0))
                                .text_color(ob.accent_text())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.toggle_current_page_bookmark(cx);
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(if current_bookmarked {
                                    if is_zh { "取消收藏" } else { "Remove" }
                                } else if is_zh {
                                    "收藏当前页"
                                } else {
                                    "Bookmark Page"
                                }),
                        )
                    }),
            )
            .child(list_col);

        Some(
            deferred(
                div()
                    .id("browser-bookmarks-popover-backdrop")
                    .absolute()
                    .inset_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.opencode_ui.bookmarks_popover_open = false;
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(top_offset))
                            .right(px(44.0))
                            .child(card),
                    ),
            )
            .with_priority(75)
            .into_any_element(),
        )
    }

    /// Renders the Saved Logins / Passwords popover anchored beneath the address bar key icon.
    /// Allows 1-click autofill of synced `CredentialVault` entries for the current origin and
    /// saving new website credentials that sync across devices.
    pub(crate) fn render_opencode_saved_logins_popover(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.opencode_ui.saved_logins_popover_open {
            return None;
        }
        let top_offset = BROWSER_FULL_TOP_HEIGHT_PX + BROWSER_ADDRESS_ROW_HEIGHT_PX + 2.0;
        let cur_url = if !self.current_url.is_empty() {
            self.current_url.as_str()
        } else {
            self.url_input.as_str()
        };
        let origin_label = bot_browser::NormalizedOrigin::parse(cur_url)
            .map(|o| o.as_str().to_string())
            .unwrap_or_else(|_| cur_url.to_string());
        let vault_unlocked = self.orchestrator.is_some() || self.unlocked_vault_key.is_some();

        let mut list_col = div()
            .id("browser-saved-logins-list")
            .w_full()
            .max_h(px(160.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(4.0));

        if !vault_unlocked {
            list_col = list_col.child(
                div()
                    .w_full()
                    .py(px(10.0))
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .bg(ob.bg_control())
                    .text_size(px(11.5))
                    .text_color(ob.text_secondary())
                    .child(if is_zh {
                        "请先登录 Fabushi 账号以解锁并自动同步已保存的密码。"
                    } else {
                        "Sign in to your Fabushi account to unlock and sync saved logins."
                    }),
            );
        } else if self.saved_logins_cache.is_empty() {
            list_col = list_col.child(
                div()
                    .w_full()
                    .py(px(8.0))
                    .text_size(px(11.5))
                    .text_color(ob.text_muted())
                    .child(if is_zh {
                        "当前站点暂无已保存密码，可在下方保存并自动云同步。"
                    } else {
                        "No saved logins for this site yet. Save one below to sync across devices."
                    }),
            );
        } else {
            for (idx, meta) in self.saved_logins_cache.iter().enumerate() {
                let cred_id = meta.credential_id.clone();
                let hint = meta.account_hint.clone();
                list_col = list_col.child(
                    div()
                        .id(SharedString::from(format!("browser-saved-login-{idx}")))
                        .w_full()
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .bg(ob.bg_control())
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
                                .text_color(ob.text_primary())
                                .child(hint),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("browser-autofill-login-{idx}")))
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(5.0))
                                .bg(ob.accent())
                                .cursor_pointer()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xFFFFFF))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.autofill_saved_login(cred_id.clone(), cx);
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(if is_zh { "自动填充" } else { "Autofill" }),
                        ),
                );
            }
        }

        let user_active = self.active_input == ActiveBrowserInput::SaveLoginUsername;
        let pass_active = self.active_input == ActiveBrowserInput::SaveLoginPassword;
        let user_text = if self.opencode_ui.save_login_username_draft.is_empty() {
            if is_zh { "用户名或邮箱" } else { "Username or email" }.to_string()
        } else {
            self.opencode_ui.save_login_username_draft.clone()
        };
        let pass_masked = if self.opencode_ui.save_login_password_draft.is_empty() {
            if is_zh { "密码" } else { "Password" }.to_string()
        } else {
            "•".repeat(self.opencode_ui.save_login_password_draft.chars().count().min(28))
        };

        let card = div()
            .id("browser-saved-logins-card")
            .w(px(336.0))
            .p(px(12.0))
            .rounded(px(10.0))
            .bg(ob.bg_surface())
            .border_1()
            .border_color(ob.border_strong_hairline())
            .shadow_lg()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .child(if is_zh { "已保存的登录信息" } else { "Saved Logins" }),
                    )
                    .child(
                        div()
                            .id("browser-saved-logins-sync-settings")
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .text_color(ob.accent_text())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.close_all_browser_popovers();
                                    cx.emit(BrowserWorkspaceEvent::OpenSyncSettings);
                                    cx.notify();
                                    cx.stop_propagation();
                                }),
                            )
                            .child(if is_zh { "同步设置" } else { "Sync settings" }),
                    ),
            )
            .child(
                div()
                    .truncate()
                    .text_size(px(11.0))
                    .text_color(ob.text_muted())
                    .child(origin_label),
            )
            .child(list_col)
            .when(vault_unlocked, |c| {
                c.child(oc_divider(ob))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_secondary())
                            .child(if is_zh {
                                "保存当前站点账号密码"
                            } else {
                                "Save login for this site"
                            }),
                    )
                    .child(
                        div()
                            .id("browser-save-login-user")
                            .w_full()
                            .h(px(28.0))
                            .px(px(8.0))
                            .rounded(px(6.0))
                            .bg(ob.bg_control())
                            .border_1()
                            .border_color(if user_active {
                                ob.accent()
                            } else {
                                ob.border_hairline()
                            })
                            .flex()
                            .items_center()
                            .cursor_text()
                            .text_size(px(12.0))
                            .text_color(if self.opencode_ui.save_login_username_draft.is_empty() {
                                ob.text_muted()
                            } else {
                                ob.text_primary()
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    this.set_active_input(
                                        ActiveBrowserInput::SaveLoginUsername,
                                        Some(window),
                                        cx,
                                    );
                                    cx.stop_propagation();
                                }),
                            )
                            .child(user_text),
                    )
                    .child(
                        div()
                            .id("browser-save-login-pass")
                            .w_full()
                            .h(px(28.0))
                            .px(px(8.0))
                            .rounded(px(6.0))
                            .bg(ob.bg_control())
                            .border_1()
                            .border_color(if pass_active {
                                ob.accent()
                            } else {
                                ob.border_hairline()
                            })
                            .flex()
                            .items_center()
                            .cursor_text()
                            .text_size(px(12.0))
                            .text_color(if self.opencode_ui.save_login_password_draft.is_empty() {
                                ob.text_muted()
                            } else {
                                ob.text_primary()
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    this.set_active_input(
                                        ActiveBrowserInput::SaveLoginPassword,
                                        Some(window),
                                        cx,
                                    );
                                    cx.stop_propagation();
                                }),
                            )
                            .child(pass_masked),
                    )
                    .child(
                        div()
                            .id("browser-save-login-submit")
                            .w_full()
                            .h(px(28.0))
                            .rounded(px(6.0))
                            .bg(ob.accent())
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xFFFFFF))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.save_current_origin_login(cx);
                                    cx.stop_propagation();
                                }),
                            )
                            .child(if is_zh {
                                "保存并同步到账号"
                            } else {
                                "Save & Sync to Account"
                            }),
                    )
            })
            .when_some(self.saved_login_status.clone(), |c, msg| {
                c.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(ob.success())
                        .child(msg),
                )
            })
            .when_some(self.saved_login_error.clone(), |c, err| {
                c.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(ob.danger())
                        .child(err),
                )
            });

        Some(
            deferred(
                div()
                    .id("browser-saved-logins-backdrop")
                    .absolute()
                    .inset_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.opencode_ui.saved_logins_popover_open = false;
                            this.opencode_ui.save_login_password_draft.clear();
                            if matches!(
                                this.active_input,
                                ActiveBrowserInput::SaveLoginUsername
                                    | ActiveBrowserInput::SaveLoginPassword
                            ) {
                                this.assign_active_input(ActiveBrowserInput::None);
                            }
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(top_offset))
                            .right(px(84.0))
                            .child(card),
                    ),
            )
            .with_priority(75)
            .into_any_element(),
        )
    }

    /// Renders OpenCode's exact 220px `...` Options popover and nested `More tools` submenu (`options.luau`).
    pub(crate) fn render_opencode_options_menu(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.page_menu_open {
            return None;
        }
        let platform = BrowserShortcutPlatform::current();
        let cef_tab = self.active_cef_tab_state();
        let url = cef_tab
            .as_ref()
            .filter(|t| !t.url.is_empty())
            .map(|t| t.url.clone())
            .unwrap_or_else(|| self.current_url.clone());
        let has_url = !url.is_empty() && !url.eq_ignore_ascii_case("about:blank");
        let zoom = self.active_zoom_level();
        let zoomed = has_url && (zoom - 1.0).abs() > 0.001;
        let pct_label = format!("{}%", (zoom * 100.0).round() as i32);
        let can_add_tab = self.session.tabs.len() < BROWSER_MAX_TABS;
        let can_reopen = self.session.can_reopen();
        let engine_status = self.cef_host.status();
        let engine_badge = match (&self.active_engine, &engine_status) {
            (BrowserEngineKind::CefEngine, EngineStatus::Ready) => {
                if is_zh { "CEF 156 就绪" } else { "CEF 156 Ready" }
            }
            (BrowserEngineKind::CefEngine, EngineStatus::NotInstalled) => {
                if is_zh { "下载 CEF 引擎" } else { "Download CEF" }
            }
            (BrowserEngineKind::CefEngine, EngineStatus::Downloading { .. }) => {
                if is_zh { "下载中…" } else { "Downloading…" }
            }
            (BrowserEngineKind::CefEngine, EngineStatus::Connecting | EngineStatus::Installed) => {
                if is_zh { "CEF 连接中…" } else { "CEF Starting…" }
            }
            (BrowserEngineKind::CefEngine, _) => {
                if is_zh { "CEF 引擎设置" } else { "CEF Engine" }
            }
            (BrowserEngineKind::RustCdp, _) => "Rust CDP",
            (BrowserEngineKind::WkWebView, _) => {
                if is_zh { "原生 WebKit 就绪" } else { "Native WebKit Ready" }
            }
        };
        let top_offset = BROWSER_FULL_TOP_HEIGHT_PX + BROWSER_ADDRESS_ROW_HEIGHT_PX + 2.0;

        let main_menu = div()
            .id("browser-options-menu")
            .w(px(220.0))
            .p(px(4.0))
            .rounded(px(8.0))
            .bg(ob.bg_surface())
            .border_1()
            .border_color(ob.border_strong_hairline())
            .shadow_lg()
            .flex()
            .flex_col()
            .gap(px(1.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            // Find in page
            .child(oc_menu_row(
                "browser-menu-find",
                if is_zh { "在页面中查找" } else { "Find in page" },
                Some(if cfg!(target_os = "macos") { "⌘F" } else { "Ctrl+F" }),
                has_url,
                false,
                false,
                ob,
                cx.listener(|this, _, window, cx| {
                    this.close_all_browser_popovers();
                    this.open_find_bar(Some(window), cx);
                    cx.stop_propagation();
                }),
            ))
            // Inline Zoom row (`options.luau:100-156`)
            .child(
                div()
                    .id("browser-menu-zoom")
                    .w_full()
                    .h(px(28.0))
                    .pl(px(10.0))
                    .pr(px(6.0))
                    .flex()
                    .items_center()
                    .gap(px(3.0))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(12.5))
                            .text_color(ob.text_primary())
                            .child(if is_zh { "缩放" } else { "Zoom" }),
                    )
                    .child(
                        div()
                            .id("browser-menu-zoom-out")
                            .w(px(22.0))
                            .h(px(22.0))
                            .rounded(px(4.0))
                            .when(has_url, |el| el.cursor_pointer().hover(|s| s.bg(ob.hover())))
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    if has_url {
                                        this.zoom_out(cx);
                                    }
                                    cx.stop_propagation();
                                }),
                            )
                            .child(openbot_browser_icon(
                                OpenBotBrowserIcon::Minus,
                                13.0,
                                if has_url {
                                    ob.text_secondary()
                                } else {
                                    ob.text_dim()
                                },
                            )),
                    )
                    .child(
                        div()
                            .id("browser-menu-zoom-reset")
                            .h(px(22.0))
                            .px(px(4.0))
                            .rounded(px(4.0))
                            .when(zoomed, |el| el.cursor_pointer().hover(|s| s.bg(ob.hover())))
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    if zoomed {
                                        this.zoom_reset(cx);
                                    }
                                    cx.stop_propagation();
                                }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(if zoomed {
                                        ob.text_primary()
                                    } else {
                                        ob.text_muted()
                                    })
                                    .child(pct_label),
                            ),
                    )
                    .child(
                        div()
                            .id("browser-menu-zoom-in")
                            .w(px(22.0))
                            .h(px(22.0))
                            .rounded(px(4.0))
                            .when(has_url, |el| el.cursor_pointer().hover(|s| s.bg(ob.hover())))
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    if has_url {
                                        this.zoom_in(cx);
                                    }
                                    cx.stop_propagation();
                                }),
                            )
                            .child(openbot_browser_icon(
                                OpenBotBrowserIcon::Plus,
                                13.0,
                                if has_url {
                                    ob.text_secondary()
                                } else {
                                    ob.text_dim()
                                },
                            )),
                    ),
            )
            // Copy link
            .child(oc_menu_row(
                "browser-menu-copy",
                if is_zh { "复制链接" } else { "Copy link" },
                None,
                has_url,
                false,
                false,
                ob,
                cx.listener({
                    let link = url.clone();
                    move |this, _, _, cx| {
                        this.close_all_browser_popovers();
                        cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
                        this.status_banner = Some(if is_zh {
                            "已复制页面链接".to_string()
                        } else {
                            "Copied link to clipboard".to_string()
                        });
                        cx.notify();
                        cx.stop_propagation();
                    }
                }),
            ))
            // Add page to chat
            .child(oc_menu_row(
                "browser-menu-add-page",
                if is_zh {
                    "将页面添加到对话"
                } else {
                    "Add page to chat"
                },
                None,
                has_url,
                false,
                false,
                ob,
                cx.listener({
                    let link = url.clone();
                    let title = self.page_title.clone();
                    move |this, _, _, cx| {
                        this.close_all_browser_popovers();
                        let snippet = if title.is_empty() {
                            link.clone()
                        } else {
                            format!("[{title}]({link})")
                        };
                        if !this.dock.draft.is_empty() {
                            this.dock.draft.push(' ');
                        }
                        this.dock.draft.push_str(&snippet);
                        this.dock.tucked = false;
                        cx.notify();
                        cx.stop_propagation();
                    }
                }),
            ))
            .child(oc_divider(ob))
            // Bookmarks popover trigger
            .child(oc_menu_row(
                "browser-menu-bookmarks",
                if is_zh { "书签" } else { "Bookmarks" },
                None,
                true,
                false,
                false,
                ob,
                cx.listener(|this, _, _, cx| {
                    this.close_all_browser_popovers();
                    this.opencode_ui.bookmarks_popover_open = true;
                    cx.notify();
                    cx.stop_propagation();
                }),
            ))
            // Saved logins / passwords popover trigger
            .child(oc_menu_row(
                "browser-menu-saved-logins",
                if is_zh { "已保存的密码" } else { "Saved passwords" },
                None,
                true,
                false,
                false,
                ob,
                cx.listener(|this, _, _, cx| {
                    this.close_all_browser_popovers();
                    this.opencode_ui.saved_logins_popover_open = true;
                    this.refresh_saved_logins_for_current_origin(cx);
                    cx.notify();
                    cx.stop_propagation();
                }),
            ))
            // Downloads popover trigger
            .child(oc_menu_row(
                "browser-menu-downloads",
                if is_zh { "下载记录" } else { "Downloads" },
                None,
                true,
                false,
                false,
                ob,
                cx.listener(|this, _, _, cx| {
                    this.close_all_browser_popovers();
                    this.opencode_ui.downloads_popover_open = true;
                    cx.notify();
                    cx.stop_propagation();
                }),
            ))
            // More tools > submenu trigger
            .child(oc_menu_row(
                "browser-menu-more",
                if is_zh { "更多工具" } else { "More tools" },
                None,
                true,
                false,
                true,
                ob,
                cx.listener(|this, _, _, cx| {
                    this.opencode_ui.options_more_tools_open =
                        !this.opencode_ui.options_more_tools_open;
                    cx.notify();
                    cx.stop_propagation();
                }),
            ))
            .child(oc_divider(ob))
            // Account browser sync shortcut
            .child(oc_menu_row(
                "browser-menu-account-sync",
                if is_zh {
                    "账号浏览器同步"
                } else {
                    "Account browser sync"
                },
                None,
                true,
                false,
                false,
                ob,
                cx.listener(|this, _, _, cx| {
                    this.close_all_browser_popovers();
                    cx.emit(BrowserWorkspaceEvent::OpenSyncSettings);
                    cx.notify();
                    cx.stop_propagation();
                }),
            ))
            // Browser settings (opens Settings > Browser, matching OpenCode options.luau)
            .child(oc_menu_row(
                "browser-menu-settings",
                if is_zh {
                    format!("浏览器设置 · {engine_badge}")
                } else {
                    format!("Browser settings · {engine_badge}")
                },
                None,
                true,
                false,
                false,
                ob,
                cx.listener(|this, _, _, cx| {
                    this.close_all_browser_popovers();
                    cx.emit(BrowserWorkspaceEvent::OpenBrowserSettings);
                    cx.notify();
                    cx.stop_propagation();
                }),
            ))
            .child(oc_menu_row(
                "browser-pm-back-chat",
                if is_zh { "返回聊天" } else { "Back to chat" },
                None,
                true,
                false,
                false,
                ob,
                cx.listener(|this, _, _, cx| {
                    this.request_back_to_chat(true, cx);
                    cx.stop_propagation();
                }),
            ));

        let more_tools_submenu = self.opencode_ui.options_more_tools_open.then(|| {
            let link_ext = url.clone();
            div()
                .id("browser-more-tools-menu")
                .w(px(228.0))
                .p(px(4.0))
                .rounded(px(8.0))
                .bg(ob.bg_surface())
                .border_1()
                .border_color(ob.border_strong_hairline())
                .shadow_lg()
                .flex()
                .flex_col()
                .gap(px(1.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(oc_menu_row(
                    "browser-more-toolbar",
                    if is_zh {
                        "切换设备仿真工具栏"
                    } else {
                        "Toggle device toolbar"
                    },
                    Some(if cfg!(target_os = "macos") {
                        "⇧⌘M"
                    } else {
                        "Ctrl+Shift+M"
                    }),
                    true,
                    self.opencode_ui.device_toolbar_open
                        || cef_tab.as_ref().is_some_and(|t| t.device.is_some()),
                    false,
                    ob,
                    cx.listener(|this, _, _, cx| {
                        this.close_all_browser_popovers();
                        this.toggle_device_toolbar(cx);
                        cx.stop_propagation();
                    }),
                ))
                .child(oc_menu_row(
                    "browser-more-external",
                    if is_zh {
                        "在系统浏览器中打开"
                    } else {
                        "Open in system browser"
                    },
                    None,
                    has_url,
                    false,
                    false,
                    ob,
                    cx.listener(move |this, _, _, cx| {
                        this.close_all_browser_popovers();
                        let _ = open_external_url_in_system_browser(&link_ext);
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ))
                .child(oc_menu_row(
                    "browser-more-hard-reload",
                    if is_zh { "强制重新加载" } else { "Hard reload" },
                    Some(if cfg!(target_os = "macos") {
                        "⇧⌘R"
                    } else {
                        "Ctrl+Shift+R"
                    }),
                    has_url,
                    false,
                    false,
                    ob,
                    cx.listener(|this, _, _, cx| {
                        this.close_all_browser_popovers();
                        this.hard_reload(cx);
                        cx.stop_propagation();
                    }),
                ))
                .child(oc_menu_row(
                    "browser-more-clear-history",
                    if is_zh {
                        "清除浏览历史"
                    } else {
                        "Clear browsing history"
                    },
                    None,
                    true,
                    false,
                    false,
                    ob,
                    cx.listener(|this, _, _, cx| {
                        this.close_all_browser_popovers();
                        this.clear_browsing_history(cx);
                        cx.stop_propagation();
                    }),
                ))
                .child(oc_divider(ob))
                .child(oc_menu_row(
                    "browser-pm-new-tab",
                    if is_zh { "新建标签页" } else { "New tab" },
                    Some(browser_shortcut_glyph(
                        BrowserShortcutName::NewTab,
                        platform,
                    )),
                    can_add_tab,
                    false,
                    false,
                    ob,
                    cx.listener(|this, _, window, cx| {
                        let _ = this.open_new_tab(None, None, true, Some(window), cx);
                        cx.stop_propagation();
                    }),
                ))
                .child(oc_menu_row(
                    "browser-pm-reopen",
                    if is_zh {
                        "重新打开关闭的标签页"
                    } else {
                        "Reopen closed tab"
                    },
                    Some(browser_shortcut_glyph(
                        BrowserShortcutName::Reopen,
                        platform,
                    )),
                    can_reopen,
                    false,
                    false,
                    ob,
                    cx.listener(|this, _, _, cx| {
                        this.reopen_closed_tab(cx);
                        cx.stop_propagation();
                    }),
                ))
                .child(oc_menu_row(
                    "browser-pm-teach",
                    if is_zh { "演示并录制任务" } else { "Teach a task" },
                    None,
                    true,
                    self.teach.is_active(),
                    false,
                    ob,
                    cx.listener(|this, _, _, cx| {
                        this.close_all_browser_popovers();
                        this.open_teach_bar(cx);
                        cx.stop_propagation();
                    }),
                ))
                .child(oc_menu_row(
                    "browser-pm-inspector",
                    if is_zh {
                        "开发者 / 脚本 / 会话抽屉"
                    } else {
                        "Browser tools drawer"
                    },
                    None,
                    true,
                    self.inspector_open,
                    false,
                    ob,
                    cx.listener(|this, _, _, cx| {
                        this.close_all_browser_popovers();
                        this.inspector_open = !this.inspector_open;
                        cx.emit(BrowserWorkspaceEvent::TabsUpdated);
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ))
        });

        Some(
            deferred(
                div()
                    .id("browser-page-menu-backdrop")
                    .absolute()
                    .inset_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.page_menu_open = false;
                            this.opencode_ui.options_more_tools_open = false;
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(top_offset))
                            .right(px(12.0))
                            .flex()
                            .items_start()
                            .gap(px(6.0))
                            .when_some(more_tools_submenu, |row, sub| row.child(sub))
                            .child(main_menu),
                    ),
            )
            .with_priority(70)
            .into_any_element(),
        )
    }

    /// Renders OpenCode's Device Preset, More Devices, and Scale popovers (`device.luau`).
    pub(crate) fn render_opencode_device_popovers(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let preset_open = self.opencode_ui.device_preset_menu_open;
        let scale_open = self.opencode_ui.device_scale_menu_open;
        if !preset_open && !scale_open {
            return None;
        }
        let cef_tab = self.active_cef_tab_state();
        let current_device = cef_tab.as_ref().and_then(|t| t.device.as_ref());
        let selected_preset = current_device.and_then(|d| d.preset.as_deref());
        let current_scale = current_device.and_then(|d| d.scale);
        let top_offset = BROWSER_FULL_TOP_HEIGHT_PX + BROWSER_ADDRESS_ROW_HEIGHT_PX + 38.0;

        let card: AnyElement = if preset_open {
            let mut primary = div()
                .id("browser-viewport-preset-menu")
                .w(px(220.0))
                .p(px(4.0))
                .rounded(px(10.0))
                .bg(ob.bg_surface())
                .border_1()
                .border_color(ob.border_strong_hairline())
                .shadow_lg()
                .flex()
                .flex_col()
                .gap(px(1.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(oc_menu_row(
                    "vp-auto",
                    if is_zh { "自适应" } else { "Responsive" },
                    None,
                    true,
                    current_device.is_none(),
                    false,
                    ob,
                    cx.listener(|this, _, _, cx| {
                        this.select_device_preset(None, cx);
                        cx.stop_propagation();
                    }),
                ));

            for p in QUICK_DEVICE_PRESETS {
                let id = p.id;
                let checked = selected_preset == Some(id);
                primary = primary.child(oc_menu_row(
                    SharedString::from(format!("vp-{id}")),
                    format!("{} ({}×{})", p.label, p.width, p.height),
                    None,
                    true,
                    checked,
                    false,
                    ob,
                    cx.listener(move |this, _, _, cx| {
                        this.select_device_preset(Some(id), cx);
                        cx.stop_propagation();
                    }),
                ));
            }
            primary = primary.child(oc_divider(ob)).child(oc_menu_row(
                "vp-more-devices",
                if is_zh { "更多设备" } else { "More devices" },
                None,
                true,
                false,
                true,
                ob,
                cx.listener(|this, _, _, cx| {
                    this.opencode_ui.device_more_menu_open = !this.opencode_ui.device_more_menu_open;
                    cx.notify();
                    cx.stop_propagation();
                }),
            ));

            let more_card = self.opencode_ui.device_more_menu_open.then(|| {
                let mut col = div()
                    .id("browser-viewport-more-menu")
                    .w(px(230.0))
                    .max_h(px(340.0))
                    .overflow_y_scroll()
                    .p(px(4.0))
                    .rounded(px(10.0))
                    .bg(ob.bg_surface())
                    .border_1()
                    .border_color(ob.border_strong_hairline())
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
                for p in MORE_DEVICE_PRESETS {
                    let id = p.id;
                    let checked = selected_preset == Some(id);
                    col = col.child(oc_menu_row(
                        SharedString::from(format!("vp-{id}")),
                        format!("{} ({}×{})", p.label, p.width, p.height),
                        None,
                        true,
                        checked,
                        false,
                        ob,
                        cx.listener(move |this, _, _, cx| {
                            this.select_device_preset(Some(id), cx);
                            cx.stop_propagation();
                        }),
                    ));
                }
                col
            });

            div()
                .absolute()
                .top(px(top_offset))
                .left(px(12.0))
                .flex()
                .items_start()
                .gap(px(6.0))
                .child(primary)
                .when_some(more_card, |row, m| row.child(m))
                .into_any_element()
        } else {
            let mut col = div()
                .id("browser-viewport-scale-menu")
                .w(px(150.0))
                .p(px(4.0))
                .rounded(px(9.0))
                .bg(ob.bg_surface())
                .border_1()
                .border_color(ob.border_strong_hairline())
                .shadow_lg()
                .flex()
                .flex_col()
                .gap(px(1.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(oc_menu_row(
                    "vp-scale-fit",
                    if is_zh { "自适应" } else { "Fit" },
                    None,
                    true,
                    current_scale.is_none(),
                    false,
                    ob,
                    cx.listener(|this, _, _, cx| {
                        this.select_device_scale(None, cx);
                        cx.stop_propagation();
                    }),
                ))
                .child(oc_divider(ob));
            for &factor in DEVICE_SCALE_OPTIONS {
                let checked = current_scale.is_some_and(|s| (s - factor).abs() < 0.001);
                col = col.child(oc_menu_row(
                    SharedString::from(format!("vp-scale-{}", (factor * 100.0) as u32)),
                    format!("{}%", (factor * 100.0).round() as i32),
                    None,
                    true,
                    checked,
                    false,
                    ob,
                    cx.listener(move |this, _, _, cx| {
                        this.select_device_scale(Some(factor), cx);
                        cx.stop_propagation();
                    }),
                ));
            }
            div()
                .absolute()
                .top(px(top_offset))
                .left(px(260.0))
                .child(col)
                .into_any_element()
        };

        Some(
            deferred(
                div()
                    .id("browser-device-popover-backdrop")
                    .absolute()
                    .inset_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.opencode_ui.device_preset_menu_open = false;
                            this.opencode_ui.device_more_menu_open = false;
                            this.opencode_ui.device_scale_menu_open = false;
                            cx.notify();
                        }),
                    )
                    .child(card),
            )
            .with_priority(74)
            .into_any_element(),
        )
    }

    /// Renders OpenCode's Omnibox suggestions popover with SQLite frecency search, bold query
    /// match spans (`highlight_matches`), punycode display, and per-row `×` forget button.
    pub(crate) fn render_opencode_address_suggestions(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.address_suggestions_open {
            return None;
        }
        let query = self.url_input.trim().to_string();
        let rows = self.current_address_suggestions();
        let sqlite_hits: Vec<HistoryVisit> = if query.is_empty() {
            self.cef_host.recent_history(6)
        } else {
            self.cef_host.search_history(&query, 6)
        };
        if rows.is_empty() && sqlite_hits.is_empty() {
            return None;
        }

        let active_idx = self.address_suggestion_active_idx;
        let top_offset = BROWSER_FULL_TOP_HEIGHT_PX + BROWSER_ADDRESS_ROW_HEIGHT_PX + 2.0;

        let mut list = div()
            .id("browser-address-suggestions-menu")
            .w_full()
            .max_w(px(720.0))
            .p(px(6.0))
            .rounded(px(12.0))
            .bg(ob.bg_surface())
            .border_1()
            .border_color(ob.border_strong_hairline())
            .shadow_lg()
            .flex()
            .flex_col()
            .gap(px(2.0));

        let mut seen_urls = std::collections::HashSet::new();

        for (idx, row) in rows.into_iter().enumerate() {
            seen_urls.insert(row.url.clone());
            let is_sel = active_idx == Some(idx);
            let row_clone = row.clone();
            let icon = match row.kind {
                BrowserSuggestionKind::Tab | BrowserSuggestionKind::Url => {
                    OpenBotBrowserIcon::Globe2
                }
                BrowserSuggestionKind::History => OpenBotBrowserIcon::Clock3,
                BrowserSuggestionKind::Search => OpenBotBrowserIcon::Search,
            };
            let is_tab = row.kind == BrowserSuggestionKind::Tab;
            let is_history = row.kind == BrowserSuggestionKind::History;
            let forget_url = row.url.clone();

            list = list.child(
                div()
                    .id(SharedString::from(format!("browser-suggest-row-{idx}")))
                    .w_full()
                    .h(px(30.0))
                    .pl(px(8.0))
                    .pr(px(4.0))
                    .rounded(px(6.0))
                    .bg(if is_sel {
                        ob.bg_control_active()
                    } else {
                        transparent()
                    })
                    .hover(|s| s.bg(ob.hover()))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.choose_address_suggestion(&row_clone, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .child(openbot_browser_icon(icon, 14.0, ob.text_secondary()))
                    .child(render_highlighted_text(&row.title, &query, ob.text_primary()))
                    .when_some(row.detail, |el, detail| {
                        el.child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(12.0))
                                .text_color(ob.text_muted())
                                .child(detail),
                        )
                    })
                    .when(is_tab, |el| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .ml_auto()
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded_full()
                                .border_1()
                                .border_color(ob.border_strong_hairline())
                                .text_size(px(11.0))
                                .text_color(ob.text_muted())
                                .child(if is_zh { "切换到标签页" } else { "Switch to tab" }),
                        )
                    })
                    .when(is_history, |el| {
                        el.child(
                            div()
                                .id(SharedString::from(format!("browser-suggest-forget-{idx}")))
                                .w(px(22.0))
                                .h(px(22.0))
                                .ml_auto()
                                .rounded(px(4.0))
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.forget_history_url(&forget_url, cx);
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(openbot_browser_icon(
                                    OpenBotBrowserIcon::CloseX,
                                    11.0,
                                    ob.text_muted(),
                                )),
                        )
                    }),
            );
        }

        // Append additional SQLite frecency history hits not already in session suggestions.
        for (h_idx, visit) in sqlite_hits.into_iter().enumerate() {
            if seen_urls.contains(&visit.url) {
                continue;
            }
            let open_url = visit.url.clone();
            let forget_url = visit.url.clone();
            let shown_url = bare_url(&visit.url);
            let title_text = if visit.title.is_empty() {
                shown_url.clone()
            } else {
                visit.title.clone()
            };
            list = list.child(
                div()
                    .id(SharedString::from(format!("browser-sqlite-hit-{h_idx}")))
                    .w_full()
                    .h(px(30.0))
                    .pl(px(8.0))
                    .pr(px(4.0))
                    .rounded(px(6.0))
                    .hover(|s| s.bg(ob.hover()))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.address_suggestions_open = false;
                            this.assign_active_input(ActiveBrowserInput::None);
                            this.navigate(&open_url, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::Clock3,
                        14.0,
                        ob.text_secondary(),
                    ))
                    .child(render_highlighted_text(&title_text, &query, ob.text_primary()))
                    .when(!visit.title.is_empty(), |el| {
                        el.child(div().text_size(px(12.0)).text_color(ob.text_muted()).child("—"))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(px(12.0))
                                    .text_color(ob.text_muted())
                                    .child(shown_url),
                            )
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!("browser-sqlite-forget-{h_idx}")))
                            .w(px(22.0))
                            .h(px(22.0))
                            .ml_auto()
                            .rounded(px(4.0))
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.forget_history_url(&forget_url, cx);
                                    cx.stop_propagation();
                                }),
                            )
                            .child(openbot_browser_icon(
                                OpenBotBrowserIcon::CloseX,
                                11.0,
                                ob.text_muted(),
                            )),
                    ),
            );
        }

        Some(
            deferred(
                div()
                    .id("browser-suggestions-backdrop")
                    .absolute()
                    .inset_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.address_suggestions_open = false;
                            this.address_suggestion_active_idx = None;
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(top_offset))
                            .left(px(102.0))
                            .right(px(52.0))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(list),
                    ),
            )
            .with_priority(60)
            .into_any_element(),
        )
    }

    /// Renders OpenCode's New Tab Home Page (`panel.luau:468-499`):
    /// top 5 recent visits from SQLite history, or centered Globe + "Open a page" prompt.
    pub(crate) fn render_opencode_home_page(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let bookmarks = self.cef_host.list_bookmarks();
        let mut visits = self.cef_host.recent_history(5);
        if visits.is_empty() {
            for h in self.session.history.iter().take(5) {
                visits.push(HistoryVisit {
                    url: h.url.clone(),
                    title: h.title.clone(),
                    favicon: None,
                    visit_count: h.visits as u64,
                    last_visited_ms: 0,
                });
            }
        }

        if visits.is_empty() && bookmarks.is_empty() {
            return div()
                .id("browser-home")
                .flex_1()
                .size_full()
                .bg(ob.bg_canvas())
                .flex()
                .flex_col()
                .items_center()
                .pt(px(80.0))
                .px(px(24.0))
                .gap(px(14.0))
                .on_any_mouse_down(cx.listener(|this, _, _, cx| {
                    if this.close_all_browser_popovers() {
                        cx.notify();
                    }
                }))
                .child(openbot_browser_icon(
                    OpenBotBrowserIcon::Globe2,
                    22.0,
                    ob.text_muted(),
                ))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_primary())
                        .child(if is_zh { "打开网页" } else { "Open a page" }),
                )
                .child(
                    div()
                        .max_w(px(360.0))
                        .text_size(px(12.5))
                        .text_color(ob.text_secondary())
                        .text_center()
                        .child(if is_zh {
                            "在上方地址栏输入网址或搜索词，即可在内置 Fabushi 浏览器中浏览并与 AI 协作。"
                        } else {
                            "Enter an address or search query above to browse and co-browse with Fabushi AI."
                        }),
                )
                .child(self.render_login_import_home_cta(ob, is_zh, cx))
                .into_any_element();
        }

        let mut bookmarks_wrap = div().w_full().flex().flex_wrap().gap(px(6.0));
        for (idx, bm) in bookmarks.iter().take(8).enumerate() {
            let open_url = bm.url.clone();
            let label = if bm.title.trim().is_empty() {
                bare_url(&bm.url)
            } else {
                bm.title.clone()
            };
            bookmarks_wrap = bookmarks_wrap.child(
                div()
                    .id(SharedString::from(format!("browser-home-bm-{idx}")))
                    .max_w(px(176.0))
                    .h(px(28.0))
                    .px(px(9.0))
                    .rounded_full()
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .hover(|s| s.bg(ob.bg_control_hover()))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.navigate(&open_url, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::StarFilled,
                        11.0,
                        ob.accent(),
                    ))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(12.0))
                            .text_color(ob.text_primary())
                            .child(label),
                    ),
            );
        }

        let mut rows_col = div().w_full().flex().flex_col().gap(px(4.0));
        for (idx, v) in visits.iter().take(5).enumerate() {
            let open_url = v.url.clone();
            let shown_url = bare_url(&v.url);
            rows_col = rows_col.child(
                div()
                    .id(SharedString::from(format!("browser-recent-{idx}")))
                    .w_full()
                    .h(px(30.0))
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .hover(|s| s.bg(ob.hover()))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.navigate(&open_url, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::Globe2,
                        15.0,
                        ob.text_secondary(),
                    ))
                    .when(!v.title.is_empty(), |r| {
                        r.child(
                            div()
                                .max_w(px(300.0))
                                .truncate()
                                .text_size(px(13.0))
                                .text_color(ob.text_primary())
                                .child(v.title.clone()),
                        )
                        .child(div().text_size(px(12.5)).text_color(ob.text_muted()).child("-"))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(12.5))
                            .text_color(ob.text_muted())
                            .child(shown_url),
                    ),
            );
        }

        let has_bookmarks = !bookmarks.is_empty();
        let has_visits = !visits.is_empty();

        div()
            .id("browser-home")
            .flex_1()
            .size_full()
            .bg(ob.bg_canvas())
            .flex()
            .flex_col()
            .items_center()
            .pt(px(48.0))
            .px(px(24.0))
            .on_any_mouse_down(cx.listener(|this, _, _, cx| {
                if this.close_all_browser_popovers() {
                    cx.notify();
                }
            }))
            .child(
                div()
                    .w_full()
                    .max_w(px(580.0))
                    .flex()
                    .flex_col()
                    .gap(px(16.0))
                    .when(has_bookmarks, |col| {
                        col.child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .px(px(8.0))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_size(px(13.0))
                                                .text_color(ob.text_secondary())
                                                .child(if is_zh { "已同步书签" } else { "Bookmarks" }),
                                        )
                                        .when(!has_visits, |row| {
                                            row.child(self.render_login_import_home_cta(ob, is_zh, cx))
                                        }),
                                )
                                .child(div().px(px(6.0)).child(bookmarks_wrap)),
                        )
                    })
                    .when(has_visits, |col| {
                        col.child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .px(px(8.0))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .text_size(px(13.0))
                                                .text_color(ob.text_secondary())
                                                .child(if is_zh { "最近访问" } else { "Recent" }),
                                        )
                                        .child(self.render_login_import_home_cta(ob, is_zh, cx)),
                                )
                                .child(rows_col),
                        )
                    }),
            )
            .into_any_element()
    }

    /// Renders OpenCode's plain-language Load Failure Page (`failure.luau::renderPage`).
    pub(crate) fn render_opencode_load_failure_page(
        &self,
        load_error: &str,
        url: &str,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let info = LoadFailureInfo::classify(load_error);
        let icon_kind = if info.kind == LoadFailureKind::Insecure {
            OpenBotBrowserIcon::ShieldAlert
        } else {
            OpenBotBrowserIcon::Globe2
        };
        let icon_color = if info.kind == LoadFailureKind::Insecure {
            ob.warning()
        } else {
            ob.text_muted()
        };
        let is_loopback_insecure = info.kind == LoadFailureKind::Insecure
            && (url.contains("localhost") || url.contains("127.0.0.1") || url.contains("[::1]"));
        let ext_url = url.to_string();

        div()
            .id("browser-failed-page")
            .flex_1()
            .size_full()
            .bg(ob.bg_canvas())
            .px(px(24.0))
            .pb(px(120.0))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.0))
            .child(openbot_browser_icon(icon_kind, 22.0, icon_color))
            .child(
                div()
                    .text_size(px(13.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ob.text_primary())
                    .child(info.title(is_zh)),
            )
            .child(
                div()
                    .max_w(px(360.0))
                    .text_size(px(12.5))
                    .text_color(ob.text_secondary())
                    .text_center()
                    .child(info.description(is_zh)),
            )
            .child(
                div()
                    .mt(px(8.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .when(info.reload, |row| {
                        row.child(
                            div()
                                .id("browser-failed-reload")
                                .h(px(30.0))
                                .px(px(14.0))
                                .rounded(px(6.0))
                                .bg(ob.bg_control())
                                .border_1()
                                .border_color(ob.border_strong_hairline())
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.reload(cx);
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_primary())
                                        .child(if is_zh { "重新加载" } else { "Reload" }),
                                ),
                        )
                    })
                    .when(is_loopback_insecure, |row| {
                        row.child(
                            div()
                                .id("browser-failed-external")
                                .h(px(30.0))
                                .px(px(14.0))
                                .rounded(px(6.0))
                                .hover(|s| s.bg(ob.hover()))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    let _ = open_external_url_in_system_browser(&ext_url);
                                    cx.stop_propagation();
                                })
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .text_color(ob.text_secondary())
                                        .child(if is_zh {
                                            "在系统浏览器中打开"
                                        } else {
                                            "Open in system browser"
                                        }),
                                ),
                        )
                    }),
            )
            .when_some(info.code, |col, code| {
                col.child(
                    div()
                        .id("browser-failed-code")
                        .mt(px(12.0))
                        .text_size(px(11.0))
                        .text_color(ob.text_muted())
                        .child(code),
                )
            })
            .into_any_element()
    }

    /// Renders OpenCode's in-pane modals (JS alert/confirm/prompt/beforeunload & HTTP Basic Auth).
    pub(crate) fn render_opencode_modals(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let cef_tab = self.active_cef_tab_state()?;
        let tab_id = cef_tab.id;

        // 1. JS Dialog Modal (`alert`, `confirm`, `prompt`, `beforeunload`)
        if let Some(dialog) = cef_tab.prompts.dialog.open() {
            let dlg_id = dialog.id;
            let kind = dialog.kind;
            let origin = host_of(&dialog.origin);
            let title = match (kind, is_zh) {
                (DialogKind::Leave, true) => "要离开此网站吗？".to_string(),
                (DialogKind::Leave, false) => "Leave site?".to_string(),
                (_, true) => format!("{} 显示：", if origin.is_empty() { "此页面" } else { &origin }),
                (_, false) => format!(
                    "{} says",
                    if origin.is_empty() { "This page" } else { &origin }
                ),
            };
            let body = if kind == DialogKind::Leave && dialog.message.trim().is_empty() {
                if is_zh {
                    "系统可能不会保存您所做的更改。"
                } else {
                    "Changes you made may not be saved."
                }
                .to_string()
            } else {
                dialog.message.clone()
            };
            let show_cancel = kind != DialogKind::Alert;
            let show_input = kind == DialogKind::Prompt;
            let show_stop = cef_tab.prompts.dialog.repeat();
            let prompt_active = self.active_input == ActiveBrowserInput::DialogPrompt;
            let prompt_text = if self.opencode_ui.dialog_last_id == Some(dlg_id) {
                self.opencode_ui.dialog_prompt_draft.clone()
            } else {
                dialog.default_text.clone()
            };
            let ok_label = match (kind, is_zh) {
                (DialogKind::Leave, true) => "离开",
                (DialogKind::Leave, false) => "Leave",
                (_, true) => "确定",
                (_, false) => "OK",
            };
            let cancel_label = match (kind, is_zh) {
                (DialogKind::Leave, true) => "留在此页",
                (DialogKind::Leave, false) => "Stay",
                (_, true) => "取消",
                (_, false) => "Cancel",
            };

            let card = div()
                .id("browser-js-dialog-card")
                .w(px(380.0))
                .max_w(px(420.0))
                .p(px(16.0))
                .rounded(px(10.0))
                .bg(ob.bg_surface())
                .border_1()
                .border_color(ob.border_strong_hairline())
                .shadow_lg()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(ob.text_secondary())
                        .child(body),
                )
                .when(show_input, |col| {
                    col.child(
                        div()
                            .id("browser-dialog-prompt-input")
                            .w_full()
                            .h(px(30.0))
                            .px(px(8.0))
                            .rounded(px(6.0))
                            .bg(ob.bg_control())
                            .border_1()
                            .border_color(if prompt_active {
                                ob.accent()
                            } else {
                                ob.border_strong_hairline()
                            })
                            .cursor_text()
                            .flex()
                            .items_center()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    crate::components::ui::notify_caret_activity();
                                    if this.opencode_ui.dialog_last_id != Some(dlg_id) {
                                        this.opencode_ui.dialog_last_id = Some(dlg_id);
                                        this.opencode_ui.dialog_prompt_draft = prompt_text.clone();
                                    }
                                    this.set_active_input(
                                        ActiveBrowserInput::DialogPrompt,
                                        Some(window),
                                        cx,
                                    );
                                    cx.stop_propagation();
                                }),
                            )
                            .child(crate::components::ui::render_unified_single_line_input(
                                &self.opencode_ui.dialog_prompt_draft,
                                None,
                                "",
                                prompt_active,
                                false,
                                false,
                                12.5,
                                crate::components::ui::ImeAnchorKey::BrowserInput,
                                &self.palette,
                            )),
                    )
                })
                .when(show_stop, |col| {
                    col.child(
                        div()
                            .id("browser-dialog-stop-checkbox")
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.opencode_ui.dialog_stop_checked =
                                        !this.opencode_ui.dialog_stop_checked;
                                    cx.notify();
                                    cx.stop_propagation();
                                }),
                            )
                            .child(
                                div()
                                    .w(px(14.0))
                                    .h(px(14.0))
                                    .rounded(px(3.0))
                                    .bg(if self.opencode_ui.dialog_stop_checked {
                                        ob.accent()
                                    } else {
                                        ob.bg_control()
                                    })
                                    .border_1()
                                    .border_color(ob.border_strong_hairline())
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(self.opencode_ui.dialog_stop_checked, |b| {
                                        b.child(openbot_browser_icon(
                                            OpenBotBrowserIcon::Check,
                                            10.0,
                                            rgb(0xffffff),
                                        ))
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(ob.text_muted())
                                    .child(if is_zh {
                                        "禁止此页面继续弹出对话框"
                                    } else {
                                        "Prevent this page from creating additional dialogs"
                                    }),
                            ),
                    )
                })
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.0))
                        .when(show_cancel, |row| {
                            row.child(
                                div()
                                    .id("browser-dialog-cancel")
                                    .h(px(28.0))
                                    .px(px(12.0))
                                    .rounded(px(6.0))
                                    .bg(ob.bg_control())
                                    .border_1()
                                    .border_color(ob.border_strong_hairline())
                                    .hover(|s| s.bg(ob.hover()))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.answer_active_js_dialog(tab_id, dlg_id, false, cx);
                                            cx.stop_propagation();
                                        }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(ob.text_primary())
                                            .child(cancel_label),
                                    ),
                            )
                        })
                        .child(
                            div()
                                .id("browser-dialog-ok")
                                .h(px(28.0))
                                .px(px(12.0))
                                .rounded(px(6.0))
                                .bg(ob.accent())
                                .hover(|s| s.bg(ob.accent_hover()))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.answer_active_js_dialog(tab_id, dlg_id, true, cx);
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(0xffffff))
                                        .child(ok_label),
                                ),
                        ),
                );

            return Some(
                div()
                    .id("browser-dialog-modal-backdrop")
                    .absolute()
                    .inset_0()
                    .bg(Rgba {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 0.42,
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(card)
                    .into_any_element(),
            );
        }

        // 2. HTTP Basic Authentication Modal (`prompts/view.rs:420-520`)
        if let Some(auth) = cef_tab.prompts.auth.active() {
            let auth_id = auth.challenge.id;
            let failed_prev = cef_tab.prompts.auth.failed();
            let user_active = self.active_input == ActiveBrowserInput::AuthUsername;
            let pass_active = self.active_input == ActiveBrowserInput::AuthPassword;
            let masked_pass: String = "•".repeat(self.opencode_ui.auth_password_draft.chars().count());

            let card = div()
                .id("browser-auth-card")
                .w(px(360.0))
                .p(px(16.0))
                .rounded(px(10.0))
                .bg(ob.bg_surface())
                .border_1()
                .border_color(ob.border_strong_hairline())
                .shadow_lg()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(if is_zh { "需要登录验证" } else { "Sign in" }),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(ob.text_secondary())
                        .child(if auth.challenge.realm.is_empty() {
                            format!("{}:{}", auth.challenge.host, auth.challenge.port)
                        } else {
                            format!("{} — {}", auth.challenge.host, auth.challenge.realm)
                        }),
                )
                .when(failed_prev, |col| {
                    col.child(
                        div()
                            .text_size(px(11.5))
                            .text_color(ob.danger())
                            .child(if is_zh {
                                "用户名或密码不正确，请重试。"
                            } else {
                                "Username or password was not accepted. Try again."
                            }),
                    )
                })
                .child(
                    div()
                        .id("browser-auth-user-input")
                        .w_full()
                        .h(px(30.0))
                        .px(px(8.0))
                        .rounded(px(6.0))
                        .bg(ob.bg_control())
                        .border_1()
                        .border_color(if user_active {
                            ob.accent()
                        } else {
                            ob.border_strong_hairline()
                        })
                        .cursor_text()
                        .flex()
                        .items_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                this.opencode_ui.auth_last_id = Some(auth_id);
                                this.set_active_input(
                                    ActiveBrowserInput::AuthUsername,
                                    Some(window),
                                    cx,
                                );
                                crate::components::ui::notify_caret_activity();
                                cx.stop_propagation();
                            }),
                        )
                        .child(crate::components::ui::render_unified_single_line_input(
                            &self.opencode_ui.auth_username_draft,
                            None,
                            if is_zh { "用户名" } else { "Username" },
                            user_active,
                            false,
                            false,
                            12.5,
                            crate::components::ui::ImeAnchorKey::BrowserInput,
                            &self.palette,
                        )),
                )
                .child(
                    div()
                        .id("browser-auth-pass-input")
                        .w_full()
                        .h(px(30.0))
                        .px(px(8.0))
                        .rounded(px(6.0))
                        .bg(ob.bg_control())
                        .border_1()
                        .border_color(if pass_active {
                            ob.accent()
                        } else {
                            ob.border_strong_hairline()
                        })
                        .cursor_text()
                        .flex()
                        .items_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                crate::components::ui::notify_caret_activity();
                                this.opencode_ui.auth_last_id = Some(auth_id);
                                this.set_active_input(
                                    ActiveBrowserInput::AuthPassword,
                                    Some(window),
                                    cx,
                                );
                                cx.stop_propagation();
                            }),
                        )
                        .child(crate::components::ui::render_unified_single_line_input(
                            &masked_pass,
                            None,
                            if is_zh { "密码" } else { "Password" },
                            pass_active,
                            false,
                            false,
                            12.5,
                            crate::components::ui::ImeAnchorKey::BrowserInput,
                            &self.palette,
                        )),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("browser-auth-cancel")
                                .h(px(28.0))
                                .px(px(12.0))
                                .rounded(px(6.0))
                                .bg(ob.bg_control())
                                .border_1()
                                .border_color(ob.border_strong_hairline())
                                .hover(|s| s.bg(ob.hover()))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.answer_active_http_auth(tab_id, auth_id, false, cx);
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(ob.text_primary())
                                        .child(if is_zh { "取消" } else { "Cancel" }),
                                ),
                        )
                        .child(
                            div()
                                .id("browser-auth-submit")
                                .h(px(28.0))
                                .px(px(12.0))
                                .rounded(px(6.0))
                                .bg(ob.accent())
                                .hover(|s| s.bg(ob.accent_hover()))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.answer_active_http_auth(tab_id, auth_id, true, cx);
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(0xffffff))
                                        .child(if is_zh { "登录" } else { "Sign in" }),
                                ),
                        ),
                );

            return Some(
                div()
                    .id("browser-auth-modal-backdrop")
                    .absolute()
                    .inset_0()
                    .bg(Rgba {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 0.42,
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(card)
                    .into_any_element(),
            );
        }

        None
    }

    /// Renders OpenCode's right-click page context menu (`context_menu.rs`).
    pub(crate) fn render_opencode_page_context_menu(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let cef_tab = self.active_cef_tab_state()?;
        let info: PageContextMenu = cef_tab.context_menu.clone()?;
        let tab_id = cef_tab.id;
        let menu_id = info.id;
        let can_back = cef_tab.can_go_back;
        let can_fwd = cef_tab.can_go_forward;
        let page_url = cef_tab.url.clone();
        let can_open_page =
            page_url.starts_with("http://") || page_url.starts_with("https://");

        let mut card = div()
            .id("browser-page-context-menu")
            .w(px(220.0))
            .p(px(4.0))
            .rounded(px(8.0))
            .bg(ob.bg_surface())
            .border_1()
            .border_color(ob.border_strong_hairline())
            .shadow_lg()
            .flex()
            .flex_col()
            .gap(px(1.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            // Navigation
            .child(oc_menu_row(
                "ctx-back",
                if is_zh { "后退" } else { "Back" },
                None,
                can_back,
                false,
                false,
                ob,
                cx.listener(move |this, _, _, cx| {
                    this.cef_host.run_context_menu_action(tab_id, menu_id, None);
                    this.go_back(cx);
                    cx.stop_propagation();
                }),
            ))
            .child(oc_menu_row(
                "ctx-forward",
                if is_zh { "前进" } else { "Forward" },
                None,
                can_fwd,
                false,
                false,
                ob,
                cx.listener(move |this, _, _, cx| {
                    this.cef_host.run_context_menu_action(tab_id, menu_id, None);
                    this.go_forward(cx);
                    cx.stop_propagation();
                }),
            ))
            .child(oc_menu_row(
                "ctx-reload",
                if is_zh { "重新加载" } else { "Reload" },
                None,
                true,
                false,
                false,
                ob,
                cx.listener(move |this, _, _, cx| {
                    this.cef_host.run_context_menu_action(tab_id, menu_id, None);
                    this.reload(cx);
                    cx.stop_propagation();
                }),
            ))
            .child(oc_menu_row(
                "ctx-hard-reload",
                if is_zh { "强制重新加载" } else { "Hard reload" },
                None,
                true,
                false,
                false,
                ob,
                cx.listener(move |this, _, _, cx| {
                    this.cef_host.run_context_menu_action(tab_id, menu_id, None);
                    this.hard_reload(cx);
                    cx.stop_propagation();
                }),
            ))
            .child(oc_divider(ob))
            .child(oc_menu_row(
                "ctx-open-page",
                if is_zh {
                    "在系统浏览器中打开页面"
                } else {
                    "Open page in system browser"
                },
                None,
                can_open_page,
                false,
                false,
                ob,
                cx.listener(move |this, _, _, cx| {
                    this.cef_host.run_context_menu_action(tab_id, menu_id, None);
                    let _ = open_external_url_in_system_browser(&page_url);
                    cx.notify();
                    cx.stop_propagation();
                }),
            ));

        if let Some(link) = info.link_url.clone() {
            let l1 = link.clone();
            let l2 = link.clone();
            let l3 = link;
            card = card
                .child(oc_divider(ob))
                .child(oc_menu_row(
                    "ctx-open-link",
                    if is_zh {
                        "在新标签页中打开链接"
                    } else {
                        "Open link in new tab"
                    },
                    None,
                    true,
                    false,
                    false,
                    ob,
                    cx.listener(move |this, _, window, cx| {
                        this.cef_host.run_context_menu_action(tab_id, menu_id, None);
                        let _ = this.open_new_tab(Some(&l1), None, false, Some(window), cx);
                        cx.stop_propagation();
                    }),
                ))
                .child(oc_menu_row(
                    "ctx-ext-link",
                    if is_zh {
                        "在系统浏览器中打开链接"
                    } else {
                        "Open link in system browser"
                    },
                    None,
                    l2.starts_with("http://") || l2.starts_with("https://"),
                    false,
                    false,
                    ob,
                    cx.listener(move |this, _, _, cx| {
                        this.cef_host.run_context_menu_action(tab_id, menu_id, None);
                        let _ = open_external_url_in_system_browser(&l2);
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ))
                .child(oc_menu_row(
                    "ctx-copy-link",
                    if is_zh { "复制链接地址" } else { "Copy link address" },
                    None,
                    true,
                    false,
                    false,
                    ob,
                    cx.listener(move |this, _, _, cx| {
                        this.cef_host.run_context_menu_action(tab_id, menu_id, None);
                        cx.write_to_clipboard(ClipboardItem::new_string(l3.clone()));
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ));
        }

        if info.is_image {
            if let Some(src) = info.src_url.clone() {
                let s1 = src.clone();
                let s2 = src;
                card = card
                    .child(oc_divider(ob))
                    .child(oc_menu_row(
                        "ctx-open-img",
                        if is_zh {
                            "在新标签页中打开图片"
                        } else {
                            "Open image in new tab"
                        },
                        None,
                        true,
                        false,
                        false,
                        ob,
                        cx.listener(move |this, _, window, cx| {
                            this.cef_host.run_context_menu_action(tab_id, menu_id, None);
                            let _ = this.open_new_tab(Some(&s1), None, false, Some(window), cx);
                            cx.stop_propagation();
                        }),
                    ))
                    .child(oc_menu_row(
                        "ctx-copy-img",
                        if is_zh { "复制图片" } else { "Copy image" },
                        None,
                        info.has_image_contents,
                        false,
                        false,
                        ob,
                        cx.listener(move |this, _, _, cx| {
                            this.cef_host.run_context_menu_action(
                                tab_id,
                                menu_id,
                                Some(ContextMenuCommand::CopyImage),
                            );
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    ))
                    .child(oc_menu_row(
                        "ctx-copy-img-url",
                        if is_zh { "复制图片地址" } else { "Copy image address" },
                        None,
                        true,
                        false,
                        false,
                        ob,
                        cx.listener(move |this, _, _, cx| {
                            this.cef_host.run_context_menu_action(tab_id, menu_id, None);
                            cx.write_to_clipboard(ClipboardItem::new_string(s2.clone()));
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    ));
            }
        }

        if info.is_editable {
            card = card
                .child(oc_divider(ob))
                .child(oc_menu_row(
                    "ctx-cut",
                    if is_zh { "剪切" } else { "Cut" },
                    None,
                    info.can_cut,
                    false,
                    false,
                    ob,
                    cx.listener(move |this, _, _, cx| {
                        this.cef_host.run_context_menu_action(
                            tab_id,
                            menu_id,
                            Some(ContextMenuCommand::Cut),
                        );
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ))
                .child(oc_menu_row(
                    "ctx-copy",
                    if is_zh { "复制" } else { "Copy" },
                    None,
                    info.can_copy,
                    false,
                    false,
                    ob,
                    cx.listener(move |this, _, _, cx| {
                        this.cef_host.run_context_menu_action(
                            tab_id,
                            menu_id,
                            Some(ContextMenuCommand::Copy),
                        );
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ))
                .child(oc_menu_row(
                    "ctx-paste",
                    if is_zh { "粘贴" } else { "Paste" },
                    None,
                    true,
                    false,
                    false,
                    ob,
                    cx.listener(move |this, _, _, cx| {
                        if let Some(clip) = cx.read_from_clipboard().and_then(|i| i.text()) {
                            this.cef_host.run_context_menu_action(tab_id, menu_id, None);
                            this.cef_host.paste_text(tab_id, clip);
                        } else {
                            this.cef_host.run_context_menu_action(
                                tab_id,
                                menu_id,
                                Some(ContextMenuCommand::Paste),
                            );
                        }
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ))
                .child(oc_menu_row(
                    "ctx-select-all",
                    if is_zh { "全选" } else { "Select all" },
                    None,
                    info.can_select_all,
                    false,
                    false,
                    ob,
                    cx.listener(move |this, _, _, cx| {
                        this.cef_host.run_context_menu_action(
                            tab_id,
                            menu_id,
                            Some(ContextMenuCommand::SelectAll),
                        );
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ));
        } else if !info.selection_text.is_empty() {
            let sel = info.selection_text.clone();
            card = card.child(oc_divider(ob)).child(oc_menu_row(
                "ctx-copy-sel",
                if is_zh { "复制" } else { "Copy" },
                None,
                true,
                false,
                false,
                ob,
                cx.listener(move |this, _, _, cx| {
                    this.cef_host.run_context_menu_action(tab_id, menu_id, None);
                    cx.write_to_clipboard(ClipboardItem::new_string(sel.clone()));
                    cx.notify();
                    cx.stop_propagation();
                }),
            ));
        }

        let left_px = (info.x.max(12) as f32).min(680.0);
        let top_px =
            BROWSER_FULL_TOP_HEIGHT_PX + BROWSER_ADDRESS_ROW_HEIGHT_PX + (info.y.max(8) as f32).min(460.0);

        Some(
            deferred(
                div()
                    .id("browser-page-ctx-backdrop")
                    .absolute()
                    .inset_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.cef_host.run_context_menu_action(tab_id, menu_id, None);
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(left_px))
                            .top(px(top_px))
                            .child(card),
                    ),
            )
            .with_priority(80)
            .into_any_element(),
        )
    }

    // ========================================================================
    // OpenCode Browser Actions (Zoom, Find, Device Emulation, Site Info, History)
    // ========================================================================

    pub fn active_cef_tab_id(&self) -> Option<u64> {
        let tab_key = self
            .session
            .active_tab_id
            .as_deref()
            .unwrap_or(&self.active_session_id);
        self.tab_cef_ids
            .get(tab_key)
            .copied()
            .or_else(|| self.cef_surface.as_ref().map(|s| s.entity_id().as_u64()).and(None))
            .or_else(|| self.tab_cef_ids.values().next().copied())
    }

    pub fn active_cef_tab_state(&self) -> Option<CefTabState> {
        let tid = self.active_cef_tab_id()?;
        self.cef_host.tab(tid)
    }

    pub fn hard_reload(&mut self, cx: &mut Context<Self>) {
        if self.active_engine == BrowserEngineKind::CefEngine {
            self.sync_cef_visibility(cx);
            if let Some(tid) = self.active_cef_tab_id() {
                self.is_loading = true;
                self.last_error = None;
                if let Some(tab) = self.session.active_tab_mut() {
                    tab.loading = true;
                }
                let fallback_url = self
                    .session
                    .active_tab()
                    .map(|t| t.url.clone())
                    .filter(|u| !u.trim().is_empty() && !u.eq_ignore_ascii_case("about:blank"))
                    .or_else(|| {
                        (!self.current_url.trim().is_empty()
                            && !self.current_url.eq_ignore_ascii_case("about:blank"))
                        .then(|| self.current_url.clone())
                    });
                if !self.cef_host.respawn_tab(tid, fallback_url.as_deref()) {
                    self.cef_host
                        .reload_with_fallback(tid, true, fallback_url.as_deref());
                }
                if let Some(ref surface) = self.cef_surface {
                    surface.update(cx, |s, scx| {
                        s.request_repaint_resize();
                        s.set_tab_id(tid, scx);
                        s.sync_latest_frame(scx);
                    });
                }
                cx.emit(BrowserWorkspaceEvent::TabsUpdated);
                cx.notify();
                return;
            }
        }
        #[cfg(target_os = "macos")]
        if self.active_engine == BrowserEngineKind::WkWebView && !Self::is_headless_or_offline_env()
        {
            self.is_loading = true;
            self.last_error = None;
            if let Some(tab) = self.session.active_tab_mut() {
                tab.loading = true;
            }
            let fallback_url = self
                .session
                .active_tab()
                .map(|t| t.url.clone())
                .filter(|u| !u.trim().is_empty() && !u.eq_ignore_ascii_case("about:blank"))
                .or_else(|| {
                    (!self.current_url.trim().is_empty()
                        && !self.current_url.eq_ignore_ascii_case("about:blank"))
                    .then(|| self.current_url.clone())
                });
            if let Some(wv) = self.active_wkwebview_mut() {
                wv.reload_from_origin_or_load_url(fallback_url.as_deref());
            } else if let Some(url) = fallback_url {
                let key = self.active_wkwebview_tab_key();
                self.wkwebview_pending_urls.insert(key, url);
            }
            cx.emit(BrowserWorkspaceEvent::TabsUpdated);
            cx.notify();
            return;
        }
        self.reload(cx);
    }

    pub fn zoom_in(&mut self, cx: &mut Context<Self>) {
        if self.active_engine == BrowserEngineKind::WkWebView {
            let key = self.active_wkwebview_tab_key();
            let cur = self.wkwebview_zooms.get(&key).copied().unwrap_or(1.0);
            let next = ((cur + 0.1) * 10.0).round() / 10.0;
            let clamped = next.clamp(0.5, 2.5);
            self.wkwebview_zooms.insert(key, clamped);
            #[cfg(target_os = "macos")]
            if let Some(wv) = self.active_wkwebview_mut() {
                wv.set_page_zoom(clamped);
            }
            cx.notify();
            return;
        }
        if let Some(tid) = self.active_cef_tab_id() {
            self.cef_host.zoom_in(tid);
            cx.notify();
        }
    }

    pub fn zoom_out(&mut self, cx: &mut Context<Self>) {
        if self.active_engine == BrowserEngineKind::WkWebView {
            let key = self.active_wkwebview_tab_key();
            let cur = self.wkwebview_zooms.get(&key).copied().unwrap_or(1.0);
            let next = ((cur - 0.1) * 10.0).round() / 10.0;
            let clamped = next.clamp(0.5, 2.5);
            self.wkwebview_zooms.insert(key, clamped);
            #[cfg(target_os = "macos")]
            if let Some(wv) = self.active_wkwebview_mut() {
                wv.set_page_zoom(clamped);
            }
            cx.notify();
            return;
        }
        if let Some(tid) = self.active_cef_tab_id() {
            self.cef_host.zoom_out(tid);
            cx.notify();
        }
    }

    pub fn zoom_reset(&mut self, cx: &mut Context<Self>) {
        if self.active_engine == BrowserEngineKind::WkWebView {
            let key = self.active_wkwebview_tab_key();
            self.wkwebview_zooms.insert(key, 1.0);
            #[cfg(target_os = "macos")]
            if let Some(wv) = self.active_wkwebview_mut() {
                wv.set_page_zoom(1.0);
            }
            cx.notify();
            return;
        }
        if let Some(tid) = self.active_cef_tab_id() {
            self.cef_host.zoom_reset(tid);
            cx.notify();
        }
    }

    pub fn toggle_opencode_inspect(&mut self, cx: &mut Context<Self>) {
        if self.active_engine == BrowserEngineKind::CefEngine {
            if let Some(tid) = self.active_cef_tab_id() {
                let next = !self
                    .cef_host
                    .tab(tid)
                    .is_some_and(|t| t.inspecting);
                self.cef_host.set_inspect(tid, next);
                cx.notify();
                return;
            }
        }
        self.toggle_design_mode(cx);
    }

    pub fn open_find_bar(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        self.opencode_ui.find_bar_open = true;
        if let Some(tid) = self.active_cef_tab_id() {
            let q = self.opencode_ui.find_query_draft.clone();
            if !q.is_empty() {
                self.cef_host.find(tid, &q, true, false);
            }
        }
        self.set_active_input(ActiveBrowserInput::FindInPage, window, cx);
    }

    pub fn update_find_query(&mut self, cx: &mut Context<Self>) {
        if let Some(tid) = self.active_cef_tab_id() {
            let q = self.opencode_ui.find_query_draft.clone();
            self.cef_host.find(tid, &q, true, false);
        }
        cx.notify();
    }

    pub fn find_next(&mut self, cx: &mut Context<Self>) {
        if let Some(tid) = self.active_cef_tab_id() {
            let q = self.opencode_ui.find_query_draft.clone();
            if !q.is_empty() {
                self.cef_host.find(tid, &q, true, true);
            }
        }
        cx.notify();
    }

    pub fn find_previous(&mut self, cx: &mut Context<Self>) {
        if let Some(tid) = self.active_cef_tab_id() {
            let q = self.opencode_ui.find_query_draft.clone();
            if !q.is_empty() {
                self.cef_host.find(tid, &q, false, true);
            }
        }
        cx.notify();
    }

    pub fn close_find_bar(&mut self, cx: &mut Context<Self>) {
        self.opencode_ui.find_bar_open = false;
        if let Some(tid) = self.active_cef_tab_id() {
            self.cef_host.stop_find(tid);
        }
        if self.active_input == ActiveBrowserInput::FindInPage {
            self.assign_active_input(ActiveBrowserInput::None);
        }
        cx.notify();
    }

    pub fn toggle_device_toolbar(&mut self, cx: &mut Context<Self>) {
        let was_open = self.opencode_ui.device_toolbar_open
            || self
                .active_cef_tab_state()
                .is_some_and(|t| t.device.is_some());
        if was_open {
            self.close_device_toolbar(cx);
        } else {
            self.opencode_ui.device_toolbar_open = true;
            cx.notify();
        }
    }

    pub fn close_device_toolbar(&mut self, cx: &mut Context<Self>) {
        self.opencode_ui.device_toolbar_open = false;
        self.opencode_ui.device_preset_menu_open = false;
        self.opencode_ui.device_more_menu_open = false;
        self.opencode_ui.device_scale_menu_open = false;
        if let Some(tid) = self.active_cef_tab_id() {
            self.cef_host.set_device_emulation(tid, None);
        }
        if matches!(
            self.active_input,
            ActiveBrowserInput::DeviceWidth | ActiveBrowserInput::DeviceHeight
        ) {
            self.assign_active_input(ActiveBrowserInput::None);
        }
        cx.notify();
    }

    pub fn select_device_preset(&mut self, preset_id: Option<&str>, cx: &mut Context<Self>) {
        self.opencode_ui.device_preset_menu_open = false;
        self.opencode_ui.device_more_menu_open = false;
        let Some(tid) = self.active_cef_tab_id() else {
            cx.notify();
            return;
        };
        if let Some(tab) = self.cef_host.tab(tid) {
            if (tab.zoom - 1.0).abs() > 0.001 {
                cx.notify();
                return;
            }
            let prior_scale = tab.device.as_ref().and_then(|d| d.scale);
            let next = preset_id.and_then(|id| {
                QUICK_DEVICE_PRESETS
                    .iter()
                    .chain(MORE_DEVICE_PRESETS.iter())
                    .find(|p| p.id == id)
                    .map(|p| Device {
                        preset: Some(p.id.to_string()),
                        width: p.width,
                        height: p.height,
                        profile: p.profile,
                        scale: prior_scale,
                    })
            });
            self.cef_host.set_device_emulation(tid, next);
        }
        cx.notify();
    }

    pub fn select_device_scale(&mut self, scale: Option<f32>, cx: &mut Context<Self>) {
        self.opencode_ui.device_scale_menu_open = false;
        let Some(tid) = self.active_cef_tab_id() else {
            cx.notify();
            return;
        };
        if let Some(tab) = self.cef_host.tab(tid) {
            if (tab.zoom - 1.0).abs() > 0.001 {
                cx.notify();
                return;
            }
            let mut next = tab.device.unwrap_or(Device {
                preset: None,
                width: tab.viewport_pt.0.round().clamp(320.0, 4096.0) as u16,
                height: tab.viewport_pt.1.round().clamp(320.0, 4096.0) as u16,
                profile: Profile::Desktop,
                scale: None,
            });
            next.scale = scale;
            self.cef_host.set_device_emulation(tid, Some(next));
        }
        cx.notify();
    }

    pub fn rotate_device_emulation(&mut self, cx: &mut Context<Self>) {
        let Some(tid) = self.active_cef_tab_id() else {
            return;
        };
        if let Some(tab) = self.cef_host.tab(tid) {
            if (tab.zoom - 1.0).abs() > 0.001 {
                return;
            }
            let cur = tab.device.unwrap_or(Device {
                preset: None,
                width: 402,
                height: 874,
                profile: Profile::Phone,
                scale: None,
            });
            self.cef_host.set_device_emulation(tid, Some(cur.rotated()));
        }
        cx.notify();
    }

    pub fn begin_edit_device_dimension(
        &mut self,
        target: ActiveBrowserInput,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cur = self.active_cef_tab_state().and_then(|t| t.device);
        let (w, h) = cur
            .map(|d| (d.width, d.height))
            .unwrap_or((1280, 800));
        self.opencode_ui.device_width_draft = w.to_string();
        self.opencode_ui.device_height_draft = h.to_string();
        self.set_active_input(target, Some(window), cx);
    }

    pub fn apply_device_dimensions_from_drafts(&mut self, cx: &mut Context<Self>) {
        let Some(tid) = self.active_cef_tab_id() else {
            return;
        };
        let Some(w) = valid_device_dimension(&self.opencode_ui.device_width_draft) else {
            return;
        };
        let Some(h) = valid_device_dimension(&self.opencode_ui.device_height_draft) else {
            return;
        };
        if let Some(tab) = self.cef_host.tab(tid) {
            if (tab.zoom - 1.0).abs() > 0.001 {
                return;
            }
            let prior_scale = tab.device.as_ref().and_then(|d| d.scale);
            self.cef_host.set_device_emulation(
                tid,
                Some(Device {
                    preset: None,
                    width: w,
                    height: h,
                    profile: Profile::Desktop,
                    scale: prior_scale,
                }),
            );
        }
        cx.notify();
    }

    pub fn toggle_site_info_popover(&mut self, cx: &mut Context<Self>) {
        let next = !self.opencode_ui.site_popover_open;
        self.close_all_browser_popovers();
        self.opencode_ui.site_popover_open = next;
        if next {
            self.dispatch_site_info(SiteInfoEvent::Opened, cx);
        } else {
            self.dispatch_site_info(SiteInfoEvent::Closed, cx);
        }
        cx.notify();
    }

    pub fn dispatch_site_info(&mut self, event: SiteInfoEvent, cx: &mut Context<Self>) {
        let Some(tid) = self.active_cef_tab_id() else {
            cx.notify();
            return;
        };
        let effects = self.cef_host.step_site_info(tid, event);
        let handle = crate::views::browser::workspace::resolve_browser_tokio_handle(
            self.tokio_handle.as_ref(),
        );
        for effect in effects {
            let host = std::sync::Arc::clone(&self.cef_host);
            match effect {
                bot_browser::engine::SiteInfoEffect::LoadCookies { attempt } => {
                    let h = handle.clone();
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        let res = crate::views::browser::workspace::run_on_tokio(&h, async move {
                            host.query_site_cookies_async(tid).await
                        })
                        .await;
                        let _ = weak.update(app, |this, cx| {
                            match res {
                                Ok(Ok(cookies)) => {
                                    this.cef_host.step_site_info(
                                        tid,
                                        SiteInfoEvent::LoadSucceeded { attempt, cookies },
                                    );
                                }
                                _ => {
                                    this.cef_host
                                        .step_site_info(tid, SiteInfoEvent::LoadFailed { attempt });
                                }
                            }
                            cx.notify();
                        });
                    })
                    .detach();
                }
                bot_browser::engine::SiteInfoEffect::ClearCookies { attempt } => {
                    let h = handle.clone();
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        let res = crate::views::browser::workspace::run_on_tokio(&h, async move {
                            host.clear_site_async(tid).await
                        })
                        .await;
                        let _ = weak.update(app, |this, cx| {
                            let ok = matches!(res, Ok(Ok(true)));
                            let ev = if ok {
                                SiteInfoEvent::ClearSucceeded { attempt }
                            } else {
                                SiteInfoEvent::ClearFailed { attempt }
                            };
                            this.dispatch_site_info(ev, cx);
                            if ok {
                                this.reload(cx);
                            }
                            cx.notify();
                        });
                    })
                    .detach();
                }
                bot_browser::engine::SiteInfoEffect::ClearCache { attempt } => {
                    let h = handle.clone();
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        let res = crate::views::browser::workspace::run_on_tokio(&h, async move {
                            host.clear_site_cache_async(tid).await
                        })
                        .await;
                        let _ = weak.update(app, |this, cx| {
                            let ok = matches!(res, Ok(Ok(true)));
                            let ev = if ok {
                                SiteInfoEvent::ClearSucceeded { attempt }
                            } else {
                                SiteInfoEvent::ClearFailed { attempt }
                            };
                            this.dispatch_site_info(ev, cx);
                            cx.notify();
                        });
                    })
                    .detach();
                }
                bot_browser::engine::SiteInfoEffect::NotifyClearFailed => {
                    let is_zh = self.language_id.starts_with("zh");
                    self.opencode_ui.command_failure_notice = Some(if is_zh {
                        "清除网站数据失败，请稍后重试。".to_string()
                    } else {
                        "Failed to clear site data. Please try again.".to_string()
                    });
                }
            }
        }
        cx.notify();
    }

    pub fn forget_history_url(&mut self, url: &str, cx: &mut Context<Self>) {
        self.cef_host.forget_history(url);
        self.session.history.retain(|h| h.url != url);
        cx.notify();
    }

    pub fn clear_browsing_history(&mut self, cx: &mut Context<Self>) {
        self.cef_host.clear_history();
        self.session.history.clear();
        let is_zh = self.language_id.starts_with("zh");
        self.status_banner = Some(if is_zh {
            "已清除浏览历史".to_string()
        } else {
            "Cleared browsing history".to_string()
        });
        cx.notify();
    }

    pub fn answer_active_js_dialog(
        &mut self,
        tab_id: u64,
        dialog_id: u64,
        accept: bool,
        cx: &mut Context<Self>,
    ) {
        let reply_text = if accept {
            self.opencode_ui.dialog_prompt_draft.clone()
        } else {
            String::new()
        };
        let stop = self.opencode_ui.dialog_stop_checked;
        self.cef_host
            .answer_dialog(tab_id, dialog_id, accept, reply_text, stop);
        self.opencode_ui.dialog_prompt_draft.clear();
        self.opencode_ui.dialog_stop_checked = false;
        self.opencode_ui.dialog_last_id = None;
        if self.active_input == ActiveBrowserInput::DialogPrompt {
            self.assign_active_input(ActiveBrowserInput::None);
        }
        cx.notify();
    }

    pub fn answer_active_http_auth(
        &mut self,
        tab_id: u64,
        auth_id: u64,
        submit: bool,
        cx: &mut Context<Self>,
    ) {
        if submit {
            let user = std::mem::take(&mut self.opencode_ui.auth_username_draft);
            let pass = std::mem::take(&mut self.opencode_ui.auth_password_draft);
            self.cef_host
                .answer_auth(tab_id, auth_id, Some(user), Some(pass));
        } else {
            self.opencode_ui.auth_username_draft.clear();
            self.opencode_ui.auth_password_draft.clear();
            self.cef_host.answer_auth(tab_id, auth_id, None, None);
        }
        self.opencode_ui.auth_last_id = None;
        if matches!(
            self.active_input,
            ActiveBrowserInput::AuthUsername | ActiveBrowserInput::AuthPassword
        ) {
            self.assign_active_input(ActiveBrowserInput::None);
        }
        cx.notify();
    }
}

fn render_highlighted_text(content: &str, query: &str, color: Rgba) -> AnyElement {
    let spans = highlight_matches(content, query);
    if spans.len() <= 1 {
        return div()
            .min_w(px(0.0))
            .truncate()
            .text_size(px(12.5))
            .text_color(color)
            .child(content.to_string())
            .into_any_element();
    }
    let mut row = div()
        .min_w(px(0.0))
        .overflow_hidden()
        .flex()
        .items_center()
        .text_size(px(12.5))
        .text_color(color);
    for span in spans {
        row = row.child(
            div()
                .flex_shrink_0()
                .font_weight(if span.matched {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .child(span.text),
        );
    }
    row.into_any_element()
}
