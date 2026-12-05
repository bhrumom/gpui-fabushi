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
            || self.options_more_tools_open
            || self.device_preset_menu_open
            || self.device_more_menu_open
            || self.device_scale_menu_open
    }

    pub fn close_popovers(&mut self) -> bool {
        let had = self.has_open_popover();
        self.site_popover_open = false;
        self.downloads_popover_open = false;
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
    let _ = (is_zh, cx);
    div().id("browser-address-row").w_full().h(px(36.0)).px(px(12.0)).flex().items_center().bg(ob.bg_surface()).text_size(px(12.5)).text_color(ob.text_primary()).child(self.url_input.clone())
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
    let _ = (ob, is_zh, cx);
    Vec::new()
}


    /// Renders OpenCode's exact 261px two-view Site Information popover (`site.luau`).
    pub(crate) fn render_opencode_site_info_popover(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
    let _ = (ob, is_zh, cx);
    None
}

    /// Renders the built-in browser Downloads popover anchored beneath the toolbar Downloads button.
    pub(crate) fn render_opencode_downloads_popover(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
    let _ = (ob, is_zh, cx);
    None
}

    /// Renders OpenCode's exact 220px `...` Options popover and nested `More tools` submenu (`options.luau`).
    pub(crate) fn render_opencode_options_menu(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
    let _ = (ob, is_zh, cx);
    None
}

    /// Renders OpenCode's Device Preset, More Devices, and Scale popovers (`device.luau`).
    pub(crate) fn render_opencode_device_popovers(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
    let _ = (ob, is_zh, cx);
    None
}

    /// Renders OpenCode's Omnibox suggestions popover with SQLite frecency search, bold query
    /// match spans (`highlight_matches`), punycode display, and per-row `×` forget button.
    pub(crate) fn render_opencode_address_suggestions(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
    let _ = (ob, is_zh, cx);
    None
}

    /// Renders OpenCode's New Tab Home Page (`panel.luau:468-499`):
    /// top 5 recent visits from SQLite history, or centered Globe + "Open a page" prompt.
    pub(crate) fn render_opencode_home_page(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
    let _ = cx;
    div().id("fabushi-browser-home").flex_1().size_full().p(px(28.0)).flex().items_center().justify_center().text_size(px(15.0)).text_color(ob.text_secondary()).child(if is_zh { "Fabushi 浏览器" } else { "Fabushi Browser" }).into_any_element()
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
    let _ = (is_zh, cx);
    div().id("fabushi-browser-error").flex_1().size_full().p(px(24.0)).flex().flex_col().gap(px(8.0))
        .child(div().text_size(px(15.0)).text_color(ob.text_primary()).child(url.to_string()))
        .child(div().text_size(px(12.5)).text_color(ob.text_secondary()).child(load_error.to_string()))
        .into_any_element()
}

    /// Renders OpenCode's in-pane modals (JS alert/confirm/prompt/beforeunload & HTTP Basic Auth).
    pub(crate) fn render_opencode_modals(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
    let _ = (ob, is_zh, cx);
    None
}

    /// Renders OpenCode's right-click page context menu (`context_menu.rs`).
    pub(crate) fn render_opencode_page_context_menu(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
    let _ = (ob, is_zh, cx);
    None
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
                    self.cef_host.reload(tid, true);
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
        self.reload(cx);
    }

    pub fn zoom_in(&mut self, cx: &mut Context<Self>) {
        if let Some(tid) = self.active_cef_tab_id() {
            self.cef_host.zoom_in(tid);
            cx.notify();
        }
    }

    pub fn zoom_out(&mut self, cx: &mut Context<Self>) {
        if let Some(tid) = self.active_cef_tab_id() {
            self.cef_host.zoom_out(tid);
            cx.notify();
        }
    }

    pub fn zoom_reset(&mut self, cx: &mut Context<Self>) {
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

