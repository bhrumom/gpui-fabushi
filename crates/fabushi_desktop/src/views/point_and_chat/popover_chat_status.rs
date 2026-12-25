//! Honest permission/error/Accessibility status cards, compact streaming chat bubbles, live
//! tool-progress row, and inline tool approval card for [`PointPopoverView`].

use fabushi_ui_specs::point_and_chat::PointAndChatMode;
use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::i18n::tr_str;
use crate::theme::palette::TdesktopThemePalette;

use super::markdown_body::render_popover_markdown;
use super::popover_window::PointPopoverView;
use super::shared_state::{PointAndChatAction, PointAndChatSharedState, PointPendingApproval};

impl PointPopoverView {
    pub(super) fn render_status_cards(
        &mut self,
        snap: &PointAndChatSharedState,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pal = &snap.palette;
        let text_pri = rgb(pal.text_primary);
        let text_sec = rgb(pal.text_secondary);

        // 1. Honest Screen Recording permission card
        if snap.mode == PointAndChatMode::PermissionRequired || !snap.screen_recording_granted {
            return Some(
                div()
                    .w_full().flex_shrink_0().px(px(12.0)).py(px(10.0))
                    .child(
                        div()
                            .w_full().p(px(10.0)).rounded(px(10.0))
                            .bg(rgba(0xF59E0B1A)).border_1().border_color(rgba(0xF59E0B66))
                            .flex().flex_col().gap(px(7.0))
                            .child(
                                div().text_size(px(12.0)).font_weight(FontWeight::SEMIBOLD).text_color(text_pri)
                                    .child(tr_str(lang, "需要屏幕录制权限", "Screen Recording Permission Needed")),
                            )
                            .child(
                                div().text_size(px(11.0)).line_height(px(16.0)).text_color(text_sec)
                                    .child(tr_str(
                                        lang,
                                        "Fabushi 需要系统“屏幕录制”权限以截取你指向的真实窗口区域，不会发送空白占位图。",
                                        "Fabushi needs Screen Recording access to inspect the screen region you select.",
                                    )),
                            )
                            .child(
                                div().flex().items_center().gap(px(6.0))
                                    .child(
                                        div()
                                            .id("pt-perm-open-screen-btn")
                                            .cursor_pointer().px(px(9.0)).py(px(4.5)).rounded(px(7.0))
                                            .bg(rgb(pal.accent)).hover(|s| s.opacity(0.9))
                                            .text_size(px(11.0)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(0xFFFFFF))
                                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                let _ = this.action_tx.send(PointAndChatAction::OpenPermissionSettings {
                                                    screen_recording: true,
                                                });
                                            }))
                                            .child(tr_str(lang, "打开系统设置", "Open System Settings")),
                                    )
                                    .child(
                                        div()
                                            .id("pt-perm-retry-btn")
                                            .cursor_pointer().px(px(9.0)).py(px(4.5)).rounded(px(7.0))
                                            .bg(pal.row_hover_rgba()).hover(|s| s.bg(pal.row_active_rgba()))
                                            .text_size(px(11.0)).font_weight(FontWeight::MEDIUM).text_color(text_pri)
                                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                let _ = this.action_tx.send(PointAndChatAction::RetryPermissions);
                                            }))
                                            .child(tr_str(lang, "重新检测", "Retry")),
                                    ),
                            ),
                    )
                    .into_any_element(),
            );
        }

        // 2. Honest Error / Vision Provider unavailable card
        if snap.mode == PointAndChatMode::Error {
            let msg = snap.error_message.clone().unwrap_or_else(|| {
                tr_str(
                    lang,
                    "无法完成本次指向提问，请检查模型配置或重试。",
                    "Unable to complete Point and Chat request. Check provider configuration or retry.",
                )
                .to_string()
            });
            return Some(
                div()
                    .w_full().flex_shrink_0().px(px(12.0)).py(px(8.0))
                    .child(
                        div()
                            .w_full().p(px(10.0)).rounded(px(10.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.12))
                            .border_1().border_color(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.45))
                            .flex().flex_col().gap(px(6.0))
                            .child(div().text_size(px(11.5)).line_height(px(16.5)).text_color(text_pri).child(msg))
                            .when(snap.error_needs_provider_settings, |card| {
                                card.child(
                                    div().flex().items_center().gap(px(6.0)).child(
                                        div()
                                            .id("pt-open-provider-settings-btn")
                                            .cursor_pointer().px(px(9.0)).py(px(4.5)).rounded(px(7.0))
                                            .bg(rgb(pal.accent)).hover(|s| s.opacity(0.9))
                                            .text_size(px(11.0)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(0xFFFFFF))
                                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                let _ = this.action_tx.send(PointAndChatAction::OpenProviderSettings);
                                            }))
                                            .child(tr_str(lang, "打开模型设置", "Open Provider Settings")),
                                    ),
                                )
                            }),
                    )
                    .into_any_element(),
            );
        }

        // 3. Compact non-blocking Accessibility tip banner on macOS (never blocks drag-select)
        if cfg!(target_os = "macos") && !snap.accessibility_granted && !self.ax_banner_dismissed {
            return Some(
                div()
                    .w_full().flex_shrink_0().px(px(12.0)).py(px(5.0))
                    .bg(rgba(0x0A84FF14)).border_b_1().border_color(pal.separator_rgba())
                    .flex().items_center().justify_between().gap(px(6.0))
                    .child(
                        div().flex_1().min_w(px(0.0)).truncate().text_size(px(10.5)).text_color(text_sec)
                            .child(tr_str(
                                lang,
                                "开启辅助功能即可一键悬停识别控件（框选已就绪）",
                                "Enable Accessibility for 1-click element hover (drag works now)",
                            )),
                    )
                    .child(
                        div().flex_shrink_0().flex().items_center().gap(px(6.0))
                            .child(
                                div()
                                    .id("pt-ax-settings-link")
                                    .cursor_pointer().text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD).text_color(rgb(pal.accent))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        let _ = this.action_tx.send(PointAndChatAction::OpenPermissionSettings {
                                            screen_recording: false,
                                        });
                                    }))
                                    .child(tr_str(lang, "去开启", "Settings")),
                            )
                            .child(
                                div()
                                    .id("pt-ax-banner-dismiss")
                                    .cursor_pointer().text_size(px(11.0)).text_color(text_sec)
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.ax_banner_dismissed = true;
                                        cx.notify();
                                    }))
                                    .child("×"),
                            ),
                    )
                    .into_any_element(),
            );
        }
        None
    }

    pub(super) fn render_chat_area(
        &mut self,
        snap: &PointAndChatSharedState,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if snap.turns.is_empty() && !snap.is_streaming() && snap.pending_approval.is_none() {
            return None;
        }
        let pal = &snap.palette;
        let text_sec = rgb(pal.text_secondary);
        let border_col = pal.hairline_border_rgba();

        let mut list = div()
            .id("pt-popover-chat-scroll")
            .flex_1().min_h(px(64.0)).max_h(px(336.0))
            .overflow_y_scroll().track_scroll(&self.chat_scroll_handle)
            .px(px(12.0)).py(px(9.0)).flex().flex_col().gap(px(9.0));

        for turn in &snap.turns {
            if turn.is_user {
                list = list.child(
                    div().w_full().flex().justify_end().child(
                        div()
                            .max_w(px(312.0)).px(px(10.0)).py(px(7.0)).rounded(px(11.0))
                            .bg(rgb(pal.accent)).flex().flex_col().gap(px(4.0))
                            .when(!turn.attachment_labels.is_empty(), |bubble| {
                                let mut badges = div().flex().flex_wrap().gap(px(4.0));
                                for lbl in &turn.attachment_labels {
                                    badges = badges.child(
                                        div().px(px(5.5)).py(px(1.0)).rounded(px(4.0))
                                            .bg(rgba(0xFFFFFF29)).text_size(px(9.5))
                                            .font_weight(FontWeight::MEDIUM).text_color(rgb(0xFFFFFF))
                                            .child(lbl.clone()),
                                    );
                                }
                                bubble.child(badges)
                            })
                            .child(div().text_size(px(12.5)).line_height(px(17.5)).text_color(rgb(0xFFFFFF)).child(turn.text.clone())),
                    ),
                );
            } else {
                let copy_key = format!("turn:{}", turn.id);
                let is_copied = self.copied_feedback_key.as_deref() == Some(copy_key.as_str());
                let turn_text_copy = turn.text.clone();
                let copy_key_cb = copy_key.clone();
                let md_body = render_popover_markdown(
                    &turn.text,
                    &turn.id,
                    turn.is_streaming,
                    pal,
                    snap.is_zh,
                    self.copied_feedback_key.as_deref(),
                    |k, code, view: &mut PointPopoverView, cx| view.copy_with_feedback(k, code, cx),
                    cx,
                );

                list = list.child(
                    div()
                        .w_full().p(px(9.0)).rounded(px(10.0))
                        .bg(if pal.mode.is_dark() { rgba(0xFFFFFF08) } else { rgba(0x1C1C1C05) })
                        .border_1().border_color(border_col)
                        .flex().flex_col().gap(px(6.0))
                        .child(md_body)
                        .when(!turn.is_streaming && !turn.text.trim().is_empty(), |card| {
                            card.child(
                                div()
                                    .pt(px(4.0)).border_t_1().border_color(pal.separator_rgba())
                                    .flex().items_center().justify_between().gap(px(8.0))
                                    .child(
                                        div().flex().items_center().gap(px(6.0))
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!("pt-turn-copy-{}", turn.id)))
                                                    .cursor_pointer().px(px(6.5)).py(px(2.0)).rounded(px(5.0))
                                                    .bg(if is_copied {
                                                        TdesktopThemePalette::rgba_with_alpha(pal.success, 0.16)
                                                    } else {
                                                        pal.row_hover_rgba()
                                                    })
                                                    .hover(|s| s.bg(pal.row_active_rgba()))
                                                    .text_size(px(10.0)).font_weight(FontWeight::MEDIUM)
                                                    .text_color(if is_copied { rgb(pal.success) } else { text_sec })
                                                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.copy_with_feedback(copy_key_cb.clone(), turn_text_copy.clone(), cx);
                                                    }))
                                                    .child(if is_copied { tr_str(lang, "已复制 ✓", "Copied ✓") } else { tr_str(lang, "复制", "Copy") }),
                                            )
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!("pt-turn-open-{}", turn.id)))
                                                    .cursor_pointer().px(px(6.5)).py(px(2.0)).rounded(px(5.0))
                                                    .bg(pal.row_hover_rgba()).hover(|s| s.bg(pal.row_active_rgba()))
                                                    .text_size(px(10.0)).font_weight(FontWeight::MEDIUM).text_color(text_sec)
                                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        let _ = this.action_tx.send(PointAndChatAction::OpenInFabushi);
                                                    }))
                                                    .child(tr_str(lang, "在 Fabushi 中打开 ↗", "Open in Fabushi ↗")),
                                            ),
                                    )
                                    .when(!turn.timestamp_label.is_empty(), |bar| {
                                        bar.child(div().text_size(px(9.5)).text_color(text_sec).child(turn.timestamp_label.clone()))
                                    }),
                            )
                        }),
                );
            }
        }

        if snap.is_streaming() {
            let status_text = snap
                .active_progress_label
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| tr_str(lang, "正在分析屏幕区域…", "Analyzing screen region…"));
            list = list.child(
                div()
                    .w_full().px(px(9.0)).py(px(6.0)).rounded(px(8.0))
                    .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.10))
                    .border_1().border_color(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.28))
                    .flex().items_center().justify_between().gap(px(8.0))
                    .child(
                        div().flex_1().min_w(px(0.0)).flex().items_center().gap(px(6.0))
                            .child(div().w(px(7.0)).h(px(7.0)).flex_shrink_0().rounded_full().bg(rgb(pal.accent)))
                            .child(div().truncate().text_size(px(11.0)).font_weight(FontWeight::MEDIUM).text_color(rgb(pal.text_primary)).child(status_text.to_string())),
                    )
                    .child(
                        div()
                            .id("pt-progress-stop-btn")
                            .cursor_pointer().flex_shrink_0().px(px(7.0)).py(px(2.0)).rounded(px(5.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.16))
                            .hover(|s| s.bg(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.28)))
                            .text_size(px(10.0)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(pal.danger))
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                let _ = this.action_tx.send(PointAndChatAction::StopStreaming);
                            }))
                            .child(tr_str(lang, "停止", "Stop")),
                    ),
            );
        }

        if let Some(ref approval) = snap.pending_approval {
            list = list.child(self.render_approval_card(approval, pal, lang, cx));
        }

        Some(list.into_any_element())
    }

    fn render_approval_card(
        &self,
        approval: &PointPendingApproval,
        pal: &TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let approve_id = approval.approval_id.clone();
        let deny_id = approval.approval_id.clone();

        div()
            .id(SharedString::from(format!("pt-approval-card-{}", approval.approval_id)))
            .w_full().p(px(9.5)).rounded(px(10.0))
            .bg(rgba(0xF59E0B1A)).border_1().border_color(rgba(0xF59E0B77))
            .flex().flex_col().gap(px(6.0))
            .child(
                div().w_full().flex().items_center().justify_between().gap(px(6.0))
                    .child(
                        div().truncate().text_size(px(11.5)).font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.text_primary))
                            .child(format!("{} · {}", tr_str(lang, "需要审批", "Approval Required"), approval.tool_name)),
                    )
                    .when(!approval.risk_level.trim().is_empty(), |hdr| {
                        hdr.child(
                            div().flex_shrink_0().px(px(5.5)).py(px(1.5)).rounded(px(4.5))
                                .bg(rgba(0xF59E0B33)).text_size(px(9.5))
                                .font_weight(FontWeight::SEMIBOLD).text_color(rgb(0xF59E0B))
                                .child(approval.risk_level.clone()),
                        )
                    }),
            )
            .child(div().text_size(px(11.0)).line_height(px(16.0)).text_color(rgb(pal.text_secondary)).child(approval.summary.clone()))
            .child(
                div().flex().items_center().gap(px(6.0))
                    .child(
                        div()
                            .id("pt-approval-approve-btn")
                            .cursor_pointer().px(px(10.0)).py(px(4.5)).rounded(px(7.0))
                            .bg(rgb(pal.accent)).hover(|s| s.opacity(0.9))
                            .text_size(px(11.0)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(0xFFFFFF))
                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                let _ = this.action_tx.send(PointAndChatAction::ResolveApproval {
                                    approval_id: approve_id.clone(),
                                    approved: true,
                                });
                            }))
                            .child(tr_str(lang, "仅本次批准", "Approve Once")),
                    )
                    .child(
                        div()
                            .id("pt-approval-deny-btn")
                            .cursor_pointer().px(px(10.0)).py(px(4.5)).rounded(px(7.0))
                            .bg(pal.row_hover_rgba())
                            .hover(|s| s.bg(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.22)))
                            .text_size(px(11.0)).font_weight(FontWeight::MEDIUM).text_color(rgb(pal.text_primary))
                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                let _ = this.action_tx.send(PointAndChatAction::ResolveApproval {
                                    approval_id: deny_id.clone(),
                                    approved: false,
                                });
                            }))
                            .child(tr_str(lang, "拒绝", "Deny")),
                    ),
            )
            .into_any_element()
    }
}
