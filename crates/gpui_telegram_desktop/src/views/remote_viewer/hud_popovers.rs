//! Floating HUD popovers (Quality/Audio, Displays, Input & Clipboard, Hotkeys, Power 2-step confirm, Telemetry).

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::remote_control_contracts::{
    ColorSubsampling, PowerActionKind, StreamCodec, StreamQuality,
};

use crate::i18n::tr_str;
use crate::theme::palette::TdesktopThemePalette;
use crate::views::computer_workbench::remote_viewer::hud_bar::hud_chip_dynamic;
use crate::views::computer_workbench::remote_viewer::input_codec::is_valid_unicast_wol_mac;
use crate::views::computer_workbench::remote_viewer::telemetry::{
    format_codec_label, format_power_action_label,
};
use crate::views::computer_workbench::{
    ComputerWorkbench, MouseControlMode, WorkbenchCommand, WorkbenchHotkeyPreset,
    WorkbenchHudPopover,
};

pub(crate) fn render_hud_popover(
    wb: &ComputerWorkbench,
    popover: WorkbenchHudPopover,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ComputerWorkbench>,
) -> AnyElement {
    let is_zh = lang.starts_with("zh");
    let mut box_el = div()
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(11.0))
        .bg(rgba(0x0B1120F5))
        .border_1()
        .border_color(rgba(0xFFFFFF2A))
        .shadow_xl()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

    match popover {
        WorkbenchHudPopover::Quality | WorkbenchHudPopover::Audio => {
            box_el = box_el
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(0x94A3B8))
                                .child(tr_str(lang, "画质:", "Quality:")),
                        )
                        .children(
                            [
                                (StreamQuality::Auto, "Auto", "wb-qual-auto"),
                                (StreamQuality::Smooth, tr_str(lang, "流畅", "Smooth"), "wb-qual-smooth"),
                                (StreamQuality::Hd, "HD 1080p", "wb-qual-hd"),
                                (StreamQuality::Ultra4K, "Ultra 4K", "wb-qual-4k"),
                            ]
                            .into_iter()
                            .map(|(q, lbl, id)| {
                                hud_chip_dynamic(
                                    id,
                                    lbl,
                                    wb.stream_settings.quality == q,
                                    pal.accent,
                                    cx.listener(move |this, _, _, cx| {
                                        this.set_stream_quality(q);
                                        cx.notify();
                                    }),
                                )
                            }),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(0x94A3B8))
                                .child(tr_str(lang, "目标帧率:", "FPS:")),
                        )
                        .children([30u32, 60, 120].into_iter().map(|fps| {
                            hud_chip_dynamic(
                                ("wb-fps", fps as usize),
                                format!("{fps}fps"),
                                wb.stream_settings.target_fps == fps,
                                pal.accent,
                                cx.listener(move |this, _, _, cx| {
                                    this.set_stream_fps(fps);
                                    cx.notify();
                                }),
                            )
                        }))
                        .child(div().w(px(6.0)))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(0x94A3B8))
                                .child(tr_str(lang, "编码:", "Codec:")),
                        )
                        .children(
                            [
                                StreamCodec::Auto,
                                StreamCodec::H264,
                                StreamCodec::H265,
                                StreamCodec::JpegFallback,
                            ]
                            .into_iter()
                            .enumerate()
                            .map(|(idx, c)| {
                                hud_chip_dynamic(
                                    ("wb-codec", idx),
                                    format_codec_label(c),
                                    wb.stream_settings.codec == c,
                                    0x8B5CF6,
                                    cx.listener(move |this, _, _, cx| {
                                        this.set_stream_codec(c);
                                        cx.notify();
                                    }),
                                )
                            }),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(5.0))
                        .child(hud_chip_dynamic(
                            "wb-qual-444",
                            "4:4:4",
                            wb.stream_settings.color_mode == ColorSubsampling::TrueColor444,
                            0x8B5CF6,
                            cx.listener(|this, _, _, cx| {
                                this.toggle_truecolor_444();
                                cx.notify();
                            }),
                        ))
                        .child(hud_chip_dynamic(
                            "wb-qual-hdr",
                            "HDR",
                            wb.stream_settings.hdr,
                            0xF59E0B,
                            cx.listener(|this, _, _, cx| {
                                this.toggle_hdr();
                                cx.notify();
                            }),
                        ))
                        .child(hud_chip_dynamic(
                            "wb-audio-stream-toggle",
                            tr_str(lang, "远程音频", "Remote Audio"),
                            wb.stream_settings.audio_enabled,
                            0x22C55E,
                            cx.listener(|this, _, _, cx| {
                                this.toggle_audio_enabled();
                                cx.notify();
                            }),
                        ))
                        .child(hud_chip_dynamic(
                            "wb-audio-mute-host-toggle",
                            tr_str(lang, "静音被控端", "Mute Host"),
                            wb.stream_settings.mute_remote_speaker,
                            0xF59E0B,
                            cx.listener(|this, _, _, cx| {
                                this.toggle_mute_remote_speaker();
                                cx.notify();
                            }),
                        )),
                );
        }
        WorkbenchHudPopover::Displays => {
            box_el = box_el.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xE2E8F0))
                            .child(tr_str(lang, "多显示器切换", "Remote Displays")),
                    )
                    .child(hud_chip_dynamic(
                        "wb-hud-virtual-disp-btn",
                        tr_str(lang, "远程虚拟屏", "Virtual Display"),
                        wb.virtual_display_enabled,
                        0x8B5CF6,
                        cx.listener(|this, _, _, cx| {
                            this.toggle_virtual_display();
                            cx.notify();
                        }),
                    )),
            );
            for d in &wb.displays {
                let did = d.display_id;
                let primary_tag = if d.is_primary {
                    tr_str(lang, " · 主屏", " · Primary")
                } else {
                    ""
                };
                let virt_tag = if d.is_virtual {
                    tr_str(lang, " · 虚拟", " · Virtual")
                } else {
                    ""
                };
                let label = format!(
                    "#{} {} ({}×{} @ {}Hz{}{})",
                    did, d.name, d.width, d.height, d.refresh_hz, primary_tag, virt_tag
                );
                // Dynamic GPUI ElementId keyed by display_id avoids collisions for >= 4 monitors!
                box_el = box_el.child(hud_chip_dynamic(
                    ("wb-disp", did as usize),
                    label,
                    wb.stream_settings.display_index == did,
                    pal.accent,
                    cx.listener(move |this, _, _, cx| {
                        this.switch_display(did);
                        cx.notify();
                    }),
                ));
            }
        }
        WorkbenchHudPopover::InputClip => {
            box_el = box_el
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(hud_chip_dynamic(
                            "wb-input-kb-toggle",
                            tr_str(lang, "键盘捕获", "Keyboard Capture"),
                            wb.is_keyboard_captured,
                            0x22C55E,
                            cx.listener(|this, _, _, cx| {
                                this.toggle_keyboard_capture();
                                cx.notify();
                            }),
                        ))
                        .child(hud_chip_dynamic(
                            "wb-input-mouse-toggle",
                            tr_str(lang, "鼠标控制", "Mouse Capture"),
                            wb.is_mouse_captured,
                            0x22C55E,
                            cx.listener(|this, _, _, cx| {
                                this.toggle_mouse_capture();
                                cx.notify();
                            }),
                        ))
                        .child(hud_chip_dynamic(
                            "wb-mouse-abs",
                            tr_str(lang, "绝对坐标", "Absolute"),
                            wb.mouse_mode == MouseControlMode::Absolute,
                            pal.accent,
                            cx.listener(|this, _, _, cx| {
                                this.set_mouse_mode(MouseControlMode::Absolute);
                                cx.notify();
                            }),
                        ))
                        .child(hud_chip_dynamic(
                            "wb-mouse-rel",
                            tr_str(lang, "相对鼠标", "Relative"),
                            wb.mouse_mode == MouseControlMode::GameRelative,
                            0xF59E0B,
                            cx.listener(|this, _, _, cx| {
                                this.set_mouse_mode(MouseControlMode::GameRelative);
                                cx.notify();
                            }),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(hud_chip_dynamic(
                            "wb-clip-sync-toggle",
                            tr_str(lang, "双向剪贴板同步", "Bidirectional Clipboard"),
                            wb.is_clipboard_synced,
                            0x14B8A6,
                            cx.listener(|this, _, _, cx| {
                                this.toggle_clipboard_sync();
                                cx.notify();
                            }),
                        ))
                        .child(hud_chip_dynamic(
                            "wb-clip-send-now",
                            tr_str(lang, "发送剪贴板", "Send Clipboard"),
                            false,
                            pal.accent,
                            cx.listener(|this, _, _, cx| {
                                this.trigger_send_clipboard();
                                cx.notify();
                            }),
                        ))
                        .child(hud_chip_dynamic(
                            "wb-clip-pull-now",
                            tr_str(lang, "拉取远程剪贴板", "Pull Clipboard"),
                            false,
                            pal.accent,
                            cx.listener(|this, _, _, cx| {
                                this.enqueue_command(WorkbenchCommand::SyncClipboard {
                                    op: "pull".to_string(),
                                    text: None,
                                });
                                cx.notify();
                            }),
                        ))
                        .child(hud_chip_dynamic(
                            "wb-release-keys-btn",
                            tr_str(lang, "释放按键", "Release Keys"),
                            false,
                            0xF59E0B,
                            cx.listener(|this, _, _, cx| {
                                this.emit_release_all_keys();
                                cx.notify();
                            }),
                        )),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(rgb(0x94A3B8))
                        .child(tr_str(
                            lang,
                            "键盘捕获开启时 Escape 将直通远程桌面；按 Ctrl+Shift+Alt+Q 强制断开。",
                            "Escape passes through to the remote OS when captured. Press Ctrl+Shift+Alt+Q to disconnect.",
                        )),
                );
        }
        WorkbenchHudPopover::Hotkeys => {
            box_el = box_el
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(0xE2E8F0))
                                .child(tr_str(lang, "快捷组合键", "Remote Hotkeys")),
                        )
                        .child(hud_chip_dynamic(
                            "wb-hotkey-remap-toggle",
                            tr_str(lang, "macOS ⇄ Win 映射", "macOS ⇄ Win Remap"),
                            wb.stream_settings.macos_hotkey_mapping,
                            0x14B8A6,
                            cx.listener(|this, _, _, cx| {
                                this.toggle_macos_key_remap();
                                cx.notify();
                            }),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(5.0))
                        .child(hud_chip_dynamic(
                            "wb-hk-cad",
                            "Ctrl+Alt+Del",
                            false,
                            pal.accent,
                            cx.listener(|this, _, _, cx| {
                                this.trigger_hotkey(WorkbenchHotkeyPreset::CtrlAltDel);
                                cx.notify();
                            }),
                        ))
                        .child(hud_chip_dynamic(
                            "wb-hk-switch",
                            "Cmd/Alt+Tab",
                            false,
                            pal.accent,
                            cx.listener(|this, _, _, cx| {
                                this.trigger_hotkey(WorkbenchHotkeyPreset::AppSwitcher);
                                cx.notify();
                            }),
                        ))
                        .child(hud_chip_dynamic(
                            "wb-hk-spot",
                            "Spotlight / Start",
                            false,
                            pal.accent,
                            cx.listener(|this, _, _, cx| {
                                this.trigger_hotkey(WorkbenchHotkeyPreset::SpotlightOrStart);
                                cx.notify();
                            }),
                        ))
                        .child(hud_chip_dynamic(
                            "wb-hk-lock",
                            tr_str(lang, "锁屏", "Lock"),
                            false,
                            pal.accent,
                            cx.listener(|this, _, _, cx| {
                                this.trigger_hotkey(WorkbenchHotkeyPreset::LockScreen);
                                cx.notify();
                            }),
                        ))
                        .child(hud_chip_dynamic(
                            "wb-hk-copy",
                            tr_str(lang, "复制", "Copy"),
                            false,
                            pal.accent,
                            cx.listener(|this, _, _, cx| {
                                this.trigger_hotkey(WorkbenchHotkeyPreset::Copy);
                                cx.notify();
                            }),
                        ))
                        .child(hud_chip_dynamic(
                            "wb-hk-paste",
                            tr_str(lang, "粘贴", "Paste"),
                            false,
                            pal.accent,
                            cx.listener(|this, _, _, cx| {
                                this.trigger_hotkey(WorkbenchHotkeyPreset::Paste);
                                cx.notify();
                            }),
                        )),
                );
        }
        WorkbenchHudPopover::Power => {
            let wol_ready = is_valid_unicast_wol_mac(&wb.wol_mac_address);
            box_el = box_el
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xE2E8F0))
                        .child(tr_str(lang, "远程电源与唤醒", "Remote Power & Wake-on-LAN")),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(6.0))
                        .child(hud_chip_dynamic(
                            "wb-pwr-lock",
                            tr_str(lang, "锁屏", "Lock"),
                            false,
                            pal.accent,
                            cx.listener(|this, _, _, cx| {
                                this.request_power_action(PowerActionKind::Lock);
                                cx.notify();
                            }),
                        ))
                        .child(hud_chip_dynamic(
                            "wb-pwr-sleep",
                            tr_str(lang, "休眠", "Sleep"),
                            false,
                            0xF59E0B,
                            cx.listener(|this, _, _, cx| {
                                this.request_power_action(PowerActionKind::Sleep);
                                cx.notify();
                            }),
                        ))
                        .child(hud_chip_dynamic(
                            "wb-pwr-reboot",
                            tr_str(lang, "重启", "Reboot"),
                            wb.pending_power_confirm == Some(PowerActionKind::Reboot),
                            pal.danger,
                            cx.listener(|this, _, _, cx| {
                                this.request_power_action(PowerActionKind::Reboot);
                                cx.notify();
                            }),
                        ))
                        .child(hud_chip_dynamic(
                            "wb-pwr-shutdown",
                            tr_str(lang, "关机", "Shutdown"),
                            wb.pending_power_confirm == Some(PowerActionKind::Shutdown),
                            pal.danger,
                            cx.listener(|this, _, _, cx| {
                                this.request_power_action(PowerActionKind::Shutdown);
                                cx.notify();
                            }),
                        ))
                        .child(if wol_ready {
                            hud_chip_dynamic(
                                "wb-pwr-wol",
                                tr_str(lang, "WOL 唤醒", "Wake-on-LAN"),
                                false,
                                0x22C55E,
                                cx.listener(|this, _, _, cx| {
                                    this.trigger_wake_on_lan();
                                    cx.notify();
                                }),
                            )
                            .into_any_element()
                        } else {
                            div()
                                .id("wb-pwr-wol-disabled")
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(7.0))
                                .bg(rgba(0xFFFFFF0A))
                                .border_1()
                                .border_color(rgba(0xFFFFFF16))
                                .text_size(px(11.0))
                                .text_color(rgb(0x64748B))
                                .child(tr_str(
                                    lang,
                                    "WOL（未配置 MAC）",
                                    "WOL (MAC unset)",
                                ))
                                .into_any_element()
                        }),
                )
                .when_some(wb.pending_power_confirm.as_ref(), |el, pending| {
                    let act_lbl = format_power_action_label(pending, is_zh);
                    let confirm_text = if is_zh {
                        format!("确认{act_lbl}？")
                    } else {
                        format!("Confirm {act_lbl}?")
                    };
                    el.child(
                        div()
                            .id("wb-pwr-confirm-bar")
                            .mt(px(4.0))
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(8.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.18))
                            .border_1()
                            .border_color(rgb(pal.danger))
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xFECACA))
                                    .child(if is_zh {
                                        format!("此操作将立即对「{}」执行{}，确定继续？", wb.device.name, act_lbl)
                                    } else {
                                        format!("Immediately {} '{}'?", act_lbl, wb.device.name)
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(hud_chip_dynamic(
                                        "wb-pwr-confirm-yes",
                                        confirm_text,
                                        true,
                                        pal.danger,
                                        cx.listener(|this, _, _, cx| {
                                            this.confirm_pending_power_action();
                                            cx.notify();
                                        }),
                                    ))
                                    .child(hud_chip_dynamic(
                                        "wb-pwr-confirm-cancel",
                                        tr_str(lang, "取消", "Cancel"),
                                        false,
                                        0x64748B,
                                        cx.listener(|this, _, _, cx| {
                                            this.cancel_pending_power_action();
                                            cx.notify();
                                        }),
                                    )),
                            ),
                    )
                });
        }
        WorkbenchHudPopover::Telemetry => {
            let t = &wb.telemetry;
            let res_str = if t.width > 0 && t.height > 0 {
                format!("{}×{}", t.width, t.height)
            } else if !wb.device.resolution.is_empty() {
                wb.device.resolution.clone()
            } else {
                "--".to_string()
            };
            let rows: Vec<(&str, String)> = vec![
                (tr_str(lang, "传输链路", "Transport"), t.relay_mode.clone()),
                (
                    tr_str(lang, "实时延迟 (RTT)", "Measured RTT"),
                    if t.rtt_ms > 0 {
                        format!("{} ms", t.rtt_ms)
                    } else {
                        "--".to_string()
                    },
                ),
                (
                    tr_str(lang, "实测帧率", "Measured FPS"),
                    format!("{} fps (target {})", t.measured_fps, wb.stream_settings.target_fps),
                ),
                (
                    tr_str(lang, "码率", "Bitrate"),
                    if t.bitrate_kbps >= 1000 {
                        format!("{:.2} Mbps", t.bitrate_kbps as f32 / 1000.0)
                    } else {
                        format!("{} kbps", t.bitrate_kbps)
                    },
                ),
                (
                    tr_str(lang, "编码 / 解码耗时", "Encode / Decode"),
                    format!("{} ms / {} ms", t.encode_ms, t.decode_ms),
                ),
                (tr_str(lang, "编码格式", "Codec"), t.codec.clone()),
                (tr_str(lang, "画面分辨率", "Resolution"), res_str),
                (
                    tr_str(lang, "静止跳帧节省", "Idle Frames Skipped"),
                    format!("{} / {}", t.skipped_unchanged_frames, t.total_frames),
                ),
            ];
            let mut grid = div().w(px(260.0)).flex().flex_col().gap(px(4.0));
            grid = grid.child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0xF8FAFC))
                    .pb(px(3.0))
                    .border_b_1()
                    .border_color(rgba(0xFFFFFF18))
                    .child(tr_str(lang, "实时流遥测诊断", "Live Stream Telemetry")),
            );
            for (k, v) in rows {
                grid = grid.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .text_size(px(11.0))
                        .child(div().text_color(rgb(0x94A3B8)).child(k.to_string()))
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xF8FAFC))
                                .child(v),
                        ),
                );
            }
            box_el = box_el.child(grid);
        }
        WorkbenchHudPopover::Sandboxes => {
            let my_pid = std::process::id();
            let runtime_hint = wb.sandbox_runtimes_summary.clone().unwrap_or_else(|| {
                tr_str(
                    lang,
                    "在本地启动 Lume 虚拟机 / Docker 沙盒，或将单个应用窗口附着到当前对话悬浮窗",
                    "Launch a local Lume VM / Docker sandbox or attach a single app window to the active chat",
                )
                .to_string()
            });
            let mut panel = div()
                .w(px(320.0))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(0xF8FAFC))
                        .child(tr_str(
                            lang,
                            "Fabushi 空间与本地窗口",
                            "Fabushi Spaces & Local Windows",
                        )),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(rgb(0x94A3B8))
                        .child(runtime_hint),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(6.0))
                        .child(hud_chip_dynamic(
                            "wb-sandbox-launch-lume",
                            tr_str(lang, "启动 Lume 虚拟机", "Launch Lume VM"),
                            false,
                            0x8B5CF6,
                            cx.listener(|this, _, _, cx| {
                                this.hud_active_popover = None;
                                this.enqueue_command(WorkbenchCommand::LaunchLocalSandbox {
                                    runtime_kind: "lume".to_string(),
                                });
                                cx.notify();
                            }),
                        ))
                        .child(hud_chip_dynamic(
                            "wb-sandbox-launch-docker",
                            tr_str(lang, "启动 Docker 沙盒", "Launch Docker Sandbox"),
                            false,
                            0x06B6D4,
                            cx.listener(|this, _, _, cx| {
                                this.hud_active_popover = None;
                                this.enqueue_command(WorkbenchCommand::LaunchLocalSandbox {
                                    runtime_kind: "docker".to_string(),
                                });
                                cx.notify();
                            }),
                        )),
                )
                .child(
                    div()
                        .pt(px(4.0))
                        .border_t_1()
                        .border_color(rgba(0xFFFFFF18))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xCBD5E1))
                                .child(tr_str(
                                    lang,
                                    "选择本地应用窗口（单窗口捕获，无镜面递归）",
                                    "Attach Local App Window (single-window capture)",
                                )),
                        )
                        .child(hud_chip_dynamic(
                            "wb-sandbox-refresh-wins",
                            "↻",
                            false,
                            pal.accent,
                            cx.listener(|this, _, _, cx| {
                                this.enqueue_command(WorkbenchCommand::RefreshLocalWindows);
                                cx.notify();
                            }),
                        )),
                );

            let filtered: Vec<_> = wb
                .available_local_windows
                .iter()
                .filter(|w| w.pid != my_pid)
                .take(8)
                .cloned()
                .collect();
            if filtered.is_empty() {
                panel = panel.child(
                    div()
                        .py(px(6.0))
                        .text_size(px(10.5))
                        .text_color(rgb(0x64748B))
                        .child(tr_str(
                            lang,
                            "暂无可附着的外部应用窗口，点击刷新重新探测",
                            "No external app windows listed yet — click refresh to probe",
                        )),
                );
            } else {
                let mut list = div().flex().flex_col().gap(px(4.0));
                for (idx, w) in filtered.into_iter().enumerate() {
                    let pid = w.pid;
                    let wid = w.window_id;
                    let app_name = w.app_name.clone();
                    let title = w.title.clone();
                    let row_label = if title.trim().is_empty() {
                        format!("{app_name} (#{wid})")
                    } else {
                        format!("{app_name} — {title}")
                    };
                    list = list.child(
                        div()
                            .id(("wb-local-win-row", idx))
                            .cursor_pointer()
                            .px(px(8.0))
                            .py(px(5.0))
                            .rounded(px(7.0))
                            .bg(rgba(0xFFFFFF0D))
                            .hover(|s| s.bg(rgba(0xFFFFFF20)))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.hud_active_popover = None;
                                    this.enqueue_command(
                                        WorkbenchCommand::AttachLocalWindowInChat {
                                            pid,
                                            window_id: wid,
                                            app_name: app_name.clone(),
                                            title: title.clone(),
                                        },
                                    );
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(px(11.0))
                                    .text_color(rgb(0xE2E8F0))
                                    .child(row_label),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(9.5))
                                    .text_color(rgb(0x38BDF8))
                                    .child(tr_str(lang, "附着到对话", "Attach")),
                            ),
                    );
                }
                panel = panel.child(list);
            }
            box_el = box_el.child(panel);
        }
    }
    box_el.into_any_element()
}
