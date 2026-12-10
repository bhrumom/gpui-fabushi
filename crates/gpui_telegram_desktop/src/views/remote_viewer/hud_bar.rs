//! Collapsible Parsec / Apple Screen Sharing style floating HUD pill and reconnect overlay.

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::remote_control_contracts::StreamQuality;
use gpui_telegram_proto::TailnetRelayMode;

use crate::i18n::tr_str;
use crate::platform::mac::macos_permissions_drag::{hide_drag_hud, request_permissions_refresh};
use crate::theme::assets::{IconName, tg_icon};
use crate::theme::palette::TdesktopThemePalette;
use crate::views::computer_workbench::remote_viewer::geometry::ViewportFitMode;
use crate::views::computer_workbench::remote_viewer::hud_popovers::render_hud_popover;
use crate::views::computer_workbench::remote_viewer::telemetry::{
    StreamConnectionState, format_os_badge,
};
use crate::views::computer_workbench::{
    ComputerWorkbench, WorkbenchCommand, WorkbenchHudPopover, WorkbenchTab,
};

pub(crate) fn hud_chip_dynamic(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    accent_hex: u32,
    on_click: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .cursor_pointer()
        .px(px(8.0))
        .py(px(4.0))
        .rounded(px(7.0))
        .bg(if active {
            TdesktopThemePalette::rgba_with_alpha(accent_hex, 0.28)
        } else {
            rgba(0xFFFFFF12)
        })
        .hover(|s| s.bg(rgba(0xFFFFFF26)))
        .border_1()
        .border_color(if active {
            rgb(accent_hex).into()
        } else {
            rgba(0xFFFFFF20)
        })
        .text_size(px(11.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(if active { 0xFFFFFF } else { 0xE2E8F0 }))
        .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
            cx.stop_propagation();
            on_click(ev, window, cx);
        })
        .child(label.into())
}

pub(crate) fn render_floating_hud(
    wb: &ComputerWorkbench,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ComputerWorkbench>,
) -> AnyElement {
    let is_zh = lang.starts_with("zh");
    let is_p2p = wb
        .tailnet_peer
        .as_ref()
        .is_some_and(|p| p.relay_mode == TailnetRelayMode::DirectUdp);
    let pill_color = match &wb.connection_state {
        StreamConnectionState::Connected => {
            if is_p2p || wb.is_local_device {
                0x22C55E
            } else {
                pal.accent
            }
        }
        StreamConnectionState::Connecting | StreamConnectionState::Reconnecting { .. } => 0xF59E0B,
        StreamConnectionState::Disconnected { .. } => pal.danger,
    };
    let pill_text = wb.telemetry.format_hud_pill(is_zh, &wb.connection_state);
    let os_badge = format_os_badge(&wb.device.os_name, wb.node_kind, is_zh);

    if !wb.hud_expanded && wb.active_tab == WorkbenchTab::DesktopScreen {
        return div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(6.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .id("wb-hud-collapsed-pill")
                    .px(px(10.0))
                    .py(px(4.5))
                    .rounded(px(999.0))
                    .bg(rgba(0x0B1120DC))
                    .border_1()
                    .border_color(rgba(0xFFFFFF24))
                    .shadow_lg()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("wb-hud-telemetry-pill")
                            .cursor_pointer()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_popover(WorkbenchHudPopover::Telemetry);
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .w(px(7.0))
                                    .h(px(7.0))
                                    .rounded(px(999.0))
                                    .bg(rgb(pill_color)),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xF8FAFC))
                                    .child(pill_text),
                            ),
                    )
                    .child(div().w(px(1.0)).h(px(12.0)).bg(rgba(0xFFFFFF22)))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xCBD5E1))
                                    .child(wb.device.name.clone()),
                            )
                            .child(
                                div()
                                    .px(px(5.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(rgba(0xFFFFFF16))
                                    .text_size(px(9.5))
                                    .text_color(rgb(0x94A3B8))
                                    .child(os_badge),
                            ),
                    )
                    .child(hud_chip_dynamic(
                        "wb-hud-expand-btn",
                        "⌄",
                        false,
                        pal.accent,
                        cx.listener(|this, _, _, cx| {
                            this.toggle_hud_expanded();
                            cx.notify();
                        }),
                    ))
                    .child(
                        div()
                            .id("wb-hud-quick-disconnect")
                            .cursor_pointer()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(999.0))
                            .hover(|s| {
                                s.bg(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.35))
                            })
                            .text_size(px(11.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xFCA5A5))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    hide_drag_hud();
                                    this.request_disconnect();
                                    cx.notify();
                                }),
                            )
                            .child("×"),
                    ),
            )
            .when(
                wb.hud_active_popover == Some(WorkbenchHudPopover::Telemetry),
                |col| col.child(render_hud_popover(wb, WorkbenchHudPopover::Telemetry, pal, lang, cx)),
            )
            .into_any_element();
    }

    let fit_label = match wb.fit_mode {
        ViewportFitMode::Fit => tr_str(lang, "适应", "Fit"),
        ViewportFitMode::NativeOneToOne => "1:1",
        ViewportFitMode::Fullscreen => tr_str(lang, "全屏", "Full"),
    };
    let next_fit = match wb.fit_mode {
        ViewportFitMode::Fit => ViewportFitMode::NativeOneToOne,
        ViewportFitMode::NativeOneToOne => ViewportFitMode::Fullscreen,
        ViewportFitMode::Fullscreen => ViewportFitMode::Fit,
    };
    let quality_label = format!(
        "{} {}fps",
        match wb.stream_settings.quality {
            StreamQuality::Ultra4K | StreamQuality::Original => "4K",
            StreamQuality::Hd => "HD",
            StreamQuality::Smooth => tr_str(lang, "流畅", "Smooth"),
            StreamQuality::Auto => "Auto",
        },
        wb.stream_settings.target_fps,
    );

    let mut col = div()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(6.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .id("wb-hud-expanded-bar")
                .px(px(10.0))
                .py(px(5.5))
                .rounded(px(12.0))
                .bg(rgba(0x0B1120EC))
                .border_1()
                .border_color(rgba(0xFFFFFF28))
                .shadow_xl()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(5.0))
                .child(
                    div()
                        .id("wb-hud-telemetry-btn")
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(3.5))
                        .rounded(px(999.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(pill_color, 0.22))
                        .border_1()
                        .border_color(rgb(pill_color))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_popover(WorkbenchHudPopover::Telemetry);
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .w(px(6.0))
                                .h(px(6.0))
                                .rounded(px(999.0))
                                .bg(rgb(pill_color)),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(0xFFFFFF))
                                .child(pill_text),
                        ),
                )
                .child(
                    div()
                        .px(px(4.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xF8FAFC))
                                .child(wb.device.name.clone()),
                        )
                        .child(
                            div()
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(rgba(0xFFFFFF16))
                                .text_size(px(9.5))
                                .text_color(rgb(0x94A3B8))
                                .child(os_badge),
                        ),
                )
                .child(div().w(px(1.0)).h(px(14.0)).bg(rgba(0xFFFFFF20)))
                .child(hud_chip_dynamic(
                    "wb-tab-desktop",
                    tr_str(lang, "桌面", "Desktop"),
                    wb.active_tab == WorkbenchTab::DesktopScreen,
                    pal.accent,
                    cx.listener(|this, _, _, cx| {
                        this.switch_tab(WorkbenchTab::DesktopScreen, cx);
                        cx.notify();
                    }),
                ))
                .child(hud_chip_dynamic(
                    "wb-tab-terminal",
                    tr_str(lang, "终端", "Terminal"),
                    wb.active_tab == WorkbenchTab::RemoteTerminal,
                    pal.accent,
                    cx.listener(|this, _, _, cx| {
                        this.switch_tab(WorkbenchTab::RemoteTerminal, cx);
                        cx.notify();
                    }),
                ))
                .child(hud_chip_dynamic(
                    "wb-tab-files",
                    if wb.file_transfers.is_empty() {
                        tr_str(lang, "文件", "Files").to_string()
                    } else {
                        format!("{} ({})", tr_str(lang, "文件", "Files"), wb.file_transfers.len())
                    },
                    wb.active_tab == WorkbenchTab::RemoteFiles,
                    pal.accent,
                    cx.listener(|this, _, _, cx| {
                        this.switch_tab(WorkbenchTab::RemoteFiles, cx);
                        cx.notify();
                    }),
                ))
                .child(div().w(px(1.0)).h(px(14.0)).bg(rgba(0xFFFFFF20)))
                .child(hud_chip_dynamic(
                    "wb-hud-fit-btn",
                    fit_label,
                    wb.fit_mode != ViewportFitMode::Fit,
                    0x38BDF8,
                    cx.listener(move |this, _, window, cx| {
                        let want_full = next_fit == ViewportFitMode::Fullscreen;
                        if window.is_fullscreen() != want_full {
                            window.toggle_fullscreen();
                        }
                        this.set_fit_mode(next_fit);
                        cx.notify();
                    }),
                ))
                .child(hud_chip_dynamic(
                    "wb-hud-display-btn",
                    format!(
                        "{} #{}",
                        tr_str(lang, "屏幕", "Disp"),
                        wb.stream_settings.display_index
                    ),
                    wb.hud_active_popover == Some(WorkbenchHudPopover::Displays),
                    pal.accent,
                    cx.listener(|this, _, _, cx| {
                        this.enqueue_command(WorkbenchCommand::ListDisplays);
                        this.toggle_popover(WorkbenchHudPopover::Displays);
                        cx.notify();
                    }),
                ))
                .child(hud_chip_dynamic(
                    "wb-hud-quality-btn",
                    quality_label,
                    wb.hud_active_popover == Some(WorkbenchHudPopover::Quality),
                    pal.accent,
                    cx.listener(|this, _, _, cx| {
                        this.toggle_popover(WorkbenchHudPopover::Quality);
                        cx.notify();
                    }),
                ))
                .child(hud_chip_dynamic(
                    "wb-hud-input-btn",
                    tr_str(lang, "键鼠·剪贴板", "Input & Clip"),
                    wb.hud_active_popover == Some(WorkbenchHudPopover::InputClip),
                    0x14B8A6,
                    cx.listener(|this, _, _, cx| {
                        this.toggle_popover(WorkbenchHudPopover::InputClip);
                        cx.notify();
                    }),
                ))
                .child(hud_chip_dynamic(
                    "wb-hud-hotkeys-btn",
                    tr_str(lang, "快捷键", "Hotkeys"),
                    wb.hud_active_popover == Some(WorkbenchHudPopover::Hotkeys),
                    pal.accent,
                    cx.listener(|this, _, _, cx| {
                        this.toggle_popover(WorkbenchHudPopover::Hotkeys);
                        cx.notify();
                    }),
                ))
                .child(hud_chip_dynamic(
                    "wb-hud-privacy-btn",
                    tr_str(lang, "隐私屏", "Privacy"),
                    wb.stream_settings.privacy_screen,
                    0x14B8A6,
                    cx.listener(|this, _, _, cx| {
                        this.toggle_privacy_screen();
                        cx.notify();
                    }),
                ))
                .child(hud_chip_dynamic(
                    "wb-hud-screenshot-btn",
                    tr_str(lang, "截屏", "Snap"),
                    false,
                    pal.accent,
                    cx.listener(|this, _, _, cx| {
                        this.trigger_screenshot();
                        cx.notify();
                    }),
                ))
                .child(hud_chip_dynamic(
                    "wb-hud-files-btn",
                    format!("⇅ {}", wb.file_transfers.len()),
                    wb.file_drawer_open,
                    0x38BDF8,
                    cx.listener(|this, _, _, cx| {
                        this.file_drawer_open = !this.file_drawer_open;
                        cx.notify();
                    }),
                ))
                .child(hud_chip_dynamic(
                    "wb-hud-sandboxes-btn",
                    tr_str(lang, "空间/沙盒", "Spaces"),
                    wb.hud_active_popover == Some(WorkbenchHudPopover::Sandboxes),
                    0x8B5CF6,
                    cx.listener(|this, _, _, cx| {
                        this.enqueue_command(WorkbenchCommand::RefreshLocalWindows);
                        this.toggle_popover(WorkbenchHudPopover::Sandboxes);
                        cx.notify();
                    }),
                ))
                .child(hud_chip_dynamic(
                    "wb-hud-pip-btn",
                    tr_str(lang, "置顶画中画", "PiP"),
                    false,
                    0x38BDF8,
                    cx.listener(|this, _, _, cx| {
                        this.enqueue_command(WorkbenchCommand::PopOutSystemPip);
                        cx.notify();
                    }),
                ))
                .child(hud_chip_dynamic(
                    "wb-hud-power-btn",
                    tr_str(lang, "电源", "Power"),
                    wb.hud_active_popover == Some(WorkbenchHudPopover::Power),
                    pal.danger,
                    cx.listener(|this, _, _, cx| {
                        this.pending_power_confirm = None;
                        this.toggle_popover(WorkbenchHudPopover::Power);
                        cx.notify();
                    }),
                ))
                .when(
                    cfg!(target_os = "macos")
                        || wb.needs_screen_permission_guide
                        || wb.needs_accessibility_permission_guide,
                    |bar| {
                        bar.child(hud_chip_dynamic(
                            "wb-perm-guide-btn",
                            tr_str(lang, "权限", "Perms"),
                            wb.needs_screen_permission_guide
                                || wb.needs_accessibility_permission_guide
                                || wb.force_local_permission_modal,
                            0xF59E0B,
                            cx.listener(|this, _, _, cx| {
                                let open = this.needs_screen_permission_guide
                                    || this.needs_accessibility_permission_guide
                                    || this.force_local_permission_modal;
                                if open {
                                    this.needs_screen_permission_guide = false;
                                    this.needs_accessibility_permission_guide = false;
                                    this.force_local_permission_modal = false;
                                    this.remote_permission_error = None;
                                    hide_drag_hud();
                                } else {
                                    this.force_local_permission_modal = true;
                                    request_permissions_refresh(true);
                                }
                                cx.notify();
                            }),
                        ))
                    },
                )
                .when(wb.is_desktop_keyboard_captured(), |bar| {
                    let chord_hint = crate::views::computer_workbench::remote_viewer::input_codec::keyboard_release_chord_hint(is_zh);
                    bar.child(hud_chip_dynamic(
                        "wb-hud-kb-release-chord",
                        chord_hint,
                        false,
                        0xF59E0B,
                        cx.listener(|this, _, _, cx| {
                            this.toggle_keyboard_capture();
                            cx.notify();
                        }),
                    ))
                })
                .when(wb.active_tab == WorkbenchTab::DesktopScreen, |bar| {
                    bar.child(hud_chip_dynamic(
                        "wb-hud-collapse-btn",
                        "⌃",
                        false,
                        pal.accent,
                        cx.listener(|this, _, _, cx| {
                            this.toggle_hud_expanded();
                            cx.notify();
                        }),
                    ))
                })
                .child(
                    div()
                        .id("wb-disconnect-btn")
                        .cursor_pointer()
                        .px(px(9.0))
                        .py(px(4.0))
                        .rounded(px(7.0))
                        .bg(rgb(pal.danger))
                        .hover(|s| s.opacity(0.9))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(0xFFFFFF))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                hide_drag_hud();
                                this.request_disconnect();
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "断开", "Disconnect")),
                ),
        );

    if let Some(popover) = wb.hud_active_popover {
        col = col.child(render_hud_popover(wb, popover, pal, lang, cx));
    }
    col.into_any_element()
}

pub(crate) fn render_reconnect_overlay(
    wb: &ComputerWorkbench,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ComputerWorkbench>,
) -> Option<AnyElement> {
    let is_zh = lang.starts_with("zh");
    let (title, subtitle) = match &wb.connection_state {
        StreamConnectionState::Reconnecting {
            attempt,
            next_retry_ms,
            last_error,
        } => {
            let secs = (*next_retry_ms as f32) / 1000.0;
            let title = if is_zh {
                format!("连接中断，正在自动重连（第 {attempt} 次）...")
            } else {
                format!("Connection lost — Reconnecting (attempt #{attempt})...")
            };
            let sub = if last_error.trim().is_empty() {
                if is_zh {
                    format!("将在 {secs:.0} 秒后重试")
                } else {
                    format!("Next retry in {secs:.0}s")
                }
            } else if is_zh {
                format!("{last_error} · {secs:.0}s 后重试")
            } else {
                format!("{last_error} · retrying in {secs:.0}s")
            };
            (title, sub)
        }
        StreamConnectionState::Disconnected { reason } => {
            let title =
                tr_str(lang, "远程连接已断开", "Remote Session Disconnected").to_string();
            let sub = reason.clone().unwrap_or_else(|| {
                tr_str(
                    lang,
                    "远程设备当前离线或不可达",
                    "Remote host is offline or unreachable",
                )
                .to_string()
            });
            (title, sub)
        }
        StreamConnectionState::Connected | StreamConnectionState::Connecting => return None,
    };

    Some(
        div()
            .id("wb-reconnect-overlay")
            .absolute()
            .inset_0()
            .bg(rgba(0x020617C8))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w(px(360.0))
                    .p(px(20.0))
                    .rounded(px(14.0))
                    .bg(rgba(0x0F172AF5))
                    .border_1()
                    .border_color(rgba(0xFFFFFF26))
                    .shadow_xl()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(10.0))
                    .child(tg_icon(IconName::ComputerDesktop, 32.0, 0xF59E0B))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xF8FAFC))
                            .child(title),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x94A3B8))
                            .child(subtitle),
                    )
                    .child(
                        div()
                            .mt(px(6.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(hud_chip_dynamic(
                                "wb-reconnect-now-btn",
                                tr_str(lang, "立即重连", "Reconnect Now"),
                                true,
                                pal.accent,
                                cx.listener(|this, _, _, cx| {
                                    this.trigger_reconnect_now();
                                    cx.notify();
                                }),
                            ))
                            .child(hud_chip_dynamic(
                                "wb-reconnect-disconnect-btn",
                                tr_str(lang, "断开会话", "Disconnect"),
                                false,
                                pal.danger,
                                cx.listener(|this, _, _, cx| {
                                    hide_drag_hud();
                                    this.request_disconnect();
                                    cx.notify();
                                }),
                            )),
                    ),
            )
            .into_any_element(),
    )
}
