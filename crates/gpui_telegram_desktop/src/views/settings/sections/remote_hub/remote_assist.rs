//! Fabushi Remote Assist 2-column Share / Connect view with live countdown, eye toggle, and disabled warning.

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::remote_control_contracts::{AssistCodeMode, RemoteControlMode};

use super::format_assist_expiry_countdown;
use crate::i18n::tr_str;
use crate::theme::assets::{IconName, tg_icon};
use crate::theme::palette::TdesktopThemePalette;
use crate::views::computer_workbench::render_ime_text_preview;
use crate::views::settings::sections::settings_computers::{
    AssistInputField, SettingsComputersEvent, SettingsComputersSections, format_assist_id_display,
};

impl SettingsComputersSections {
    /// Renders the balanced 2-column Remote Assist tab:
    /// Left: Share This Device (disabled warning banner + 1-click Enable, live expiry countdown, copy invite, custom code)
    /// Right: Assist Partner (smart paste, show/hide code eye toggle, mode selector, E2EE connect)
    pub(crate) fn render_remote_assist_tab(
        &self,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cfg = self.assist_config.as_ref();
        let assist_id_fmt =
            format_assist_id_display(cfg.map(|c| c.assist_id.as_str()).unwrap_or(""));
        let allow_assist = cfg.map_or(true, |c| c.allow_assist);
        let current_code = cfg
            .and_then(|c| c.current_code.as_deref())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("------")
            .to_string();
        let code_mode_label = match cfg.map(|c| c.code_mode) {
            Some(AssistCodeMode::Custom) => tr_str(lang, "自定义固定验证码", "Custom Fixed Code"),
            _ => tr_str(lang, "临时安全验证码", "Temporary Access Code"),
        };
        let now_ms = chrono::Utc::now().timestamp_millis();
        let expiry_countdown = cfg
            .filter(|c| c.code_mode == AssistCodeMode::Temporary)
            .and_then(|c| c.expires_at_ms)
            .map(|exp| format_assist_expiry_countdown(exp, now_ms, lang));

        let (custom_text, custom_pre) = self
            .input_assist_custom_code
            .as_ref()
            .map(|c| {
                c.read(cx)
                    .text_and_preedit(self.assist_custom_code_draft.clone())
            })
            .unwrap_or_else(|| (self.assist_custom_code_draft.clone(), None));
        let (target_id_text, target_id_pre) = self
            .input_assist_target_id
            .as_ref()
            .map(|c| {
                c.read(cx)
                    .text_and_preedit(self.assist_target_id_draft.clone())
            })
            .unwrap_or_else(|| (self.assist_target_id_draft.clone(), None));
        let (target_code_text, target_code_pre) = self
            .input_assist_target_code
            .as_ref()
            .map(|c| {
                c.read(cx)
                    .text_and_preedit(self.assist_target_code_draft.clone())
            })
            .unwrap_or_else(|| (self.assist_target_code_draft.clone(), None));

        let show_code = self.assist_show_partner_code;
        let selected_mode = self.assist_connect_mode;

        div()
            .w_full()
            .flex()
            .flex_row()
            .items_start()
            .gap(px(16.0))
            .child(
                // Left Card: Share This Device
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .rounded(px(14.0))
                    .bg(rgb(pal.card_bg))
                    .border_1()
                    .border_color(pal.separator_rgba())
                    .p(px(18.0))
                    .flex()
                    .flex_col()
                    .gap(px(14.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(14.5))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(pal.text_primary))
                                            .child(tr_str(
                                                lang,
                                                "允许他人协助我",
                                                "Share This Device",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(rgb(pal.text_secondary))
                                            .child(tr_str(
                                                lang,
                                                "将设备识别码与验证码发送给对方即可接受协助",
                                                "Share your 9-digit ID & code for instant assist",
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .id("sc-assist-allow-toggle")
                                    .cursor_pointer()
                                    .flex_shrink_0()
                                    .px(px(11.0))
                                    .py(px(5.0))
                                    .rounded_full()
                                    .bg(rgb(if allow_assist {
                                        pal.success
                                    } else {
                                        pal.input_bg
                                    }))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(if allow_assist {
                                        0xFFFFFF
                                    } else {
                                        pal.text_primary
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            let next = !allow_assist;
                                            if let Some(c) = this.assist_config.as_mut() {
                                                c.allow_assist = next;
                                            }
                                            this.pending_event = Some(
                                                SettingsComputersEvent::SetAssistAllow(next),
                                            );
                                            cx.notify();
                                        }),
                                    )
                                    .child(if allow_assist {
                                        tr_str(lang, "已允许", "Allowed")
                                    } else {
                                        tr_str(lang, "已关闭", "Disabled")
                                    }),
                            ),
                    )
                    .when(!allow_assist, |card| {
                        card.child(
                            div()
                                .id("sc-assist-disabled-warning")
                                .px(px(12.0))
                                .py(px(10.0))
                                .rounded(px(10.0))
                                .bg(TdesktopThemePalette::rgba_with_alpha(0xF59E0B, 0.14))
                                .border_1()
                                .border_color(TdesktopThemePalette::rgba_with_alpha(0xF59E0B, 0.35))
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .text_size(px(11.5))
                                        .text_color(rgb(pal.text_primary))
                                        .child(tr_str(
                                            lang,
                                            "当前已禁止远程协助：对方无法连接本机，请先开启。",
                                            "Remote Assist is paused — enable it before sharing your code.",
                                        )),
                                )
                                .child(
                                    div()
                                        .id("sc-assist-enable-now-btn")
                                        .cursor_pointer()
                                        .flex_shrink_0()
                                        .px(px(10.0))
                                        .py(px(5.0))
                                        .rounded(px(7.0))
                                        .bg(rgb(pal.accent))
                                        .hover(|s| s.bg(rgb(pal.accent_hover)))
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(0xFFFFFF))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                if let Some(c) = this.assist_config.as_mut() {
                                                    c.allow_assist = true;
                                                }
                                                this.pending_event = Some(
                                                    SettingsComputersEvent::SetAssistAllow(true),
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "立即开启", "Enable Now")),
                                ),
                        )
                    })
                    .child(
                        div()
                            .when(!allow_assist, |el| el.opacity(0.55))
                            .p(px(16.0))
                            .rounded(px(12.0))
                            .bg(rgb(pal.window_bg))
                            .border_1()
                            .border_color(pal.separator_rgba())
                            .flex()
                            .flex_col()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.0))
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(rgb(pal.text_secondary))
                                            .child(tr_str(
                                                lang,
                                                "本机 9 位设备识别码",
                                                "My 9-Digit Device ID",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(26.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(pal.accent))
                                            .child(assist_id_fmt),
                                    ),
                            )
                            .child(div().w_full().h(px(1.0)).bg(pal.separator_rgba()))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap(px(3.0))
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(7.0))
                                                    .child(
                                                        div()
                                                            .text_size(px(11.0))
                                                            .text_color(rgb(pal.text_secondary))
                                                            .child(code_mode_label),
                                                    )
                                                    .when_some(expiry_countdown, |row, cd| {
                                                        row.child(
                                                            div()
                                                                .px(px(6.5))
                                                                .py(px(1.5))
                                                                .rounded_full()
                                                                .bg(TdesktopThemePalette::rgba_with_alpha(
                                                                    pal.accent,
                                                                    0.14,
                                                                ))
                                                                .text_size(px(10.0))
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(rgb(pal.accent))
                                                                .child(cd),
                                                        )
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(20.0))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(rgb(pal.text_primary))
                                                    .child(current_code),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("sc-assist-reset-code-btn")
                                            .cursor_pointer()
                                            .flex_shrink_0()
                                            .px(px(10.0))
                                            .py(px(6.0))
                                            .rounded(px(8.0))
                                            .bg(rgb(pal.input_bg))
                                            .border_1()
                                            .border_color(rgb(pal.border_fg))
                                            .hover(|s| s.bg(rgb(pal.hover_bg)))
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(pal.text_primary))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    this.pending_event = Some(
                                                        SettingsComputersEvent::ResetAssistTempCode,
                                                    );
                                                    cx.notify();
                                                }),
                                            )
                                            .child(tr_str(lang, "刷新临时码", "Refresh")),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("sc-assist-copy-invite-btn")
                            .cursor_pointer()
                            .when(!allow_assist, |el| el.opacity(0.65))
                            .w_full()
                            .h(px(36.0))
                            .rounded(px(9.0))
                            .bg(rgb(pal.accent))
                            .hover(|s| s.bg(rgb(pal.accent_hover)))
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_center()
                            .gap(px(6.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    let invite = this.formatted_assist_invite_text();
                                    this.status_message = Some(format!(
                                        "{} {invite}",
                                        tr_str(
                                            &this.language_id,
                                            "已复制协助邀请：",
                                            "Copied invite:",
                                        )
                                    ));
                                    this.pending_event = Some(
                                        SettingsComputersEvent::CopyAssistInvite {
                                            invite_text: invite,
                                        },
                                    );
                                    cx.notify();
                                }),
                            )
                            .child(tg_icon(IconName::Copy, 13.5, 0xFFFFFF))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .child(tr_str(lang, "复制识别码与验证码", "Copy Assist Invite")),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("sc-assist-custom-code-input")
                                    .cursor_text()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .min_h(px(34.0))
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(pal.input_bg))
                                    .border_1()
                                    .border_color(rgb(
                                        if self.assist_focus == AssistInputField::CustomCode {
                                            pal.accent
                                        } else {
                                            pal.border_fg
                                        },
                                    ))
                                    .flex()
                                    .items_center()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.ensure_form_inputs(cx);
                                            this.assist_focus = AssistInputField::CustomCode;
                                            cx.notify();
                                        }),
                                    )
                                    .child(render_ime_text_preview(
                                        &custom_text,
                                        custom_pre.as_deref(),
                                        tr_str(
                                            lang,
                                            "自定义固定验证码（8-16位字母数字）",
                                            "Custom fixed code (8-16 alphanumeric)",
                                        ),
                                        self.assist_focus == AssistInputField::CustomCode,
                                        false,
                                        pal.text_primary,
                                        pal,
                                    )),
                            )
                            .child(
                                div()
                                    .id("sc-assist-save-custom-btn")
                                    .cursor_pointer()
                                    .flex_shrink_0()
                                    .px(px(11.0))
                                    .py(px(7.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(pal.input_bg))
                                    .border_1()
                                    .border_color(rgb(pal.border_fg))
                                    .hover(|s| s.bg(rgb(pal.hover_bg)))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.submit_assist_custom_code();
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "保存", "Save")),
                            ),
                    ),
            )
            .child(
                // Right Card: Assist Partner
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .rounded(px(14.0))
                    .bg(rgb(pal.card_bg))
                    .border_1()
                    .border_color(pal.separator_rgba())
                    .p(px(18.0))
                    .flex()
                    .flex_col()
                    .gap(px(14.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .text_size(px(14.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .child(tr_str(
                                        lang,
                                        "远程协助他人",
                                        "Assist Another Computer",
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(tr_str(
                                        lang,
                                        "支持直接粘贴完整邀请文本，自动拆分 9 位识别码与验证码",
                                        "Paste full invite text to auto-fill both 9-digit ID & code",
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.text_secondary))
                                    .child(tr_str(lang, "对方 9 位设备识别码", "Partner 9-Digit ID")),
                            )
                            .child(
                                div()
                                    .id("sc-assist-target-id-input")
                                    .cursor_text()
                                    .w_full()
                                    .min_h(px(40.0))
                                    .px(px(12.0))
                                    .py(px(8.0))
                                    .rounded(px(9.0))
                                    .bg(rgb(pal.input_bg))
                                    .border_1()
                                    .border_color(rgb(
                                        if self.assist_focus == AssistInputField::TargetAssistId {
                                            pal.accent
                                        } else {
                                            pal.border_fg
                                        },
                                    ))
                                    .flex()
                                    .items_center()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.ensure_form_inputs(cx);
                                            this.assist_focus = AssistInputField::TargetAssistId;
                                            cx.notify();
                                        }),
                                    )
                                    .child(render_ime_text_preview(
                                        &target_id_text,
                                        target_id_pre.as_deref(),
                                        tr_str(lang, "例如 482 910 375", "e.g. 482 910 375"),
                                        self.assist_focus == AssistInputField::TargetAssistId,
                                        false,
                                        pal.text_primary,
                                        pal,
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.text_secondary))
                                    .child(tr_str(lang, "安全验证码", "Access Code")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id("sc-assist-target-code-input")
                                            .cursor_text()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .min_h(px(40.0))
                                            .px(px(12.0))
                                            .py(px(8.0))
                                            .rounded(px(9.0))
                                            .bg(rgb(pal.input_bg))
                                            .border_1()
                                            .border_color(rgb(
                                                if self.assist_focus
                                                    == AssistInputField::TargetAccessCode
                                                {
                                                    pal.accent
                                                } else {
                                                    pal.border_fg
                                                },
                                            ))
                                            .flex()
                                            .items_center()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    this.ensure_form_inputs(cx);
                                                    this.assist_focus =
                                                        AssistInputField::TargetAccessCode;
                                                    cx.notify();
                                                }),
                                            )
                                            .child(render_ime_text_preview(
                                                &target_code_text,
                                                target_code_pre.as_deref(),
                                                tr_str(
                                                    lang,
                                                    "输入对方提供的验证码",
                                                    "Enter access code",
                                                ),
                                                self.assist_focus
                                                    == AssistInputField::TargetAccessCode,
                                                !show_code,
                                                pal.text_primary,
                                                pal,
                                            )),
                                    )
                                    .child(
                                        div()
                                            .id("sc-assist-code-eye-toggle")
                                            .cursor_pointer()
                                            .flex_shrink_0()
                                            .h(px(40.0))
                                            .px(px(11.0))
                                            .rounded(px(9.0))
                                            .bg(rgb(pal.input_bg))
                                            .border_1()
                                            .border_color(rgb(pal.border_fg))
                                            .hover(|s| s.bg(rgb(pal.hover_bg)))
                                            .flex()
                                            .items_center()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(pal.text_secondary))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    this.assist_show_partner_code =
                                                        !this.assist_show_partner_code;
                                                    cx.notify();
                                                }),
                                            )
                                            .child(if show_code {
                                                tr_str(lang, "隐藏", "Hide")
                                            } else {
                                                tr_str(lang, "显示", "Show")
                                            }),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .children(
                                [
                                    (
                                        RemoteControlMode::Desktop,
                                        "sc-assist-mode-desktop",
                                        tr_str(lang, "桌面控制", "Desktop"),
                                    ),
                                    (
                                        RemoteControlMode::Terminal,
                                        "sc-assist-mode-terminal",
                                        tr_str(lang, "仅远程终端", "Terminal Only"),
                                    ),
                                ]
                                .into_iter()
                                .map(|(mode, id, label)| {
                                    let active = selected_mode == mode;
                                    div()
                                        .id(id)
                                        .cursor_pointer()
                                        .px(px(10.0))
                                        .py(px(5.0))
                                        .rounded(px(7.0))
                                        .bg(if active {
                                            TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.16)
                                        } else {
                                            rgb(pal.input_bg).into()
                                        })
                                        .border_1()
                                        .border_color(rgb(if active {
                                            pal.accent
                                        } else {
                                            pal.border_fg
                                        }))
                                        .text_size(px(11.5))
                                        .font_weight(if active {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(rgb(if active {
                                            pal.accent
                                        } else {
                                            pal.text_secondary
                                        }))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.assist_connect_mode = mode;
                                                cx.notify();
                                            }),
                                        )
                                        .child(label)
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id("sc-assist-connect-btn")
                            .cursor_pointer()
                            .mt(px(4.0))
                            .w_full()
                            .h(px(40.0))
                            .rounded(px(9.0))
                            .bg(rgb(pal.accent))
                            .hover(|s| s.bg(rgb(pal.accent_hover)))
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_center()
                            .gap(px(6.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.submit_assist_connect();
                                    cx.notify();
                                }),
                            )
                            .child(tg_icon(IconName::Play, 12.0, 0xFFFFFF))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .child(tr_str(lang, "发起加密远程协助", "Connect Now")),
                            ),
                    )
                    .child(
                        div()
                            .pt(px(2.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(tg_icon(IconName::Lock, 12.0, pal.success))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(tr_str(
                                        lang,
                                        "端到端加密传输（X25519 + ChaCha20-Poly1305）· 需对方确认授权",
                                        "End-to-end encrypted (X25519 + ChaCha20-Poly1305) · Host consent required",
                                    )),
                            ),
                    ),
            )
            .into_any_element()
    }

}
