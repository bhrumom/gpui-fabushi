use crate::i18n::tr_str;
use crate::theme::assets::{IconName, tg_icon};
use crate::views::boxes::create_poll_box::{
    K_MAX_OPTIONS_COUNT, K_OPTION_LIMIT, K_QUESTION_LIMIT,
};
use crate::views::boxes::modal_theme::{
    modal_card, modal_error_banner, modal_field, modal_footer_cancel, modal_header,
    modal_toggle_chip, DialogClose, DialogMut,
};
use crate::views::boxes::modal_types::{ActiveTextField, ModalActionOutcome};
use crate::views::modal_boxes_suite::ActiveModalDialog;
use crate::views::stage::cards::{PollOption, PollType};
use gpui::prelude::FluentBuilder;
use gpui::*;

pub fn render_create_poll<V: 'static>(
    dlg: &ActiveModalDialog,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    let quiz = dlg.poll_quiz_mode;
    let opts = dlg.poll_options.clone();
    let correct = dlg.poll_correct_idx;

    modal_card(440.0, pal)
        .child(modal_header(
            IconName::Poll,
            tr_str(lang, "创建投票 / 测验", "Create Poll"),
            pal,
            on_close,
            cx,
        ))
        .child(modal_field(
            &format!(
                "{} ({}/{})",
                tr_str(lang, "问题", "Question"),
                dlg.primary_input.chars().count(),
                K_QUESTION_LIMIT
            ),
            &dlg.primary_input,
            tr_str(lang, "输入投票问题...", "Ask a question..."),
            ActiveTextField::Primary,
            dlg.active_field == ActiveTextField::Primary,
            pal,
            access,
            cx,
        ))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .children(opts.iter().enumerate().map(|(idx, opt_txt)| {
                    let foc = dlg.active_field == ActiveTextField::OptionIndex(idx);
                    let is_corr = correct == idx;
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .when(quiz, |el| {
                            el.child(
                                div()
                                    .cursor_pointer()
                                    .w(px(22.0))
                                    .h(px(22.0))
                                    .rounded_full()
                                    .bg(rgb(if is_corr { pal.success } else { pal.input_bg }))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _e, _w, cx| {
                                            access(this).poll_correct_idx = idx;
                                            cx.notify();
                                        }),
                                    )
                                    .child(tg_icon(IconName::SelectCheck, 12.0, pal.active_button_fg)),
                            )
                        })
                        .child(
                            div()
                                .cursor_pointer()
                                .flex_1()
                                .px(px(8.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .bg(rgb(pal.input_bg))
                                .border_1()
                                .border_color(rgb(if foc { pal.accent } else { pal.border_fg }))
                                .text_size(px(13.0))
                                .text_color(rgb(if opt_txt.is_empty() {
                                    pal.text_secondary
                                } else {
                                    pal.text_primary
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _e, _w, cx| {
                                        access(this).active_field = ActiveTextField::OptionIndex(idx);
                                        cx.notify();
                                    }),
                                )
                                .child(if opt_txt.is_empty() {
                                    format!("{} {}", tr_str(lang, "选项", "Option"), idx + 1)
                                } else {
                                    opt_txt.clone()
                                }),
                        )
                        .when(opts.len() > 2, |el| {
                            el.child(
                                div()
                                    .cursor_pointer()
                                    .p(px(4.0))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _e, _w, cx| {
                                            let d = access(this);
                                            if d.poll_options.len() > 2 && idx < d.poll_options.len() {
                                                d.poll_options.remove(idx);
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .child(tg_icon(IconName::DeleteTrash, 14.0, pal.danger)),
                            )
                        })
                })),
        )
        .when(opts.len() < K_MAX_OPTIONS_COUNT, |el| {
            el.child(
                div()
                    .cursor_pointer()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(pal.text_link))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _e, _w, cx| {
                            let d = access(this);
                            if d.poll_options.len() < K_MAX_OPTIONS_COUNT {
                                d.poll_options.push(String::new());
                            }
                            cx.notify();
                        }),
                    )
                    .child(tr_str(lang, "+ 添加选项", "+ Add an option").to_string()),
            )
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.0))
                .child(modal_toggle_chip(
                    tr_str(lang, "匿名投票", "Anonymous"),
                    dlg.poll_anonymous,
                    pal,
                    move |this| {
                        let d = access(this);
                        d.poll_anonymous = !d.poll_anonymous;
                    },
                    cx,
                ))
                .child(modal_toggle_chip(
                    tr_str(lang, "多选", "Multiple Answers"),
                    dlg.poll_multiple,
                    pal,
                    move |this| {
                        let d = access(this);
                        d.poll_multiple = !d.poll_multiple;
                        if d.poll_multiple {
                            d.poll_quiz_mode = false;
                        }
                    },
                    cx,
                ))
                .child(modal_toggle_chip(
                    tr_str(lang, "测验模式", "Quiz Mode"),
                    dlg.poll_quiz_mode,
                    pal,
                    move |this| {
                        let d = access(this);
                        d.poll_quiz_mode = !d.poll_quiz_mode;
                        if d.poll_quiz_mode {
                            d.poll_multiple = false;
                        }
                    },
                    cx,
                ))
                .child(modal_toggle_chip(
                    tr_str(lang, "截止前隐藏结果", "Hide Results"),
                    dlg.poll_hide_results_until_close,
                    pal,
                    move |this| {
                        let d = access(this);
                        d.poll_hide_results_until_close = !d.poll_hide_results_until_close;
                    },
                    cx,
                ))
                .child(modal_toggle_chip(
                    tr_str(lang, "禁止改票", "No Revote"),
                    dlg.poll_revoting_disabled,
                    pal,
                    move |this| {
                        let d = access(this);
                        d.poll_revoting_disabled = !d.poll_revoting_disabled;
                    },
                    cx,
                ))
                .child(modal_toggle_chip(
                    tr_str(lang, "随机选项", "Shuffle"),
                    dlg.poll_shuffle_options,
                    pal,
                    move |this| {
                        let d = access(this);
                        d.poll_shuffle_options = !d.poll_shuffle_options;
                    },
                    cx,
                )),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(rgb(pal.text_secondary))
                        .child(tr_str(lang, "自动截止:", "Auto-close:")),
                )
                .children([
                    (None, tr_str(lang, "无", "Off")),
                    (Some(300u32), "5m"),
                    (Some(3600u32), "1h"),
                    (Some(86400u32), "24h"),
                ].into_iter().map(|(secs, lbl)| {
                    let active = dlg.poll_close_period_secs == secs;
                    div()
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .bg(rgb(if active { pal.accent } else { pal.input_bg }))
                        .text_size(px(11.0))
                        .text_color(rgb(if active { pal.active_button_fg } else { pal.text_primary }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                access(this).poll_close_period_secs = secs;
                                cx.notify();
                            }),
                        )
                        .child(lbl)
                })),
        )
        .when(quiz, |el| {
            el.child(modal_field(
                tr_str(lang, "测验解析（可选）", "Quiz Explanation (optional)"),
                &dlg.secondary_input,
                tr_str(lang, "回答后展示的解析说明...", "Shown after user answers..."),
                ActiveTextField::Secondary,
                dlg.active_field == ActiveTextField::Secondary,
                pal,
                access,
                cx,
            ))
        })
        .child(modal_error_banner(dlg.validation_error.as_ref(), pal))
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(modal_footer_cancel(lang, pal, on_close, cx))
                .child(
                    div()
                        .cursor_pointer()
                        .px(px(16.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.accent))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.active_button_fg))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _e, _w, cx| {
                                let d = access(this);
                                let q = d.primary_input.trim().to_string();
                                let valid_opts: Vec<String> = d
                                    .poll_options
                                    .iter()
                                    .map(|o| o.trim().chars().take(K_OPTION_LIMIT).collect::<String>())
                                    .filter(|o| !o.is_empty())
                                    .collect();
                                if q.is_empty() || q.chars().count() > K_QUESTION_LIMIT || valid_opts.len() < 2 {
                                    d.validation_error = Some(
                                        tr_str(
                                            &d.language_id,
                                            "请输入投票问题并至少填写 2 个选项",
                                            "Enter a question and at least 2 options",
                                        )
                                        .into(),
                                    );
                                    cx.notify();
                                    return;
                                }
                                let poll_type = if d.poll_quiz_mode {
                                    PollType::Quiz
                                } else if d.poll_anonymous {
                                    PollType::Anonymous
                                } else {
                                    PollType::Regular
                                };
                                let correct_idx = d.poll_correct_idx.min(valid_opts.len().saturating_sub(1));
                                let options = valid_opts
                                    .into_iter()
                                    .enumerate()
                                    .map(|(i, text)| PollOption {
                                        id: (i + 1) as u32,
                                        text,
                                        votes: 0,
                                        percentage: 0.0,
                                        is_selected: false,
                                        is_correct: d.poll_quiz_mode && i == correct_idx,
                                    })
                                    .collect();
                                let solution = (!d.secondary_input.trim().is_empty())
                                    .then(|| d.secondary_input.trim().to_string());
                                d.pending_outcome = Some(ModalActionOutcome::CreatePollExtendedSubmitted {
                                    question: q,
                                    poll_type,
                                    options,
                                    allows_multiple_answers: d.poll_multiple && !d.poll_quiz_mode,
                                    is_anonymous: d.poll_anonymous,
                                    correct_option_id: d.poll_quiz_mode.then_some(correct_idx as u8),
                                    solution,
                                    close_period: d.poll_close_period_secs,
                                    hide_results_until_close: d.poll_hide_results_until_close,
                                    revoting_disabled: d.poll_revoting_disabled,
                                    shuffle_options: d.poll_shuffle_options,
                                });
                                on_close(this);
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "创建", "Create").to_string()),
                ),
        )
        .into_any_element()
}

pub fn render_forward_box<V: 'static>(
    dlg: &ActiveModalDialog,
    message_ids: Vec<u64>,
    preview_snippet: String,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    let query = dlg.primary_input.to_lowercase();
    let targets: Vec<_> = dlg
        .forward_targets
        .iter()
        .filter(|(_, name, _, _)| query.is_empty() || name.to_lowercase().contains(&query))
        .cloned()
        .collect();

    modal_card(420.0, pal)
        .child(modal_header(
            IconName::Forward,
            &format!("{} ({})", tr_str(lang, "转发消息", "Forward"), message_ids.len()),
            pal,
            on_close,
            cx,
        ))
        .child(
            div()
                .p(px(8.0))
                .rounded(px(8.0))
                .bg(rgb(pal.input_bg))
                .text_size(px(12.0))
                .text_color(rgb(pal.text_secondary))
                .child(preview_snippet),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.0))
                .child(modal_toggle_chip(
                    tr_str(lang, "显示发送者名称", "Show Sender Name"),
                    dlg.flag_a,
                    pal,
                    move |this| {
                        let d = access(this);
                        d.flag_a = !d.flag_a;
                    },
                    cx,
                ))
                .child(modal_toggle_chip(
                    tr_str(lang, "隐藏说明文字", "Hide Captions"),
                    dlg.flag_b,
                    pal,
                    move |this| {
                        let d = access(this);
                        d.flag_b = !d.flag_b;
                    },
                    cx,
                ))
                .child(modal_toggle_chip(
                    tr_str(lang, "静音发送", "Silent"),
                    dlg.forward_silent,
                    pal,
                    move |this| {
                        let d = access(this);
                        d.forward_silent = !d.forward_silent;
                    },
                    cx,
                )),
        )
        .child(modal_field(
            tr_str(lang, "附加留言（可选）", "Comment (optional)"),
            &dlg.secondary_input,
            tr_str(lang, "输入转发附言...", "Add an optional comment..."),
            ActiveTextField::Secondary,
            dlg.active_field == ActiveTextField::Secondary,
            pal,
            access,
            cx,
        ))
        .child(modal_field(
            tr_str(lang, "筛选会话", "Filter Chats"),
            &dlg.primary_input,
            tr_str(lang, "搜索目标会话...", "Search target chats..."),
            ActiveTextField::Primary,
            dlg.active_field == ActiveTextField::Primary,
            pal,
            access,
            cx,
        ))
        .map(|el| {
            if targets.is_empty() {
                el.child(
                    div()
                        .p(px(14.0))
                        .text_size(px(12.5))
                        .text_color(rgb(pal.text_secondary))
                        .child(tr_str(lang, "暂无可转发的目标会话。", "No available target chats.")),
                )
            } else {
                el.children(targets.into_iter().map(|(cid, name, init, col)| {
                    let mids = message_ids.clone();
                    div()
                        .cursor_pointer()
                        .h(px(44.0))
                        .px(px(10.0))
                        .rounded(px(8.0))
                        .hover(move |s| s.bg(rgb(pal.dialogs_hover_bg)))
                        .flex()
                        .items_center()
                        .justify_between()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _e, _w, cx| {
                                let d = access(this);
                                d.pending_outcome = Some(ModalActionOutcome::ForwardMessagesExtended {
                                    target_chat_id: cid,
                                    message_ids: mids.clone(),
                                    show_sender: d.flag_a,
                                    drop_media_captions: d.flag_b,
                                    silent: d.forward_silent,
                                    extra_caption: d.secondary_input.clone(),
                                });
                                on_close(this);
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .w(px(32.0))
                                        .h(px(32.0))
                                        .rounded_full()
                                        .bg(rgb(col))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(pal.active_button_fg))
                                        .child(init),
                                )
                                .child(div().text_size(px(13.0)).text_color(rgb(pal.text_primary)).child(name)),
                        )
                        .child(tg_icon(IconName::SendPlane, 15.0, pal.accent))
                }))
            }
        })
        .into_any_element()
}

pub fn render_schedule_message<V: 'static>(
    dlg: &ActiveModalDialog,
    editing_scheduled_id: Option<i64>,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    let presets: [(i64, bool, &str); 4] = [
        (60, false, tr_str(lang, "1 小时后", "In 1 hour")),
        (1440, false, tr_str(lang, "明天此时", "Tomorrow")),
        (10080, false, tr_str(lang, "下周此时", "Next week")),
        (0, true, tr_str(lang, "对方上线时", "When Online")),
    ];
    let repeats: [(Option<u32>, &str); 4] = [
        (None, tr_str(lang, "不重复", "Once")),
        (Some(86_400), tr_str(lang, "每日", "Daily")),
        (Some(604_800), tr_str(lang, "每周", "Weekly")),
        (Some(2_592_000), tr_str(lang, "每月", "Monthly")),
    ];

    modal_card(440.0, pal)
        .child(modal_header(
            IconName::ClockSending,
            if editing_scheduled_id.is_some() {
                tr_str(lang, "编辑定时消息", "Edit Scheduled Message")
            } else {
                tr_str(lang, "定时发送消息", "Schedule Message")
            },
            pal,
            on_close,
            cx,
        ))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.0))
                .children(presets.into_iter().map(|(mins, online, lbl)| {
                    let active = (online && dlg.schedule_when_online)
                        || (!online && !dlg.schedule_when_online && dlg.schedule_preset_mins == mins);
                    div()
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(8.0))
                        .bg(rgb(if active { pal.accent } else { pal.input_bg }))
                        .text_size(px(12.0))
                        .text_color(rgb(if active { pal.active_button_fg } else { pal.text_primary }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let d = access(this);
                                d.schedule_when_online = online;
                                if !online {
                                    d.schedule_preset_mins = mins;
                                    d.primary_input = mins.to_string();
                                }
                                cx.notify();
                            }),
                        )
                        .child(lbl)
                })),
        )
        .when(!dlg.schedule_when_online, |el| {
            el.child(modal_field(
                tr_str(lang, "自定义延迟（分钟）", "Custom delay (minutes from now)"),
                &dlg.primary_input,
                "60",
                ActiveTextField::Primary,
                dlg.active_field == ActiveTextField::Primary,
                pal,
                access,
                cx,
            ))
        })
        .child(modal_field(
            tr_str(lang, "消息内容", "Message text"),
            &dlg.secondary_input,
            tr_str(lang, "输入定时发送的消息...", "Message to send..."),
            ActiveTextField::Secondary,
            dlg.active_field == ActiveTextField::Secondary,
            pal,
            access,
            cx,
        ))
        .child(
            div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(6.0))
                .children(repeats.into_iter().map(|(rep, lbl)| {
                    let active = dlg.schedule_repeat_secs == rep;
                    div()
                        .cursor_pointer()
                        .px(px(9.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .bg(rgb(if active { pal.accent } else { pal.input_bg }))
                        .text_size(px(11.5))
                        .text_color(rgb(if active { pal.active_button_fg } else { pal.text_primary }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                access(this).schedule_repeat_secs = rep;
                                cx.notify();
                            }),
                        )
                        .child(lbl)
                }))
                .child(modal_toggle_chip(
                    tr_str(lang, "静音发送", "Silent"),
                    dlg.flag_b,
                    pal,
                    move |this| {
                        let d = access(this);
                        d.flag_b = !d.flag_b;
                    },
                    cx,
                )),
        )
        .child(modal_error_banner(dlg.validation_error.as_ref(), pal))
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(modal_footer_cancel(lang, pal, on_close, cx))
                .child(
                    div()
                        .cursor_pointer()
                        .px(px(16.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.accent))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.active_button_fg))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let d = access(this);
                                let body = d.secondary_input.trim().to_string();
                                if body.is_empty() {
                                    d.validation_error = Some(
                                        tr_str(&d.language_id, "消息内容不能为空", "Message cannot be empty").into(),
                                    );
                                    cx.notify();
                                    return;
                                }
                                let mins = d
                                    .primary_input
                                    .trim()
                                    .parse::<i64>()
                                    .unwrap_or(d.schedule_preset_mins)
                                    .max(1);
                                let scheduled_at_ms = if d.schedule_when_online {
                                    chrono::Utc::now().timestamp_millis() + 60_000
                                } else {
                                    chrono::Utc::now().timestamp_millis() + mins * 60_000
                                };
                                d.pending_outcome = Some(ModalActionOutcome::ScheduleMessageSubmitted {
                                    text: body,
                                    scheduled_at_ms,
                                    send_when_online: d.schedule_when_online,
                                    repeat_period_seconds: d.schedule_repeat_secs,
                                    silent: d.flag_b,
                                    editing_scheduled_id,
                                });
                                on_close(this);
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "确认定时", "Schedule").to_string()),
                ),
        )
        .into_any_element()
}

pub fn render_send_location<V: 'static>(
    dlg: &ActiveModalDialog,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    let modes: [(u8, &str); 3] = [
        (0, tr_str(lang, "静态位置", "Static Pin")),
        (1, tr_str(lang, "实时位置", "Live Location")),
        (2, tr_str(lang, "地点卡片", "Venue")),
    ];

    modal_card(420.0, pal)
        .child(modal_header(
            IconName::LocationPin,
            tr_str(lang, "发送位置", "Send Location"),
            pal,
            on_close,
            cx,
        ))
        .child(
            div()
                .flex()
                .gap(px(6.0))
                .children(modes.into_iter().map(|(m, lbl)| {
                    let active = dlg.location_mode == m;
                    div()
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(8.0))
                        .bg(rgb(if active { pal.accent } else { pal.input_bg }))
                        .text_size(px(12.0))
                        .text_color(rgb(if active { pal.active_button_fg } else { pal.text_primary }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                access(this).location_mode = m;
                                cx.notify();
                            }),
                        )
                        .child(lbl)
                })),
        )
        .child(modal_field(
            tr_str(lang, "纬度 (Latitude)", "Latitude"),
            &dlg.primary_input,
            "37.7749",
            ActiveTextField::Primary,
            dlg.active_field == ActiveTextField::Primary,
            pal,
            access,
            cx,
        ))
        .child(modal_field(
            tr_str(lang, "经度 (Longitude)", "Longitude"),
            &dlg.secondary_input,
            "-122.4194",
            ActiveTextField::Secondary,
            dlg.active_field == ActiveTextField::Secondary,
            pal,
            access,
            cx,
        ))
        .when(dlg.location_mode == 1, |el| {
            el.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(div().text_size(px(11.5)).text_color(rgb(pal.text_secondary)).child(tr_str(lang, "共享时长:", "Duration:")))
                    .children([(900u32, "15m"), (3600u32, "1h"), (28800u32, "8h")].into_iter().map(|(secs, lbl)| {
                        let active = dlg.location_live_period_secs == secs;
                        div()
                            .cursor_pointer()
                            .px(px(9.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .bg(rgb(if active { pal.accent } else { pal.input_bg }))
                            .text_size(px(11.5))
                            .text_color(rgb(if active { pal.active_button_fg } else { pal.text_primary }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    access(this).location_live_period_secs = secs;
                                    cx.notify();
                                }),
                            )
                            .child(lbl)
                    })),
            )
        })
        .when(dlg.location_mode == 2, |el| {
            el.child(modal_field(
                tr_str(lang, "地点名称 | 地址", "Venue Title | Address"),
                &dlg.tertiary_input,
                "Coffee House | 123 Main St",
                ActiveTextField::Tertiary,
                dlg.active_field == ActiveTextField::Tertiary,
                pal,
                access,
                cx,
            ))
        })
        .child(modal_error_banner(dlg.validation_error.as_ref(), pal))
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(modal_footer_cancel(lang, pal, on_close, cx))
                .child(
                    div()
                        .cursor_pointer()
                        .px(px(16.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.accent))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.active_button_fg))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let d = access(this);
                                let Ok(lat) = d.primary_input.trim().parse::<f64>() else {
                                    d.validation_error = Some("Invalid latitude (-90..90)".into());
                                    cx.notify();
                                    return;
                                };
                                let Ok(lon) = d.secondary_input.trim().parse::<f64>() else {
                                    d.validation_error = Some("Invalid longitude (-180..180)".into());
                                    cx.notify();
                                    return;
                                };
                                if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
                                    d.validation_error = Some("Coordinates out of range".into());
                                    cx.notify();
                                    return;
                                }
                                let (live_period_seconds, venue_title, venue_address) = match d.location_mode {
                                    1 => (Some(d.location_live_period_secs), None, None),
                                    2 => {
                                        let raw = d.tertiary_input.trim();
                                        let (t, a) = raw
                                            .split_once('|')
                                            .map(|(l, r)| (l.trim().to_string(), r.trim().to_string()))
                                            .unwrap_or_else(|| (
                                                if raw.is_empty() { "Pinned Venue".to_string() } else { raw.to_string() },
                                                String::new(),
                                            ));
                                        (None, Some(t), Some(a))
                                    }
                                    _ => (None, None, None),
                                };
                                d.pending_outcome = Some(ModalActionOutcome::SendLocationSubmitted {
                                    latitude: lat,
                                    longitude: lon,
                                    live_period_seconds,
                                    venue_title,
                                    venue_address,
                                });
                                on_close(this);
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "发送", "Send").to_string()),
                ),
        )
        .into_any_element()
}

pub fn render_share_contact<V: 'static>(
    dlg: &ActiveModalDialog,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    let quick_contacts: Vec<_> = dlg.contacts_list.iter().take(4).cloned().collect();

    modal_card(420.0, pal)
        .child(modal_header(
            IconName::ContactsUsers,
            tr_str(lang, "分享联系人名片", "Share Contact"),
            pal,
            on_close,
            cx,
        ))
        .child(modal_field(
            tr_str(lang, "手机号", "Phone Number"),
            &dlg.primary_input,
            "+1 555 0100",
            ActiveTextField::Primary,
            dlg.active_field == ActiveTextField::Primary,
            pal,
            access,
            cx,
        ))
        .child(modal_field(
            tr_str(lang, "名字", "First Name"),
            &dlg.secondary_input,
            "Alice",
            ActiveTextField::Secondary,
            dlg.active_field == ActiveTextField::Secondary,
            pal,
            access,
            cx,
        ))
        .child(modal_field(
            tr_str(lang, "姓氏（可选）", "Last Name (optional)"),
            &dlg.tertiary_input,
            "Smith",
            ActiveTextField::Tertiary,
            dlg.active_field == ActiveTextField::Tertiary,
            pal,
            access,
            cx,
        ))
        .when(!quick_contacts.is_empty(), |el| {
            el.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.0))
                    .children(quick_contacts.into_iter().map(|(name, sub, _init, _col, _onl)| {
                        let n_clone = name.clone();
                        let s_clone = sub.clone();
                        div()
                            .cursor_pointer()
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .bg(rgb(pal.input_bg))
                            .text_size(px(11.5))
                            .text_color(rgb(pal.text_primary))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    let d = access(this);
                                    let mut parts = n_clone.splitn(2, ' ');
                                    d.secondary_input = parts.next().unwrap_or("").to_string();
                                    d.tertiary_input = parts.next().unwrap_or("").to_string();
                                    if s_clone.starts_with('+') || s_clone.chars().any(|c| c.is_ascii_digit()) {
                                        d.primary_input = s_clone.clone();
                                    }
                                    cx.notify();
                                }),
                            )
                            .child(name)
                    })),
            )
        })
        .child(modal_error_banner(dlg.validation_error.as_ref(), pal))
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(modal_footer_cancel(lang, pal, on_close, cx))
                .child(
                    div()
                        .cursor_pointer()
                        .px(px(16.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.accent))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.active_button_fg))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let d = access(this);
                                let phone = d.primary_input.trim().to_string();
                                let first = d.secondary_input.trim().to_string();
                                if phone.is_empty() || first.is_empty() {
                                    d.validation_error = Some(
                                        tr_str(&d.language_id, "请填写手机号和名字", "Enter phone number and first name").into(),
                                    );
                                    cx.notify();
                                    return;
                                }
                                let last = (!d.tertiary_input.trim().is_empty())
                                    .then(|| d.tertiary_input.trim().to_string());
                                d.pending_outcome = Some(ModalActionOutcome::ShareContactSubmitted {
                                    phone_number: phone,
                                    first_name: first,
                                    last_name: last,
                                    user_id: None,
                                });
                                on_close(this);
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "分享", "Share").to_string()),
                ),
        )
        .into_any_element()
}

pub fn render_create_todo<V: 'static>(
    dlg: &ActiveModalDialog,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    let items = dlg.poll_options.clone();

    modal_card(440.0, pal)
        .child(modal_header(
            IconName::SelectCheck,
            tr_str(lang, "创建任务清单", "Create Checklist"),
            pal,
            on_close,
            cx,
        ))
        .child(modal_field(
            tr_str(lang, "清单标题", "Checklist Title"),
            &dlg.primary_input,
            tr_str(lang, "输入任务清单标题...", "Release checklist..."),
            ActiveTextField::Primary,
            dlg.active_field == ActiveTextField::Primary,
            pal,
            access,
            cx,
        ))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .children(items.iter().enumerate().map(|(idx, txt)| {
                    let foc = dlg.active_field == ActiveTextField::OptionIndex(idx);
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .cursor_pointer()
                                .flex_1()
                                .px(px(8.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .bg(rgb(pal.input_bg))
                                .border_1()
                                .border_color(rgb(if foc { pal.accent } else { pal.border_fg }))
                                .text_size(px(13.0))
                                .text_color(rgb(if txt.is_empty() { pal.text_secondary } else { pal.text_primary }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        access(this).active_field = ActiveTextField::OptionIndex(idx);
                                        cx.notify();
                                    }),
                                )
                                .child(if txt.is_empty() {
                                    format!("{} {}", tr_str(lang, "任务项", "Item"), idx + 1)
                                } else {
                                    txt.clone()
                                }),
                        )
                        .when(items.len() > 1, |el| {
                            el.child(
                                div()
                                    .cursor_pointer()
                                    .p(px(4.0))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            let d = access(this);
                                            if d.poll_options.len() > 1 && idx < d.poll_options.len() {
                                                d.poll_options.remove(idx);
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .child(tg_icon(IconName::DeleteTrash, 14.0, pal.danger)),
                            )
                        })
                })),
        )
        .when(items.len() < 12, |el| {
            el.child(
                div()
                    .cursor_pointer()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(pal.text_link))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            access(this).poll_options.push(String::new());
                            cx.notify();
                        }),
                    )
                    .child(tr_str(lang, "+ 添加任务项", "+ Add item").to_string()),
            )
        })
        .child(modal_error_banner(dlg.validation_error.as_ref(), pal))
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(modal_footer_cancel(lang, pal, on_close, cx))
                .child(
                    div()
                        .cursor_pointer()
                        .px(px(16.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.accent))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.active_button_fg))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let d = access(this);
                                let title = d.primary_input.trim().to_string();
                                let clean_items: Vec<String> = d
                                    .poll_options
                                    .iter()
                                    .map(|s| s.trim().to_string())
                                    .filter(|s| !s.is_empty())
                                    .collect();
                                if title.is_empty() || clean_items.is_empty() {
                                    d.validation_error = Some(
                                        tr_str(&d.language_id, "请输入标题和至少 1 个任务项", "Enter a title and at least 1 item").into(),
                                    );
                                    cx.notify();
                                    return;
                                }
                                d.pending_outcome = Some(ModalActionOutcome::CreateTodoSubmitted {
                                    title,
                                    items: clean_items,
                                });
                                on_close(this);
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "发送清单", "Create").to_string()),
                ),
        )
        .into_any_element()
}

pub fn render_append_todo_item<V: 'static>(
    dlg: &ActiveModalDialog,
    msg_id: u64,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    modal_card(400.0, pal)
        .child(modal_header(
            IconName::SelectCheck,
            tr_str(lang, "添加任务项", "Add Checklist Item"),
            pal,
            on_close,
            cx,
        ))
        .child(modal_field(
            tr_str(lang, "任务内容", "Item Title"),
            &dlg.primary_input,
            tr_str(lang, "输入新任务项...", "New task item..."),
            ActiveTextField::Primary,
            dlg.active_field == ActiveTextField::Primary,
            pal,
            access,
            cx,
        ))
        .child(modal_field(
            tr_str(lang, "负责人（可选）", "Assignee (optional)"),
            &dlg.secondary_input,
            "@alice",
            ActiveTextField::Secondary,
            dlg.active_field == ActiveTextField::Secondary,
            pal,
            access,
            cx,
        ))
        .child(modal_error_banner(dlg.validation_error.as_ref(), pal))
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(modal_footer_cancel(lang, pal, on_close, cx))
                .child(
                    div()
                        .cursor_pointer()
                        .px(px(16.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.accent))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.active_button_fg))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let d = access(this);
                                let title = d.primary_input.trim().to_string();
                                if title.is_empty() {
                                    d.validation_error = Some(
                                        tr_str(&d.language_id, "任务内容不能为空", "Item title cannot be empty").into(),
                                    );
                                    cx.notify();
                                    return;
                                }
                                let assignee = (!d.secondary_input.trim().is_empty())
                                    .then(|| d.secondary_input.trim().to_string());
                                d.pending_outcome = Some(ModalActionOutcome::AppendTodoItemSubmitted {
                                    msg_id,
                                    title,
                                    assignee,
                                });
                                on_close(this);
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "添加", "Add").to_string()),
                ),
        )
        .into_any_element()
}

pub fn render_poll_voters<V: 'static>(
    dlg: &ActiveModalDialog,
    question: String,
    voters: Vec<(String, String)>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    modal_card(420.0, pal)
        .child(modal_header(
            IconName::Poll,
            tr_str(lang, "投票详情", "Poll Voters"),
            pal,
            on_close,
            cx,
        ))
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.text_primary))
                .child(question),
        )
        .child(
            div()
                .id("modal-poll-voters-scroll")
                .max_h(px(260.0))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .when(voters.is_empty(), |el| {
                    el.child(
                        div()
                            .py(px(12.0))
                            .text_size(px(12.5))
                            .text_color(rgb(pal.text_secondary))
                            .child(tr_str(lang, "暂无公开投票记录", "No public votes yet.")),
                    )
                })
                .children(voters.into_iter().map(|(opt_lbl, voter_name)| {
                    div()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.input_bg))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(div().text_size(px(13.0)).text_color(rgb(pal.text_primary)).child(voter_name))
                        .child(div().text_size(px(11.5)).text_color(rgb(pal.accent)).child(opt_lbl))
                })),
        )
        .child(div().flex().justify_end().child(modal_footer_cancel(lang, pal, on_close, cx)))
        .into_any_element()
}

pub fn render_reaction_voters<V: 'static>(
    dlg: &ActiveModalDialog,
    filter_emoji: Option<String>,
    entries: Vec<(String, String)>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    let visible: Vec<_> = entries
        .into_iter()
        .filter(|(em, _)| filter_emoji.as_deref().map_or(true, |f| f == em))
        .collect();
    modal_card(400.0, pal)
        .child(modal_header(
            IconName::ContactsUsers,
            tr_str(lang, "回应成员列表", "Who Reacted"),
            pal,
            on_close,
            cx,
        ))
        .child(
            div()
                .id("modal-reaction-voters-scroll")
                .max_h(px(260.0))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .when(visible.is_empty(), |el| {
                    el.child(
                        div()
                            .py(px(12.0))
                            .text_size(px(12.5))
                            .text_color(rgb(pal.text_secondary))
                            .child(tr_str(lang, "暂无回应详情", "No reaction voters recorded.")),
                    )
                })
                .children(visible.into_iter().map(|(emoji, user_lbl)| {
                    div()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.input_bg))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(div().text_size(px(13.0)).text_color(rgb(pal.text_primary)).child(user_lbl))
                        .child(div().text_size(px(16.0)).child(emoji))
                })),
        )
        .child(div().flex().justify_end().child(modal_footer_cancel(lang, pal, on_close, cx)))
        .into_any_element()
}

pub fn render_add_saved_tag<V: 'static>(
    dlg: &ActiveModalDialog,
    msg_id: u64,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    let presets = ["⭐", "🔖", "📌", "💼", "💡", "❤️", "🔥", "✅"];
    modal_card(400.0, pal)
        .child(modal_header(
            IconName::Bookmark,
            tr_str(lang, "为收藏消息添加标签", "Add Saved Tag"),
            pal,
            on_close,
            cx,
        ))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.0))
                .children(presets.into_iter().map(|em| {
                    let active = dlg.selected_tag_emoji == em;
                    let em_s = em.to_string();
                    div()
                        .cursor_pointer()
                        .w(px(36.0))
                        .h(px(36.0))
                        .rounded(px(8.0))
                        .bg(rgb(if active { pal.accent } else { pal.input_bg }))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(18.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                access(this).selected_tag_emoji = em_s.clone();
                                cx.notify();
                            }),
                        )
                        .child(em)
                })),
        )
        .child(modal_field(
            tr_str(lang, "标签名称（可选）", "Tag Label (optional)"),
            &dlg.primary_input,
            tr_str(lang, "例如：工作 / 稍后阅读", "e.g. Work / Read later"),
            ActiveTextField::Primary,
            dlg.active_field == ActiveTextField::Primary,
            pal,
            access,
            cx,
        ))
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(modal_footer_cancel(lang, pal, on_close, cx))
                .child(
                    div()
                        .cursor_pointer()
                        .px(px(16.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.accent))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.active_button_fg))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let d = access(this);
                                let title = (!d.primary_input.trim().is_empty())
                                    .then(|| d.primary_input.trim().to_string());
                                d.pending_outcome = Some(ModalActionOutcome::AddSavedTagSubmitted {
                                    msg_id,
                                    emoji: d.selected_tag_emoji.clone(),
                                    title,
                                });
                                on_close(this);
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "保存标签", "Save Tag").to_string()),
                ),
        )
        .into_any_element()
}

pub fn render_create_sticker_set<V: 'static>(
    dlg: &ActiveModalDialog,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    modal_card(420.0, pal)
        .child(modal_header(
            IconName::Sticker,
            tr_str(lang, "创建贴纸包", "Create Sticker Pack"),
            pal,
            on_close,
            cx,
        ))
        .child(modal_field(
            tr_str(lang, "短名称 (slug)", "Short Name (slug)"),
            &dlg.primary_input,
            "my_cool_pack",
            ActiveTextField::Primary,
            dlg.active_field == ActiveTextField::Primary,
            pal,
            access,
            cx,
        ))
        .child(modal_field(
            tr_str(lang, "贴纸包标题", "Pack Title"),
            &dlg.secondary_input,
            "My Cool Stickers",
            ActiveTextField::Secondary,
            dlg.active_field == ActiveTextField::Secondary,
            pal,
            access,
            cx,
        ))
        .child(modal_field(
            tr_str(lang, "默认表情 | 文件路径/file_id", "Emoji | Local file path or file_id"),
            &dlg.tertiary_input,
            "✨ | /path/to/sticker.webp",
            ActiveTextField::Tertiary,
            dlg.active_field == ActiveTextField::Tertiary,
            pal,
            access,
            cx,
        ))
        .child(modal_error_banner(dlg.validation_error.as_ref(), pal))
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(modal_footer_cancel(lang, pal, on_close, cx))
                .child(
                    div()
                        .cursor_pointer()
                        .px(px(16.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.accent))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.active_button_fg))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let d = access(this);
                                let short_name = d.primary_input.trim().to_string();
                                let title = d.secondary_input.trim().to_string();
                                if short_name.is_empty() || title.is_empty() {
                                    d.validation_error = Some(
                                        tr_str(&d.language_id, "请填写短名称和标题", "Enter short name and title").into(),
                                    );
                                    cx.notify();
                                    return;
                                }
                                let (emoji, path_or_id) = d
                                    .tertiary_input
                                    .split_once('|')
                                    .map(|(l, r)| (l.trim().to_string(), r.trim().to_string()))
                                    .unwrap_or_else(|| (d.tertiary_input.trim().to_string(), String::new()));
                                d.pending_outcome = Some(ModalActionOutcome::CreateStickerSetSubmitted {
                                    short_name,
                                    title,
                                    emoji: if emoji.is_empty() { "✨".to_string() } else { emoji },
                                    file_id_or_path: path_or_id,
                                });
                                on_close(this);
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "创建", "Create").to_string()),
                ),
        )
        .into_any_element()
}

pub fn render_upload_gif<V: 'static>(
    dlg: &ActiveModalDialog,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    modal_card(420.0, pal)
        .child(modal_header(
            IconName::Gif,
            tr_str(lang, "上传 GIF 动图", "Upload GIF"),
            pal,
            on_close,
            cx,
        ))
        .child(modal_field(
            tr_str(lang, "标题", "Title"),
            &dlg.primary_input,
            "Funny Reaction",
            ActiveTextField::Primary,
            dlg.active_field == ActiveTextField::Primary,
            pal,
            access,
            cx,
        ))
        .child(modal_field(
            tr_str(lang, "搜索标签（逗号分隔）", "Tags (comma-separated)"),
            &dlg.secondary_input,
            "funny, reaction",
            ActiveTextField::Secondary,
            dlg.active_field == ActiveTextField::Secondary,
            pal,
            access,
            cx,
        ))
        .child(modal_field(
            tr_str(lang, "GIF 文件路径或 URL / file_id", "GIF file path or URL / file_id"),
            &dlg.tertiary_input,
            "/path/to/anim.gif",
            ActiveTextField::Tertiary,
            dlg.active_field == ActiveTextField::Tertiary,
            pal,
            access,
            cx,
        ))
        .child(modal_error_banner(dlg.validation_error.as_ref(), pal))
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(modal_footer_cancel(lang, pal, on_close, cx))
                .child(
                    div()
                        .cursor_pointer()
                        .px(px(16.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.accent))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.active_button_fg))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let d = access(this);
                                let title = d.primary_input.trim().to_string();
                                let file_ref = d.tertiary_input.trim().to_string();
                                if title.is_empty() || file_ref.is_empty() {
                                    d.validation_error = Some(
                                        tr_str(&d.language_id, "请填写标题和 GIF 文件路径/ID", "Enter title and GIF file path or ID").into(),
                                    );
                                    cx.notify();
                                    return;
                                }
                                let tags: Vec<String> = d
                                    .secondary_input
                                    .split(',')
                                    .map(|s| s.trim().to_string())
                                    .filter(|s| !s.is_empty())
                                    .collect();
                                d.pending_outcome = Some(ModalActionOutcome::UploadGifSubmitted {
                                    title,
                                    tags,
                                    file_id_or_path: file_ref,
                                });
                                on_close(this);
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "上传", "Upload").to_string()),
                ),
        )
        .into_any_element()
}
