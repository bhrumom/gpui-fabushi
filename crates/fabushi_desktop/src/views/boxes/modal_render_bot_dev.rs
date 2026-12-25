//! Modal renderers for M5 Part 2 Bot Interactive UX & BotFather Developer Console:
//! - `ChooseChatForInline` (`InlineButtonType::SwitchInline`)
//! - `BotLoginUrlConfirm` (`InlineButtonType::LoginUrl`)
//! - `ChooseRequestedPeer` (`BotKeyboardButtonKind::RequestPeer`)
//! - `BotDeveloperConsole` (All 8 M2 BotFather Management RPCs)

use crate::i18n::tr_str;
use crate::theme::assets::IconName;
use crate::views::boxes::modal_theme::{
    modal_card, modal_error_banner, modal_field, modal_footer_cancel, modal_header,
    modal_toggle_chip, DialogClose, DialogMut,
};
use crate::views::boxes::modal_types::{ActiveTextField, ModalActionOutcome};
use crate::views::modal_boxes_suite::ActiveModalDialog;
use gpui::prelude::FluentBuilder;
use gpui::*;

pub fn render_choose_chat_for_inline<V: 'static>(
    dlg: &ActiveModalDialog,
    bot_username: String,
    query: String,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let ob = pal.openbot_palette();
    let lang = dlg.language_id.as_str();
    let filter = dlg.primary_input.trim().to_ascii_lowercase();
    let targets: Vec<_> = dlg
        .forward_targets
        .iter()
        .filter(|(_, name, _, _)| filter.is_empty() || name.to_ascii_lowercase().contains(&filter))
        .cloned()
        .collect();

    modal_card(420.0, pal)
        .child(modal_header(
            IconName::FolderBots,
            tr_str(lang, "选择发送内联结果的对话", "Choose Chat for Inline Query"),
            pal,
            on_close,
            cx,
        ))
        .child(
            div()
                .text_size(px(12.0))
                .text_color(ob.text_secondary())
                .child(format!("@{} {}", bot_username.trim_start_matches('@'), query)),
        )
        .child(modal_field(
            tr_str(lang, "搜索对话", "Search chats"),
            &dlg.primary_input,
            tr_str(lang, "输入对话名称...", "Filter chats..."),
            ActiveTextField::Primary,
            dlg.active_field == ActiveTextField::Primary,
            pal,
            access,
            cx,
        ))
        .child(
            div()
                .id("inline-chat-picker-list")
                .flex()
                .flex_col()
                .gap(px(4.0))
                .max_h(px(280.0))
                .overflow_y_scroll()
                .children(targets.into_iter().map(|(cid, name, init, color)| {
                    let bot_u = bot_username.clone();
                    let q_val = query.clone();
                    let hover_bg = ob.hover();
                    div()
                        .id(SharedString::from(format!("inline-target-chat-{cid}")))
                        .cursor_pointer()
                        .w_full()
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .hover(move |s| s.bg(hover_bg))
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let d = access(this);
                                d.pending_outcome =
                                    Some(ModalActionOutcome::ChooseChatForInlineSelected {
                                        target_chat_id: cid,
                                        bot_username: bot_u.clone(),
                                        query: q_val.clone(),
                                    });
                                on_close(this);
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .w(px(30.0))
                                .h(px(30.0))
                                .rounded_full()
                                .bg(rgb(color))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(0xFFFFFF))
                                .child(init),
                        )
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_primary())
                                .child(name),
                        )
                })),
        )
        .child(
            div()
                .flex()
                .justify_end()
                .child(modal_footer_cancel(lang, pal, on_close, cx)),
        )
        .into_any_element()
}

pub fn render_bot_login_url_confirm<V: 'static>(
    dlg: &ActiveModalDialog,
    url: String,
    forward_text: Option<String>,
    bot_username: Option<String>,
    request_write_access: bool,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let ob = pal.openbot_palette();
    let lang = dlg.language_id.as_str();
    let domain = url
        .trim()
        .strip_prefix("https://")
        .or_else(|| url.trim().strip_prefix("http://"))
        .and_then(|s| s.split('/').next())
        .unwrap_or(url.as_str())
        .to_string();
    let write_opt = dlg.flag_a;

    let url_go = url.clone();
    let bot_go = bot_username.clone();
    modal_card(440.0, pal)
        .child(modal_header(
            IconName::Lock,
            tr_str(lang, "确认登录外部网站", "Confirm Bot Login URL"),
            pal,
            on_close,
            cx,
        ))
        .child(
            div()
                .text_size(px(13.0))
                .text_color(ob.text_primary())
                .child(format!(
                    "{} {}",
                    tr_str(lang, "将使用当前账号授权登录到：", "Authorize login to domain:"),
                    domain
                )),
        )
        .when_some(forward_text.filter(|s| !s.trim().is_empty()), |col, ft| {
            col.child(
                div()
                    .text_size(px(12.0))
                    .text_color(ob.text_secondary())
                    .child(ft),
            )
        })
        .child(
            div()
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(8.0))
                .bg(ob.bg_control())
                .text_size(px(11.5))
                .text_color(ob.text_muted())
                .child(url),
        )
        .when(request_write_access, |col| {
            let bot_lbl = bot_username
                .as_deref()
                .unwrap_or("Bot")
                .trim_start_matches('@');
            col.child(modal_toggle_chip(
                &format!(
                    "{} @{}",
                    tr_str(lang, "允许该机器人向我发送消息", "Allow bot to send me messages"),
                    bot_lbl
                ),
                write_opt,
                pal,
                move |this| {
                    let d = access(this);
                    d.flag_a = !d.flag_a;
                },
                cx,
            ))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(modal_footer_cancel(lang, pal, on_close, cx))
                .child(
                    div()
                        .id("bot-login-url-confirm-btn")
                        .cursor_pointer()
                        .px(px(14.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.accent))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xFFFFFF))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let d = access(this);
                                let allow_write = request_write_access && d.flag_a;
                                d.pending_outcome = Some(ModalActionOutcome::ConfirmBotLoginUrl {
                                    url: url_go.clone(),
                                    bot_username: bot_go.clone(),
                                    request_write_access: allow_write,
                                });
                                on_close(this);
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "登录并打开", "Log In & Open").to_string()),
                ),
        )
        .into_any_element()
}

pub fn render_choose_requested_peer<V: 'static>(
    dlg: &ActiveModalDialog,
    request_id: i32,
    peer_type: String,
    user_is_bot: Option<bool>,
    _max_quantity: Option<u32>,
    candidates: Vec<(u64, String, bool)>,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let ob = pal.openbot_palette();
    let lang = dlg.language_id.as_str();
    let filter = dlg.primary_input.trim().to_ascii_lowercase();
    let filtered: Vec<_> = candidates
        .into_iter()
        .filter(|(_, name, is_bot)| {
            let bot_ok = user_is_bot.map_or(true, |want| *is_bot == want);
            let name_ok = filter.is_empty() || name.to_ascii_lowercase().contains(&filter);
            bot_ok && name_ok
        })
        .collect();

    modal_card(420.0, pal)
        .child(modal_header(
            IconName::GroupUsers,
            tr_str(lang, "选择共享对象", "Choose Requested Peer"),
            pal,
            on_close,
            cx,
        ))
        .child(
            div()
                .text_size(px(12.0))
                .text_color(ob.text_secondary())
                .child(format!(
                    "{}: {} (#{})",
                    tr_str(lang, "类型", "Type"),
                    if peer_type.is_empty() { "user" } else { peer_type.as_str() },
                    request_id
                )),
        )
        .child(modal_field(
            tr_str(lang, "筛选联系人/群组", "Filter peers"),
            &dlg.primary_input,
            tr_str(lang, "输入名称搜索...", "Type to filter..."),
            ActiveTextField::Primary,
            dlg.active_field == ActiveTextField::Primary,
            pal,
            access,
            cx,
        ))
        .child(
            div()
                .id("requested-peer-list")
                .flex()
                .flex_col()
                .gap(px(4.0))
                .max_h(px(260.0))
                .overflow_y_scroll()
                .children(filtered.into_iter().map(|(pid, name, is_bot)| {
                    let pt = peer_type.clone();
                    let name_out = name.clone();
                    let hover_bg = ob.hover();
                    div()
                        .id(SharedString::from(format!("req-peer-{pid}")))
                        .cursor_pointer()
                        .w_full()
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .hover(move |s| s.bg(hover_bg))
                        .flex()
                        .items_center()
                        .justify_between()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let d = access(this);
                                d.pending_outcome =
                                    Some(ModalActionOutcome::ChooseRequestedPeerSelected {
                                        request_id,
                                        peer_type: pt.clone(),
                                        peer_id: pid,
                                        peer_name: name_out.clone(),
                                    });
                                on_close(this);
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_primary())
                                .child(name),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(ob.text_dim())
                                .child(if is_bot { "BOT" } else { "USER" }),
                        )
                })),
        )
        .child(
            div()
                .flex()
                .justify_end()
                .child(modal_footer_cancel(lang, pal, on_close, cx)),
        )
        .into_any_element()
}

pub fn render_bot_developer_console<V: 'static>(
    dlg: &ActiveModalDialog,
    bot_id: u64,
    bot_username: String,
    bot_display_name: String,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let ob = pal.openbot_palette();
    let lang = dlg.language_id.as_str();
    let tab = dlg.bot_dev_tab;
    let tabs = [
        (0u8, tr_str(lang, "令牌与隐私", "Token & Privacy")),
        (1u8, tr_str(lang, "多语言资料", "Localized Info")),
        (2u8, tr_str(lang, "媒体预览", "Media Previews")),
        (3u8, tr_str(lang, "转让所有权", "Transfer")),
    ];

    let body: AnyElement = match tab {
        0 => render_bot_dev_token_privacy_tab(dlg, bot_id, access, cx),
        1 => render_bot_dev_localized_tab(dlg, bot_id, access, cx),
        2 => render_bot_dev_previews_tab(dlg, bot_id, access, cx),
        _ => render_bot_dev_transfer_tab(dlg, bot_id, access, cx),
    };

    modal_card(520.0, pal)
        .child(modal_header(
            IconName::SettingsGear,
            &format!(
                "{} — {} (@{})",
                tr_str(lang, "机器人开发者控制台", "BotFather Developer Console"),
                bot_display_name,
                bot_username.trim_start_matches('@')
            ),
            pal,
            on_close,
            cx,
        ))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .children(tabs.into_iter().map(|(idx, label)| {
                    let active = tab == idx;
                    div()
                        .id(SharedString::from(format!("bot-dev-tab-{idx}")))
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .bg(if active {
                            ob.bg_control_active()
                        } else {
                            ob.bg_control()
                        })
                        .border_1()
                        .border_color(if active {
                            ob.border_strong_hairline()
                        } else {
                            ob.border_hairline()
                        })
                        .text_size(px(12.0))
                        .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                        .text_color(if active { ob.text_primary() } else { ob.text_secondary() })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let d = access(this);
                                d.bot_dev_tab = idx;
                                d.validation_error = None;
                                if idx == 1 && d.bot_dev_localized_entries.is_empty() {
                                    d.pending_outcome =
                                        Some(ModalActionOutcome::BotDevLoadLocalizedInfo {
                                            bot_id,
                                            language_code: d.bot_dev_lang_code.clone(),
                                        });
                                } else if idx == 2 && d.bot_dev_media_previews.is_empty() {
                                    d.pending_outcome =
                                        Some(ModalActionOutcome::BotDevRefreshMediaPreviews {
                                            bot_id,
                                            language_code: None,
                                        });
                                }
                                cx.notify();
                            }),
                        )
                        .child(label.to_string())
                })),
        )
        .child(modal_error_banner(dlg.validation_error.as_ref(), pal))
        .when_some(dlg.bot_dev_status.clone(), |col, msg| {
            col.child(
                div()
                    .w_full()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(ob.bg_control())
                    .text_size(px(12.0))
                    .text_color(ob.text_primary())
                    .child(msg),
            )
        })
        .child(body)
        .child(
            div()
                .flex()
                .justify_end()
                .child(modal_footer_cancel(lang, pal, on_close, cx)),
        )
        .into_any_element()
}

fn render_bot_dev_token_privacy_tab<V: 'static>(
    dlg: &ActiveModalDialog,
    bot_id: u64,
    access: DialogMut<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let ob = pal.openbot_palette();
    let lang = dlg.language_id.as_str();
    let can_read_all = dlg.bot_dev_can_read_all_group_messages;
    let confirm_rotate = dlg.bot_dev_confirm_rotate;
    let rotated = dlg.bot_dev_rotated_token.clone();

    div()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(modal_toggle_chip(
            tr_str(
                lang,
                "关闭群组隐私模式（允许读取所有群消息）",
                "Disable Group Privacy Mode (can_read_all_group_messages)",
            ),
            can_read_all,
            pal,
            move |this| {
                let d = access(this);
                let next = !d.bot_dev_can_read_all_group_messages;
                d.bot_dev_can_read_all_group_messages = next;
                d.pending_outcome = Some(ModalActionOutcome::BotDevUpdatePrivacyMode {
                    bot_id,
                    can_read_all_group_messages: next,
                });
            },
            cx,
        ))
        .child(
            div()
                .p(px(10.0))
                .rounded(px(10.0))
                .bg(ob.bg_control())
                .border_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(tr_str(lang, "重置 Bot API Token", "Rotate Bot API Token")),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(ob.text_secondary())
                        .child(tr_str(
                            lang,
                            "重置后旧令牌立即失效并断开旧连接，新令牌仅展示一次。",
                            "Revokes the current token immediately and disconnects active bot sockets. New token is shown once.",
                        )),
                )
                .when(!confirm_rotate, |col| {
                    col.child(
                        div()
                            .id("bot-dev-rotate-arm-btn")
                            .cursor_pointer()
                            .px(px(12.0))
                            .py(px(7.0))
                            .rounded(px(8.0))
                            .bg(ob.bg_control_active())
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.danger())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    access(this).bot_dev_confirm_rotate = true;
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "重置令牌...", "Rotate Token...")),
                    )
                })
                .when(confirm_rotate, |col| {
                    col.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("bot-dev-rotate-confirm-btn")
                                    .cursor_pointer()
                                    .px(px(12.0))
                                    .py(px(7.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(pal.danger))
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            let d = access(this);
                                            d.bot_dev_confirm_rotate = false;
                                            d.bot_dev_loading = true;
                                            d.pending_outcome =
                                                Some(ModalActionOutcome::BotDevRotateToken { bot_id });
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "确认立即重置", "Confirm Rotate Now")),
                            )
                            .child(
                                div()
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(7.0))
                                    .text_size(px(12.0))
                                    .text_color(ob.text_secondary())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            access(this).bot_dev_confirm_rotate = false;
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "取消", "Cancel")),
                            ),
                    )
                })
                .when_some(rotated, |col, tok| {
                    let tok_copy = tok.clone();
                    col.child(
                        div()
                            .p(px(8.0))
                            .rounded(px(8.0))
                            .bg(ob.bg_canvas())
                            .border_1()
                            .border_color(ob.border_strong_hairline())
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(ob.text_primary())
                                    .child(tok),
                            )
                            .child(
                                div()
                                    .id("bot-dev-copy-rotated-token")
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(6.0))
                                    .bg(rgb(pal.accent))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            access(this).pending_outcome =
                                                Some(ModalActionOutcome::CopyToClipboard(
                                                    tok_copy.clone(),
                                                ));
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "复制令牌", "Copy Token")),
                            ),
                    )
                }),
        )
        .into_any_element()
}

fn render_bot_dev_localized_tab<V: 'static>(
    dlg: &ActiveModalDialog,
    bot_id: u64,
    access: DialogMut<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let ob = pal.openbot_palette();
    let lang = dlg.language_id.as_str();
    let cur_code = dlg.bot_dev_lang_code.clone();
    let langs = [("", "Default"), ("en", "EN"), ("zh", "ZH"), ("ru", "RU"), ("ja", "JA")];

    div()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .children(langs.into_iter().map(|(code, lbl)| {
                    let selected = cur_code == code;
                    let code_owned = code.to_string();
                    div()
                        .id(SharedString::from(format!("bot-dev-lang-{}", if code.is_empty() { "default" } else { code })))
                        .cursor_pointer()
                        .px(px(9.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .bg(if selected { ob.bg_control_active() } else { ob.bg_control() })
                        .text_size(px(12.0))
                        .text_color(if selected { ob.text_primary() } else { ob.text_secondary() })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let d = access(this);
                                d.bot_dev_lang_code = code_owned.clone();
                                if let Some(entry) = d
                                    .bot_dev_localized_entries
                                    .iter()
                                    .find(|e| e.language_code == code_owned)
                                    .cloned()
                                {
                                    d.primary_input = entry.name.unwrap_or_default();
                                    d.secondary_input = entry.description.unwrap_or_default();
                                    d.tertiary_input = entry.short_description.unwrap_or_default();
                                } else {
                                    d.pending_outcome =
                                        Some(ModalActionOutcome::BotDevLoadLocalizedInfo {
                                            bot_id,
                                            language_code: code_owned.clone(),
                                        });
                                }
                                cx.notify();
                            }),
                        )
                        .child(lbl)
                })),
        )
        .child(modal_field(
            tr_str(lang, "显示名称 (Name)", "Localized Name"),
            &dlg.primary_input,
            tr_str(lang, "机器人名称", "Bot name"),
            ActiveTextField::Primary,
            dlg.active_field == ActiveTextField::Primary,
            pal,
            access,
            cx,
        ))
        .child(modal_field(
            tr_str(lang, "详细说明 (Description)", "Description"),
            &dlg.secondary_input,
            tr_str(lang, "聊天前展示的完整描述", "Full description shown before starting chat"),
            ActiveTextField::Secondary,
            dlg.active_field == ActiveTextField::Secondary,
            pal,
            access,
            cx,
        ))
        .child(modal_field(
            tr_str(lang, "简介 (Short Description)", "Short Description"),
            &dlg.tertiary_input,
            tr_str(lang, "资料页与分享卡片简介", "Short bio for profile & share links"),
            ActiveTextField::Tertiary,
            dlg.active_field == ActiveTextField::Tertiary,
            pal,
            access,
            cx,
        ))
        .child(
            div()
                .flex()
                .justify_end()
                .child(
                    div()
                        .id("bot-dev-save-localized-btn")
                        .cursor_pointer()
                        .px(px(14.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.accent))
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xFFFFFF))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let d = access(this);
                                let opt = |s: &str| {
                                    let t = s.trim();
                                    (!t.is_empty()).then(|| t.to_string())
                                };
                                d.pending_outcome =
                                    Some(ModalActionOutcome::BotDevSaveLocalizedInfo {
                                        bot_id,
                                        language_code: d.bot_dev_lang_code.clone(),
                                        name: opt(&d.primary_input),
                                        description: opt(&d.secondary_input),
                                        short_description: opt(&d.tertiary_input),
                                    });
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "保存多语言资料", "Save Localized Info")),
                ),
        )
        .into_any_element()
}

fn render_bot_dev_previews_tab<V: 'static>(
    dlg: &ActiveModalDialog,
    bot_id: u64,
    access: DialogMut<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let ob = pal.openbot_palette();
    let lang = dlg.language_id.as_str();
    let previews = dlg.bot_dev_media_previews.clone();
    let media_type = dlg.bot_dev_preview_media_type.clone();

    div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .children(["photo", "video"].into_iter().map(|kind| {
                    let active = media_type == kind;
                    let k_str = kind.to_string();
                    div()
                        .id(SharedString::from(format!("bot-dev-preview-kind-{kind}")))
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .bg(if active { ob.bg_control_active() } else { ob.bg_control() })
                        .text_size(px(12.0))
                        .text_color(if active { ob.text_primary() } else { ob.text_secondary() })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                access(this).bot_dev_preview_media_type = k_str.clone();
                                cx.notify();
                            }),
                        )
                        .child(kind)
                })),
        )
        .child(modal_field(
            tr_str(lang, "媒体 file_id 或 URL", "Media file_id"),
            &dlg.primary_input,
            "media_preview_file_id",
            ActiveTextField::Primary,
            dlg.active_field == ActiveTextField::Primary,
            pal,
            access,
            cx,
        ))
        .child(modal_field(
            tr_str(lang, "预览说明（可选）", "Caption (optional)"),
            &dlg.secondary_input,
            tr_str(lang, "展示在机器人简介中的说明文字", "Caption for bot profile preview"),
            ActiveTextField::Secondary,
            dlg.active_field == ActiveTextField::Secondary,
            pal,
            access,
            cx,
        ))
        .child(
            div()
                .flex()
                .justify_end()
                .child(
                    div()
                        .id("bot-dev-add-preview-btn")
                        .cursor_pointer()
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.accent))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xFFFFFF))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let d = access(this);
                                let fid = d.primary_input.trim().to_string();
                                if fid.is_empty() {
                                    d.validation_error = Some("file_id is required".to_string());
                                } else {
                                    let cap = d.secondary_input.trim().to_string();
                                    let lang_opt = (!d.bot_dev_lang_code.trim().is_empty())
                                        .then(|| d.bot_dev_lang_code.clone());
                                    d.pending_outcome =
                                        Some(ModalActionOutcome::BotDevAddMediaPreview {
                                            bot_id,
                                            language_code: lang_opt,
                                            media_type: d.bot_dev_preview_media_type.clone(),
                                            file_id: fid,
                                            caption: (!cap.is_empty()).then_some(cap),
                                        });
                                    d.primary_input.clear();
                                    d.secondary_input.clear();
                                }
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "添加预览", "Add Preview")),
                ),
        )
        .child(
            div()
                .id("bot-dev-previews-list")
                .flex()
                .flex_col()
                .gap(px(4.0))
                .max_h(px(150.0))
                .overflow_y_scroll()
                .children(previews.into_iter().map(|p| {
                    let pid = p.preview_id.clone();
                    let summary = format!(
                        "[{}] {}{}",
                        p.media_type,
                        p.file_id,
                        p.caption
                            .as_deref()
                            .filter(|c| !c.is_empty())
                            .map(|c| format!(" — {c}"))
                            .unwrap_or_default()
                    );
                    div()
                        .id(SharedString::from(format!("bot-dev-preview-{}", p.preview_id)))
                        .w_full()
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .bg(ob.bg_control())
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .min_w(px(0.0))
                                .text_size(px(12.0))
                                .text_color(ob.text_primary())
                                .truncate()
                                .child(summary),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("bot-dev-del-preview-{}", p.preview_id)))
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(5.0))
                                .text_size(px(11.5))
                                .text_color(ob.danger())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        access(this).pending_outcome =
                                            Some(ModalActionOutcome::BotDevDeleteMediaPreview {
                                                bot_id,
                                                preview_id: pid.clone(),
                                            });
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "删除", "Delete")),
                        )
                })),
        )
        .into_any_element()
}

fn render_bot_dev_transfer_tab<V: 'static>(
    dlg: &ActiveModalDialog,
    bot_id: u64,
    access: DialogMut<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let ob = pal.openbot_palette();
    let lang = dlg.language_id.as_str();
    let selected = dlg.selected_transfer_user_id;
    let candidates = dlg.bot_dev_transfer_candidates.clone();

    div()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .text_size(px(12.0))
                .text_color(ob.text_secondary())
                .child(tr_str(
                    lang,
                    "将机器人所有权转让给其他人类用户（不可转让给机器人账号）。",
                    "Transfer ownership of this bot to another human user (bot accounts cannot own bots).",
                )),
        )
        .child(
            div()
                .id("bot-dev-transfer-candidates")
                .flex()
                .flex_col()
                .gap(px(4.0))
                .max_h(px(130.0))
                .overflow_y_scroll()
                .children(candidates.into_iter().map(|(uid, name)| {
                    let is_sel = selected == Some(uid);
                    div()
                        .id(SharedString::from(format!("bot-dev-owner-{uid}")))
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .bg(if is_sel { ob.bg_control_active() } else { ob.bg_control() })
                        .border_1()
                        .border_color(if is_sel {
                            ob.border_strong_hairline()
                        } else {
                            ob.border_hairline()
                        })
                        .text_size(px(12.5))
                        .text_color(ob.text_primary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let d = access(this);
                                d.selected_transfer_user_id = Some(uid);
                                d.primary_input = uid.to_string();
                                cx.notify();
                            }),
                        )
                        .child(format!("{name} (#{uid})"))
                })),
        )
        .child(modal_field(
            tr_str(lang, "目标用户 ID", "Target User ID"),
            &dlg.primary_input,
            "12345",
            ActiveTextField::Primary,
            dlg.active_field == ActiveTextField::Primary,
            pal,
            access,
            cx,
        ))
        .child(modal_field(
            tr_str(lang, "2FA 密码（若已启用）", "2FA Password (if enabled)"),
            &dlg.secondary_input,
            tr_str(lang, "可选", "Optional"),
            ActiveTextField::Secondary,
            dlg.active_field == ActiveTextField::Secondary,
            pal,
            access,
            cx,
        ))
        .child(
            div()
                .flex()
                .justify_end()
                .child(
                    div()
                        .id("bot-dev-transfer-submit-btn")
                        .cursor_pointer()
                        .px(px(14.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.danger))
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xFFFFFF))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let d = access(this);
                                let uid = d
                                    .primary_input
                                    .trim()
                                    .parse::<u64>()
                                    .ok()
                                    .or(d.selected_transfer_user_id)
                                    .filter(|&id| id > 0);
                                if let Some(new_owner_user_id) = uid {
                                    let pw = d.secondary_input.trim().to_string();
                                    d.pending_outcome =
                                        Some(ModalActionOutcome::BotDevTransferOwnership {
                                            bot_id,
                                            new_owner_user_id,
                                            password: (!pw.is_empty()).then_some(pw),
                                        });
                                } else {
                                    d.validation_error = Some(
                                        "Please select or enter a valid target user ID".to_string(),
                                    );
                                }
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "确认转让所有权", "Confirm Ownership Transfer")),
                ),
        )
        .into_any_element()
}
