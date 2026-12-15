//! GPUI rendering for Chat-Bound CUA 2.0 Live Software Floating Windows, Trajectory Timeline &
//! Replay Drawer, Sandbox/Local Window Quick-Launcher, Consented Teleport Checklist Modal,
//! and Chat-Level CUA Action Strip.

use std::sync::Arc;
use std::time::{Duration, Instant};

use fabushi_harness::computer_use::{CuaInteractionMode, CuaSixClocks};
use fabushi_remote_engine::input_arbiter::PointerTolerance;
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::computer_contracts::{
    TeleportItemKind, TeleportTransferStatus,
};

use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette, tg_icon, tg_icon_rgba};
use crate::views::app_shell::modal_container::{
    macos_modal_backdrop_rgba, macos_modal_card, macos_primary_pill_btn, macos_secondary_pill_btn,
};
use crate::views::app_shell::shell_floating_cua::{
    FloatingComputerStreamState, FloatingCuaConnectionStatus, FloatingCuaSourceKind,
};
use crate::views::app_shell::shell_floating_tabs::{
    FloatingTabContent, TabDragGhostView, TabDragPayload,
};
use crate::views::computer_workbench::remote_viewer::cursors::{
    filter_cursors_for_cua_viewport, render_agent_cursors_overlay_layer,
};
use crate::views::computer_workbench::remote_viewer::geometry::{
    ViewportFitMode, compute_rendered_image_rect,
};
use crate::views::computer_workbench::remote_viewer::input_codec::{
    gpui_modifiers_to_vec, pointer_button_str,
};
use crate::views::computer_workbench::remote_viewer::telemetry::format_bytes;
use crate::views::shell::AppShell;
use crate::views::stage::openbot_stage_chrome::{OpenBotStageIcon, openbot_stage_icon};

impl AppShell {
    /// Renders ONE unified sleek 32px draggable header bar for an in-app CUA floating window
    /// (eliminating the legacy double-stacked generic titlebar + CUA toolbar).
    #[allow(clippy::too_many_arguments)]
    pub fn render_floating_cua_unified_header(
        &mut self,
        idx: usize,
        window_id: &str,
        state: &FloatingComputerStreamState,
        collapsed: bool,
        drag_payload: TabDragPayload,
        pal: &TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ob = pal.openbot_palette();
        let is_zh = lang.starts_with("zh");
        let is_interactive = state.is_interactive();
        let is_replay_only = state.is_replay_only;
        let is_replay_mode = state.timeline_open;
        let is_checkpoint = matches!(
            state.status,
            FloatingCuaConnectionStatus::HumanCheckpoint { .. }
        );
        let is_local_window =
            !is_replay_only && matches!(state.source, FloatingCuaSourceKind::LocalWindow { .. });
        let source_color = if is_replay_only {
            pal.accent
        } else {
            state.source.badge_color_hex()
        };
        let title = state.display_title(is_zh);
        let next_interactive = !is_interactive;
        let next_paused = !state.paused;

        let status_dot_col = if is_replay_mode {
            pal.accent
        } else if is_checkpoint || state.paused {
            0xF59E0B
        } else if is_interactive {
            0x22C55E
        } else if matches!(state.status, FloatingCuaConnectionStatus::Live) {
            0x10B981
        } else if matches!(
            state.status,
            FloatingCuaConnectionStatus::Unavailable(_) | FloatingCuaConnectionStatus::Closed(_)
        ) {
            0x64748B
        } else {
            source_color
        };

        let fps_chip = if is_replay_mode {
            Some(
                if state.timeline_playing {
                    tr_str(lang, "回放中", "Playing")
                } else {
                    tr_str(lang, "回放", "Replay")
                }
                .to_string(),
            )
        } else if state.target_idle {
            Some(tr_str(lang, "静止", "Idle").to_string())
        } else if state.fps_estimate >= 0.5 {
            Some(format!("{:.0}fps", state.fps_estimate))
        } else {
            None
        };

        let win_id = window_id.to_string();
        let wid_mode = win_id.clone();
        let wid_pause = win_id.clone();
        let wid_stop = win_id.clone();
        let wid_focus_app = win_id.clone();
        let wid_pip = win_id.clone();
        let wid_collapse = win_id.clone();
        let wid_close = win_id;

        div()
            .id(("chat-floating-cua-unified-hdr", idx))
            .h(px(32.0))
            .w_full()
            .flex_shrink_0()
            .px(px(7.0))
            .bg(ob.bg_surface())
            .border_b_1()
            .border_color(ob.border_hairline())
            .flex()
            .items_center()
            .justify_between()
            .gap(px(4.0))
            .child(
                div()
                    .id(("chat-floating-cua-drag-zone", idx))
                    .flex_1()
                    .min_w(px(0.0))
                    .h_full()
                    .cursor_grab()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .on_drag(drag_payload, |payload: &TabDragPayload, _offset, _, cx| {
                        cx.new(|_| TabDragGhostView::from_payload(payload))
                    })
                    .child(
                        div()
                            .w(px(6.5))
                            .h(px(6.5))
                            .flex_shrink_0()
                            .rounded(px(999.0))
                            .bg(rgb(status_dot_col)),
                    )
                    .child(tg_icon_rgba(
                        IconName::ComputerDesktop,
                        12.0,
                        rgb(source_color).into(),
                    ))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .child(title),
                    )
                    .when_some(fps_chip, |row, chip| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .px(px(4.0))
                                .py(px(0.5))
                                .rounded(px(4.0))
                                .bg(if is_replay_mode {
                                    TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.24)
                                } else {
                                    rgba(0xFFFFFF12)
                                })
                                .text_size(px(8.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if is_replay_mode {
                                    ob.accent()
                                } else {
                                    ob.text_muted()
                                })
                                .child(chip),
                        )
                    }),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(2.5))
                    .when(!is_replay_only, |row| {
                        row.child(
                            div()
                                .id(("cua-float-mode-btn", idx))
                                .cursor_pointer()
                                .px(px(5.5))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .bg(if is_interactive {
                                    rgb(0x16A34A)
                                } else {
                                    rgb(pal.accent)
                                })
                                .hover(|s| s.opacity(0.9))
                                .text_size(px(9.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xFFFFFF))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.set_floating_cua_interactive_mode(
                                            &wid_mode,
                                            next_interactive,
                                            cx,
                                        );
                                    }),
                                )
                                .child(if is_interactive {
                                    tr_str(lang, "交还", "Back")
                                } else {
                                    tr_str(lang, "接管", "Take")
                                }),
                        )
                        .child(
                            div()
                                .id(("cua-float-pause-btn", idx))
                                .cursor_pointer()
                                .px(px(4.5))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .bg(if state.paused {
                                    rgb(0xF59E0B)
                                } else {
                                    rgba(0xFFFFFF12)
                                })
                                .hover(|s| s.opacity(0.9))
                                .text_size(px(9.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if state.paused {
                                    rgb(0x0B1120).into()
                                } else {
                                    ob.text_secondary()
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.set_floating_cua_paused(&wid_pause, next_paused, cx);
                                    }),
                                )
                                .child(if state.paused {
                                    tr_str(lang, "继续", "Run")
                                } else {
                                    tr_str(lang, "暂停", "Pause")
                                }),
                        )
                        .child(
                            div()
                                .id(("cua-float-stop-btn", idx))
                                .cursor_pointer()
                                .px(px(4.5))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .bg(rgb(0xDC2626))
                                .hover(|s| s.opacity(0.9))
                                .text_size(px(9.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(0xFFFFFF))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        let cid = this
                                            .floating_tabs
                                            .windows
                                            .iter()
                                            .find(|w| w.id == wid_stop)
                                            .map(|w| w.bound_chat_id)
                                            .or_else(|| this.stage.read(cx).active_chat_id)
                                            .unwrap_or(0);
                                        this.stop_floating_cua_agent_turn(cid, &wid_stop, cx);
                                    }),
                                )
                                .child(tr_str(lang, "停止", "Stop")),
                        )
                    })
                    .when(is_local_window, |row| {
                        row.child(
                            div()
                                .id(("cua-float-focus-app-btn", idx))
                                .cursor_pointer()
                                .px(px(4.5))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .bg(rgba(0xFFFFFF10))
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .text_size(px(9.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_secondary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.focus_floating_cua_target_window(&wid_focus_app, cx);
                                    }),
                                )
                                .child(tr_str(lang, "原窗", "App")),
                        )
                    })
                    .when(!is_replay_only, |row| {
                        row.child(
                            div()
                                .id(("cua-float-pip-btn", idx))
                                .cursor_pointer()
                                .px(px(4.5))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .bg(rgba(0xFFFFFF10))
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .text_size(px(9.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_secondary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_cua_system_pip_for_window(&wid_pip, cx);
                                    }),
                                )
                                .child(tr_str(lang, "置顶", "PiP")),
                        )
                    })
                    .child(
                        div()
                            .id(("chat-floating-win-collapse", idx))
                            .cursor_pointer()
                            .w(px(18.0))
                            .h(px(18.0))
                            .rounded(px(5.0))
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(10.0))
                            .text_color(ob.text_muted())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.floating_tabs.toggle_collapsed(&wid_collapse);
                                    this.persist_workspace_tab_session_now(cx);
                                    cx.notify();
                                }),
                            )
                            .child(if collapsed { "▢" } else { "—" }),
                    )
                    .child(
                        div()
                            .id(("chat-floating-win-close", idx))
                            .cursor_pointer()
                            .w(px(18.0))
                            .h(px(18.0))
                            .rounded(px(5.0))
                            .hover(|s| s.bg(rgba(0xEF444433)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.close_floating_window(&wid_close, cx);
                                }),
                            )
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::Close,
                                10.0,
                                ob.text_muted(),
                            )),
                    ),
            )
            .into_any_element()
    }

    /// Renders the live interactive body of a [`FloatingTabContent::ComputerWindowStream`] window
    /// (checkpoint banner, zero-lag interactive viewport, compact 22px bottom tool strip, and
    /// optional Trajectory Timeline drawer).
    #[allow(clippy::too_many_arguments)]
    pub fn render_floating_cua_window_body(
        &mut self,
        idx: usize,
        window_id: &str,
        state: &FloatingComputerStreamState,
        _width: f32,
        _height: f32,
        pal: &TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ob = pal.openbot_palette();
        let is_zh = lang.starts_with("zh");
        let is_interactive = state.is_interactive();
        let source_badge = state.source.badge_label(is_zh);
        let source_color = state.source.badge_color_hex();
        let is_sandbox = state.source.is_sandbox();
        let win_id = window_id.to_string();
        let display_spec = state.display_mapping();

        let frame_rect = state
            .viewport_bounds
            .lock()
            .ok()
            .and_then(|g| *g)
            .map(|b| {
                compute_rendered_image_rect(
                    f32::from(b.size.width),
                    f32::from(b.size.height),
                    display_spec.logical_width,
                    display_spec.logical_height,
                    ViewportFitMode::Fit,
                )
            });

        let chord_hint =
            crate::views::computer_workbench::remote_viewer::input_codec::keyboard_release_chord_hint(
                is_zh,
            );

        // 1. Checkpoint Alert Banner (if HumanCheckpointTriggered)
        let checkpoint_banner = state.checkpoint_banner.clone().map(|(reason, msg)| {
            let wid_cp = win_id.clone();
            div()
                .w_full()
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(4.5))
                .bg(rgba(0x78350FE6))
                .border_b_1()
                .border_color(rgb(0xF59E0B))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(10.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xFEF3C7))
                        .child(format!("{reason}: {msg}")),
                )
                .child(
                    div()
                        .id(("cua-float-cp-takeover", idx))
                        .cursor_pointer()
                        .flex_shrink_0()
                        .px(px(6.5))
                        .py(px(2.0))
                        .rounded(px(5.0))
                        .bg(rgb(0xF59E0B))
                        .text_size(px(9.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(0x0B1120))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.set_floating_cua_interactive_mode(&wid_cp, true, cx);
                            }),
                        )
                        .child(tr_str(lang, "立即接管", "Take Over")),
                )
        });

        // 2. Live RenderImage Viewport + Filtered Multi-Cursor Overlay + Bounds Tracker
        let vp_bounds = state.viewport_bounds.clone();
        let bounds_canvas = canvas(
            |bounds, _, _| bounds,
            move |bounds, _, _, _| {
                if let Ok(mut g) = vp_bounds.lock() {
                    *g = Some(bounds);
                }
            },
        )
        .absolute()
        .inset_0();

        let traj_steps = state.trajectory.as_ref().map(|t| t.steps.len()).unwrap_or(0);
        let wid_open_replay_placeholder = win_id.clone();
        let wid_exit_replay = win_id.clone();
        let wid_toggle_play_overlay = win_id.clone();

        let media_layer: AnyElement = if state.timeline_open {
            let total_steps = traj_steps;
            let sel_idx = state
                .timeline_selected_step
                .unwrap_or_else(|| total_steps.saturating_sub(1))
                .min(total_steps.saturating_sub(1));
            let selected_step = state.selected_trajectory_step();
            let effective_view = state
                .resolved_replay_frame_view()
                .unwrap_or(state.timeline_frame_view);
            let view_label = match effective_view {
                1 => tr_str(lang, "点击标点", "Click Marker"),
                2 => tr_str(lang, "执行前画面", "Before"),
                _ => tr_str(lang, "执行后画面", "After"),
            };

            let replay_content: AnyElement = if let Some(ref replay_frame) = state.replay_cached_frame {
                let (rw, rh) = state.replay_cached_dims;
                let replay_rect = state
                    .viewport_bounds
                    .lock()
                    .ok()
                    .and_then(|g| *g)
                    .map(|b| {
                        compute_rendered_image_rect(
                            f32::from(b.size.width),
                            f32::from(b.size.height),
                            rw.max(1) as f32,
                            rh.max(1) as f32,
                            ViewportFitMode::Fit,
                        )
                    });
                let click_marker_pos = if effective_view != 1 {
                    selected_step
                        .and_then(|st| st.cursor_x.zip(st.cursor_y))
                        .zip(replay_rect)
                        .map(|((cx_px, cy_px), rect)| {
                            let (ref_w, ref_h) = match state.target_logical_bounds {
                                Some([_, _, bw, bh]) if bw > 0 && bh > 0 => (bw as f32, bh as f32),
                                _ => (rw.max(1) as f32, rh.max(1) as f32),
                            };
                            let (ox, oy) = match state.target_logical_bounds {
                                Some([bx, by, bw, bh])
                                    if bw > 0 && bh > 0 && cx_px > bw && cx_px >= bx && cy_px >= by =>
                                {
                                    (bx, by)
                                }
                                _ => (0, 0),
                            };
                            let nx = ((cx_px - ox) as f32 / ref_w.max(1.0)).clamp(0.0, 1.0);
                            let ny = ((cy_px - oy) as f32 / ref_h.max(1.0)).clamp(0.0, 1.0);
                            (rect.x + nx * rect.width, rect.y + ny * rect.height)
                        })
                } else {
                    None
                };

                div()
                    .relative()
                    .size_full()
                    .bg(rgb(0x050811))
                    .child(
                        img(ImageSource::Render(Arc::clone(replay_frame)))
                            .size_full()
                            .object_fit(ObjectFit::Contain),
                    )
                    .when_some(click_marker_pos, |vp, (mx, my)| {
                        vp.child(
                            div()
                                .absolute()
                                .left(px((mx - 10.0).max(0.0)))
                                .top(px((my - 10.0).max(0.0)))
                                .w(px(20.0))
                                .h(px(20.0))
                                .rounded(px(999.0))
                                .bg(rgba(0xEF444438))
                                .border_2()
                                .border_color(rgb(0xEF4444))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    div()
                                        .w(px(5.0))
                                        .h(px(5.0))
                                        .rounded(px(999.0))
                                        .bg(rgb(0xFFFFFF)),
                                ),
                        )
                    })
                    .into_any_element()
            } else if let Some(step) = selected_step {
                let (verify_lbl, verify_col) = match step.verify_passed {
                    Some(true) => (tr_str(lang, "校验通过", "Verified"), 0x22C55E),
                    Some(false) => (tr_str(lang, "校验失败", "Failed"), 0xEF4444),
                    None => (tr_str(lang, "未校验", "Unverified"), 0x94A3B8),
                };
                let cursor_txt = match (step.cursor_x, step.cursor_y) {
                    (Some(x), Some(y)) => format!(" · @({x},{y})"),
                    _ => String::new(),
                };
                let detail_line = step
                    .verify_summary
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&step.target_summary)
                    .to_string();
                div()
                    .size_full()
                    .bg(rgb(0x070B14))
                    .p(px(14.0))
                    .pt(px(30.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .px(px(6.0))
                                    .py(px(1.5))
                                    .rounded(px(5.0))
                                    .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.25))
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(ob.accent())
                                    .child(format!("#{}/{}", sel_idx + 1, total_steps)),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xF8FAFC))
                                    .child(format!(
                                        "{}{} ({}ms)",
                                        step.action_name, cursor_txt, step.duration_ms
                                    )),
                            )
                            .child(
                                div()
                                    .px(px(5.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(TdesktopThemePalette::rgba_with_alpha(verify_col, 0.22))
                                    .text_size(px(9.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(verify_col))
                                    .child(verify_lbl),
                            ),
                    )
                    .when(!detail_line.trim().is_empty(), |col| {
                        col.child(
                            div()
                                .max_w(px(320.0))
                                .truncate()
                                .text_size(px(10.5))
                                .text_color(rgb(0xCBD5E1))
                                .child(detail_line),
                        )
                    })
                    .child(
                        div()
                            .max_w(px(320.0))
                            .text_size(px(9.5))
                            .text_color(rgb(0x64748B))
                            .child(tr_str(
                                lang,
                                "此步骤未捕获到窗口截图（仅记录了动作轨迹元数据）",
                                "No window screenshot captured for this step (action metadata recorded)",
                            )),
                    )
                    .into_any_element()
            } else {
                div()
                    .size_full()
                    .bg(rgb(0x070B14))
                    .p(px(12.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(5.0))
                    .child(tg_icon(IconName::ComputerDesktop, 22.0, pal.accent))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xF1F5F9))
                            .child(tr_str(lang, "暂无可回放轨迹步骤", "No Trajectory Steps Yet")),
                    )
                    .child(
                        div()
                            .max_w(px(280.0))
                            .text_size(px(9.5))
                            .text_color(rgb(0x94A3B8))
                            .child(tr_str(
                                lang,
                                "助手执行桌面 GUI 动作后将自动记录每步前后画面",
                                "Before/after screenshots will appear here once the assistant runs GUI actions",
                            )),
                    )
                    .into_any_element()
            };

            div()
                .relative()
                .size_full()
                .child(replay_content)
                .child(
                    div()
                        .absolute()
                        .top(px(6.0))
                        .left(px(6.0))
                        .right(px(6.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id(("cua-replay-hud-pill", idx))
                                .cursor_pointer()
                                .px(px(6.5))
                                .py(px(2.0))
                                .rounded(px(6.0))
                                .bg(rgba(0x090E1AD9))
                                .border_1()
                                .border_color(TdesktopThemePalette::rgba_with_alpha(
                                    pal.accent, 0.55,
                                ))
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_floating_cua_timeline_playback(
                                            &wid_toggle_play_overlay,
                                            cx,
                                        );
                                    }),
                                )
                                .child(
                                    div()
                                        .w(px(6.0))
                                        .h(px(6.0))
                                        .rounded(px(999.0))
                                        .bg(if state.timeline_playing {
                                            rgb(0x22C55E)
                                        } else {
                                            rgb(pal.accent)
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(0xF8FAFC))
                                        .child(if total_steps > 0 {
                                            format!(
                                                "{} {}/{} · {}",
                                                if state.timeline_playing {
                                                    tr_str(lang, "回放中", "Playing")
                                                } else {
                                                    tr_str(lang, "轨迹回放", "Replay")
                                                },
                                                sel_idx + 1,
                                                total_steps,
                                                view_label
                                            )
                                        } else {
                                            tr_str(lang, "轨迹回放", "Replay").to_string()
                                        }),
                                ),
                        )
                        .when(!state.is_replay_only, |bar| {
                            bar.child(
                                div()
                                    .id(("cua-replay-exit-live", idx))
                                    .cursor_pointer()
                                    .px(px(6.5))
                                    .py(px(2.0))
                                    .rounded(px(6.0))
                                    .bg(rgba(0x090E1AD9))
                                    .border_1()
                                    .border_color(rgba(0xFFFFFF26))
                                    .hover(|s| s.bg(rgba(0x1E293BE6)))
                                    .text_size(px(9.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xE2E8F0))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.set_floating_cua_timeline_open(
                                                &wid_exit_replay,
                                                false,
                                                cx,
                                            );
                                        }),
                                    )
                                    .child(tr_str(lang, "返回实时", "Live")),
                            )
                        }),
                )
                .into_any_element()
        } else if let Some(ref frame) = state.latest_frame {
            img(ImageSource::Render(Arc::clone(frame)))
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element()
        } else {
            let (headline, detail, icon_col) = match &state.status {
                FloatingCuaConnectionStatus::Connecting | FloatingCuaConnectionStatus::Live => (
                    tr_str(lang, "正在连接实时窗口画面...", "Connecting live window stream...")
                        .to_string(),
                    tr_str(
                        lang,
                        "等待目标窗口的首帧真实画面（绝不伪造灰色占位图）",
                        "Waiting for first live frame from target window",
                    )
                    .to_string(),
                    source_color,
                ),
                FloatingCuaConnectionStatus::PermissionRequired(detail) => (
                    tr_str(lang, "需要屏幕录制权限", "Screen Recording Permission Required")
                        .to_string(),
                    detail.clone(),
                    0xF59E0B,
                ),
                FloatingCuaConnectionStatus::Unavailable(reason) => (
                    tr_str(lang, "实时流当前不可用", "Live Stream Unavailable").to_string(),
                    reason.clone(),
                    0xEF4444,
                ),
                FloatingCuaConnectionStatus::HumanCheckpoint { reason, message } => (
                    format!(
                        "{}: {reason}",
                        tr_str(lang, "等待人工接管", "Awaiting Human Takeover")
                    ),
                    message.clone(),
                    0xF59E0B,
                ),
                FloatingCuaConnectionStatus::Closed(reason) => (
                    tr_str(lang, "目标窗口流已结束", "Window Stream Ended").to_string(),
                    reason.clone(),
                    0x64748B,
                ),
            };
            div()
                .size_full()
                .bg(rgb(0x070B14))
                .p(px(12.0))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(5.0))
                .child(tg_icon(IconName::ComputerDesktop, 24.0, icon_col))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xF1F5F9))
                        .child(headline),
                )
                .child(
                    div()
                        .max_w(px(280.0))
                        .text_size(px(10.0))
                        .text_color(rgb(0x94A3B8))
                        .child(detail),
                )
                .when(traj_steps > 0, |box_el| {
                    box_el.child(
                        div()
                            .id(("cua-placeholder-open-replay", idx))
                            .cursor_pointer()
                            .mt(px(4.0))
                            .px(px(9.0))
                            .py(px(3.0))
                            .rounded(px(999.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.25))
                            .border_1()
                            .border_color(rgb(pal.accent))
                            .hover(|s| s.opacity(0.9))
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xF8FAFC))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.set_floating_cua_timeline_open(
                                        &wid_open_replay_placeholder,
                                        true,
                                        cx,
                                    );
                                }),
                            )
                            .child(format!(
                                "{} ({traj_steps})",
                                tr_str(lang, "查看轨迹回放", "Open Trajectory Replay")
                            )),
                    )
                })
                .when(is_sandbox, |box_el| {
                    box_el.child(
                        div()
                            .mt(px(3.0))
                            .px(px(7.0))
                            .py(px(2.5))
                            .rounded(px(999.0))
                            .bg(rgba(0x8B5CF620))
                            .border_1()
                            .border_color(rgba(0x8B5CF655))
                            .text_size(px(9.5))
                            .text_color(rgb(0xC4B5FD))
                            .child(tr_str(
                                lang,
                                "拖放本地文件至此触发 SHA-256 传送",
                                "Drop files for SHA-256 Teleport",
                            )),
                    )
                })
                .into_any_element()
        };

        // Suppress redundant local human takeover ghost cursors during Interactive takeover and
        // hide live cursors while inspecting Trajectory Replay.
        let cursor_layer = if state.timeline_open {
            None
        } else {
            let visible_cursors =
                filter_cursors_for_cua_viewport(&state.agent_cursors, is_interactive);
            render_agent_cursors_overlay_layer(
                &visible_cursors,
                frame_rect,
                pal,
                lang,
                "cua-float-cursor",
                true,
            )
        };

        let wid_down_l = win_id.clone();
        let wid_down_r = win_id.clone();
        let wid_down_m = win_id.clone();
        let wid_up_l = win_id.clone();
        let wid_up_r = win_id.clone();
        let wid_up_m = win_id.clone();
        let wid_move = win_id.clone();
        let wid_scroll = win_id.clone();
        let wid_drop = win_id.clone();

        let viewport = div()
            .id(("cua-float-viewport", idx))
            .relative()
            .flex_1()
            .w_full()
            .min_h(px(100.0))
            .bg(rgb(0x050811))
            .overflow_hidden()
            .drag_over::<gpui::ExternalPaths>(move |style, _paths: &gpui::ExternalPaths, _, _| {
                style.border_2().border_color(rgb(0x8B5CF6))
            })
            .on_drop::<gpui::ExternalPaths>(cx.listener(
                move |this, paths: &gpui::ExternalPaths, _, cx| {
                    let dropped = paths.paths().to_vec();
                    if !dropped.is_empty() {
                        this.open_cua_teleport_modal_for_paths(&wid_drop, dropped, cx);
                    }
                },
            ))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let in_replay = this
                        .floating_tabs
                        .cua_stream_state(&wid_down_l)
                        .is_some_and(|s| s.timeline_open || s.is_replay_only);
                    if in_replay {
                        this.toggle_floating_cua_timeline_playback(&wid_down_l, cx);
                        return;
                    }
                    let interactive_now = this
                        .floating_tabs
                        .cua_stream_state(&wid_down_l)
                        .is_some_and(|s| s.is_interactive());
                    if !interactive_now {
                        this.set_floating_cua_interactive_mode(&wid_down_l, true, cx);
                        return;
                    }
                    this.floating_tabs.focused_cua_stream_window_id = Some(wid_down_l.clone());
                    let coords = this
                        .floating_tabs
                        .cua_stream_state_mut(&wid_down_l)
                        .map(|s| {
                            s.active_mouse_button = Some(MouseButton::Left);
                            s.map_pointer_coords(ev.position)
                        });
                    if let Some(coords) = coords {
                        let click_count = ev.click_count.clamp(1, 255) as u8;
                        this.dispatch_floating_cua_pointer_event_with_clicks(
                            &wid_down_l,
                            "down".to_string(),
                            Some(pointer_button_str(MouseButton::Left).to_string()),
                            click_count,
                            coords.nx,
                            coords.ny,
                            None,
                            None,
                            gpui_modifiers_to_vec(ev.modifiers),
                            cx,
                        );
                    }
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let Some(coords) = this
                        .floating_tabs
                        .cua_stream_state_mut(&wid_down_r)
                        .filter(|s| s.is_interactive() && !s.timeline_open && !s.is_replay_only)
                        .map(|s| {
                            s.active_mouse_button = Some(MouseButton::Right);
                            s.map_pointer_coords(ev.position)
                        })
                    else {
                        return;
                    };
                    let click_count = ev.click_count.clamp(1, 255) as u8;
                    this.dispatch_floating_cua_pointer_event_with_clicks(
                        &wid_down_r,
                        "down".to_string(),
                        Some(pointer_button_str(MouseButton::Right).to_string()),
                        click_count,
                        coords.nx,
                        coords.ny,
                        None,
                        None,
                        gpui_modifiers_to_vec(ev.modifiers),
                        cx,
                    );
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let Some(coords) = this
                        .floating_tabs
                        .cua_stream_state_mut(&wid_down_m)
                        .filter(|s| s.is_interactive() && !s.timeline_open && !s.is_replay_only)
                        .map(|s| {
                            s.active_mouse_button = Some(MouseButton::Middle);
                            s.map_pointer_coords(ev.position)
                        })
                    else {
                        return;
                    };
                    let click_count = ev.click_count.clamp(1, 255) as u8;
                    this.dispatch_floating_cua_pointer_event_with_clicks(
                        &wid_down_m,
                        "down".to_string(),
                        Some(pointer_button_str(MouseButton::Middle).to_string()),
                        click_count,
                        coords.nx,
                        coords.ny,
                        None,
                        None,
                        gpui_modifiers_to_vec(ev.modifiers),
                        cx,
                    );
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseUpEvent, _, cx| {
                    let coords = this
                        .floating_tabs
                        .cua_stream_state_mut(&wid_up_l)
                        .and_then(|s| {
                            if s.active_mouse_button == Some(MouseButton::Left) {
                                s.active_mouse_button = None;
                            }
                            if !s.is_interactive() || s.timeline_open || s.is_replay_only {
                                return None;
                            }
                            Some(s.map_pointer_coords(ev.position))
                        });
                    if let Some(coords) = coords {
                        let click_count = ev.click_count.clamp(1, 255) as u8;
                        this.dispatch_floating_cua_pointer_event_with_clicks(
                            &wid_up_l,
                            "up".to_string(),
                            Some(pointer_button_str(MouseButton::Left).to_string()),
                            click_count,
                            coords.nx,
                            coords.ny,
                            None,
                            None,
                            gpui_modifiers_to_vec(ev.modifiers),
                            cx,
                        );
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseUpEvent, _, cx| {
                    let coords = this
                        .floating_tabs
                        .cua_stream_state_mut(&wid_up_r)
                        .and_then(|s| {
                            if s.active_mouse_button == Some(MouseButton::Right) {
                                s.active_mouse_button = None;
                            }
                            if !s.is_interactive() || s.timeline_open || s.is_replay_only {
                                return None;
                            }
                            Some(s.map_pointer_coords(ev.position))
                        });
                    if let Some(coords) = coords {
                        let click_count = ev.click_count.clamp(1, 255) as u8;
                        this.dispatch_floating_cua_pointer_event_with_clicks(
                            &wid_up_r,
                            "up".to_string(),
                            Some(pointer_button_str(MouseButton::Right).to_string()),
                            click_count,
                            coords.nx,
                            coords.ny,
                            None,
                            None,
                            gpui_modifiers_to_vec(ev.modifiers),
                            cx,
                        );
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(move |this, ev: &MouseUpEvent, _, cx| {
                    let coords = this
                        .floating_tabs
                        .cua_stream_state_mut(&wid_up_m)
                        .and_then(|s| {
                            if s.active_mouse_button == Some(MouseButton::Middle) {
                                s.active_mouse_button = None;
                            }
                            if !s.is_interactive() || s.timeline_open || s.is_replay_only {
                                return None;
                            }
                            Some(s.map_pointer_coords(ev.position))
                        });
                    if let Some(coords) = coords {
                        let click_count = ev.click_count.clamp(1, 255) as u8;
                        this.dispatch_floating_cua_pointer_event_with_clicks(
                            &wid_up_m,
                            "up".to_string(),
                            Some(pointer_button_str(MouseButton::Middle).to_string()),
                            click_count,
                            coords.nx,
                            coords.ny,
                            None,
                            None,
                            gpui_modifiers_to_vec(ev.modifiers),
                            cx,
                        );
                    }
                }),
            )
            .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
                let moved = this
                    .floating_tabs
                    .cua_stream_state_mut(&wid_move)
                    .and_then(|s| {
                        if !s.is_interactive() || s.timeline_open || s.is_replay_only {
                            return None;
                        }
                        let now = Instant::now();
                        if let Some(prev) = s.last_mouse_move_at {
                            if now.duration_since(prev) < Duration::from_millis(8) {
                                return None;
                            }
                        }
                        s.last_mouse_move_at = Some(now);
                        let btn = ev
                            .pressed_button
                            .or(s.active_mouse_button)
                            .map(|b| pointer_button_str(b).to_string());
                        Some((s.map_pointer_coords(ev.position), btn))
                    });
                if let Some((coords, pressed_btn)) = moved {
                    this.dispatch_floating_cua_pointer_event_with_clicks(
                        &wid_move,
                        "move".to_string(),
                        pressed_btn,
                        0,
                        coords.nx,
                        coords.ny,
                        None,
                        None,
                        gpui_modifiers_to_vec(ev.modifiers),
                        cx,
                    );
                }
            }))
            .on_scroll_wheel(cx.listener(move |this, ev: &ScrollWheelEvent, _, cx| {
                let (dx, dy) = match ev.delta {
                    ScrollDelta::Lines(p) => (p.x * 3.0, p.y * 3.0),
                    ScrollDelta::Pixels(p) => (f32::from(p.x) / 24.0, f32::from(p.y) / 24.0),
                };
                if dx.abs() < 0.05 && dy.abs() < 0.05 {
                    return;
                }
                let Some(coords) = this
                    .floating_tabs
                    .cua_stream_state(&wid_scroll)
                    .filter(|s| s.is_interactive() && !s.timeline_open && !s.is_replay_only)
                    .map(|s| s.map_pointer_coords(ev.position))
                else {
                    return;
                };
                this.dispatch_floating_cua_pointer_event_with_clicks(
                    &wid_scroll,
                    "scroll".to_string(),
                    None,
                    0,
                    coords.nx,
                    coords.ny,
                    Some(dx),
                    Some(dy),
                    gpui_modifiers_to_vec(ev.modifiers),
                    cx,
                );
            }))
            .child(media_layer)
            .child(bounds_canvas)
            .when_some(cursor_layer, |vp, layer| vp.child(layer))
            .when(state.quick_launcher_open, |vp| {
                vp.child(self.render_floating_cua_quick_launcher(idx, window_id, pal, lang, cx))
            });

        // 3. Sleek 22px Bottom Status & Secondary Tools Strip (Trajectory, Spaces, Teleport, Workbench)
        let wid_tl = win_id.clone();
        let wid_launch = win_id.clone();
        let wid_tp = win_id.clone();
        let wid_wb = win_id;
        let next_timeline_open = !state.timeline_open;
        let status_label = if state.timeline_open {
            state
                .selected_trajectory_step()
                .map(|st| {
                    format!(
                        "#{} · {} ({}ms)",
                        st.step_index + 1,
                        st.action_name.trim(),
                        st.duration_ms
                    )
                })
                .unwrap_or_else(|| tr_str(lang, "轨迹回放", "Trajectory Replay").to_string())
        } else if is_interactive {
            chord_hint.to_string()
        } else {
            state.active_step_label.clone().unwrap_or_else(|| {
                if state.paused {
                    tr_str(lang, "已暂停", "Paused").to_string()
                } else {
                    tr_str(lang, "实时观测", "Watching").to_string()
                }
            })
        };

        let bottom_strip = div()
            .id(("cua-float-bottom-strip", idx))
            .h(px(22.0))
            .w_full()
            .flex_shrink_0()
            .pl(px(7.0))
            .pr(px(16.0))
            .bg(ob.bg_surface())
            .border_t_1()
            .border_color(ob.border_hairline())
            .flex()
            .items_center()
            .justify_between()
            .gap(px(4.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(4.0))
                            .py(px(0.5))
                            .rounded(px(4.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                if state.is_replay_only {
                                    pal.accent
                                } else {
                                    source_color
                                },
                                0.20,
                            ))
                            .text_size(px(8.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(if state.is_replay_only {
                                pal.accent
                            } else {
                                source_color
                            }))
                            .child(if state.is_replay_only {
                                tr_str(lang, "轨迹回放", "Replay")
                            } else {
                                source_badge
                            }),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(8.5))
                            .text_color(if is_interactive && !state.timeline_open {
                                rgb(0xFDE68A).into()
                            } else {
                                ob.text_muted()
                            })
                            .child(status_label),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(3.0))
                    .when(is_sandbox, |row| {
                        row.child(
                            div()
                                .id(("cua-float-teleport-btn", idx))
                                .cursor_pointer()
                                .px(px(4.5))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(rgba(0x8B5CF622))
                                .hover(|s| s.bg(rgba(0x8B5CF63D)))
                                .text_size(px(8.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xC4B5FD))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        let sample_paths = this
                                            .composer
                                            .read(cx)
                                            .editor
                                            .attachments
                                            .clone();
                                        this.open_cua_teleport_modal_for_paths(
                                            &wid_tp,
                                            sample_paths,
                                            cx,
                                        );
                                    }),
                                )
                                .child(tr_str(lang, "传送", "Teleport")),
                        )
                    })
                    .child(
                        div()
                            .id(("cua-float-timeline-btn", idx))
                            .cursor_pointer()
                            .px(px(4.5))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(if state.timeline_open {
                                TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.25)
                            } else {
                                rgba(0xFFFFFF0D)
                            })
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .text_size(px(8.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if state.timeline_open {
                                ob.accent()
                            } else {
                                ob.text_secondary()
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.set_floating_cua_timeline_open(
                                        &wid_tl,
                                        next_timeline_open,
                                        cx,
                                    );
                                }),
                            )
                            .child(if traj_steps > 0 {
                                format!("{} {traj_steps}", tr_str(lang, "轨迹", "Log"))
                            } else {
                                tr_str(lang, "轨迹", "Log").to_string()
                            }),
                    )
                    .child(
                        div()
                            .id(("cua-float-launch-btn", idx))
                            .cursor_pointer()
                            .px(px(4.5))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(if state.quick_launcher_open {
                                TdesktopThemePalette::rgba_with_alpha(0x8B5CF6, 0.28)
                            } else {
                                rgba(0xFFFFFF0D)
                            })
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .text_size(px(8.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_secondary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    let open_now = this
                                        .floating_tabs
                                        .cua_stream_state_mut(&wid_launch)
                                        .map(|s| {
                                            s.quick_launcher_open = !s.quick_launcher_open;
                                            s.quick_launcher_open
                                        })
                                        .unwrap_or(false);
                                    if open_now {
                                        this.refresh_cua_local_windows_and_sandboxes(cx);
                                    } else {
                                        cx.notify();
                                    }
                                }),
                            )
                            .child(tr_str(lang, "沙盒", "Spaces")),
                    )
                    .child(
                        div()
                            .id(("cua-float-expand-wb-btn", idx))
                            .cursor_pointer()
                            .px(px(4.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(rgba(0xFFFFFF0D))
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .flex()
                            .items_center()
                            .gap(px(2.0))
                            .text_size(px(8.5))
                            .text_color(ob.text_muted())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.expand_floating_cua_to_workbench(&wid_wb, cx);
                                }),
                            )
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::MaximizeDiagonal,
                                9.5,
                                ob.text_muted(),
                            ))
                            .child(tr_str(lang, "工作台", "Desk")),
                    ),
            );

        // 4. Optional Trajectory Timeline & Replay Drawer
        let timeline_drawer = if state.timeline_open {
            Some(self.render_floating_cua_timeline_drawer(idx, window_id, state, pal, lang, cx))
        } else {
            None
        };

        // 5. CUA 3.0 Mode/Privacy Strip, Vendor Disclosure, Inline Hover-to-Pause Confirm, and Draw/Answer Strip
        let mode_privacy_strip =
            self.render_floating_cua_mode_privacy_strip(idx, window_id, state, pal, lang, cx);
        let vendor_bar =
            self.render_floating_cua_vendor_disclosure_bar(idx, window_id, state, pal, lang, cx);
        let human_yield_banner = state.fusion_ui.human_yielded_banner.clone().map(|msg| {
            div()
                .w_full()
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(3.5))
                .bg(rgba(0x78350FE6))
                .border_b_1()
                .border_color(rgb(0xF59E0B))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(9.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xFEF3C7))
                        .child(msg),
                )
                .child(
                    div()
                        .text_size(px(8.5))
                        .text_color(rgb(0xFDE68A))
                        .child("Esc×2"),
                )
        });
        let confirm_pill =
            self.render_floating_cua_inline_confirm_pill(idx, window_id, state, pal, lang, cx);
        let draw_answer_strip =
            self.render_floating_cua_draw_and_answer_strip(idx, window_id, state, pal, lang, cx);

        div()
            .flex_1()
            .w_full()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .child(mode_privacy_strip)
            .child(vendor_bar)
            .when_some(human_yield_banner, |col, b| col.child(b))
            .when_some(checkpoint_banner, |col, b| col.child(b))
            .when_some(confirm_pill, |col, p| col.child(p))
            .child(viewport)
            .when_some(draw_answer_strip, |col, strip| col.child(strip))
            .child(bottom_strip)
            .when_some(timeline_drawer, |col, drawer| col.child(drawer))
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_floating_cua_mode_privacy_strip(
        &self,
        idx: usize,
        window_id: &str,
        state: &FloatingComputerStreamState,
        pal: &TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ob = pal.openbot_palette();
        let is_zh = lang.starts_with("zh");
        let cur_mode = state.fusion_ui.interaction_mode;
        let drive_consented = state.fusion_ui.drive_consent;
        let modes = [
            (CuaInteractionMode::DryRun, tr_str(lang, "演练", "Dry-Run"), 0x64748B_u32),
            (CuaInteractionMode::Background, tr_str(lang, "后台", "Background"), 0x3B82F6_u32),
            (CuaInteractionMode::Drive, tr_str(lang, "直控", "Drive"), 0xF59E0B_u32),
            (CuaInteractionMode::Guide, tr_str(lang, "引导", "Guide"), 0x8B5CF6_u32),
        ];

        let mut mode_pills = div().flex().items_center().gap(px(2.5));
        for (m_i, (mode, label, accent)) in modes.into_iter().enumerate() {
            let active = cur_mode == mode;
            let wid_m = window_id.to_string();
            let next_drive_consent = mode == CuaInteractionMode::Drive && !(active && drive_consented);
            let pill_label = if mode == CuaInteractionMode::Drive && active && drive_consented {
                if is_zh { "直控·撤销" } else { "Drive · Revoke" }.to_string()
            } else {
                label.to_string()
            };
            mode_pills = mode_pills.child(
                div()
                    .id(("cua-fusion-mode-pill", idx * 16 + m_i))
                    .cursor_pointer()
                    .px(px(5.0))
                    .py(px(1.5))
                    .rounded(px(4.5))
                    .bg(if active {
                        TdesktopThemePalette::rgba_with_alpha(accent, 0.30)
                    } else {
                        rgba(0xFFFFFF0A)
                    })
                    .border_1()
                    .border_color(if active {
                        rgb(accent).into()
                    } else {
                        rgba(0xFFFFFF12)
                    })
                    .hover(|s| s.bg(ob.bg_control_hover()))
                    .text_size(px(8.5))
                    .font_weight(if active {
                        FontWeight::BOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if active {
                        rgb(0xF8FAFC).into()
                    } else {
                        ob.text_secondary()
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.set_floating_cua_interaction_mode(
                                &wid_m,
                                mode,
                                next_drive_consent,
                                cx,
                            );
                        }),
                    )
                    .child(pill_label),
            );
        }

        let wid_priv = window_id.to_string();
        let wid_dvis = window_id.to_string();
        let wid_tol = window_id.to_string();
        let tol_label = match state.fusion_ui.pointer_tolerance {
            PointerTolerance::Sensitive => tr_str(lang, "敏", "Sen"),
            PointerTolerance::Standard => tr_str(lang, "标", "Std"),
            PointerTolerance::Assistive => tr_str(lang, "辅", "Ast"),
        };

        div()
            .w_full()
            .flex_shrink_0()
            .px(px(7.0))
            .py(px(3.0))
            .bg(ob.bg_surface())
            .border_b_1()
            .border_color(ob.border_hairline())
            .flex()
            .items_center()
            .justify_between()
            .gap(px(4.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(mode_pills)
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(3.0))
                    .child(
                        div()
                            .id(("cua-fusion-private-btn", idx))
                            .cursor_pointer()
                            .px(px(4.5))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(if state.fusion_ui.private_app_scope {
                                rgba(0x10B9812E)
                            } else {
                                rgba(0xFFFFFF0B)
                            })
                            .border_1()
                            .border_color(if state.fusion_ui.private_app_scope {
                                rgb(0x10B981).into()
                            } else {
                                rgba(0xFFFFFF12)
                            })
                            .text_size(px(8.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if state.fusion_ui.private_app_scope {
                                rgb(0xA7F3D0).into()
                            } else {
                                ob.text_muted()
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_floating_cua_private_scope(&wid_priv, cx);
                                }),
                            )
                            .child(if state.fusion_ui.private_app_scope {
                                tr_str(lang, "隐私应用", "Private App")
                            } else {
                                tr_str(lang, "全屏", "Screen")
                            }),
                    )
                    .child(
                        div()
                            .id(("cua-fusion-draw-vis-btn", idx))
                            .cursor_pointer()
                            .px(px(4.5))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(if state.fusion_ui.draw_visible {
                                rgba(0x8B5CF630)
                            } else {
                                rgba(0xFFFFFF0B)
                            })
                            .text_size(px(8.0))
                            .text_color(if state.fusion_ui.draw_visible {
                                rgb(0xDDD6FE).into()
                            } else {
                                ob.text_muted()
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_floating_cua_draw_visible(&wid_dvis, cx);
                                }),
                            )
                            .child(tr_str(lang, "标注可见", "Draw Vis")),
                    )
                    .child(
                        div()
                            .id(("cua-fusion-tol-btn", idx))
                            .cursor_pointer()
                            .px(px(4.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(rgba(0xFFFFFF0B))
                            .text_size(px(8.0))
                            .text_color(ob.text_muted())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.cycle_floating_cua_pointer_tolerance(&wid_tol, cx);
                                }),
                            )
                            .child(format!("{}:{tol_label}", tr_str(lang, "灵敏", "Tol"))),
                    ),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_floating_cua_vendor_disclosure_bar(
        &self,
        idx: usize,
        window_id: &str,
        state: &FloatingComputerStreamState,
        pal: &TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ob = pal.openbot_palette();
        let is_zh = lang.starts_with("zh");
        let active_streaming = state.status == FloatingCuaConnectionStatus::Live && !state.paused;
        let status_label = state
            .fusion_ui
            .vendor_disclosure_status(active_streaming, is_zh);
        let needs_consent = !state.fusion_ui.vendor_consented;
        let wid_grant = window_id.to_string();
        let vendor_name = state.fusion_ui.active_vendor.clone();

        div()
            .w_full()
            .flex_shrink_0()
            .px(px(7.0))
            .py(px(2.5))
            .bg(if needs_consent {
                rgba(0x78350FD8)
            } else {
                rgba(0x0B1120B8)
            })
            .border_b_1()
            .border_color(if needs_consent {
                rgb(0xF59E0B).into()
            } else {
                ob.border_hairline()
            })
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_size(px(8.5))
                    .text_color(if needs_consent {
                        rgb(0xFEF3C7).into()
                    } else {
                        ob.text_muted()
                    })
                    .child(if needs_consent {
                        format!(
                            "{}: {}",
                            tr_str(lang, "需确认共享给新模型商", "New AI vendor disclosure"),
                            vendor_name
                        )
                    } else {
                        status_label
                    }),
            )
            .when(needs_consent, |row| {
                row.child(
                    div()
                        .id(("cua-fusion-vendor-consent-btn", idx))
                        .cursor_pointer()
                        .flex_shrink_0()
                        .px(px(5.5))
                        .py(px(1.5))
                        .rounded(px(4.5))
                        .bg(rgb(0xF59E0B))
                        .text_size(px(8.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(0x0B1120))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.grant_floating_cua_vendor_disclosure(
                                    &wid_grant,
                                    vendor_name.clone(),
                                    cx,
                                );
                            }),
                        )
                        .child(tr_str(lang, "同意共享", "Allow Vendor")),
                )
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_floating_cua_inline_confirm_pill(
        &self,
        idx: usize,
        window_id: &str,
        state: &FloatingComputerStreamState,
        _pal: &TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let conf = state
            .fusion_ui
            .pending_confirm
            .as_ref()
            .filter(|c| c.resolved.is_none())?;
        let wid_hover = window_id.to_string();
        let wid_cancel = window_id.to_string();
        let wid_confirm = window_id.to_string();
        let pct = conf.progress_fraction();
        let timer_txt = if conf.hovered {
            tr_str(lang, "悬停暂停", "Paused on hover").to_string()
        } else {
            format!("{}s", conf.remaining_secs())
        };

        Some(
            div()
                .id(("cua-fusion-inline-confirm", idx))
                .w_full()
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(5.0))
                .bg(rgba(0x78350FF0))
                .border_b_1()
                .border_color(rgb(0xF59E0B))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    this.set_floating_cua_confirm_hovered(&wid_hover, *hovered, cx);
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(1.0))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(10.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(0xFEF3C7))
                                        .child(format!(
                                            "{} · {}",
                                            conf.target_description, timer_txt
                                        )),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(8.5))
                                        .text_color(rgb(0xFDE68A))
                                        .child(conf.risk_reason.clone()),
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
                                        .id(("cua-fusion-confirm-cancel", idx))
                                        .cursor_pointer()
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(4.5))
                                        .bg(rgba(0xFFFFFF18))
                                        .text_size(px(9.0))
                                        .text_color(rgb(0xF8FAFC))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.resolve_floating_cua_inline_confirm(
                                                    &wid_cancel,
                                                    false,
                                                    cx,
                                                );
                                            }),
                                        )
                                        .child(tr_str(lang, "取消 (Esc)", "Cancel (Esc)")),
                                )
                                .child(
                                    div()
                                        .id(("cua-fusion-confirm-ok", idx))
                                        .cursor_pointer()
                                        .px(px(6.5))
                                        .py(px(2.0))
                                        .rounded(px(4.5))
                                        .bg(rgb(0xF59E0B))
                                        .text_size(px(9.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(0x0B1120))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.resolve_floating_cua_inline_confirm(
                                                    &wid_confirm,
                                                    true,
                                                    cx,
                                                );
                                            }),
                                        )
                                        .child(tr_str(lang, "确认 (Enter)", "Confirm (Enter)")),
                                ),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(3.0))
                        .rounded(px(2.0))
                        .bg(rgba(0xFFFFFF22))
                        .child(
                            div()
                                .h_full()
                                .w(relative(pct))
                                .rounded(px(2.0))
                                .bg(rgb(0xFBBF24)),
                        ),
                )
                .into_any_element(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_floating_cua_draw_and_answer_strip(
        &self,
        idx: usize,
        window_id: &str,
        state: &FloatingComputerStreamState,
        pal: &TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let draw_cnt = state.fusion_ui.active_draw_count;
        let kept_cnt = state.fusion_ui.kept_draw_count;
        let answer_card = state.fusion_ui.active_answer_card.as_ref();
        if draw_cnt == 0 && answer_card.is_none() {
            return None;
        }
        let ob = pal.openbot_palette();
        let wid_clear = window_id.to_string();
        let wid_copy = window_id.to_string();
        let wid_insert = window_id.to_string();
        let wid_dismiss = window_id.to_string();

        Some(
            div()
                .w_full()
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(5.0))
                .bg(ob.bg_surface())
                .border_t_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_col()
                .gap(px(4.0))
                .when(draw_cnt > 0, |col| {
                    col.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(9.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.text_secondary())
                                    .child(format!(
                                        "{}: {} ({} {})",
                                        tr_str(lang, "屏幕引导标注", "Guide Drawings"),
                                        draw_cnt,
                                        kept_cnt,
                                        tr_str(lang, "固定", "kept")
                                    )),
                            )
                            .child(
                                div()
                                    .id(("cua-fusion-clear-draw", idx))
                                    .cursor_pointer()
                                    .px(px(5.5))
                                    .py(px(1.5))
                                    .rounded(px(4.0))
                                    .bg(rgba(0xF9731628))
                                    .border_1()
                                    .border_color(rgb(0xFB923C))
                                    .text_size(px(8.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xFFEDD5))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.clear_floating_cua_drawings(&wid_clear, cx);
                                        }),
                                    )
                                    .child(tr_str(lang, "清除标注", "Clear Drawings")),
                            ),
                    )
                })
                .when_some(answer_card, |col, card| {
                    col.child(
                        div()
                            .w_full()
                            .px(px(7.0))
                            .py(px(5.0))
                            .rounded(px(7.0))
                            .bg(rgba(0x0F172AE6))
                            .border_1()
                            .border_color(rgb(0x8B5CF6))
                            .flex()
                            .flex_col()
                            .gap(px(3.5))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(4.0))
                                            .child(
                                                div()
                                                    .w(px(14.0))
                                                    .h(px(14.0))
                                                    .rounded(px(999.0))
                                                    .bg(rgb(0x8B5CF6))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .text_size(px(8.5))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(rgb(0xFFFFFF))
                                                    .child("F"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(9.5))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(rgb(0xE2E8F0))
                                                    .child(format!(
                                                        "{} · {}",
                                                        card.brand_header, card.title
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(3.0))
                                            .child(
                                                div()
                                                    .id(("cua-answer-copy", idx))
                                                    .cursor_pointer()
                                                    .px(px(4.5))
                                                    .py(px(1.0))
                                                    .rounded(px(4.0))
                                                    .bg(rgba(0xFFFFFF14))
                                                    .text_size(px(8.0))
                                                    .text_color(rgb(0xE2E8F0))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.handle_floating_cua_answer_card_action(
                                                                &wid_copy, "copy", cx,
                                                            );
                                                        }),
                                                    )
                                                    .child(tr_str(lang, "复制", "Copy")),
                                            )
                                            .child(
                                                div()
                                                    .id(("cua-answer-insert", idx))
                                                    .cursor_pointer()
                                                    .px(px(4.5))
                                                    .py(px(1.0))
                                                    .rounded(px(4.0))
                                                    .bg(rgba(0x8B5CF638))
                                                    .text_size(px(8.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(0xDDD6FE))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.handle_floating_cua_answer_card_action(
                                                                &wid_insert, "insert", cx,
                                                            );
                                                        }),
                                                    )
                                                    .child(tr_str(lang, "插入", "Insert")),
                                            )
                                            .child(
                                                div()
                                                    .id(("cua-answer-dismiss", idx))
                                                    .cursor_pointer()
                                                    .px(px(4.0))
                                                    .py(px(1.0))
                                                    .rounded(px(4.0))
                                                    .bg(rgba(0xFFFFFF10))
                                                    .text_size(px(8.0))
                                                    .text_color(rgb(0x94A3B8))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.handle_floating_cua_answer_card_action(
                                                                &wid_dismiss, "dismiss", cx,
                                                            );
                                                        }),
                                                    )
                                                    .child("×"),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(9.5))
                                    .text_color(rgb(0xF1F5F9))
                                    .child(card.sanitized_body.clone()),
                            )
                            .when_some(state.fusion_ui.last_answer_status.clone(), |c, note| {
                                c.child(
                                    div()
                                        .text_size(px(8.0))
                                        .text_color(rgb(0xA5B4FC))
                                        .child(note),
                                )
                            }),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_floating_cua_six_clocks_waterfall(
        clocks: &[CuaSixClocks],
        pal: &TdesktopThemePalette,
        lang: &str,
    ) -> Option<AnyElement> {
        if clocks.is_empty() {
            return None;
        }
        let ob = pal.openbot_palette();
        let mut rows = div().flex().flex_col().gap(px(2.5));
        for entry in clocks.iter().rev().take(4).rev() {
            let see = entry.observation_ms.unwrap_or(0.0).max(0.0);
            let send = entry.transport_ms.unwrap_or(0.0).max(0.0);
            let think = entry.inference_ms.unwrap_or(0.0).max(0.0);
            let act = entry.dispatch_ms.unwrap_or(0.0).max(0.0);
            let app = entry.app_response_ms.unwrap_or(0.0).max(0.0);
            let chk = entry.feedback_ms.unwrap_or(0.0).max(0.0);
            let wait = entry.confirm_wait_ms.unwrap_or(0.0).max(0.0);
            let sum = (see + send + think + act + app + chk + wait).max(1.0);
            let total_disp = entry.total_ms.unwrap_or(sum).round() as u64;
            let segments: [(f64, u32); 7] = [
                (see, 0x38BDF8),
                (send, 0x60A5FA),
                (think, 0xA78BFA),
                (act, 0x34D399),
                (app, 0x2DD4BF),
                (chk, 0x22D3EE),
                (wait, 0xF59E0B),
            ];
            let mut bar = div()
                .flex_1()
                .h(px(6.0))
                .rounded(px(3.0))
                .overflow_hidden()
                .bg(rgba(0xFFFFFF12))
                .flex()
                .items_center();
            for (ms, color) in segments {
                if ms > 0.1 {
                    let frac = (ms / sum) as f32;
                    bar = bar.child(div().h_full().w(relative(frac)).bg(rgb(color)));
                }
            }
            rows = rows.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .child(
                        div()
                            .w(px(74.0))
                            .truncate()
                            .text_size(px(8.0))
                            .text_color(ob.text_secondary())
                            .child(entry.command.clone()),
                    )
                    .child(bar)
                    .child(
                        div()
                            .w(px(38.0))
                            .text_size(px(8.0))
                            .text_color(ob.text_muted())
                            .child(format!("{total_disp}ms")),
                    ),
            );
        }

        Some(
            div()
                .w_full()
                .pt(px(3.0))
                .border_t_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_col()
                .gap(px(2.5))
                .child(
                    div()
                        .text_size(px(8.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_secondary())
                        .child(tr_str(
                            lang,
                            "六时钟延迟瀑布 (观测/传输/推理/执行/响应/复核/确认)",
                            "Six-Clock Waterfall (See/Send/Think/Act/App/Check/Confirm)",
                        )),
                )
                .child(rows)
                .into_any_element(),
        )
    }

    fn render_floating_cua_quick_launcher(
        &self,
        idx: usize,
        window_id: &str,
        pal: &TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let wid_lume = window_id.to_string();
        let wid_docker = window_id.to_string();
        let wid_close = window_id.to_string();
        let summary = self
            .cua_runtime
            .cached_sandbox_summary
            .clone()
            .unwrap_or_default();
        let local_wins: Vec<_> = self
            .cua_runtime
            .cached_local_windows
            .iter()
            .take(6)
            .cloned()
            .collect();

        let mut list = div().flex().flex_col().gap(px(3.0));
        if local_wins.is_empty() {
            list = list.child(
                div()
                    .text_size(px(10.0))
                    .text_color(rgb(0x64748B))
                    .child(tr_str(
                        lang,
                        "未探测到其他本地应用窗口",
                        "No external local app windows detected",
                    )),
            );
        } else {
            for (w_idx, w) in local_wins.into_iter().enumerate() {
                let pid = w.pid;
                let wid_num = w.window_id;
                let app_name = w.app_name.clone();
                let title = w.title.clone();
                let wid_close_row = window_id.to_string();
                let label = if title.trim().is_empty() {
                    format!("{app_name} (#{wid_num})")
                } else {
                    format!("{app_name} — {title}")
                };
                list = list.child(
                    div()
                        .id(("cua-ql-win", idx * 32 + w_idx))
                        .cursor_pointer()
                        .px(px(7.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .bg(rgba(0xFFFFFF0D))
                        .hover(|s| s.bg(rgba(0xFFFFFF22)))
                        .text_size(px(10.5))
                        .text_color(rgb(0xE2E8F0))
                        .truncate()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if let Some(s) =
                                    this.floating_tabs.cua_stream_state_mut(&wid_close_row)
                                {
                                    s.quick_launcher_open = false;
                                }
                                if let Some(cid) = this.stage.read(cx).active_chat_id {
                                    this.open_floating_local_window_stream_in_chat(
                                        cid,
                                        pid,
                                        wid_num,
                                        app_name.clone(),
                                        title.clone(),
                                        cx,
                                    );
                                }
                            }),
                        )
                        .child(label),
                );
            }
        }

        div()
            .id(("cua-float-quick-launcher", idx))
            .absolute()
            .top(px(6.0))
            .right(px(6.0))
            .w(px(272.0))
            .p(px(10.0))
            .rounded(px(10.0))
            .bg(rgba(0x0B1120F6))
            .border_1()
            .border_color(rgba(0xFFFFFF28))
            .shadow_xl()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xF8FAFC))
                            .child(tr_str(lang, "启动沙盒或附着窗口", "Launch Sandbox / Attach Window")),
                    )
                    .child(
                        div()
                            .id(("cua-ql-close", idx))
                            .cursor_pointer()
                            .px(px(4.0))
                            .text_size(px(11.0))
                            .text_color(rgb(0x94A3B8))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if let Some(s) =
                                        this.floating_tabs.cua_stream_state_mut(&wid_close)
                                    {
                                        s.quick_launcher_open = false;
                                    }
                                    cx.notify();
                                }),
                            )
                            .child("×"),
                    ),
            )
            .when(!summary.is_empty(), |col| {
                col.child(
                    div()
                        .text_size(px(9.5))
                        .text_color(rgb(0x94A3B8))
                        .child(summary),
                )
            })
            .child(
                div()
                    .flex()
                    .gap(px(5.0))
                    .child(
                        div()
                            .id(("cua-ql-lume", idx))
                            .cursor_pointer()
                            .flex_1()
                            .px(px(7.0))
                            .py(px(4.5))
                            .rounded(px(6.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(0x8B5CF6, 0.28))
                            .border_1()
                            .border_color(rgb(0x8B5CF6))
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xF8FAFC))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if let Some(s) =
                                        this.floating_tabs.cua_stream_state_mut(&wid_lume)
                                    {
                                        s.quick_launcher_open = false;
                                    }
                                    if let Some(cid) = this.stage.read(cx).active_chat_id {
                                        this.quick_launch_local_sandbox_in_chat(cid, "lume", cx);
                                    }
                                }),
                            )
                            .child(tr_str(lang, "启动 Lume VM", "Launch Lume VM")),
                    )
                    .child(
                        div()
                            .id(("cua-ql-docker", idx))
                            .cursor_pointer()
                            .flex_1()
                            .px(px(7.0))
                            .py(px(4.5))
                            .rounded(px(6.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(0x06B6D4, 0.25))
                            .border_1()
                            .border_color(rgb(0x06B6D4))
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xF8FAFC))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if let Some(s) =
                                        this.floating_tabs.cua_stream_state_mut(&wid_docker)
                                    {
                                        s.quick_launcher_open = false;
                                    }
                                    if let Some(cid) = this.stage.read(cx).active_chat_id {
                                        this.quick_launch_local_sandbox_in_chat(cid, "docker", cx);
                                    }
                                }),
                            )
                            .child(tr_str(lang, "Docker 沙盒", "Docker Sandbox")),
                    ),
            )
            .child(
                div()
                    .pt(px(4.0))
                    .border_t_1()
                    .border_color(rgba(0xFFFFFF16))
                    .text_size(px(9.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(pal.accent))
                    .child(tr_str(lang, "本地应用窗口", "Local App Windows")),
            )
            .child(list)
            .into_any_element()
    }

    fn render_floating_cua_timeline_drawer(
        &self,
        idx: usize,
        window_id: &str,
        state: &FloatingComputerStreamState,
        pal: &TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ob = pal.openbot_palette();
        let wid_play = window_id.to_string();
        let wid_prev = window_id.to_string();
        let wid_next = window_id.to_string();
        let wid_ba = window_id.to_string();
        let wid_exp = window_id.to_string();
        let wid_dry_replay = window_id.to_string();
        let waterfall_opt =
            Self::render_floating_cua_six_clocks_waterfall(&state.fusion_ui.recent_clocks, pal, lang);

        let Some(traj) = state.trajectory.as_ref() else {
            return div()
                .w_full()
                .flex_shrink_0()
                .px(px(10.0))
                .py(px(6.0))
                .bg(ob.bg_surface())
                .border_t_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_col()
                .justify_center()
                .gap(px(3.0))
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(tr_str(lang, "操作轨迹回放", "Trajectory Replay")),
                )
                .child(
                    div()
                        .text_size(px(10.0))
                        .text_color(ob.text_muted())
                        .child(tr_str(
                            lang,
                            "当前会话尚未记录操作步骤；助手执行 GUI 动作后将自动记录每步前后截图与校验状态",
                            "No trajectory steps recorded yet — GUI actions will appear here with before/after frames and verify badges",
                        )),
                )
                .when_some(waterfall_opt, |col, wf| col.child(wf))
                .into_any_element();
        };

        let total = traj.steps.len();
        let sel_idx = state
            .timeline_selected_step
            .unwrap_or_else(|| total.saturating_sub(1))
            .min(total.saturating_sub(1));
        let selected_step = traj.steps.get(sel_idx);
        let frame_view = state.timeline_frame_view;
        let is_playing = state.timeline_playing;
        let has_click_marker = selected_step
            .and_then(|st| st.click_marker_frame_b64.as_deref())
            .is_some_and(|s| !s.trim().is_empty());
        let ffmpeg_ok = traj.ffmpeg_render_available;

        let mut step_chips = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .items_center()
            .gap(px(3.0))
            .overflow_hidden();
        for (s_i, step) in traj.steps.iter().enumerate().take(24) {
            let wid_chip = window_id.to_string();
            let active = s_i == sel_idx;
            let dot_col = match step.verify_passed {
                Some(true) => 0x22C55E,
                Some(false) => 0xEF4444,
                None => 0x94A3B8,
            };
            step_chips = step_chips.child(
                div()
                    .id(("cua-tl-step", idx * 64 + s_i))
                    .cursor_pointer()
                    .px(px(5.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .bg(if active {
                        TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.30)
                    } else {
                        rgba(0xFFFFFF0D)
                    })
                    .border_1()
                    .border_color(if active {
                        rgb(pal.accent).into()
                    } else {
                        rgba(0xFFFFFF18)
                    })
                    .flex()
                    .items_center()
                    .gap(px(3.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.stop_floating_cua_timeline_playback(&wid_chip);
                            if let Some(s) = this.floating_tabs.cua_stream_state_mut(&wid_chip) {
                                s.scrub_step(s_i);
                            }
                            cx.notify();
                        }),
                    )
                    .child(div().w(px(5.0)).h(px(5.0)).rounded(px(999.0)).bg(rgb(dot_col)))
                    .child(
                        div()
                            .text_size(px(9.5))
                            .text_color(ob.text_primary())
                            .child(format!("{}", s_i + 1)),
                    ),
            );
        }

        div()
            .w_full()
            .flex_shrink_0()
            .px(px(8.0))
            .py(px(6.0))
            .bg(ob.bg_surface())
            .border_t_1()
            .border_color(ob.border_hairline())
            .flex()
            .flex_col()
            .gap(px(4.5))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .child(format!(
                                "{} ({}/{})",
                                tr_str(lang, "轨迹回放", "Replay"),
                                if total == 0 { 0 } else { sel_idx + 1 },
                                total
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .id(("cua-tl-ba-toggle", idx))
                                    .cursor_pointer()
                                    .px(px(5.5))
                                    .py(px(1.5))
                                    .rounded(px(5.0))
                                    .bg(if frame_view == 1 && has_click_marker {
                                        rgba(0xEF444433)
                                    } else {
                                        rgba(0xFFFFFF12)
                                    })
                                    .text_size(px(9.5))
                                    .text_color(if frame_view == 1 && has_click_marker {
                                        rgb(0xFCA5A5).into()
                                    } else {
                                        ob.text_secondary()
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.stop_floating_cua_timeline_playback(&wid_ba);
                                            if let Some(s) =
                                                this.floating_tabs.cua_stream_state_mut(&wid_ba)
                                            {
                                                s.cycle_timeline_frame_view();
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .child(match frame_view {
                                        1 => tr_str(lang, "点击标点", "Click Marker"),
                                        2 => tr_str(lang, "执行前画面", "Before"),
                                        _ => tr_str(lang, "执行后画面", "After"),
                                    }),
                            )
                            .child(
                                div()
                                    .id(("cua-tl-dry-run-replay", idx))
                                    .cursor_pointer()
                                    .px(px(5.5))
                                    .py(px(1.5))
                                    .rounded(px(5.0))
                                    .bg(if state.fusion_ui.dry_run_replay_active {
                                        rgba(0x64748B44)
                                    } else {
                                        rgba(0xFFFFFF12)
                                    })
                                    .text_size(px(9.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.text_primary())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.start_floating_cua_dry_run_replay(
                                                &wid_dry_replay,
                                                cx,
                                            );
                                        }),
                                    )
                                    .child(tr_str(lang, "演练回放", "Replay in Dry-Run")),
                            )
                            .child(
                                div()
                                    .id(("cua-tl-ffmpeg-export", idx))
                                    .cursor_pointer()
                                    .px(px(6.0))
                                    .py(px(1.5))
                                    .rounded(px(5.0))
                                    .bg(if ffmpeg_ok {
                                        TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.25)
                                    } else {
                                        rgba(0xFFFFFF0A)
                                    })
                                    .text_size(px(9.5))
                                    .text_color(if ffmpeg_ok {
                                        ob.accent()
                                    } else {
                                        ob.text_muted()
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.export_floating_cua_trajectory_video(&wid_exp, cx);
                                        }),
                                    )
                                    .child(if ffmpeg_ok {
                                        tr_str(lang, "导出缩放 MP4", "Auto-Zoom MP4")
                                    } else {
                                        tr_str(lang, "无 ffmpeg", "No ffmpeg")
                                    }),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        div()
                            .id(("cua-tl-play-btn", idx))
                            .cursor_pointer()
                            .flex_shrink_0()
                            .px(px(6.5))
                            .py(px(2.0))
                            .rounded(px(4.5))
                            .bg(if is_playing {
                                rgba(0xF59E0B33)
                            } else {
                                TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.26)
                            })
                            .border_1()
                            .border_color(if is_playing {
                                rgb(0xF59E0B).into()
                            } else {
                                TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.55)
                            })
                            .text_size(px(9.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if is_playing {
                                rgb(0xFDE68A).into()
                            } else {
                                ob.text_primary()
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_floating_cua_timeline_playback(&wid_play, cx);
                                }),
                            )
                            .child(if is_playing {
                                tr_str(lang, "⏸ 暂停", "⏸ Pause")
                            } else {
                                tr_str(lang, "▶ 播放", "▶ Play")
                            }),
                    )
                    .child(
                        div()
                            .id(("cua-tl-prev", idx))
                            .cursor_pointer()
                            .px(px(5.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(rgba(0xFFFFFF10))
                            .text_size(px(10.0))
                            .text_color(ob.text_primary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.stop_floating_cua_timeline_playback(&wid_prev);
                                    if let Some(s) =
                                        this.floating_tabs.cua_stream_state_mut(&wid_prev)
                                    {
                                        s.step_prev();
                                    }
                                    cx.notify();
                                }),
                            )
                            .child("◀"),
                    )
                    .child(step_chips)
                    .child(
                        div()
                            .id(("cua-tl-next", idx))
                            .cursor_pointer()
                            .px(px(5.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(rgba(0xFFFFFF10))
                            .text_size(px(10.0))
                            .text_color(ob.text_primary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.stop_floating_cua_timeline_playback(&wid_next);
                                    if let Some(s) =
                                        this.floating_tabs.cua_stream_state_mut(&wid_next)
                                    {
                                        s.step_next();
                                    }
                                    cx.notify();
                                }),
                            )
                            .child("▶"),
                    ),
            )
            .when_some(selected_step, |col, step| {
                let (verify_lbl, verify_col) = match step.verify_passed {
                    Some(true) => (tr_str(lang, "校验通过", "Verified"), 0x22C55E),
                    Some(false) => (tr_str(lang, "校验失败", "Failed"), 0xEF4444),
                    None => (tr_str(lang, "未校验", "Unverified"), 0x64748B),
                };
                let cursor_txt = match (step.cursor_x, step.cursor_y) {
                    (Some(x), Some(y)) => format!(" @({x},{y})"),
                    _ => String::new(),
                };
                let summary_txt = step
                    .verify_summary
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&step.target_summary)
                    .to_string();
                col.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(format!(
                                            "{}{} ({}ms)",
                                            step.action_name, cursor_txt, step.duration_ms
                                        )),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(4.5))
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .bg(TdesktopThemePalette::rgba_with_alpha(
                                            verify_col, 0.22,
                                        ))
                                        .text_size(px(9.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(verify_col))
                                        .child(verify_lbl),
                                ),
                        )
                        .when(!summary_txt.trim().is_empty(), |box_el| {
                            box_el.child(
                                div()
                                    .truncate()
                                    .text_size(px(9.5))
                                    .text_color(ob.text_muted())
                                    .child(summary_txt),
                            )
                        }),
                )
            })
            .when_some(waterfall_opt, |col, wf| col.child(wf))
            .when_some(state.ffmpeg_export_status.clone(), |col, status| {
                col.child(
                    div()
                        .truncate()
                        .text_size(px(9.5))
                        .text_color(ob.accent())
                        .child(status),
                )
            })
            .into_any_element()
    }

    /// Renders the Consented Session Teleport checklist modal when active (`pending_teleport_modal`).
    ///
    /// Enforces zero default selection, explicit warning badges + separate risk acknowledgement
    /// for sensitive items (`BrowserProfile` / `CredentialSecret`), and SHA-256 verification status.
    pub fn render_cua_teleport_consent_modal(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let modal = self.cua_runtime.pending_teleport_modal.as_ref()?;
        let pal = self.theme_state.palette;
        let ob = pal.openbot_palette();
        let lang = self.active_lang_id();
        let is_zh = lang.starts_with("zh");
        let can_confirm = modal.can_confirm();
        let in_flight = modal.in_flight;

        let mut list = div()
            .id("cua-teleport-items-list")
            .max_h(px(280.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(6.0));

        if modal.manifest.items.is_empty() {
            list = list.child(
                div()
                    .p(px(12.0))
                    .rounded(px(8.0))
                    .bg(ob.bg_surface())
                    .text_size(px(11.5))
                    .text_color(ob.text_muted())
                    .child(tr_str(
                        lang,
                        "请将本地文件或工作区拖放到沙盒悬浮窗，以生成待确认的 Teleport 清单",
                        "Drop local files or app workspace folders onto the sandbox floating window to build a Teleport manifest",
                    )),
            );
        } else {
            for (idx, item) in modal.manifest.items.iter().enumerate() {
                let id_toggle = item.item_id.clone();
                let id_ack = item.item_id.clone();
                let checked = modal.selected_item_ids.contains(&item.item_id);
                let is_sensitive = item.is_sensitive();
                let acked = modal.acknowledged_sensitive_ids.contains(&item.item_id);
                let kind_lbl = match item.kind {
                    TeleportItemKind::File => tr_str(lang, "文件", "File"),
                    TeleportItemKind::BrowserProfile => tr_str(lang, "浏览器配置", "Browser Profile"),
                    TeleportItemKind::AppWorkspace => tr_str(lang, "应用工作区", "Workspace"),
                    TeleportItemKind::CredentialSecret => tr_str(lang, "敏感凭据", "Credential Secret"),
                };
                let size_str = format_bytes(item.size_bytes);

                list = list.child(
                    div()
                        .id(("cua-tp-item-row", idx))
                        .p(px(9.0))
                        .rounded(px(9.0))
                        .bg(if is_sensitive {
                            rgba(0x78350F26)
                        } else {
                            ob.bg_surface()
                        })
                        .border_1()
                        .border_color(if is_sensitive {
                            rgba(0xF59E0B77)
                        } else if checked {
                            ob.accent()
                        } else {
                            ob.border_hairline()
                        })
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .id(("cua-tp-check", idx))
                                        .cursor_pointer()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .items_center()
                                        .gap(px(8.0))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                if let Some(m) =
                                                    this.cua_runtime.pending_teleport_modal.as_mut()
                                                {
                                                    m.toggle_item(&id_toggle);
                                                }
                                                cx.notify();
                                            }),
                                        )
                                        .child(
                                            div()
                                                .w(px(16.0))
                                                .h(px(16.0))
                                                .rounded(px(4.0))
                                                .flex_shrink_0()
                                                .bg(if checked {
                                                    rgb(pal.accent).into()
                                                } else {
                                                    ob.bg_control()
                                                })
                                                .border_1()
                                                .border_color(if checked {
                                                    rgb(pal.accent).into()
                                                } else {
                                                    ob.border_strong_hairline()
                                                })
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .when(checked, |cb| {
                                                    cb.child(openbot_stage_icon(
                                                        OpenBotStageIcon::Check,
                                                        10.0,
                                                        rgb(0xFFFFFF).into(),
                                                    ))
                                                }),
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
                                                        .text_size(px(12.0))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(ob.text_primary())
                                                        .child(item.label.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .truncate()
                                                        .text_size(px(10.0))
                                                        .text_color(ob.text_muted())
                                                        .child(format!(
                                                            "{} · {size_str}",
                                                            item.path_hint
                                                        )),
                                                ),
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
                                                .px(px(5.0))
                                                .py(px(1.5))
                                                .rounded(px(4.0))
                                                .bg(rgba(0xFFFFFF12))
                                                .text_size(px(9.5))
                                                .text_color(ob.text_secondary())
                                                .child(kind_lbl),
                                        )
                                        .when(is_sensitive, |row| {
                                            row.child(
                                                div()
                                                    .px(px(5.5))
                                                    .py(px(1.5))
                                                    .rounded(px(4.0))
                                                    .bg(rgba(0xEF444433))
                                                    .border_1()
                                                    .border_color(rgb(0xEF4444))
                                                    .text_size(px(9.5))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(rgb(0xFCA5A5))
                                                    .child(tr_str(lang, "敏感数据", "SENSITIVE")),
                                            )
                                        }),
                                ),
                        )
                        .when(is_sensitive && checked, |card| {
                            card.child(
                                div()
                                    .id(("cua-tp-sens-ack", idx))
                                    .cursor_pointer()
                                    .pl(px(24.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            if let Some(m) =
                                                this.cua_runtime.pending_teleport_modal.as_mut()
                                            {
                                                m.toggle_sensitive_ack(&id_ack);
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .child(
                                        div()
                                            .w(px(14.0))
                                            .h(px(14.0))
                                            .rounded(px(3.5))
                                            .bg(if acked {
                                                rgb(0xF59E0B).into()
                                            } else {
                                                ob.bg_control()
                                            })
                                            .border_1()
                                            .border_color(rgb(0xF59E0B))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .when(acked, |cb| {
                                                cb.child(openbot_stage_icon(
                                                    OpenBotStageIcon::Check,
                                                    9.0,
                                                    rgb(0x0B1120).into(),
                                                ))
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(0xFDE68A))
                                            .child(tr_str(
                                                lang,
                                                "我已确认将该敏感项显式传送至目标沙盒（绝不静默导出）",
                                                "I explicitly confirm transferring this sensitive item to the target sandbox",
                                            )),
                                    ),
                            )
                        }),
                );
            }
        }

        let result_banner = modal.transfer_result.as_ref().map(|res| {
            let ok = res.status == TeleportTransferStatus::Completed && res.sha256_verified;
            div()
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(8.0))
                .bg(if ok {
                    rgba(0x16A34A26)
                } else {
                    rgba(0xEF444426)
                })
                .border_1()
                .border_color(if ok { rgb(0x22C55E) } else { rgb(0xEF4444) })
                .text_size(px(11.0))
                .text_color(if ok { rgb(0x86EFAC) } else { rgb(0xFCA5A5) })
                .child(if ok {
                    if is_zh {
                        format!(
                            "SHA-256 校验通过 · 已导入 {} 项 → {}",
                            res.imported_count, res.destination_hint
                        )
                    } else {
                        format!(
                            "SHA-256 verified · Imported {} item(s) → {}",
                            res.imported_count, res.destination_hint
                        )
                    }
                } else {
                    res.error
                        .clone()
                        .unwrap_or_else(|| format!("Teleport status: {}", res.status.as_str()))
                })
        });

        Some(
            div()
                .id("cua-teleport-modal-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .bg(macos_modal_backdrop_rgba(pal))
                .flex()
                .items_center()
                .justify_center()
                .p(px(16.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.cua_runtime.pending_teleport_modal = None;
                        cx.notify();
                    }),
                )
                .child(
                    macos_modal_card("cua-teleport-modal-card", pal)
                        .w(px(500.0))
                        .max_w_full()
                        .p(px(18.0))
                        .flex()
                        .flex_col()
                        .gap(px(12.0))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(openbot_stage_icon(
                                            OpenBotStageIcon::ShieldCheck,
                                            16.0,
                                            ob.accent(),
                                        ))
                                        .child(
                                            div()
                                                .text_size(px(14.5))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(ob.text_primary())
                                                .child(tr_str(
                                                    lang,
                                                    "Fabushi 沙盒安全 Teleport 确认",
                                                    "Fabushi Consented Teleport",
                                                )),
                                        ),
                                )
                                .child(
                                    div()
                                        .px(px(7.0))
                                        .py(px(2.0))
                                        .rounded(px(999.0))
                                        .bg(rgba(0x8B5CF624))
                                        .text_size(px(10.0))
                                        .text_color(rgb(0xC4B5FD))
                                        .child(modal.manifest.target_sandbox_id.clone()),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(ob.text_secondary())
                                .child(tr_str(
                                    lang,
                                    "默认全部未勾选。请显式勾选需要传送至沙盒的文件/会话项；传输前将执行 SHA-256 完整性校验。",
                                    "Every item starts unchecked. Explicitly select items to transfer into the sandbox; payloads are SHA-256 verified before import.",
                                )),
                        )
                        .child(list)
                        .when_some(modal.error.clone(), |card, err| {
                            card.child(
                                div()
                                    .px(px(9.0))
                                    .py(px(6.0))
                                    .rounded(px(7.0))
                                    .bg(rgba(0xEF444422))
                                    .text_size(px(10.5))
                                    .text_color(rgb(0xFCA5A5))
                                    .child(err),
                            )
                        })
                        .when_some(result_banner, |card, b| card.child(b))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_end()
                                .gap(px(8.0))
                                .child(
                                    macos_secondary_pill_btn(
                                        "cua-tp-cancel-btn",
                                        tr_str(lang, "取消", "Cancel"),
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.cua_runtime.pending_teleport_modal = None;
                                            cx.notify();
                                        }),
                                    ),
                                )
                                .child(
                                    macos_primary_pill_btn(
                                        "cua-tp-confirm-btn",
                                        if in_flight {
                                            tr_str(lang, "正在校验传输...", "Verifying & Transferring...")
                                        } else {
                                            tr_str(lang, "确认并校验 SHA-256 传送", "Confirm & Transfer (SHA-256)")
                                        },
                                        pal,
                                    )
                                    .opacity(if can_confirm { 1.0 } else { 0.45 })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.confirm_cua_teleport_modal(cx);
                                        }),
                                    ),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    /// Renders a compact chat-level CUA action pill (when the active chat has a live/dismissed
    /// software window or recorded action trajectory) so the user can open Trajectory Replay or
    /// re-surface the software floating window right from the chat.
    pub fn render_cua_chat_action_pill(
        &self,
        chat_id: u64,
        pal: &TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let active_cua = self
            .floating_tabs
            .windows_for_chat(chat_id)
            .into_iter()
            .rev()
            .find_map(|fw| {
                if let FloatingTabContent::ComputerWindowStream(ref s) = fw.content {
                    let is_zh = lang.starts_with("zh");
                    let (badge, badge_col) = if s.is_replay_only {
                        (tr_str(lang, "轨迹回放", "Replay"), pal.accent)
                    } else {
                        (s.source.badge_label(is_zh), s.source.badge_color_hex())
                    };
                    Some((
                        fw.id.clone(),
                        fw.collapsed,
                        s.pip_open,
                        s.display_title(is_zh),
                        badge,
                        badge_col,
                        s.timeline_open,
                        s.trajectory.as_ref().map(|t| t.steps.len()).unwrap_or(0),
                    ))
                } else {
                    None
                }
            });
        let cached_traj_steps = self
            .cua_runtime
            .latest_trajectory_for_chat(chat_id)
            .map(|t| t.steps.len())
            .unwrap_or(0);
        let coord_traj_steps = self
            .fabushi_harness
            .as_ref()
            .and_then(|h| {
                h.computer_use_coordinator()
                    .list_chat_trajectories(chat_id)
                    .into_iter()
                    .next()
            })
            .map(|t| t.steps.len())
            .unwrap_or(0);
        let best_traj_steps = cached_traj_steps.max(coord_traj_steps);
        if active_cua.is_none() && best_traj_steps == 0 {
            return None;
        }
        let ob = pal.openbot_palette();
        let (win_id_opt, collapsed, pip_open, label, badge, badge_col, tl_open, steps) =
            match active_cua {
                Some((wid, col, pip, title, b, c, tl, st)) => {
                    (Some(wid), col, pip, title, b, c, tl, st.max(best_traj_steps))
                }
                None => (
                    None,
                    true,
                    false,
                    tr_str(lang, "Fabushi 电脑操作轨迹", "Fabushi Computer Trajectory").to_string(),
                    tr_str(lang, "轨迹", "Replay"),
                    pal.accent,
                    false,
                    best_traj_steps,
                ),
            };
        let wid_focus = win_id_opt.clone();
        let wid_tl = win_id_opt;

        Some(
            div()
                .id("cua-chat-action-pill")
                .w_full()
                .px(px(12.0))
                .py(px(6.0))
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
                        .child(
                            div()
                                .px(px(5.0))
                                .py(px(1.5))
                                .rounded(px(4.0))
                                .bg(TdesktopThemePalette::rgba_with_alpha(badge_col, 0.20))
                                .text_size(px(9.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(badge_col))
                                .child(badge),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_primary())
                                .child(label),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .when_some(wid_focus, |row, wid| {
                            row.child(
                                div()
                                    .id("cua-chat-pill-focus")
                                    .cursor_pointer()
                                    .px(px(7.0))
                                    .py(px(2.5))
                                    .rounded(px(6.0))
                                    .bg(if pip_open {
                                        TdesktopThemePalette::rgba_with_alpha(0x38BDF8, 0.22)
                                    } else {
                                        ob.bg_control()
                                    })
                                    .hover(|s| s.bg(ob.bg_control_hover()))
                                    .text_size(px(10.5))
                                    .font_weight(if pip_open {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if pip_open {
                                        rgb(0x38BDF8).into()
                                    } else {
                                        ob.text_primary()
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            if this
                                                .floating_tabs
                                                .cua_stream_state(&wid)
                                                .is_some_and(|s| s.pip_open)
                                            {
                                                this.dock_cua_pip_back_to_chat(&wid, cx);
                                            } else {
                                                if let Some(fw) = this
                                                    .floating_tabs
                                                    .windows
                                                    .iter_mut()
                                                    .find(|w| w.id == wid)
                                                {
                                                    fw.collapsed = false;
                                                }
                                                this.floating_tabs.bring_to_front(&wid);
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .child(if pip_open {
                                        tr_str(lang, "置顶小窗中 · 收回对话", "In PiP · Dock to Chat")
                                    } else if collapsed {
                                        tr_str(lang, "展开软件窗", "Show Window")
                                    } else {
                                        tr_str(lang, "前置软件窗", "Focus Window")
                                    }),
                            )
                        })
                        .child(
                            div()
                                .id("cua-chat-pill-replay")
                                .cursor_pointer()
                                .px(px(7.0))
                                .py(px(2.5))
                                .rounded(px(6.0))
                                .bg(if tl_open {
                                    TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.26)
                                } else {
                                    ob.bg_control()
                                })
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if tl_open { ob.accent() } else { ob.text_primary() })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        if let Some(ref wid) = wid_tl {
                                            if this
                                                .floating_tabs
                                                .cua_stream_state(wid)
                                                .is_some_and(|s| s.pip_open)
                                            {
                                                this.dock_cua_pip_back_to_chat(wid, cx);
                                            }
                                            let (currently_open, is_replay_only) = this
                                                .floating_tabs
                                                .cua_stream_state(wid)
                                                .map(|s| (s.timeline_open, s.is_replay_only))
                                                .unwrap_or((false, false));
                                            let next_open = if is_replay_only {
                                                true
                                            } else {
                                                !currently_open
                                            };
                                            this.set_floating_cua_timeline_open(wid, next_open, cx);
                                        } else {
                                            this.open_chat_trajectory_replay_window(chat_id, cx);
                                        }
                                    }),
                                )
                                .child(if steps > 0 {
                                    format!("{} ({steps})", tr_str(lang, "轨迹回放", "Replay"))
                                } else {
                                    tr_str(lang, "轨迹回放", "Replay").to_string()
                                }),
                        ),
                )
                .into_any_element(),
        )
    }
}
