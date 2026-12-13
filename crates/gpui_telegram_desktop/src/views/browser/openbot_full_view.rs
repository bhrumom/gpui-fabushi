//! OpenBot 1:1 `BrowserFullView` Renderer for [`BrowserWorkspace`].
//!
//! Mirrors upstream `nightly-labs/openbot` (`image_2.png`):
//! - `packages/ui/src/features/browser/BrowserFullView.tsx`
//! - `packages/ui/src/features/browser/BrowserTabStrip.tsx` & `BrowserTabMenu.tsx`
//! - `packages/ui/src/features/browser/BrowserAddressRow.tsx` & `BrowserPageMenu.tsx`
//! - `packages/ui/src/features/browser/BrowserTeachBar.tsx`
//! - `packages/ui/src/features/browser/BrowserDock.tsx` & `BrowserIsland.tsx`

use bot_browser::BrowserControlMode;
use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::theme::openbot_palette::OpenBotPalette;
use crate::views::browser::chrome_tab_strip::{
    compute_chrome_tab_content_policy, compute_chrome_tab_strip_layout,
    should_show_chrome_tab_trailing_divider, stable_tab_element_id_hash, ChromeTabHoverCardView,
    ChromeTabStripParams, CHROME_TAB_ACTIVE_HEIGHT_PX, CHROME_TAB_DIVIDER_HEIGHT_PX,
    CHROME_TAB_FILLET_RADIUS_PX, CHROME_TAB_INACTIVE_HEIGHT_PX, CHROME_TAB_NTB_SIZE_PX,
    CHROME_TAB_TOP_RADIUS_PX,
};
use crate::views::browser::openbot_browser_chrome::{
    browser_profile_hue_color, openbot_browser_icon, render_browser_owner_avatar,
    OpenBotBrowserIcon,
};
use crate::views::browser::openbot_session::{
    browser_shortcut_glyph, BrowserIslandView, BrowserShortcutName, BrowserShortcutPlatform,
    BrowserTeachUiState, BROWSER_DOCK_MAX_WIDTH_PX, BROWSER_FULL_TOP_HEIGHT_PX,
    BROWSER_MAC_TRAFFIC_LIGHTS_INSET_PX, BROWSER_MAX_TABS,
};
use crate::views::browser::workspace::{
    ActiveBrowserInput, BrowserInspectorTab, BrowserWorkspace,
};
use crate::views::browser::BrowserWorkspaceEvent;
use crate::views::stage::openbot_stage_chrome::render_tab_concave_fillet;
use crate::views::tdesktop_theme::tr_str;

#[derive(Clone, Debug)]
struct FullBrowserTabDragPayload {
    tab_id: String,
    title: String,
}

struct FullBrowserTabDragGhost {
    title: String,
    bg: Rgba,
    border: Rgba,
    text: Rgba,
}

impl Render for FullBrowserTabDragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(10.0))
            .py(px(5.0))
            .max_w(px(220.0))
            .rounded(px(8.0))
            .bg(self.bg)
            .border_1()
            .border_color(self.border)
            .text_size(px(12.0))
            .text_color(self.text)
            .truncate()
            .child(self.title.clone())
    }
}

fn chrome_tab_host_subtitle(url: &str) -> String {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        return String::new();
    }
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let host = without_scheme
        .split('/')
        .next()
        .unwrap_or(without_scheme)
        .trim();
    host.strip_prefix("www.").unwrap_or(host).to_string()
}

fn dock_glass_bg(ob: &OpenBotPalette) -> Rgba {
    if ob.scheme.is_dark() {
        Rgba {
            r: 0.13,
            g: 0.13,
            b: 0.13,
            a: 0.86,
        }
    } else {
        Rgba {
            r: 0.99,
            g: 0.99,
            b: 1.0,
            a: 0.90,
        }
    }
}

fn dock_glass_border(ob: &OpenBotPalette) -> Rgba {
    if ob.scheme.is_dark() {
        Rgba {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 0.11,
        }
    } else {
        Rgba {
            r: 0.08,
            g: 0.08,
            b: 0.08,
            a: 0.12,
        }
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

fn menu_row_button(
    id: impl Into<ElementId>,
    label: String,
    shortcut: Option<&'static str>,
    disabled: bool,
    danger: bool,
    checked: bool,
    ob: &OpenBotPalette,
    on_click: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let fg = if disabled {
        ob.text_dim()
    } else if danger {
        ob.danger()
    } else {
        ob.text_primary()
    };
    let hover_bg = if disabled {
        Rgba {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        }
    } else {
        ob.hover()
    };
    let mut row = div()
        .id(id)
        .w_full()
        .h(px(30.0))
        .px(px(10.0))
        .rounded(px(6.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .text_size(px(12.5))
        .text_color(fg)
        .hover(move |s| s.bg(hover_bg))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .min_w(px(0.0))
                .child(div().truncate().child(label)),
        );

    if checked || shortcut.is_some() {
        let right_text = if checked {
            "✓".to_string()
        } else {
            shortcut.unwrap_or("").to_string()
        };
        row = row.child(
            div()
                .flex_shrink_0()
                .text_size(px(11.0))
                .text_color(if checked { ob.accent_text() } else { ob.text_muted() })
                .child(right_text),
        );
    }

    if !disabled {
        row = row.cursor_pointer().on_mouse_down(MouseButton::Left, on_click);
    }
    row
}

fn menu_divider(ob: &OpenBotPalette) -> Div {
    div()
        .w_full()
        .h(px(1.0))
        .my(px(4.0))
        .bg(ob.border_hairline())
}

impl BrowserWorkspace {
    /// Renders the complete Fabushi `BrowserFullView`.
    pub(crate) fn render_openbot_full_view(
        &mut self,
        viewport_element: AnyElement,
        inspector_body: AnyElement,
        dock_floats_over_viewport: bool,
        viewport_width_px: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let is_zh = self.language_id.starts_with("zh");
        let lang = self.language_id.clone();

        let profiles_tab_label = tr_str(&lang, "指纹配置", "Profiles");
        let inspector_tabs: &[(BrowserInspectorTab, &str)] = &[
            (BrowserInspectorTab::Copilot, "Copilot"),
            (BrowserInspectorTab::Recorder, "Script Apps"),
            (BrowserInspectorTab::Session, profiles_tab_label),
            (BrowserInspectorTab::Store, "Store"),
            (BrowserInspectorTab::Design, "Design"),
        ];

        let top_bar = self.render_openbot_full_top_bar(&ob, is_zh, viewport_width_px, cx);
        let task_spaces_strip = self.render_fabushi_task_spaces_strip(&ob, is_zh, cx);
        let address_row = self.render_opencode_address_row(&ob, is_zh, cx);
        let opencode_bars = self.render_opencode_stacked_bars(&ob, is_zh, cx);
        let popup_alert = self.render_openbot_popup_alert(&ob, is_zh, cx);
        let teach_bar = self.render_openbot_teach_bar(&ob, is_zh, cx);
        let dock_element = self.render_openbot_browser_dock(&ob, is_zh, cx);
        let tab_menu_overlay = self.render_openbot_tab_context_menu(&ob, is_zh, cx);
        let page_menu_overlay = self.render_opencode_options_menu(&ob, is_zh, cx);
        let site_info_overlay = self.render_opencode_site_info_popover(&ob, is_zh, cx);
        let downloads_overlay = self.render_opencode_downloads_popover(&ob, is_zh, cx);
        let bookmarks_overlay = self.render_opencode_bookmarks_popover(&ob, is_zh, cx);
        let saved_logins_overlay = self.render_opencode_saved_logins_popover(&ob, is_zh, cx);
        let login_import_overlay = self.render_login_import_popover(&ob, is_zh, cx);
        let fingerprint_switcher_overlay = self.render_fingerprint_switcher_popover(&ob, is_zh, cx);
        let device_popover_overlay = self.render_opencode_device_popovers(&ob, is_zh, cx);
        let page_context_menu_overlay = self.render_opencode_page_context_menu(&ob, is_zh, cx);
        let suggestions_overlay = self.render_opencode_address_suggestions(&ob, is_zh, cx);

        let is_teach_recording = self.teach.is_recording();

        let dock_tucked = self.dock.tucked;
        let viewport_stack = if dock_floats_over_viewport {
            div()
                .relative()
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .h_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .when(is_teach_recording, |el| {
                    el.border_2().border_color(soft_rgba(ob.danger(), 0.35))
                })
                .child(viewport_element)
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom(px(16.0))
                        .px(px(20.0))
                        .flex()
                        .when(dock_tucked, |el| el.justify_end())
                        .when(!dock_tucked, |el| el.justify_center())
                        .child(dock_element),
                )
        } else {
            // Native macOS WKWebView: keep dock in an explicit bottom tray outside NSView bounds
            // so the native WebKit subview never paints over or intercepts clicks on BrowserDock.
            div()
                .relative()
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .h_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .when(is_teach_recording, |el| {
                    el.border_2().border_color(soft_rgba(ob.danger(), 0.35))
                })
                .child(viewport_element)
                .child(
                    div()
                        .flex_shrink_0()
                        .w_full()
                        .px(px(20.0))
                        .py(px(if dock_tucked { 6.0 } else { 10.0 }))
                        .bg(ob.bg_canvas())
                        .border_t_1()
                        .border_color(ob.border_hairline())
                        .flex()
                        .when(dock_tucked, |el| el.justify_end())
                        .when(!dock_tucked, |el| el.justify_center())
                        .child(dock_element),
                )
        };

        div()
            .id("browser-workspace-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if this.is_workspace_occluded() {
                    return;
                }
                let key = ev.keystroke.key.as_str();
                let mods = ev.keystroke.modifiers;
                let primary = if cfg!(target_os = "macos") {
                    mods.platform
                } else {
                    mods.control
                };
                let edit_mod = mods.platform || mods.control;
                let has_ime_preedit = crate::components::ui::active_shell_ime_preedit_for(
                    crate::components::ui::ImeAnchorKey::BrowserInput,
                )
                .is_some();

                // Unified editing shortcuts (`Cmd/Ctrl+A/C/X/V/Z/Y/Left/Right/Up/Down/Backspace/Delete`)
                // run first whenever any browser text input (BrowserDockInput, AddressBar, FindInPage, etc.)
                // is focused so Cmd+A select-all and selection editing work uniformly everywhere.
                if this.has_focused_text_input() && edit_mod && !mods.alt {
                    if this.handle_active_input_shortcut(key, mods.shift, cx) {
                        cx.stop_propagation();
                        return;
                    }
                }
                // OpenCode browser shortcuts: Find (`Cmd/Ctrl+F`), Device toolbar (`Cmd/Ctrl+Shift+M`),
                // Hard reload (`Cmd/Ctrl+Shift+R`), Zoom (`Cmd/Ctrl + = / - / 0`).
                if primary && !mods.alt {
                    if !mods.shift && key.eq_ignore_ascii_case("f") {
                        this.open_find_bar(Some(window), cx);
                        cx.stop_propagation();
                        return;
                    }
                    if mods.shift && key.eq_ignore_ascii_case("m") {
                        this.toggle_device_toolbar(cx);
                        cx.stop_propagation();
                        return;
                    }
                    if mods.shift && key.eq_ignore_ascii_case("r") {
                        this.hard_reload(cx);
                        cx.stop_propagation();
                        return;
                    }
                    if key == "=" || key == "+" {
                        this.zoom_in(cx);
                        cx.stop_propagation();
                        return;
                    }
                    if key == "-" {
                        this.zoom_out(cx);
                        cx.stop_propagation();
                        return;
                    }
                    if key == "0" {
                        this.zoom_reset(cx);
                        cx.stop_propagation();
                        return;
                    }
                }
                // Handle OpenBot browser view keyboard shortcuts (`Cmd+T`, `Cmd+W`, `Cmd+L`, `Cmd+R`, etc.)
                if let Some(cmd) = crate::views::browser::openbot_session::resolve_browser_view_command(
                    key,
                    mods,
                    BrowserShortcutPlatform::current(),
                ) {
                    let is_single_tab_digit = matches!(
                        cmd,
                        crate::views::browser::openbot_session::BrowserViewCommand::SelectIndex(_)
                    ) && this.session.tabs.len() <= 1;
                    if !is_single_tab_digit
                        && this.handle_browser_view_command(cmd, Some(window), cx)
                    {
                        cx.stop_propagation();
                        return;
                    }
                }
                if has_ime_preedit {
                    return;
                }
                if this.handle_non_char_key_input_with_shift(key, mods.shift, mods.alt, cx) {
                    cx.stop_propagation();
                    return;
                }
                if let Some(ref ch) = ev.keystroke.key_char {
                    if !mods.platform
                        && !mods.control
                        && this.insert_text_to_active_input(ch, cx)
                    {
                        cx.stop_propagation();
                    }
                }
            }))
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .w_full()
            .h_full()
            .overflow_hidden()
            .bg(ob.bg_frame())
            .text_color(ob.text_primary())
            // 38px top tab strip (`browser-full-top`)
            .child(top_bar)
            // Rounded-top main browser card (`browser-full-card`)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w(px(0.0))
                    .min_h(px(0.0))
                    .w_full()
                    .rounded_t(px(14.0))
                    .border_t_1()
                    .border_color(ob.frame_card_border())
                    .bg(ob.bg_canvas())
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    // Fabushi Agent TaskSpaces Co-Browsing Strip (`我的空间` | Parallel Agent TaskSpaces)
                    .child(task_spaces_strip)
                    // 44px Browser Toolbar (`browser-full-address-row`)
                    .child(address_row)
                    // OpenCode Stacked Bars (Refusal -> Failure -> Popup -> Permission -> Find -> Device)
                    .children(opencode_bars)
                    // Optional Legacy Popup Blocked Alert
                    .when_some(popup_alert, |col, alert| col.child(alert))
                    // Optional Error Strip (dismissible)
                    .when_some(self.last_error.clone(), |col, err| {
                        col.child(
                            div()
                                .flex_shrink_0()
                                .mx(px(8.0))
                                .mt(px(6.0))
                                .px(px(10.0))
                                .py(px(6.0))
                                .rounded(px(8.0))
                                .bg(soft_rgba(ob.danger(), 0.14))
                                .border_1()
                                .border_color(soft_rgba(ob.danger(), 0.28))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .text_size(px(12.0))
                                        .text_color(ob.danger())
                                        .truncate()
                                        .child(err),
                                )
                                .child(
                                    div()
                                        .id("browser-error-dismiss-btn")
                                        .w(px(20.0))
                                        .h(px(20.0))
                                        .rounded(px(5.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .hover(|s| s.bg(ob.hover()))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.last_error = None;
                                                cx.notify();
                                            }),
                                        )
                                        .child(openbot_browser_icon(
                                            OpenBotBrowserIcon::CloseX,
                                            11.0,
                                            ob.danger(),
                                        )),
                                ),
                        )
                    })
                    // Optional Teach Bar (`BrowserTeachBar`)
                    .when_some(teach_bar, |col, bar| col.child(bar))
                    // Split-Pane Body: Viewport + Optional Tools Inspector Drawer
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.0))
                            .w_full()
                            .flex()
                            .overflow_hidden()
                            .child(viewport_stack)
                            .when(self.inspector_open, |row| {
                                row.child(
                                    div()
                                        .id("browser-tools-inspector-drawer")
                                        .w(px(360.0))
                                        .h_full()
                                        .flex_shrink_0()
                                        .bg(rgb(pal.dialogs_bg))
                                        .border_l_1()
                                        .border_color(ob.border_hairline())
                                        .p(px(10.0))
                                        .flex()
                                        .flex_col()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .gap(px(6.0))
                                                .child(
                                                    div()
                                                        .text_size(px(12.5))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(ob.text_primary())
                                                        .child(tr_str(
                                                            &lang,
                                                            "浏览器开发者工具",
                                                            "Browser Tools",
                                                        )),
                                                )
                                                .child(
                                                    div()
                                                        .id("browser-inspector-close-btn")
                                                        .w(px(24.0))
                                                        .h(px(24.0))
                                                        .rounded(px(6.0))
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .cursor_pointer()
                                                        .hover(|s| s.bg(ob.hover()))
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            cx.listener(|this, _, _, cx| {
                                                                this.inspector_open = false;
                                                                if this
                                                                    .active_input
                                                                    .owner_inspector_tab()
                                                                    .is_some()
                                                                {
                                                                    this.set_active_input(
                                                                        ActiveBrowserInput::None,
                                                                        None,
                                                                        cx,
                                                                    );
                                                                } else {
                                                                    cx.notify();
                                                                }
                                                                cx.emit(BrowserWorkspaceEvent::TabsUpdated);
                                                            }),
                                                        )
                                                        .child(openbot_browser_icon(
                                                            OpenBotBrowserIcon::CloseX,
                                                            12.0,
                                                            ob.text_muted(),
                                                        )),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(4.0))
                                                .children(inspector_tabs.iter().map(
                                                    |(tab, title)| {
                                                        let is_sel = self.inspector_tab == *tab;
                                                        let t = *tab;
                                                        div()
                                                            .flex_1()
                                                            .px(px(6.0))
                                                            .py(px(5.0))
                                                            .rounded(px(6.0))
                                                            .bg(if is_sel {
                                                                ob.accent()
                                                            } else {
                                                                ob.bg_control()
                                                            })
                                                            .text_xs()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(if is_sel {
                                                                rgb(0xFFFFFF)
                                                            } else {
                                                                ob.text_secondary()
                                                            })
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .cursor_pointer()
                                                            .on_mouse_down(
                                                                MouseButton::Left,
                                                                cx.listener(move |this, _, _, cx| {
                                                                    this.set_inspector_tab(t, cx);
                                                                }),
                                                            )
                                                            .child(*title)
                                                    },
                                                )),
                                        )
                                        .child(inspector_body),
                                )
                            }),
                    ),
            )
            // Deferred Popover Layers (render above browser card & address bar)
            .when_some(suggestions_overlay, |root, ov| root.child(ov))
            .when_some(site_info_overlay, |root, ov| root.child(ov))
            .when_some(downloads_overlay, |root, ov| root.child(ov))
            .when_some(bookmarks_overlay, |root, ov| root.child(ov))
            .when_some(saved_logins_overlay, |root, ov| root.child(ov))
            .when_some(login_import_overlay, |root, ov| root.child(ov))
            .when_some(fingerprint_switcher_overlay, |root, ov| root.child(ov))
            .when_some(page_menu_overlay, |root, ov| root.child(ov))
            .when_some(device_popover_overlay, |root, ov| root.child(ov))
            .when_some(tab_menu_overlay, |root, ov| root.child(ov))
            .when_some(page_context_menu_overlay, |root, ov| root.child(ov))
            .into_any_element()
    }

    /// Renders the 38px Chrome-aligned Fabushi Browser Full View top tab strip:
    /// macOS traffic lights inset + single-row shrinking tabs (zero overflow/scroll hiding)
    /// + circular `+` New Tab button + window drag handle + `[← 返回聊天]`.
    fn render_openbot_full_top_bar(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        viewport_width_px: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active_id = self.session.active_tab_id.as_deref();
        let can_add = self.session.tabs.len() < BROWSER_MAX_TABS;
        let is_agent_acting = matches!(
            self.control_mode(),
            BrowserControlMode::AiControlling { .. }
        );
        let default_owner = &self.dock.active_agent;
        let hovered_tab = self.hovered_tab_id.as_deref();

        let left_inset = if cfg!(target_os = "macos") {
            BROWSER_MAC_TRAFFIC_LIGHTS_INSET_PX
        } else {
            8.0
        };

        let open_tab_ids: Vec<String> = self.session.tabs.iter().map(|t| t.id.clone()).collect();
        let scoped_tab_ids = self
            .task_spaces
            .visible_tab_ids_for_active_space(&open_tab_ids);
        let scoped_tabs: Vec<&crate::views::browser::BrowserTabEntry> = self
            .session
            .tabs
            .iter()
            .filter(|tab| scoped_tab_ids.iter().any(|id| id == &tab.id))
            .collect();

        let tab_count = scoped_tabs.len();
        let active_idx = active_id
            .and_then(|aid| scoped_tabs.iter().position(|t| t.id == aid));
        let hovered_idx = hovered_tab
            .and_then(|hid| scoped_tabs.iter().position(|t| t.id == hid));

        // Budget exact horizontal width so ALL open tabs always stay visible on ONE single row
        // (Chrome TabStrip invariant: never hide tabs off-screen or into an overflow menu).
        let back_to_chat_reserve_w = if is_zh { 104.0 } else { 116.0 };
        let ntb_and_drag_reserve_w =
            CHROME_TAB_FILLET_RADIUS_PX + CHROME_TAB_NTB_SIZE_PX + 40.0;
        let avail_tabs_w =
            (viewport_width_px - left_inset - back_to_chat_reserve_w - ntb_and_drag_reserve_w)
                .max(64.0);
        let strip_layout = compute_chrome_tab_strip_layout(
            ChromeTabStripParams::for_full_browser(
                tab_count,
                active_idx,
                avail_tabs_w,
                self.closing_locked_tab_width_px,
            ),
        );
        let lock_width_on_close = strip_layout.inactive_width_px;

        let mut tab_strip = div()
            .id("browser-full-tab-strip")
            .h_full()
            .pl(px(CHROME_TAB_FILLET_RADIUS_PX))
            .flex()
            .items_end()
            .min_w(px(0.0))
            .flex_shrink_0()
            .on_hover(cx.listener(|this, hovering: &bool, _, cx| {
                if !*hovering {
                    let changed = this.hovered_tab_id.take().is_some()
                        || this.closing_locked_tab_width_px.take().is_some();
                    if changed {
                        cx.notify();
                    }
                }
            }));

        if scoped_tabs.is_empty() && !self.task_spaces.is_user_space_active() {
            let space_name = self.task_spaces.active_space().name.clone();
            tab_strip = tab_strip.child(
                div()
                    .id("browser-tab-space-empty-hint")
                    .h(px(26.0))
                    .mb(px(5.0))
                    .px(px(10.0))
                    .rounded(px(7.0))
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .flex()
                    .items_center()
                    .text_size(px(11.5))
                    .text_color(ob.text_muted())
                    .child(if is_zh {
                        format!("「{space_name}」暂无标签页")
                    } else {
                        format!("No tabs in \"{space_name}\"")
                    }),
            );
        }

        let chrome_hover_bg = ob.bg_control_hover();
        let chrome_divider_color = ob.border_strong_hairline();
        let drop_accent = ob.accent();
        let ghost_bg = ob.bg_surface();
        let ghost_border = ob.border_strong_hairline();
        let ghost_text = ob.text_primary();

        for (idx, tab) in scoped_tabs.into_iter().enumerate() {
            let is_active = active_idx == Some(idx);
            let is_hovered = hovered_idx == Some(idx);
            let tab_w = strip_layout.width_for(idx);
            let policy = compute_chrome_tab_content_policy(tab_w, is_active, is_hovered, true);
            let show_divider = should_show_chrome_tab_trailing_divider(
                idx,
                tab_count,
                active_idx,
                hovered_idx,
            );
            let tab_hash = stable_tab_element_id_hash(&tab.id);

            let tab_id_click = tab.id.clone();
            let tab_id_mid = tab.id.clone();
            let tab_id_ctx = tab.id.clone();
            let tab_id_hover = tab.id.clone();
            let tab_id_close = tab.id.clone();
            let tab_id_drag_target = tab.id.clone();
            let tab_id_drop_target = tab.id.clone();
            let title = tab.display_title(is_zh);
            let tooltip_title = title.clone();
            let tooltip_subtitle = chrome_tab_host_subtitle(&tab.url);
            let ob_tooltip = ob.clone();
            let owner = tab.owner_agent_id.as_ref().map(|_| default_owner);
            let show_acting = is_active && is_agent_acting;

            let leading_icon: AnyElement = if tab.loading {
                div()
                    .w(px(16.0))
                    .h(px(16.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::LoaderSpin,
                        13.0,
                        if is_active {
                            ob.text_primary()
                        } else {
                            ob.text_muted()
                        },
                    ))
                    .into_any_element()
            } else {
                render_browser_owner_avatar(
                    owner.or(Some(default_owner)),
                    show_acting,
                    16.0,
                    ob,
                )
            };

            let profile_accent = tab
                .profile_hue
                .map(|hue| browser_profile_hue_color(hue, ob));

            let drag_payload = FullBrowserTabDragPayload {
                tab_id: tab.id.clone(),
                title: title.clone(),
            };

            let mut chip = div()
                .id(("browser-chrome-tab", tab_hash))
                .relative()
                .cursor_pointer()
                .w(px(tab_w))
                .flex_shrink_0()
                .h(px(if is_active {
                    CHROME_TAB_ACTIVE_HEIGHT_PX
                } else {
                    CHROME_TAB_INACTIVE_HEIGHT_PX
                }))
                .mb(px(if is_active { 0.0 } else { 4.0 }))
                .px(px(policy.horizontal_padding_px))
                .when(is_active, |el| {
                    el.rounded_t(px(CHROME_TAB_TOP_RADIUS_PX))
                        .bg(ob.bg_canvas())
                        .border_t_1()
                        .border_l_1()
                        .border_r_1()
                        .border_color(ob.frame_card_border())
                })
                .when(!is_active, |el| {
                    el.rounded(px(8.0)).bg(if is_hovered {
                        chrome_hover_bg
                    } else {
                        Rgba::default()
                    })
                })
                .flex()
                .items_center()
                .when(policy.center_single_item, |el| el.justify_center())
                .when(!policy.center_single_item, |el| el.justify_between())
                .gap(px(policy.content_gap_px))
                .on_hover(cx.listener(move |this, hovering: &bool, _, cx| {
                    if *hovering {
                        if this.hovered_tab_id.as_deref() != Some(tab_id_hover.as_str()) {
                            this.hovered_tab_id = Some(tab_id_hover.clone());
                            cx.notify();
                        }
                    } else if this.hovered_tab_id.as_deref() == Some(tab_id_hover.as_str()) {
                        this.hovered_tab_id = None;
                        cx.notify();
                    }
                }))
                .tooltip(move |_window, cx| {
                    let t = tooltip_title.clone();
                    let s = tooltip_subtitle.clone();
                    let ob_c = ob_tooltip.clone();
                    cx.new(|_| ChromeTabHoverCardView::new(t, s, &ob_c)).into()
                })
                // Exact Chrome behavior: switch immediately on MouseDown while preserving
                // horizontal drag-to-reorder on the same stable ElementId.
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.activate_tab(&tab_id_click, cx);
                        cx.stop_propagation();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _, _, cx| {
                        this.closing_locked_tab_width_px = Some(lock_width_on_close);
                        this.close_tabs(std::slice::from_ref(&tab_id_mid), cx);
                        cx.stop_propagation();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, _, _, cx| {
                        this.page_menu_open = false;
                        this.address_suggestions_open = false;
                        this.tab_context_menu_tab_id = Some(tab_id_ctx.clone());
                        cx.notify();
                        cx.stop_propagation();
                    }),
                )
                .on_drag(drag_payload, move |payload: &FullBrowserTabDragPayload, _offset, _, cx| {
                    let title = payload.title.clone();
                    cx.new(|_| FullBrowserTabDragGhost {
                        title,
                        bg: ghost_bg,
                        border: ghost_border,
                        text: ghost_text,
                    })
                })
                .drag_over::<FullBrowserTabDragPayload>(move |style, payload, _, _| {
                    if payload.tab_id != tab_id_drag_target {
                        style.border_l_2().border_color(drop_accent)
                    } else {
                        style
                    }
                })
                .on_drop::<FullBrowserTabDragPayload>(cx.listener(
                    move |this, payload: &FullBrowserTabDragPayload, _, cx| {
                        if payload.tab_id != tab_id_drop_target {
                            if let Some(target_idx) = this
                                .session
                                .tabs
                                .iter()
                                .position(|t| t.id == tab_id_drop_target)
                            {
                                this.move_tab(&payload.tab_id, target_idx, cx);
                            }
                        }
                    },
                ));

            // Overlapping Chrome concave bottom fillets on active tab (0px horizontal flow cost ->
            // switching active tabs never shifts sibling tabs horizontally).
            if is_active {
                let fillet_r = CHROME_TAB_FILLET_RADIUS_PX;
                chip = chip
                    .child(
                        div()
                            .absolute()
                            .bottom_0()
                            .left(px(-fillet_r))
                            .w(px(fillet_r))
                            .h(px(fillet_r))
                            .child(render_tab_concave_fillet(
                                true,
                                fillet_r,
                                ob.bg_canvas(),
                                ob.frame_card_border(),
                            )),
                    )
                    .child(
                        div()
                            .absolute()
                            .bottom_0()
                            .right(px(-fillet_r))
                            .w(px(fillet_r))
                            .h(px(fillet_r))
                            .child(render_tab_concave_fillet(
                                false,
                                fillet_r,
                                ob.bg_canvas(),
                                ob.frame_card_border(),
                            )),
                    );
            }

            // Leading favicon/owner avatar + truncated title (follows Chrome progressive collapse).
            if policy.show_icon || policy.show_title {
                let mut main_content = div()
                    .when(!policy.center_single_item, |el| el.flex_1().min_w(px(0.0)))
                    .flex()
                    .items_center()
                    .when(policy.center_single_item, |el| el.justify_center())
                    .gap(px(policy.content_gap_px));

                if policy.show_icon {
                    main_content = main_content.child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(leading_icon),
                    );
                }

                if policy.show_title {
                    main_content = main_content.child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(12.0))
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
                            .child(title),
                    );
                }

                chip = chip.child(main_content);
            }

            // Chrome trailing circular `×` close button on the RIGHT side (always shown on active
            // tab; hidden on narrow inactive tabs to prevent accidental closes while switching).
            if policy.show_close {
                chip = chip.child(
                    div()
                        .id(("browser-chrome-tab-close", tab_hash))
                        .cursor_pointer()
                        .flex_shrink_0()
                        .w(px(16.0))
                        .h(px(16.0))
                        .rounded_full()
                        .hover(|s| s.bg(ob.bg_control_active()))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.closing_locked_tab_width_px = Some(lock_width_on_close);
                                this.close_tabs(std::slice::from_ref(&tab_id_close), cx);
                                cx.stop_propagation();
                            }),
                        )
                        .child(openbot_browser_icon(
                            OpenBotBrowserIcon::CloseX,
                            10.0,
                            if is_active {
                                ob.text_secondary()
                            } else {
                                ob.text_muted()
                            },
                        )),
                );
            }

            // Fingerprint profile color bar (Chrome tab-group style subtle top accent line).
            if let Some(col) = profile_accent {
                chip = chip.child(
                    div()
                        .absolute()
                        .top(px(1.5))
                        .left(px(8.0))
                        .right(px(8.0))
                        .h(px(2.0))
                        .rounded_full()
                        .bg(col),
                );
            }

            // Chrome Refresh 2023 `1px × 16px` vertical hairline divider between inactive tabs.
            if show_divider {
                chip = chip.child(
                    div()
                        .absolute()
                        .right_0()
                        .top(px(6.0))
                        .w(px(1.0))
                        .h(px(CHROME_TAB_DIVIDER_HEIGHT_PX))
                        .bg(chrome_divider_color),
                );
            }

            tab_strip = tab_strip.child(chip);
        }

        // Chrome Refresh 2023 circular `+` New Tab button immediately after the last tab.
        let new_tab_btn = div()
            .id("browser-full-new-tab-btn")
            .w(px(CHROME_TAB_NTB_SIZE_PX))
            .h(px(CHROME_TAB_NTB_SIZE_PX))
            .mb(px(4.0))
            .ml(px(6.0))
            .rounded_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .when(can_add, |el| {
                el.cursor_pointer()
                    .hover(|s| s.bg(ob.bg_control_hover()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.closing_locked_tab_width_px = None;
                            let _ = this.open_new_tab(None, None, true, Some(window), cx);
                            cx.stop_propagation();
                        }),
                    )
            })
            .child(openbot_browser_icon(
                OpenBotBrowserIcon::Plus,
                14.0,
                if can_add {
                    ob.text_secondary()
                } else {
                    ob.text_dim()
                },
            ));

        let back_to_chat_btn = div()
            .id("browser-full-back-to-chat-btn")
            .h(px(26.0))
            .mb(px(5.0))
            .px(px(11.0))
            .mr(px(8.0))
            .rounded_full()
            .flex_shrink_0()
            .bg(ob.bg_control())
            .border_1()
            .border_color(ob.border_strong_hairline())
            .hover(|s| s.bg(ob.bg_control_hover()))
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(5.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.request_back_to_chat(true, cx);
                    cx.stop_propagation();
                }),
            )
            .child(openbot_browser_icon(
                OpenBotBrowserIcon::ArrowLeft,
                12.5,
                ob.text_primary(),
            ))
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ob.text_primary())
                    .child(if is_zh { "返回聊天" } else { "Back to chat" }),
            );

        div()
            .id("browser-full-top-bar")
            .h(px(BROWSER_FULL_TOP_HEIGHT_PX))
            .w_full()
            .flex_shrink_0()
            .pl(px(left_inset))
            .pr(px(4.0))
            .flex()
            .items_end()
            .child(tab_strip)
            .child(new_tab_btn)
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .min_w(px(24.0))
                    .window_control_area(WindowControlArea::Drag),
            )
            .child(back_to_chat_btn)
    }

    /// Renders OpenBot's right-click `BrowserTabMenu`.
    fn render_openbot_tab_context_menu(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let target_id = self.tab_context_menu_tab_id.clone()?;
        let idx = self.session.tabs.iter().position(|t| t.id == target_id)?;
        let len = self.session.tabs.len();
        let platform = BrowserShortcutPlatform::current();
        let can_add = len < BROWSER_MAX_TABS;
        let can_reopen = self.session.can_reopen();

        let id_new_right = target_id.clone();
        let id_reload = target_id.clone();
        let id_dup = target_id.clone();
        let id_move_l = target_id.clone();
        let id_move_r = target_id.clone();
        let id_close = target_id.clone();
        let id_close_l = target_id.clone();
        let id_close_r = target_id.clone();
        let id_close_o = target_id.clone();

        let left_offset = (if cfg!(target_os = "macos") {
            BROWSER_MAC_TRAFFIC_LIGHTS_INSET_PX
        } else {
            12.0
        }) + (idx as f32) * 140.0;

        let menu = div()
            .id("browser-tab-context-menu-card")
            .w(px(236.0))
            .p(px(5.0))
            .rounded(px(10.0))
            .bg(ob.bg_surface())
            .border_1()
            .border_color(ob.border_strong_hairline())
            .shadow_lg()
            .flex()
            .flex_col()
            .gap(px(1.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(menu_row_button(
                "browser-tm-new-right",
                if is_zh {
                    "在右侧新建标签页".into()
                } else {
                    "New tab to the right".into()
                },
                Some(browser_shortcut_glyph(
                    BrowserShortcutName::NewTab,
                    platform,
                )),
                !can_add,
                false,
                false,
                ob,
                cx.listener(move |this, _, window, cx| {
                    let _ = this.open_new_tab(
                        None,
                        Some(id_new_right.clone()),
                        true,
                        Some(window),
                        cx,
                    );
                    cx.stop_propagation();
                }),
            ))
            .child(menu_row_button(
                "browser-tm-reload",
                if is_zh {
                    "重新加载".into()
                } else {
                    "Reload".into()
                },
                Some(browser_shortcut_glyph(
                    BrowserShortcutName::Reload,
                    platform,
                )),
                false,
                false,
                false,
                ob,
                cx.listener(move |this, _, _, cx| {
                    this.tab_context_menu_tab_id = None;
                    let _ = this.activate_tab(&id_reload, cx);
                    this.reload(cx);
                    cx.stop_propagation();
                }),
            ))
            .child(menu_row_button(
                "browser-tm-duplicate",
                if is_zh {
                    "复制标签页".into()
                } else {
                    "Duplicate tab".into()
                },
                None,
                !can_add,
                false,
                false,
                ob,
                cx.listener(move |this, _, _, cx| {
                    this.duplicate_tab(&id_dup, cx);
                    cx.stop_propagation();
                }),
            ))
            .child(menu_divider(ob))
            .child(menu_row_button(
                "browser-tm-move-left",
                if is_zh {
                    "向左移动".into()
                } else {
                    "Move left".into()
                },
                Some(browser_shortcut_glyph(
                    BrowserShortcutName::MoveLeft,
                    platform,
                )),
                idx == 0,
                false,
                false,
                ob,
                cx.listener(move |this, _, _, cx| {
                    this.tab_context_menu_tab_id = None;
                    if idx > 0 {
                        this.move_tab(&id_move_l, idx - 1, cx);
                    }
                    cx.stop_propagation();
                }),
            ))
            .child(menu_row_button(
                "browser-tm-move-right",
                if is_zh {
                    "向右移动".into()
                } else {
                    "Move right".into()
                },
                Some(browser_shortcut_glyph(
                    BrowserShortcutName::MoveRight,
                    platform,
                )),
                idx + 1 >= len,
                false,
                false,
                ob,
                cx.listener(move |this, _, _, cx| {
                    this.tab_context_menu_tab_id = None;
                    this.move_tab(&id_move_r, idx + 1, cx);
                    cx.stop_propagation();
                }),
            ))
            .child(menu_divider(ob))
            .child(menu_row_button(
                "browser-tm-close",
                if is_zh {
                    "关闭标签页".into()
                } else {
                    "Close tab".into()
                },
                Some(browser_shortcut_glyph(
                    BrowserShortcutName::Close,
                    platform,
                )),
                false,
                false,
                false,
                ob,
                cx.listener(move |this, _, _, cx| {
                    this.close_tabs(std::slice::from_ref(&id_close), cx);
                    cx.stop_propagation();
                }),
            ))
            .child(menu_row_button(
                "browser-tm-close-left",
                if is_zh {
                    "关闭左侧标签页".into()
                } else {
                    "Close tabs to the left".into()
                },
                None,
                idx == 0,
                false,
                false,
                ob,
                cx.listener(move |this, _, _, cx| {
                    this.close_tabs_left(&id_close_l, cx);
                    cx.stop_propagation();
                }),
            ))
            .child(menu_row_button(
                "browser-tm-close-right",
                if is_zh {
                    "关闭右侧标签页".into()
                } else {
                    "Close tabs to the right".into()
                },
                None,
                idx + 1 >= len,
                false,
                false,
                ob,
                cx.listener(move |this, _, _, cx| {
                    this.close_tabs_right(&id_close_r, cx);
                    cx.stop_propagation();
                }),
            ))
            .child(menu_row_button(
                "browser-tm-close-others",
                if is_zh {
                    "关闭其他标签页".into()
                } else {
                    "Close other tabs".into()
                },
                None,
                len <= 1,
                false,
                false,
                ob,
                cx.listener(move |this, _, _, cx| {
                    this.close_other_tabs(&id_close_o, cx);
                    cx.stop_propagation();
                }),
            ))
            .child(menu_divider(ob))
            .child(menu_row_button(
                "browser-tm-reopen",
                if is_zh {
                    "重新打开关闭的标签页".into()
                } else {
                    "Reopen closed tab".into()
                },
                Some(browser_shortcut_glyph(
                    BrowserShortcutName::Reopen,
                    platform,
                )),
                !can_reopen,
                false,
                false,
                ob,
                cx.listener(|this, _, _, cx| {
                    this.reopen_closed_tab(cx);
                    cx.stop_propagation();
                }),
            ));

        Some(
            deferred(
                div()
                    .id("browser-tab-menu-backdrop")
                    .absolute()
                    .inset_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.tab_context_menu_tab_id = None;
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(BROWSER_FULL_TOP_HEIGHT_PX + 2.0))
                            .left(px(left_offset.min(540.0)))
                            .child(menu),
                    ),
            )
            .with_priority(75)
            .into_any_element(),
        )
    }

    /// Renders dismissible popup-blocked alert bar (`BrowserFullView.tsx`).
    fn render_openbot_popup_alert(
        &self,
        ob: &OpenBotPalette,
        _is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let failure = self.session.active_tab()?.popup_failure.as_ref()?;
        if self.session.dismissed_popup_failures.contains(&failure.id) {
            return None;
        }
        let failure_id = failure.id.clone();
        let message = failure.message.clone();
        Some(
            div()
                .id("browser-popup-failure-alert")
                .flex_shrink_0()
                .mx(px(8.0))
                .mt(px(6.0))
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(8.0))
                .bg(soft_rgba(ob.warning(), 0.14))
                .border_1()
                .border_color(soft_rgba(ob.warning(), 0.30))
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(openbot_browser_icon(
                    OpenBotBrowserIcon::TriangleAlert,
                    14.0,
                    ob.warning(),
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(px(12.0))
                        .text_color(ob.text_primary())
                        .truncate()
                        .child(message),
                )
                .child(
                    div()
                        .id("browser-popup-alert-dismiss")
                        .w(px(20.0))
                        .h(px(20.0))
                        .rounded(px(5.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(|s| s.bg(ob.hover()))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.session
                                    .dismissed_popup_failures
                                    .insert(failure_id.clone());
                                cx.notify();
                            }),
                        )
                        .child(openbot_browser_icon(
                            OpenBotBrowserIcon::CloseX,
                            11.5,
                            ob.text_secondary(),
                        )),
                ),
        )
    }

    /// Renders OpenBot's `BrowserTeachBar` (ready state + red-tinted live recording state).
    fn render_openbot_teach_bar(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let name = &self.dock.active_agent.name;
        match &self.teach {
            BrowserTeachUiState::Inactive => None,
            BrowserTeachUiState::Ready => Some(
                div()
                    .id("browser-teach-bar")
                    .flex_shrink_0()
                    .w_full()
                    .px(px(12.0))
                    .py(px(8.0))
                    .border_b_1()
                    .border_color(ob.border_hairline())
                    .bg(ob.bg_surface())
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(12.5))
                            .text_color(ob.text_primary())
                            .truncate()
                            .child(if is_zh {
                                format!("在浏览器中演示一次操作，让 {name} 学会这项任务")
                            } else {
                                format!("Show {name} how to complete a task in this browser")
                            }),
                    )
                    .child(
                        div()
                            .id("browser-teach-start-btn")
                            .h(px(28.0))
                            .px(px(10.0))
                            .rounded_full()
                            .bg(ob.bg_control_active())
                            .border_1()
                            .border_color(ob.border_strong_hairline())
                            .hover(|s| s.bg(ob.hover()))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.start_teach_recording(cx);
                                    cx.stop_propagation();
                                }),
                            )
                            .child(div().w(px(8.0)).h(px(8.0)).rounded_full().bg(ob.danger()))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_primary())
                                    .child(if is_zh { "开始录制" } else { "Start recording" }),
                            ),
                    )
                    .child(
                        div()
                            .id("browser-teach-close-btn")
                            .w(px(26.0))
                            .h(px(26.0))
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(ob.hover()))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.discard_teach_recording(cx);
                                    cx.stop_propagation();
                                }),
                            )
                            .child(openbot_browser_icon(
                                OpenBotBrowserIcon::CloseX,
                                13.0,
                                ob.text_muted(),
                            )),
                    ),
            ),
            BrowserTeachUiState::Recording { .. } => {
                let elapsed = self.teach.elapsed_label(Self::now_epoch_ms());
                Some(
                    div()
                        .id("browser-teach-bar-recording")
                        .flex_shrink_0()
                        .w_full()
                        .px(px(12.0))
                        .py(px(8.0))
                        .border_b_1()
                        .border_color(soft_rgba(ob.danger(), 0.40))
                        .bg(soft_rgba(ob.danger(), 0.14))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(div().w(px(8.0)).h(px(8.0)).rounded_full().bg(ob.danger()))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_primary())
                                .truncate()
                                .child(if is_zh {
                                    format!("{name} 正在录制你的步骤")
                                } else {
                                    format!("{name} is recording your steps")
                                }),
                        )
                        .child(
                            div()
                                .id("browser-teach-stop-btn")
                                .h(px(28.0))
                                .px(px(10.0))
                                .rounded_full()
                                .bg(ob.danger())
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.save_teach_recording(cx);
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(openbot_browser_icon(
                                    OpenBotBrowserIcon::StopSquare,
                                    10.0,
                                    rgb(0xFFFFFF),
                                ))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(0xFFFFFF))
                                        .child(elapsed),
                                ),
                        )
                        .child(
                            div()
                                .id("browser-teach-discard-btn")
                                .w(px(26.0))
                                .h(px(26.0))
                                .rounded(px(6.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(|s| s.bg(ob.hover()))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.discard_teach_recording(cx);
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(openbot_browser_icon(
                                    OpenBotBrowserIcon::CloseX,
                                    13.0,
                                    ob.text_primary(),
                                )),
                        ),
                )
            }
        }
    }

    /// Renders OpenBot's bottom floating translucent glass `BrowserDock` + stacked `BrowserIsland` (`image_2.png`).
    fn render_openbot_browser_dock(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let now_ms = Self::now_epoch_ms();
        let control_mode = self.control_mode();
        let island = self.dock.resolve_island(&control_mode, now_ms, is_zh);
        let glass_bg = dock_glass_bg(ob);
        let glass_border = dock_glass_border(ob);

        // Tucked compact floating Bot Avatar mode (mirrors `FullViewBotDockMode::MinimizedIcon`):
        // shrinks into a clean bottom-right live Bot Avatar button, optionally flanked by a compact
        // activity/reply/takeover pill when the bot is actively working or waiting for user takeover.
        if self.dock.tucked {
            let label = self.dock.tucked_label(island.as_ref(), is_zh);
            let show_done = matches!(
                island,
                Some(BrowserIslandView::ActivityUser | BrowserIslandView::ActivityRequest { .. })
            );
            let has_unread = matches!(island, Some(BrowserIslandView::Reply { .. }));
            let show_status_pill = self.dock.working || has_unread || show_done;
            let dot_color = if show_done {
                rgb(0xFF9F0A)
            } else {
                ob.accent()
            };
            return div()
                .id("browser-dock-tucked-pill")
                .flex()
                .items_center()
                .gap(px(8.0))
                .when(show_status_pill, |row| {
                    row.child(
                        div()
                            .id("browser-dock-tucked-status-pill")
                            .max_w(px(280.0))
                            .h(px(34.0))
                            .pl(px(11.0))
                            .pr(px(if show_done { 5.0 } else { 11.0 }))
                            .rounded_full()
                            .bg(glass_bg)
                            .border_1()
                            .border_color(glass_border)
                            .shadow_lg()
                            .cursor_pointer()
                            .hover(|s| s.border_color(ob.border_strong_hairline()))
                            .flex()
                            .items_center()
                            .gap(px(7.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    this.toggle_dock_tucked(cx);
                                    this.set_active_input(
                                        ActiveBrowserInput::BrowserDockInput,
                                        Some(window),
                                        cx,
                                    );
                                    cx.stop_propagation();
                                }),
                            )
                            .child(
                                div()
                                    .w(px(6.0))
                                    .h(px(6.0))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(dot_color),
                            )
                            .child(
                                div()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_primary())
                                    .child(label),
                            )
                            .when(show_done, |pill| {
                                pill.child(
                                    div()
                                        .id("browser-dock-tucked-done-btn")
                                        .h(px(24.0))
                                        .px(px(10.0))
                                        .rounded_full()
                                        .bg(ob.surface_light())
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_on_light())
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.user_resume_ai_from_dock(cx);
                                                cx.stop_propagation();
                                            }),
                                        )
                                        .child(if is_zh { "完成" } else { "Done" }),
                                )
                            }),
                    )
                })
                .child(
                    div()
                        .id("browser-dock-tucked-open-btn")
                        .relative()
                        .w(px(50.0))
                        .h(px(50.0))
                        .rounded_full()
                        .bg(glass_bg)
                        .border_1()
                        .border_color(glass_border)
                        .shadow_lg()
                        .hover(|s| s.border_color(ob.border_strong_hairline()))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                this.toggle_dock_tucked(cx);
                                this.set_active_input(
                                    ActiveBrowserInput::BrowserDockInput,
                                    Some(window),
                                    cx,
                                );
                                cx.stop_propagation();
                            }),
                        )
                        .child(render_browser_owner_avatar(
                            Some(&self.dock.active_agent),
                            self.dock.working,
                            40.0,
                            ob,
                        ))
                        .when(has_unread && !self.dock.working, |el| {
                            el.child(
                                div()
                                    .absolute()
                                    .top(px(2.0))
                                    .right(px(2.0))
                                    .w(px(9.0))
                                    .h(px(9.0))
                                    .rounded_full()
                                    .bg(ob.accent())
                                    .border_1()
                                    .border_color(glass_bg),
                            )
                        }),
                );
        }

        // Expanded floating BrowserDock stack (`max-w: 640px`)
        let mut stack = div()
            .id("browser-dock-expanded")
            .w_full()
            .max_w(px(BROWSER_DOCK_MAX_WIDTH_PX))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(8.0));

        // 1. Optional stacked `BrowserIsland` above composer pill
        if let Some(island_view) = island {
            let island_card: AnyElement = match island_view {
                BrowserIslandView::ActivityAgent { label } => div()
                    .id("browser-island-activity-agent")
                    .h(px(34.0))
                    .pl(px(10.0))
                    .pr(px(5.0))
                    .rounded_full()
                    .bg(glass_bg)
                    .border_1()
                    .border_color(glass_border)
                    .shadow_md()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::LoaderSpin,
                        13.5,
                        ob.text_muted(),
                    ))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(ob.text_secondary())
                            .child(label),
                    )
                    .child(
                        div()
                            .id("browser-takeover-btn")
                            .h(px(24.0))
                            .px(px(10.0))
                            .rounded_full()
                            .bg(ob.bg_control_active())
                            .border_1()
                            .border_color(ob.border_strong_hairline())
                            .hover(|s| s.bg(ob.hover()))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_primary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.user_take_over(cx);
                                    cx.stop_propagation();
                                }),
                            )
                            .child(if is_zh { "接管" } else { "Take over" }),
                    )
                    .into_any_element(),

                BrowserIslandView::ActivityUser => div()
                    .id("browser-island-activity-user")
                    .h(px(34.0))
                    .pl(px(10.0))
                    .pr(px(5.0))
                    .rounded_full()
                    .bg(glass_bg)
                    .border_1()
                    .border_color(glass_border)
                    .shadow_md()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::MousePointer2,
                        13.5,
                        ob.success(),
                    ))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(ob.text_primary())
                            .child(if is_zh {
                                "你正在控制该页面"
                            } else {
                                "You're controlling this page"
                            }),
                    )
                    .child(
                        div()
                            .id("browser-resume-ai-btn")
                            .h(px(24.0))
                            .px(px(10.0))
                            .rounded_full()
                            .bg(ob.surface_light())
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_on_light())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.user_resume_ai_from_dock(cx);
                                    cx.stop_propagation();
                                }),
                            )
                            .child(if is_zh { "完成" } else { "Done" }),
                    )
                    .into_any_element(),

                BrowserIslandView::ActivityRequest { agent_name, reason } => div()
                    .id("browser-island-activity-request")
                    .min_h(px(34.0))
                    .pl(px(10.0))
                    .pr(px(5.0))
                    .py(px(4.0))
                    .rounded_full()
                    .bg(glass_bg)
                    .border_1()
                    .border_color(soft_rgba(ob.warning(), 0.40))
                    .shadow_md()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::MousePointer2,
                        13.5,
                        ob.warning(),
                    ))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(ob.text_primary())
                            .child(if reason.trim().is_empty() {
                                if is_zh {
                                    format!("{agent_name} 需要你在该页面操作")
                                } else {
                                    format!("{agent_name} needs you on this page")
                                }
                            } else if is_zh {
                                format!("{agent_name} 需要你在该页面操作：{reason}")
                            } else {
                                format!("{agent_name} needs you: {reason}")
                            }),
                    )
                    .child(
                        div()
                            .id("browser-request-done-btn")
                            .h(px(24.0))
                            .px(px(10.0))
                            .rounded_full()
                            .bg(ob.surface_light())
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_on_light())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.user_resume_ai_from_dock(cx);
                                    cx.stop_propagation();
                                }),
                            )
                            .child(if is_zh { "完成" } else { "Done" }),
                    )
                    .into_any_element(),

                BrowserIslandView::Reply {
                    id,
                    body,
                    is_question,
                    ..
                } => {
                    let dismiss_id = id.clone();
                    div()
                        .id("browser-island-reply-card")
                        .w_full()
                        .p(px(12.0))
                        .rounded(px(14.0))
                        .bg(glass_bg)
                        .border_1()
                        .border_color(glass_border)
                        .shadow_lg()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                            this.dock.reply_hovered = *hovered;
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(render_browser_owner_avatar(
                                    Some(&self.dock.active_agent),
                                    false,
                                    16.0,
                                    ob,
                                ))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_secondary())
                                        .child(self.dock.active_agent.name.clone()),
                                )
                                .child(
                                    div()
                                        .id("browser-island-reply-close")
                                        .ml_auto()
                                        .w(px(22.0))
                                        .h(px(22.0))
                                        .rounded(px(6.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .hover(|s| s.bg(ob.hover()))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.dock.dismiss_reply(&dismiss_id);
                                                cx.notify();
                                                cx.stop_propagation();
                                            }),
                                        )
                                        .child(openbot_browser_icon(
                                            OpenBotBrowserIcon::CloseX,
                                            12.0,
                                            ob.text_muted(),
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(ob.text_primary())
                                .child(body),
                        )
                        .when(is_question, |card| {
                            card.child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .child(
                                        div()
                                            .id("browser-island-answer-in-chat")
                                            .h(px(26.0))
                                            .px(px(10.0))
                                            .rounded_full()
                                            .bg(ob.bg_control_active())
                                            .border_1()
                                            .border_color(ob.border_strong_hairline())
                                            .hover(|s| s.bg(ob.hover()))
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .text_size(px(12.0))
                                            .text_color(ob.text_primary())
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    this.request_back_to_chat(false, cx);
                                                    cx.stop_propagation();
                                                }),
                                            )
                                            .child(if is_zh {
                                                "在对话中回答"
                                            } else {
                                                "Answer in chat"
                                            }),
                                    ),
                            )
                        })
                        .into_any_element()
                }

                BrowserIslandView::Approval { title, detail, .. } => div()
                    .id("browser-island-approval-card")
                    .w_full()
                    .p(px(12.0))
                    .rounded(px(14.0))
                    .bg(glass_bg)
                    .border_1()
                    .border_color(soft_rgba(ob.accent(), 0.45))
                    .shadow_lg()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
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
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.text_primary())
                                    .child(title),
                            )
                            .when(!detail.is_empty(), |col| {
                                col.child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(ob.text_secondary())
                                        .truncate()
                                        .child(detail),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id("browser-island-approval-open-chat")
                            .h(px(28.0))
                            .px(px(11.0))
                            .rounded_full()
                            .bg(ob.accent())
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xFFFFFF))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.request_back_to_chat(false, cx);
                                    cx.stop_propagation();
                                }),
                            )
                            .child(if is_zh { "去对话审批" } else { "Review in chat" }),
                    )
                    .into_any_element(),
            };
            stack = stack.child(island_card);
        }

        // 2. Optional floating queued messages summary
        if !self.dock.queued_messages.is_empty() {
            let count = self.dock.queued_messages.len();
            let first = self
                .dock
                .queued_messages
                .first()
                .map(|(_, t)| crate::views::composer::format_compact_queue_preview(t, is_zh))
                .unwrap_or_default();
            stack = stack.child(
                div()
                    .w_full()
                    .px(px(24.0))
                    .child(
                        div()
                            .w_full()
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded_t(px(12.0))
                            .bg(glass_bg)
                            .border_1()
                            .border_color(glass_border)
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_secondary())
                                    .child(if is_zh {
                                        format!("队列 ({count}):")
                                    } else {
                                        format!("Queued ({count}):")
                                    }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(px(11.5))
                                    .text_color(ob.text_muted())
                                    .child(first),
                            ),
                    ),
            );
        }

        // 3. Main Floating Glass Composer Pill (with optional removable Selected Elements strip)
        let dock_focused = self.active_input == ActiveBrowserInput::BrowserDockInput;
        let has_picked = !self.dock.picked_elements.is_empty();
        let has_content = self.dock.has_pending_input();
        let show_stop = self.dock.working && !has_content;
        let placeholder = if has_picked {
            if is_zh {
                "描述想对已选元素做什么，或直接发送…".to_string()
            } else {
                "Ask about selected elements, or press Enter…".to_string()
            }
        } else if is_zh {
            format!("发消息给 {}", self.dock.active_agent.name)
        } else {
            format!("Message {}", self.dock.active_agent.name)
        };

        let send_btn_bg = if show_stop || has_content {
            ob.surface_light()
        } else {
            soft_rgba(ob.surface_light(), 0.72)
        };

        let input_row = div()
            .w_full()
            .min_h(px(if has_picked { 42.0 } else { 44.0 }))
            .pl(px(10.0))
            .pr(px(6.0))
            .py(px(6.0))
            .flex()
            .items_end()
            .gap(px(8.0))
            .child(
                div()
                    .h(px(32.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(render_browser_owner_avatar(
                        Some(&self.dock.active_agent),
                        self.dock.working,
                        24.0,
                        ob,
                    )),
            )
            .child(
                div()
                    .id("browser-dock-input")
                    .flex_1()
                    .min_w(px(0.0))
                    .min_h(px(32.0))
                    .py(px(4.0))
                    .flex()
                    .items_center()
                    .cursor_text()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            crate::components::ui::notify_caret_activity();
                            this.close_all_browser_popovers();
                            this.set_active_input(
                                ActiveBrowserInput::BrowserDockInput,
                                Some(window),
                                cx,
                            );
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        crate::components::ui::render_unified_scrollable_multiline_input(
                            "browser-dock-input-scroll",
                            &self.dock_scroll_handle,
                            &self.dock.draft,
                            None,
                            &placeholder,
                            dock_focused,
                            false,
                            13.5,
                            136.0,
                            crate::components::ui::ImeAnchorKey::BrowserInput,
                            &self.palette,
                        ),
                    ),
            )
            // Tuck chevron (`⌄`) — shrinks dock into compact bottom-right floating live Bot Avatar
            .child(
                div()
                    .h(px(32.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .id("browser-dock-tuck-btn")
                            .w(px(28.0))
                            .h(px(28.0))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(ob.hover()))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.toggle_dock_tucked(cx);
                                    cx.stop_propagation();
                                }),
                            )
                            .child(openbot_browser_icon(
                                OpenBotBrowserIcon::ChevronDown,
                                15.0,
                                ob.text_secondary(),
                            )),
                    ),
            )
            // Send (`↑`) or Stop (`■`) circular white button
            .child(
                div()
                    .id("browser-dock-send-btn")
                    .w(px(32.0))
                    .h(px(32.0))
                    .rounded_full()
                    .flex_shrink_0()
                    .bg(send_btn_bg)
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            if show_stop {
                                cx.emit(BrowserWorkspaceEvent::StopActiveTurn);
                            } else {
                                this.submit_dock_message(cx);
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .child(openbot_browser_icon(
                        if show_stop {
                            OpenBotBrowserIcon::StopSquare
                        } else {
                            OpenBotBrowserIcon::ArrowUp
                        },
                        if show_stop { 12.0 } else { 15.0 },
                        ob.text_on_light(),
                    )),
            );

        let composer_pill = if has_picked {
            let mut chips_row = div()
                .id("browser-dock-picked-elements")
                .w_full()
                .px(px(10.0))
                .pt(px(8.0))
                .pb(px(4.0))
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.0));

            for (idx, item) in self.dock.picked_elements.iter().enumerate() {
                let (kind_label, preview_opt) =
                    crate::views::browser::format_picked_element_chip(&item.element, is_zh);
                let tab_id = item.element.tab_id;
                let backend_node_id = item.element.backend_node_id;
                let chip = div()
                    .id(("browser-dock-picked-chip", idx))
                    .h(px(26.0))
                    .max_w(px(270.0))
                    .pl(px(8.0))
                    .pr(px(5.0))
                    .rounded_full()
                    .bg(soft_rgba(ob.accent(), 0.14))
                    .border_1()
                    .border_color(soft_rgba(ob.accent(), 0.34))
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .on_hover(cx.listener(move |this, hovered: &bool, _, _cx| {
                        if *hovered {
                            this.cef_host.highlight_node(tab_id, Some(backend_node_id));
                        } else {
                            this.cef_host.highlight_node(tab_id, None);
                        }
                    }))
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::SelectElement,
                        12.0,
                        ob.accent_text(),
                    ))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.accent_text())
                            .child(kind_label),
                    )
                    .when_some(preview_opt, |pill, preview| {
                        pill.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(11.0))
                                .text_color(ob.text_muted())
                                .child("·"),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(12.0))
                                .text_color(ob.text_primary())
                                .child(preview),
                        )
                    })
                    .child(
                        div()
                            .id(("browser-dock-picked-remove", idx))
                            .w(px(16.0))
                            .h(px(16.0))
                            .rounded_full()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(soft_rgba(ob.accent(), 0.24)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.remove_dock_picked_element(idx, cx);
                                    cx.stop_propagation();
                                }),
                            )
                            .child(openbot_browser_icon(
                                OpenBotBrowserIcon::CloseX,
                                10.0,
                                ob.text_secondary(),
                            )),
                    );
                chips_row = chips_row.child(chip);
            }

            if self.dock.picked_elements.len() >= 2 {
                chips_row = chips_row.child(
                    div()
                        .id("browser-dock-picked-clear")
                        .ml_auto()
                        .h(px(22.0))
                        .px(px(7.0))
                        .rounded_full()
                        .cursor_pointer()
                        .hover(|s| s.bg(ob.hover()))
                        .flex()
                        .items_center()
                        .text_size(px(11.0))
                        .text_color(ob.text_muted())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.clear_dock_picked_elements(cx);
                                cx.stop_propagation();
                            }),
                        )
                        .child(if is_zh { "清空" } else { "Clear" }),
                );
            }

            div()
                .id("browser-dock-composer-pill")
                .w_full()
                .rounded(px(20.0))
                .bg(glass_bg)
                .border_1()
                .border_color(if dock_focused {
                    ob.border_strong_hairline()
                } else {
                    glass_border
                })
                .shadow_lg()
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(chips_row)
                .child(
                    div()
                        .w_full()
                        .px(px(10.0))
                        .child(div().w_full().h(px(1.0)).bg(ob.border_hairline())),
                )
                .child(input_row)
        } else {
            div()
                .id("browser-dock-composer-pill")
                .w_full()
                .min_h(px(44.0))
                .rounded(px(22.0))
                .bg(glass_bg)
                .border_1()
                .border_color(if dock_focused {
                    ob.border_strong_hairline()
                } else {
                    glass_border
                })
                .shadow_lg()
                .flex()
                .items_center()
                .child(input_row)
        };

        stack.child(composer_pill)
    }
}
