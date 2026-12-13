//! Themed 1:1 GPUI Renderers for Poll/Quiz (with explanation), Location, Call, Story, Invoice & BotKeyboard.

use gpui::*;
use gpui::prelude::FluentBuilder;

use crate::i18n::tr_key_or;
use crate::theme::{tg_icon, IconName, TdesktopThemePalette};
use super::cards::bot_assist_card::BotAssistCardAction;
use super::cards::models::{
    CallDirection, CallType, InlineButtonType, InlineKeyboardButton, InvoiceStatus, PollOption,
    PollType,
};

use super::rich_meta::MessageRichMeta;

#[derive(Debug, Clone)]
pub enum InteractiveCardAction {
    VotePoll(u64, u32),
    SubmitMultiPollVote(u64),
    RetractPollVote(u64),
    ClosePoll(u64),
    ViewPollVoters(u64),
    ToggleTodoItem {
        msg_id: u64,
        item_id: String,
        completed: bool,
    },
    PromptAppendTodoItem(u64),
    AppendTodoItem {
        msg_id: u64,
        title: String,
    },
    OpenHtmlWidget(u64, String),
    CallBack(u64, bool),
    OpenStory(u64, String),
    PayInvoice(u64, String, u64),
    BotButton(u64, InlineButtonType),
    GenerativeButton(u64, String, String),
    BotAssist(BotAssistCardAction),
    OpenLinkContextMenu(u64, String, Point<Pixels>),
}

#[allow(clippy::too_many_arguments)]
pub fn render_poll_card<V: 'static>(
    msg_id: u64,
    question: &str,
    poll_type: PollType,
    options: &[PollOption],
    total_votes: u32,
    is_closed: bool,
    selected_option_id: Option<u32>,
    meta: Option<&MessageRichMeta>,
    is_outgoing: bool,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, InteractiveCardAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let quiz_explanation = meta.and_then(|m| m.quiz_explanation.as_deref());
    let allows_multiple = meta.is_some_and(|m| m.poll_allows_multiple);
    let is_anonymous = meta.map_or(matches!(poll_type, PollType::Anonymous), |m| m.poll_is_anonymous);
    let hide_results = meta.is_some_and(|m| m.poll_hide_results_until_close);
    let revoting_disabled = meta.is_some_and(|m| m.poll_revoting_disabled);
    let pending_selected: &[u32] = meta.map(|m| m.poll_selected_ids.as_slice()).unwrap_or(&[]);
    let has_voted = selected_option_id.is_some() || options.iter().any(|o| o.is_selected);
    let show_results = is_closed || (has_voted && !hide_results);
    let is_quiz = matches!(poll_type, PollType::Quiz);
    let is_zh = lang_id.starts_with("zh");
    let type_label = match poll_type {
        PollType::Regular => {
            if allows_multiple {
                if is_zh { "多选投票" } else { "Multiple Choice" }
            } else {
                tr_key_or(lang_id, "lng_polls_poll", "Poll")
            }
        }
        PollType::Quiz => tr_key_or(lang_id, "lng_polls_quiz", "Quiz"),
        PollType::Anonymous => tr_key_or(lang_id, "lng_polls_anonymous", "Anonymous Poll"),
    };

    let close_badge = meta.and_then(|m| m.poll_close_date).filter(|&ts| ts > 0).map(|ts| {
        let now = chrono::Utc::now().timestamp();
        let rem = ts.saturating_sub(now);
        if rem <= 0 {
            if is_zh { "已截止".to_string() } else { "Closing".to_string() }
        } else if rem >= 3600 {
            format!("⏱ {}h", rem / 3600)
        } else {
            format!("⏱ {}m", (rem / 60).max(1))
        }
    });

    let mut card = div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .min_w(px(250.0))
        .max_w(px(360.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(palette.text_primary))
                        .child(question.to_string()),
                )
                .child(tg_icon(IconName::Poll, 15.0, palette.accent)),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(palette.text_secondary))
                        .child(if is_closed {
                            format!("{} · Closed", type_label)
                        } else if hide_results && !is_closed {
                            format!("{} · Results hidden", type_label)
                        } else {
                            type_label.to_string()
                        }),
                )
                .when_some(close_badge, |el, cb| {
                    el.child(
                        div()
                            .text_size(px(10.5))
                            .text_color(rgb(palette.accent))
                            .child(cb),
                    )
                }),
        );

    for opt in options {
        let oid = opt.id;
        let act = on_action.clone();
        let chosen = opt.is_selected
            || selected_option_id == Some(oid)
            || (allows_multiple && !has_voted && pending_selected.contains(&oid));
        let fill_color = if show_results && is_quiz {
            if opt.is_correct {
                palette.success
            } else if chosen {
                palette.danger
            } else {
                palette.accent
            }
        } else {
            palette.accent
        };
        let fill_pct = if show_results { opt.percentage.clamp(0.0, 100.0) } else { 0.0 };

        card = card.child(
            div()
                .id(SharedString::from(format!("poll-{}-{}", msg_id, oid)))
                .relative()
                .w_full()
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(8.0))
                .overflow_hidden()
                .bg(TdesktopThemePalette::rgba_with_alpha(palette.border_fg, 0.25))
                .border_1()
                .border_color(if chosen {
                    rgb(fill_color)
                } else {
                    TdesktopThemePalette::rgba_with_alpha(palette.border_fg, 0.5)
                })
                .when(!is_closed, |el| {
                    el.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
                        act(this, InteractiveCardAction::VotePoll(msg_id, oid), cx);
                    }))
                })
                .when(show_results && fill_pct > 0.0, |el| {
                    el.child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left_0()
                            .w(relative(fill_pct / 100.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(fill_color, 0.20)),
                    )
                })
                .child(
                    div()
                        .relative()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .w(px(16.0))
                                        .h(px(16.0))
                                        .when(allows_multiple, |d| d.rounded(px(4.0)))
                                        .when(!allows_multiple, |d| d.rounded_full())
                                        .border_1()
                                        .border_color(rgb(if chosen { fill_color } else { palette.text_secondary }))
                                        .when(chosen || (show_results && is_quiz && opt.is_correct), |c| {
                                            c.bg(rgb(fill_color))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .child(tg_icon(IconName::SelectCheck, 10.0, 0xFFFFFF))
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(rgb(palette.text_primary))
                                        .child(opt.text.clone()),
                                ),
                        )
                        .when(show_results, |el| {
                            el.child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(if chosen { fill_color } else { palette.text_secondary }))
                                    .child(format!("{:.0}%", opt.percentage)),
                            )
                        }),
                ),
        );
    }

    if allows_multiple && !has_voted && !is_closed && !pending_selected.is_empty() {
        let act_submit = on_action.clone();
        card = card.child(
            div()
                .id(SharedString::from(format!("poll-submit-{msg_id}")))
                .w_full()
                .py(px(6.0))
                .rounded(px(8.0))
                .bg(rgb(palette.accent))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0xFFFFFF))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    act_submit(this, InteractiveCardAction::SubmitMultiPollVote(msg_id), cx);
                }))
                .child(if is_zh { "提交投票" } else { "Vote" }),
        );
    }

    let can_retract = has_voted && !is_closed && !is_quiz && !revoting_disabled;
    let can_view_voters = !is_anonymous && total_votes > 0;
    let can_close = is_outgoing && !is_closed;

    let mut footer_actions = div().flex().items_center().gap(px(8.0));
    if can_view_voters {
        let act_v = on_action.clone();
        footer_actions = footer_actions.child(
            div()
                .id(SharedString::from(format!("poll-voters-{msg_id}")))
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(palette.accent))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    act_v(this, InteractiveCardAction::ViewPollVoters(msg_id), cx);
                }))
                .child(if is_zh { "查看投票人" } else { "View Voters" }),
        );
    }
    if can_retract {
        let act_r = on_action.clone();
        footer_actions = footer_actions.child(
            div()
                .id(SharedString::from(format!("poll-retract-{msg_id}")))
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(palette.text_secondary))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    act_r(this, InteractiveCardAction::RetractPollVote(msg_id), cx);
                }))
                .child(if is_zh { "撤回投票" } else { "Retract" }),
        );
    }
    if can_close {
        let act_c = on_action.clone();
        footer_actions = footer_actions.child(
            div()
                .id(SharedString::from(format!("poll-close-{msg_id}")))
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(palette.danger))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    act_c(this, InteractiveCardAction::ClosePoll(msg_id), cx);
                }))
                .child(if is_zh { "结束投票" } else { "Stop Poll" }),
        );
    }

    card = card
        .when(show_results && is_quiz && quiz_explanation.is_some(), |el| {
            el.child(
                div()
                    .mt(px(2.0))
                    .p(px(8.0))
                    .rounded(px(8.0))
                    .bg(TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.14))
                    .border_l_2()
                    .border_color(rgb(palette.accent))
                    .text_size(px(12.0))
                    .text_color(rgb(palette.text_primary))
                    .child(format!("💡 {}", quiz_explanation.unwrap_or_default())),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(palette.text_secondary))
                        .child(format!("{} votes", total_votes)),
                )
                .child(footer_actions),
        );

    card.into_any_element()
}

pub fn render_location_card(
    latitude: f64,
    longitude: f64,
    title: &str,
    address: &str,
    palette: &TdesktopThemePalette,
) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .w(px(280.0))
        .rounded(px(10.0))
        .overflow_hidden()
        .border_1()
        .border_color(TdesktopThemePalette::rgba_with_alpha(palette.border_fg, 0.6))
        .child(
            div()
                .relative()
                .h(px(118.0))
                .bg(if palette.mode.is_fabushi_style() {
                    if palette.mode.is_dark() { rgb(0x1C1E22) } else { rgb(0xEAECEF) }
                } else if palette.mode.is_dark() {
                    rgb(0x1E2F40)
                } else {
                    rgb(0xDCE7EE)
                })
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .w(px(36.0))
                        .h(px(36.0))
                        .rounded_full()
                        .bg(rgb(palette.danger))
                        .flex()
                        .items_center()
                        .justify_center()
                        .shadow_md()
                        .child(tg_icon(IconName::LocationPin, 18.0, 0xFFFFFF)),
                )
                .child(
                    div()
                        .absolute()
                        .bottom(px(6.0))
                        .right(px(8.0))
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.55))
                        .text_size(px(10.0))
                        .text_color(rgb(0xFFFFFF))
                        .child(format!("{:.4}, {:.4}", latitude, longitude)),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .px(px(10.0))
                .py(px(8.0))
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(palette.text_primary))
                        .child(title.to_string()),
                )
                .when(!address.is_empty(), |el| {
                    el.child(
                        div()
                            .text_size(px(12.0))
                            .text_color(rgb(palette.text_secondary))
                            .child(address.to_string()),
                    )
                }),
        )
        .into_any_element()
}

pub fn render_call_card<V: 'static>(
    msg_id: u64,
    call_type: CallType,
    direction: CallDirection,
    duration_secs: u32,
    status_text: &str,
    palette: &TdesktopThemePalette,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, InteractiveCardAction, &mut Context<V>) + 'static,
) -> AnyElement {
    let is_video = matches!(call_type, CallType::Video);
    let is_missed = matches!(direction, CallDirection::Missed);
    let label = match direction {
        CallDirection::Outgoing => if is_video { "Outgoing Video Call" } else { "Outgoing Call" },
        CallDirection::Incoming => if is_video { "Incoming Video Call" } else { "Incoming Call" },
        CallDirection::Missed => if is_video { "Missed Video Call" } else { "Missed Call" },
    };
    let sub = if !status_text.is_empty() {
        status_text.to_string()
    } else if duration_secs >= 60 {
        format!("{} min {} sec", duration_secs / 60, duration_secs % 60)
    } else if duration_secs > 0 {
        format!("{} sec", duration_secs)
    } else {
        "Tap to call back".to_string()
    };
    let tint = if is_missed { palette.danger } else { palette.accent };

    div()
        .id(SharedString::from(format!("call-card-{}", msg_id)))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .min_w(px(210.0))
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, _, cx| {
            on_action(this, InteractiveCardAction::CallBack(msg_id, is_video), cx);
        }))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(palette.text_primary))
                        .child(label),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(if is_missed { palette.danger } else { palette.text_secondary }))
                        .child(sub),
                ),
        )
        .child(
            div()
                .w(px(34.0))
                .h(px(34.0))
                .rounded_full()
                .bg(TdesktopThemePalette::rgba_with_alpha(tint, 0.16))
                .flex()
                .items_center()
                .justify_center()
                .child(tg_icon(
                    if is_video { IconName::VideoCall } else { IconName::PhoneCall },
                    16.0,
                    tint,
                )),
        )
        .into_any_element()
}

pub fn render_story_card<V: 'static>(
    msg_id: u64,
    user_name: &str,
    avatar_initials: &str,
    caption: &str,
    preview_color: u32,
    expires_in: &str,
    palette: &TdesktopThemePalette,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, InteractiveCardAction, &mut Context<V>) + 'static,
) -> AnyElement {
    let auth_owned = user_name.to_string();
    let is_expired = expires_in.eq_ignore_ascii_case("expired");
    div()
        .id(SharedString::from(format!("story-card-{}", msg_id)))
        .flex()
        .items_center()
        .gap(px(10.0))
        .p(px(8.0))
        .rounded(px(10.0))
        .bg(TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.10))
        .border_l_2()
        .border_color(if is_expired { rgb(palette.text_secondary) } else { rgb(0xA855F7) })
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, _, cx| {
            on_action(this, InteractiveCardAction::OpenStory(msg_id, auth_owned.clone()), cx);
        }))
        .child(
            div()
                .w(px(38.0))
                .h(px(46.0))
                .rounded(px(8.0))
                .border_2()
                .border_color(if is_expired { rgb(palette.text_secondary) } else { rgb(0xEC4899) })
                .bg(rgb(preview_color))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.0))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(0xFFFFFF))
                .child(avatar_initials.to_string()),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(if is_expired { palette.text_secondary } else { palette.accent }))
                        .child(if expires_in.is_empty() {
                            format!("Story · {}", user_name)
                        } else {
                            format!("Story · {} ({})", user_name, expires_in)
                        }),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(rgb(palette.text_primary))
                        .child(caption.to_string()),
                ),
        )
        .into_any_element()
}

pub fn render_invoice_card<V: 'static>(
    msg_id: u64,
    title: &str,
    description: &str,
    amount_stars: u64,
    currency: &str,
    status: InvoiceStatus,
    receipt_id: Option<&str>,
    palette: &TdesktopThemePalette,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, InteractiveCardAction, &mut Context<V>) + 'static,
) -> AnyElement {
    let is_paid = matches!(status, InvoiceStatus::Paid);
    let is_refunded = matches!(status, InvoiceStatus::Refunded);
    let price_str = if currency.eq_ignore_ascii_case("XTR") || currency.eq_ignore_ascii_case("STARS") {
        format!("{} Stars", amount_stars)
    } else {
        format!("{:.2} {}", amount_stars as f64 / 100.0, currency)
    };
    let cur_owned = currency.to_string();

    div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .min_w(px(240.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(0xF59E0B))
                        .child(tg_icon(IconName::PremiumStar, 14.0, 0xF59E0B))
                        .child(price_str.clone()),
                )
                .when_some(receipt_id, |el, rid| {
                    el.child(
                        div()
                            .text_size(px(10.0))
                            .text_color(rgb(palette.text_secondary))
                            .child(format!("#{}", rid)),
                    )
                }),
        )
        .child(
            div()
                .text_size(px(14.0))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(palette.text_primary))
                .child(title.to_string()),
        )
        .child(
            div()
                .text_size(px(12.0))
                .text_color(rgb(palette.text_secondary))
                .child(description.to_string()),
        )
        .child(
            div()
                .id(SharedString::from(format!("invoice-pay-{}", msg_id)))
                .w_full()
                .py(px(7.0))
                .rounded(px(8.0))
                .bg(rgb(if is_paid { palette.success } else if is_refunded { palette.text_secondary } else { palette.accent }))
                .flex()
                .items_center()
                .justify_center()
                .when(!is_paid && !is_refunded, |el| {
                    el.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
                        on_action(this, InteractiveCardAction::PayInvoice(msg_id, cur_owned.clone(), amount_stars), cx);
                    }))
                })
                .text_size(px(12.0))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(0xFFFFFF))
                .child(if is_paid {
                    format!("✓ Paid ({})", price_str)
                } else if is_refunded {
                    format!("Refunded ({})", price_str)
                } else {
                    format!("Pay {}", price_str)
                }),
        )
        .into_any_element()
}

pub fn render_inline_bot_keyboard<V: 'static>(
    msg_id: u64,
    rows: &[Vec<InlineKeyboardButton>],
    pending_callbacks: Option<&std::collections::HashSet<(u64, String)>>,
    palette: &TdesktopThemePalette,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, InteractiveCardAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let mut grid = div().flex().flex_col().flex_shrink_0().gap(px(4.0)).mt(px(4.0)).w_full();
    for (r_idx, row) in rows.iter().enumerate() {
        let mut row_el = div().flex().flex_row().h(px(34.0)).flex_shrink_0().gap(px(4.0)).w_full();
        for (c_idx, btn) in row.iter().enumerate() {
            let label = btn.text.clone();
            let btype = btn.button_type.clone();
            let is_pending = match &btype {
                InlineButtonType::Callback(data) => pending_callbacks
                    .is_some_and(|set| set.contains(&(msg_id, data.trim().to_string()))),
                _ => false,
            };
            let glyph: Option<&'static str> = if is_pending {
                Some("⏳")
            } else {
                match &btype {
                    InlineButtonType::Callback(_) => None,
                    InlineButtonType::Url(_) | InlineButtonType::LoginUrl { .. } => Some("↗"),
                    InlineButtonType::WebApp(_) => Some("🌐"),
                    InlineButtonType::CopyText(_) => Some("📋"),
                    InlineButtonType::SwitchInline(_)
                    | InlineButtonType::SwitchInlineCurrentChat(_) => Some("🔍"),
                    InlineButtonType::Pay => Some("💳"),
                }
            };
            let act = on_action.clone();
            let right_click_url: Option<String> = match &btype {
                InlineButtonType::Url(u) => Some(u.clone()),
                InlineButtonType::LoginUrl { url, .. } => Some(url.clone()),
                _ => None,
            };
            let act_rclick = on_action.clone();
            row_el = row_el.child(
                div()
                    .id(SharedString::from(format!("bot-btn-{}-{}-{}", msg_id, r_idx, c_idx)))
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .h(px(34.0))
                    .px(px(8.0))
                    .rounded(px(8.0))
                    .bg(palette.service_pill_rgba())
                    .when(is_pending, |el| el.opacity(0.65))
                    .cursor_pointer()
                    .hover(|s| s.opacity(0.85))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        act(this, InteractiveCardAction::BotButton(msg_id, btype.clone()), cx);
                    }))
                    .when_some(right_click_url, |el, url_rc| {
                        el.on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                act_rclick(
                                    this,
                                    InteractiveCardAction::OpenLinkContextMenu(
                                        msg_id,
                                        url_rc.clone(),
                                        ev.position,
                                    ),
                                    cx,
                                );
                            }),
                        )
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(4.0))
                    .child(
                        div()
                            .min_w(px(0.0))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(palette.service_pill_fg))
                            .truncate()
                            .child(label),
                    )
                    .when_some(glyph, |el, sym| {
                        el.child(
                            div()
                                .text_size(px(10.0))
                                .text_color(rgb(palette.service_pill_fg))
                                .child(sym),
                        )
                    }),
            );
        }
        grid = grid.child(row_el);
    }
    grid.into_any_element()
}

fn compass_heading_label(deg: u16) -> &'static str {
    match ((deg % 360) + 22) / 45 {
        0 | 8 => "N",
        1 => "NE",
        2 => "E",
        3 => "SE",
        4 => "S",
        5 => "SW",
        6 => "W",
        _ => "NW",
    }
}

pub fn render_live_location_card(
    latitude: f64,
    longitude: f64,
    heading: Option<u16>,
    live_period_seconds: u32,
    expires_at_ms: Option<i64>,
    palette: &TdesktopThemePalette,
    lang_id: &str,
) -> AnyElement {
    let is_zh = lang_id.starts_with("zh");
    let now_ms = chrono::Utc::now().timestamp_millis();
    let remaining_secs = expires_at_ms
        .map(|exp| ((exp - now_ms) / 1000).max(0) as u32)
        .unwrap_or(live_period_seconds);
    let is_active = remaining_secs > 0;
    let countdown = if !is_active {
        if is_zh { "已结束".to_string() } else { "Ended".to_string() }
    } else if remaining_secs >= 3600 {
        format!("{}h {}m", remaining_secs / 3600, (remaining_secs % 3600) / 60)
    } else {
        format!("{}m left", (remaining_secs / 60).max(1))
    };
    let heading_text = heading.map(|h| format!("🧭 {} ({}°)", compass_heading_label(h), h));

    div()
        .flex()
        .flex_col()
        .w(px(290.0))
        .rounded(px(10.0))
        .overflow_hidden()
        .border_1()
        .border_color(TdesktopThemePalette::rgba_with_alpha(palette.border_fg, 0.6))
        .child(
            div()
                .relative()
                .h(px(112.0))
                .bg(if palette.mode.is_dark() { rgb(0x182A24) } else { rgb(0xD8EFE4) })
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .w(px(40.0))
                        .h(px(40.0))
                        .rounded_full()
                        .bg(rgb(if is_active { 0x22C55E } else { palette.text_secondary }))
                        .flex()
                        .items_center()
                        .justify_center()
                        .shadow_md()
                        .child(tg_icon(IconName::LocationPin, 20.0, 0xFFFFFF)),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(8.0))
                        .left(px(8.0))
                        .px(px(8.0))
                        .py(px(2.5))
                        .rounded_full()
                        .bg(rgb(if is_active { 0xEF4444 } else { 0x6B7280 }))
                        .text_size(px(10.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(0xFFFFFF))
                        .child(if is_active { "● LIVE" } else { "ENDED" }),
                )
                .child(
                    div()
                        .absolute()
                        .bottom(px(6.0))
                        .right(px(8.0))
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.55))
                        .text_size(px(10.0))
                        .text_color(rgb(0xFFFFFF))
                        .child(format!("{:.4}, {:.4}", latitude, longitude)),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .px(px(10.0))
                .py(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(palette.text_primary))
                                .child(if is_zh { "实时位置" } else { "Live Location" }),
                        )
                        .when_some(heading_text, |el, ht| {
                            el.child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(palette.text_secondary))
                                    .child(ht),
                            )
                        }),
                )
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded_full()
                        .bg(TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.14))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(palette.accent))
                        .child(countdown),
                ),
        )
        .into_any_element()
}

pub fn render_venue_card(
    latitude: f64,
    longitude: f64,
    title: &str,
    address: &str,
    provider: Option<&str>,
    palette: &TdesktopThemePalette,
) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .w(px(290.0))
        .rounded(px(10.0))
        .overflow_hidden()
        .border_1()
        .border_color(TdesktopThemePalette::rgba_with_alpha(palette.border_fg, 0.6))
        .child(
            div()
                .relative()
                .h(px(104.0))
                .bg(if palette.mode.is_dark() { rgb(0x1E2F40) } else { rgb(0xDCE7EE) })
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .w(px(36.0))
                        .h(px(36.0))
                        .rounded_full()
                        .bg(rgb(palette.accent))
                        .flex()
                        .items_center()
                        .justify_center()
                        .shadow_md()
                        .child(tg_icon(IconName::LocationPin, 18.0, 0xFFFFFF)),
                )
                .when_some(provider.filter(|p| !p.trim().is_empty()), |el, prov| {
                    el.child(
                        div()
                            .absolute()
                            .top(px(6.0))
                            .left(px(8.0))
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.55))
                            .text_size(px(10.0))
                            .text_color(rgb(0xFFFFFF))
                            .child(prov.to_string()),
                    )
                })
                .child(
                    div()
                        .absolute()
                        .bottom(px(6.0))
                        .right(px(8.0))
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.55))
                        .text_size(px(10.0))
                        .text_color(rgb(0xFFFFFF))
                        .child(format!("{:.4}, {:.4}", latitude, longitude)),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .px(px(10.0))
                .py(px(8.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(palette.text_primary))
                        .child(title.to_string()),
                )
                .when(!address.trim().is_empty(), |el| {
                    el.child(
                        div()
                            .text_size(px(11.5))
                            .text_color(rgb(palette.text_secondary))
                            .child(address.to_string()),
                    )
                }),
        )
        .into_any_element()
}

pub fn format_dice_result_badge(emoji: &str, value: u8, lang_id: &str) -> String {
    let is_zh = lang_id.starts_with("zh");
    match emoji.trim() {
        "🎯" => match value {
            6 => if is_zh { "🎯 正中靶心!".into() } else { "🎯 Bullseye!".into() },
            1 => if is_zh { "🎯 脱靶".into() } else { "🎯 Miss".into() },
            v => if is_zh { format!("🎯 命中 {v}/6") } else { format!("🎯 Hit {v}/6") },
        },
        "🏀" => if value >= 4 {
            if is_zh { format!("🏀 进球! ({value})") } else { format!("🏀 Swish! ({value})") }
        } else if is_zh {
            format!("🏀 未进 ({value})")
        } else {
            format!("🏀 Rim out ({value})")
        },
        "⚽" => if value >= 3 {
            if is_zh { format!("⚽ 进球! ({value})") } else { format!("⚽ Goal! ({value})") }
        } else if is_zh {
            format!("⚽ 偏出 ({value})")
        } else {
            format!("⚽ Missed ({value})")
        },
        "🎳" => if value == 6 {
            if is_zh { "🎳 全中!".into() } else { "🎳 Strike!".into() }
        } else if is_zh {
            format!("🎳 击倒 {value}")
        } else {
            format!("🎳 Pins: {value}")
        },
        "🎰" => if value == 64 {
            if is_zh { "🎰 777 大奖!".into() } else { "🎰 Jackpot!".into() }
        } else if is_zh {
            format!("🎰 点数 #{value}")
        } else {
            format!("🎰 Spin #{value}")
        },
        _ => {
            if is_zh {
                format!("{emoji} 掷出 {value}")
            } else {
                format!("{emoji} Rolled {value}")
            }
        }
    }
}

pub fn render_dice_card(
    emoji: &str,
    value: u8,
    palette: &TdesktopThemePalette,
    lang_id: &str,
) -> AnyElement {
    let badge = format_dice_result_badge(emoji, value, lang_id);
    div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .min_w(px(140.0))
        .p(px(10.0))
        .child(
            div()
                .text_size(px(54.0))
                .line_height(px(60.0))
                .child(emoji.to_string()),
        )
        .child(
            div()
                .px(px(10.0))
                .py(px(3.0))
                .rounded_full()
                .bg(TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.16))
                .text_size(px(12.0))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(palette.accent))
                .child(badge),
        )
        .into_any_element()
}

pub fn render_todo_card<V: 'static>(
    msg_id: u64,
    todo: &gpui_telegram_proto::cards::TodoCard,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, InteractiveCardAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let is_zh = lang_id.starts_with("zh");
    let total = todo.items.len();
    let done = todo.items.iter().filter(|i| i.completed).count();
    let pct = if total > 0 { done as f32 / total as f32 } else { 0.0 };

    let mut card = div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .min_w(px(260.0))
        .max_w(px(360.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(palette.text_primary))
                        .child(if todo.title.trim().is_empty() {
                            if is_zh { "任务清单".to_string() } else { "Checklist".to_string() }
                        } else {
                            todo.title.clone()
                        }),
                )
                .child(
                    div()
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded_full()
                        .bg(TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.14))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(palette.accent))
                        .child(format!("{}/{}", done, total)),
                ),
        )
        .child(
            div()
                .w_full()
                .h(px(4.0))
                .rounded_full()
                .bg(TdesktopThemePalette::rgba_with_alpha(palette.border_fg, 0.35))
                .overflow_hidden()
                .child(
                    div()
                        .h_full()
                        .w(relative(pct))
                        .bg(rgb(if total > 0 && done == total { palette.success } else { palette.accent })),
                ),
        );

    for item in &todo.items {
        let item_id = item.id.clone();
        let next_completed = !item.completed;
        let act = on_action.clone();
        let is_done = item.completed;
        card = card.child(
            div()
                .id(SharedString::from(format!("todo-{}-{}", msg_id, item.id)))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .px(px(8.0))
                .py(px(5.5))
                .rounded(px(7.0))
                .bg(TdesktopThemePalette::rgba_with_alpha(palette.border_fg, 0.18))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    act(
                        this,
                        InteractiveCardAction::ToggleTodoItem {
                            msg_id,
                            item_id: item_id.clone(),
                            completed: next_completed,
                        },
                        cx,
                    );
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(7.0))
                        .flex_1()
                        .min_w(px(0.0))
                        .child(
                            div()
                                .w(px(16.0))
                                .h(px(16.0))
                                .rounded(px(4.0))
                                .flex_shrink_0()
                                .border_1()
                                .border_color(rgb(if is_done { palette.success } else { palette.text_secondary }))
                                .when(is_done, |c| {
                                    c.bg(rgb(palette.success))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(tg_icon(IconName::SelectCheck, 10.0, 0xFFFFFF))
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(rgb(if is_done { palette.text_secondary } else { palette.text_primary }))
                                .when(is_done, |el| el.line_through())
                                .child(item.title.clone()),
                        ),
                )
                .when_some(item.assignee.as_ref().filter(|a| !a.trim().is_empty()), |el, assignee| {
                    el.child(
                        div()
                            .text_size(px(10.5))
                            .text_color(rgb(palette.accent))
                            .child(assignee.clone()),
                    )
                }),
        );
    }

    let act_add = on_action;
    card = card.child(
        div()
            .id(SharedString::from(format!("todo-add-{msg_id}")))
            .mt(px(2.0))
            .px(px(8.0))
            .py(px(5.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.45))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(12.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(palette.accent))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| {
                act_add(this, InteractiveCardAction::PromptAppendTodoItem(msg_id), cx);
            }))
            .child(if is_zh { "+ 添加任务项" } else { "+ Add item" }),
    );
    card.into_any_element()
}

/// Strips HTML tags and `<script>` / `<style>` blocks so `HtmlWidget` renders safely as structured text.
pub fn sanitize_html_widget_summary(html: &str) -> String {
    let mut lowered = html.to_ascii_lowercase();
    let mut cleaned = html.to_string();
    for tag in ["script", "style"] {
        let open = format!("<{tag}");
        let close = format!("</{tag}>");
        while let Some(start) = lowered.find(&open) {
            if let Some(end_rel) = lowered[start..].find(&close) {
                let end = start + end_rel + close.len();
                cleaned.replace_range(start..end, " ");
                lowered.replace_range(start..end, " ");
            } else {
                cleaned.truncate(start);
                lowered.truncate(start);
                break;
            }
        }
    }
    let mut out = String::with_capacity(cleaned.len());
    let mut in_tag = false;
    for ch in cleaned.chars() {
        match ch {
            '<' => {
                in_tag = true;
                out.push(' ');
            }
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    let collapsed: String = out.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(280).collect()
}

pub fn is_safe_html_widget_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("file:")
        || lower.starts_with("vbscript:")
    {
        return false;
    }
    lower.starts_with("http://") || lower.starts_with("https://")
}

pub fn render_html_widget_card<V: 'static>(
    msg_id: u64,
    html: &str,
    title: Option<&str>,
    widget_url: Option<&str>,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, InteractiveCardAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let is_zh = lang_id.starts_with("zh");
    let header_title = title
        .filter(|t| !t.trim().is_empty())
        .unwrap_or(if is_zh { "交互式卡片" } else { "Interactive Widget" });
    let summary = sanitize_html_widget_summary(html);
    let url_hint = widget_url
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| html.trim().to_string());
    let is_safe_http = is_safe_html_widget_url(&url_hint);
    let act_open = on_action;

    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .min_w(px(250.0))
        .max_w(px(360.0))
        .p(px(10.0))
        .rounded(px(9.0))
        .bg(TdesktopThemePalette::rgba_with_alpha(palette.border_fg, 0.22))
        .border_1()
        .border_color(TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.35))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(palette.text_primary))
                        .child(header_title.to_string()),
                )
                .child(
                    div()
                        .px(px(6.0))
                        .py(px(1.5))
                        .rounded(px(4.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.16))
                        .text_size(px(10.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(palette.accent))
                        .child("WIDGET"),
                ),
        )
        .when(!summary.is_empty(), |el| {
            el.child(
                div()
                    .text_size(px(12.0))
                    .text_color(rgb(palette.text_secondary))
                    .child(summary),
            )
        })
        .when(is_safe_http, |el| {
            el.child(
                div()
                    .id(SharedString::from(format!("html-widget-open-{msg_id}")))
                    .pt(px(2.0))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(palette.text_link))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        act_open(
                            this,
                            InteractiveCardAction::OpenHtmlWidget(msg_id, url_hint.clone()),
                            cx,
                        );
                    }))
                    .child(if is_zh { "在沙盒中打开 ↗" } else { "Open Sandboxed Widget ↗" }),
            )
        })
        .into_any_element()
}
