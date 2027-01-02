//! Embedded structured attachment cards for the Muse-style Fabushi Editorial Feed (`动态`).
//!
//! Renders three first-class rich card types right beneath feed body prose:
//! - [`FeedAttachmentCard::Deadline`]: Signature Muse dark slate-blue tinted card with `2px`
//!   luminous cyan/blue top accent border, left red-header mini calendar badge (`Dec / 8 / Tue`),
//!   event title, subtitle, live dynamic countdown (`明天` coral-red / `3天后` indigo-blue),
//!   and exact local time (`18:42`).
//! - [`FeedAttachmentCard::Status`]: Tone-matched workflow / blocker / checkpoint / OAuth card
//!   with status pill badge, title, subtitle, and left/right metadata footer.
//! - [`FeedAttachmentCard::Checklist`]: Actionable multi-step checklist card with completion
//!   counter (`1/3`) and crisp check/circle step indicators.

use chrono::{Datelike, Local, Timelike, Weekday};
use fabushi_harness::feed::{
    FeedAttachmentCard, FeedCardTone, FeedChecklistItem, is_allowed_feed_link_url,
};
use gpui::prelude::FluentBuilder;
use gpui::*;

use fabushi_desktop_ui::i18n::tr_str;
use fabushi_desktop_ui::theme::TdesktopThemePalette;
use fabushi_desktop_ui::openbot_stage_chrome::{OpenBotStageIcon, openbot_stage_icon};

use super::editorial_feed_controls::EditorialActionKind;
use super::workspace::CommunityWorkspace;

/// Computed calendar badge strings for a [`FeedAttachmentCard::Deadline`] widget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeadlineCalendarParts {
    pub month_label: String,
    pub day_number: String,
    pub weekday_label: String,
    pub time_label: Option<String>,
}

/// Visual urgency tier driving the countdown text color on a deadline card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeadlineUrgency {
    Expired,
    Critical,
    Soon,
    Calm,
}

fn month_abbrev(month: u32) -> &'static str {
    match month {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        12 => "Dec",
        _ => "Date",
    }
}

fn weekday_abbrev(wd: Weekday) -> &'static str {
    match wd {
        Weekday::Mon => "Mon",
        Weekday::Tue => "Tue",
        Weekday::Wed => "Wed",
        Weekday::Thu => "Thu",
        Weekday::Fri => "Fri",
        Weekday::Sat => "Sat",
        Weekday::Sun => "Sun",
    }
}

/// Derives `Dec / 8 / Tue` + optional `18:42` from `due_at_ms` while honoring explicit overrides.
pub fn compute_deadline_calendar_parts(
    due_at_ms: i64,
    month_override: Option<&str>,
    day_override: Option<&str>,
    weekday_override: Option<&str>,
    time_override: Option<&str>,
) -> DeadlineCalendarParts {
    let dt_local =
        chrono::DateTime::from_timestamp_millis(due_at_ms).map(|dt| dt.with_timezone(&Local));

    let month_label = month_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| {
            dt_local
                .map(|d| month_abbrev(d.month()).to_string())
                .unwrap_or_else(|| "Due".to_string())
        });

    let day_number = day_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| {
            dt_local
                .map(|d| d.day().to_string())
                .unwrap_or_else(|| "!".to_string())
        });

    let weekday_label = weekday_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| {
            dt_local
                .map(|d| weekday_abbrev(d.weekday()).to_string())
                .unwrap_or_default()
        });

    let time_label = match time_override {
        Some(raw) => {
            let trimmed = raw.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        None => dt_local.and_then(|d| {
            if d.hour() == 0 && d.minute() == 0 {
                None
            } else {
                Some(format!("{:02}:{:02}", d.hour(), d.minute()))
            }
        }),
    };

    DeadlineCalendarParts {
        month_label,
        day_number,
        weekday_label,
        time_label,
    }
}

/// Formats a crisp Muse-style live countdown (`今天`, `明天`, `3天后`, `已过期`) + urgency tier.
pub fn format_deadline_countdown(
    due_at_ms: i64,
    now_ms: i64,
    tone: FeedCardTone,
    is_zh: bool,
) -> (String, DeadlineUrgency) {
    let diff_ms = due_at_ms.saturating_sub(now_ms);
    if diff_ms <= 0 {
        return (
            if is_zh {
                "已过期".to_string()
            } else {
                "Expired".to_string()
            },
            DeadlineUrgency::Expired,
        );
    }

    let day_diff = match (
        chrono::DateTime::from_timestamp_millis(due_at_ms),
        chrono::DateTime::from_timestamp_millis(now_ms),
    ) {
        (Some(due_utc), Some(now_utc)) => {
            let due_date = due_utc.with_timezone(&Local).date_naive();
            let now_date = now_utc.with_timezone(&Local).date_naive();
            Some(due_date.signed_duration_since(now_date).num_days())
        }
        _ => None,
    };

    match day_diff {
        Some(d) if d <= 0 => {
            let mins = (diff_ms / 60_000).max(1);
            let label = if mins < 60 {
                if is_zh {
                    format!("{mins}分钟后")
                } else {
                    format!("In {mins}m")
                }
            } else if is_zh {
                "今天".to_string()
            } else {
                "Today".to_string()
            };
            (label, DeadlineUrgency::Critical)
        }
        Some(1) => (
            if is_zh {
                "明天".to_string()
            } else {
                "Tomorrow".to_string()
            },
            DeadlineUrgency::Critical,
        ),
        Some(days) if days <= 7 => {
            let urgency = if matches!(tone, FeedCardTone::Critical) {
                DeadlineUrgency::Critical
            } else {
                DeadlineUrgency::Soon
            };
            let label = if is_zh {
                format!("{days}天后")
            } else {
                format!("In {days}d")
            };
            (label, urgency)
        }
        Some(days) => {
            let label = if is_zh {
                format!("{days}天后")
            } else {
                format!("In {days}d")
            };
            let urgency = match tone {
                FeedCardTone::Critical => DeadlineUrgency::Critical,
                FeedCardTone::Soon | FeedCardTone::Warning => DeadlineUrgency::Soon,
                FeedCardTone::Info | FeedCardTone::Success => DeadlineUrgency::Calm,
            };
            (label, urgency)
        }
        None => {
            let hours = (diff_ms / 3_600_000).max(1);
            if hours <= 24 {
                (
                    if is_zh {
                        format!("{hours}小时后")
                    } else {
                        format!("In {hours}h")
                    },
                    DeadlineUrgency::Critical,
                )
            } else {
                let days = (hours / 24).max(1);
                (
                    if is_zh {
                        format!("{days}天后")
                    } else {
                        format!("In {days}d")
                    },
                    if days <= 7 {
                        DeadlineUrgency::Soon
                    } else {
                        DeadlineUrgency::Calm
                    },
                )
            }
        }
    }
}

fn tone_accent_colors(tone: FeedCardTone, is_dark: bool) -> (u32, u32, u32) {
    // Returns (top_strip_hex, pill_bg_hex, pill_text_hex)
    if is_dark {
        match tone {
            FeedCardTone::Critical => (0xF26D63, 0x3D2024, 0xFDA4AF),
            FeedCardTone::Warning => (0xF59E0B, 0x3B2B14, 0xFCD34D),
            FeedCardTone::Soon => (0x38BDF8, 0x1A3047, 0x7DD3FC),
            FeedCardTone::Success => (0x34D399, 0x15352B, 0x6EE7B7),
            FeedCardTone::Info => (0x60A5FA, 0x1C2E4A, 0x93C5FD),
        }
    } else {
        match tone {
            FeedCardTone::Critical => (0xDC2626, 0xFEE2E2, 0xB91C1C),
            FeedCardTone::Warning => (0xD97706, 0xFEF3C7, 0xB45309),
            FeedCardTone::Soon => (0x0284C7, 0xE0F2FE, 0x0369A1),
            FeedCardTone::Success => (0x059669, 0xD1FAE5, 0x047857),
            FeedCardTone::Info => (0x2563EB, 0xDBEAFE, 0x1D4ED8),
        }
    }
}

fn card_surface_colors(is_dark: bool) -> (u32, u32, u32, u32) {
    // Returns (bg, hover_bg, border, hover_border)
    if is_dark {
        (0x1B2330, 0x202A3A, 0x2A3649, 0x3A4C66)
    } else {
        (0xF4F7FB, 0xECF2F9, 0xD9E3F0, 0xB8CBE3)
    }
}

fn trigger_attachment_click(
    this: &mut CommunityWorkspace,
    post_id: String,
    action_url: Option<String>,
    fallback_action: EditorialActionKind,
    cx: &mut Context<CommunityWorkspace>,
) {
    this.mark_editorial_post_read(post_id.clone(), cx);
    if let Some(url) = action_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty() && is_allowed_feed_link_url(u))
    {
        this.open_editorial_link(url.to_string(), cx);
        return;
    }
    match fallback_action {
        EditorialActionKind::StartNow => this.start_editorial_post_action(post_id, cx),
        EditorialActionKind::Discuss => this.discuss_editorial_post(post_id, cx),
    }
}

/// Renders all embedded structured attachment cards (`Deadline`, `Status`, `Checklist`) for a post.
#[allow(clippy::too_many_arguments)]
pub fn render_editorial_attachment_cards(
    post_id: &str,
    cards: &[FeedAttachmentCard],
    fallback_action: EditorialActionKind,
    post_idx: usize,
    docked: bool,
    now_ms: i64,
    is_zh: bool,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let mut stack = div()
        .mt(px(4.0))
        .w_full()
        .min_w(px(0.0))
        .max_w(px(if docked { 392.0 } else { 540.0 }))
        .flex()
        .flex_col()
        .gap(px(8.0));

    for (cidx, card) in cards.iter().enumerate() {
        let el = match card {
            FeedAttachmentCard::Deadline {
                title,
                subtitle,
                due_at_ms,
                month_label,
                day_number,
                weekday_label,
                time_label,
                tone,
                action_url,
            } => render_deadline_attachment_card(
                post_id,
                post_idx,
                cidx,
                title,
                subtitle,
                *due_at_ms,
                month_label.as_deref(),
                day_number.as_deref(),
                weekday_label.as_deref(),
                time_label.as_deref(),
                *tone,
                action_url.clone(),
                fallback_action,
                docked,
                now_ms,
                is_zh,
                pal,
                cx,
            ),
            FeedAttachmentCard::Status {
                badge_label,
                title,
                subtitle,
                meta_left,
                meta_right,
                tone,
                action_url,
            } => render_status_attachment_card(
                post_id,
                post_idx,
                cidx,
                badge_label,
                title,
                subtitle,
                meta_left.as_deref(),
                meta_right.as_deref(),
                *tone,
                action_url.clone(),
                fallback_action,
                docked,
                pal,
                cx,
            ),
            FeedAttachmentCard::Checklist {
                title,
                items,
                action_url,
            } => render_checklist_attachment_card(
                post_id,
                post_idx,
                cidx,
                title,
                items,
                action_url.clone(),
                fallback_action,
                docked,
                pal,
                lang,
                cx,
            ),
        };
        stack = stack.child(el);
    }

    stack.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_deadline_attachment_card(
    post_id: &str,
    post_idx: usize,
    card_idx: usize,
    title: &str,
    subtitle: &str,
    due_at_ms: i64,
    month_override: Option<&str>,
    day_override: Option<&str>,
    weekday_override: Option<&str>,
    time_override: Option<&str>,
    tone: FeedCardTone,
    action_url: Option<String>,
    fallback_action: EditorialActionKind,
    docked: bool,
    now_ms: i64,
    is_zh: bool,
    pal: &TdesktopThemePalette,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let is_dark = pal.mode.is_dark();
    let (bg, hover_bg, border, hover_border) = card_surface_colors(is_dark);
    let top_accent_hex = if is_dark { 0x38BDF8 } else { 0x0284C7 };

    let cal = compute_deadline_calendar_parts(
        due_at_ms,
        month_override,
        day_override,
        weekday_override,
        time_override,
    );
    let (countdown_label, urgency) = format_deadline_countdown(due_at_ms, now_ms, tone, is_zh);

    let countdown_color: Rgba = match (urgency, is_dark) {
        (DeadlineUrgency::Critical, true) => rgb(0xF26D63).into(),
        (DeadlineUrgency::Critical, false) => rgb(0xDC2626).into(),
        (DeadlineUrgency::Soon, true) => rgb(0x8B9AF8).into(),
        (DeadlineUrgency::Soon, false) => rgb(0x4F46E5).into(),
        (DeadlineUrgency::Expired, true) => rgb(0xD4727A).into(),
        (DeadlineUrgency::Expired, false) => rgb(0xBE123C).into(),
        (DeadlineUrgency::Calm, true) => rgb(0x7DD3FC).into(),
        (DeadlineUrgency::Calm, false) => rgb(0x0369A1).into(),
    };

    let cal_body_bg = if is_dark { 0x131924 } else { 0xFFFFFF };
    let cal_border = if is_dark { 0x2F3B4F } else { 0xD7DFE9 };
    let cal_w = if docked { 48.0 } else { 52.0 };
    let cal_h = if docked { 54.0 } else { 58.0 };

    let calendar_badge = div()
        .w(px(cal_w))
        .h(px(cal_h))
        .flex_shrink_0()
        .rounded(px(10.0))
        .bg(rgb(cal_body_bg))
        .border_1()
        .border_color(rgb(cal_border))
        .overflow_hidden()
        .flex()
        .flex_col()
        // Crimson-red top header band (`Dec`)
        .child(
            div()
                .w_full()
                .h(px(16.0))
                .bg(rgb(0xDC4545))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(10.0))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(0xFFFFFF))
                .child(cal.month_label),
        )
        // Day number (`8`) + weekday (`Tue`)
        .child(
            div()
                .flex_1()
                .w_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .text_size(px(if docked { 17.0 } else { 19.0 }))
                        .line_height(px(if docked { 19.0 } else { 21.0 }))
                        .font_weight(FontWeight::BOLD)
                        .text_color(ob.text_primary())
                        .child(cal.day_number),
                )
                .when(!cal.weekday_label.is_empty(), |col| {
                    col.child(
                        div()
                            .text_size(px(9.5))
                            .line_height(px(12.0))
                            .text_color(ob.text_muted())
                            .child(cal.weekday_label),
                    )
                }),
        );

    let pid = post_id.to_string();
    let subtitle_clean = subtitle.trim().to_string();

    div()
        .id(SharedString::from(format!(
            "editorial-att-deadline-{post_idx}-{card_idx}"
        )))
        .w_full()
        .min_w(px(0.0))
        .rounded(px(12.0))
        .bg(rgb(bg))
        .border_1()
        .border_color(rgb(border))
        .hover(move |s| s.bg(rgb(hover_bg)).border_color(rgb(hover_border)))
        .overflow_hidden()
        .cursor_pointer()
        .flex()
        .flex_col()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                trigger_attachment_click(
                    this,
                    pid.clone(),
                    action_url.clone(),
                    fallback_action,
                    cx,
                );
            }),
        )
        // Crisp 2px luminous cyan/blue top accent strip (Muse signature)
        .child(div().w_full().h(px(2.0)).bg(rgb(top_accent_hex)))
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .px(px(if docked { 12.0 } else { 14.0 }))
                .py(px(if docked { 10.0 } else { 12.0 }))
                .flex()
                .items_center()
                .gap(px(if docked { 11.0 } else { 14.0 }))
                .child(calendar_badge)
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(3.5))
                        .child(
                            div()
                                .w_full()
                                .min_w(px(0.0))
                                .whitespace_normal()
                                .text_size(px(if docked { 13.5 } else { 14.5 }))
                                .line_height(px(19.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .line_clamp(2)
                                .child(title.to_string()),
                        )
                        .when(!subtitle_clean.is_empty(), |col| {
                            col.child(
                                div()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .whitespace_normal()
                                    .text_size(px(12.0))
                                    .line_height(px(17.0))
                                    .text_color(ob.text_muted())
                                    .line_clamp(2)
                                    .child(subtitle_clean),
                            )
                        })
                        .child(
                            div()
                                .pt(px(2.0))
                                .flex()
                                .items_baseline()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(countdown_color)
                                        .child(countdown_label),
                                )
                                .when_some(cal.time_label, |row, time_str| {
                                    row.child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(ob.text_dim())
                                            .child(time_str),
                                    )
                                }),
                        ),
                ),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_status_attachment_card(
    post_id: &str,
    post_idx: usize,
    card_idx: usize,
    badge_label: &str,
    title: &str,
    subtitle: &str,
    meta_left: Option<&str>,
    meta_right: Option<&str>,
    tone: FeedCardTone,
    action_url: Option<String>,
    fallback_action: EditorialActionKind,
    docked: bool,
    pal: &TdesktopThemePalette,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let is_dark = pal.mode.is_dark();
    let (bg, hover_bg, border, hover_border) = card_surface_colors(is_dark);
    let (strip_hex, pill_bg_hex, pill_fg_hex) = tone_accent_colors(tone, is_dark);

    let badge_icon = match tone {
        FeedCardTone::Critical | FeedCardTone::Warning => OpenBotStageIcon::TriangleAlert,
        FeedCardTone::Success => OpenBotStageIcon::CircleCheck,
        FeedCardTone::Soon => OpenBotStageIcon::CalendarClock,
        FeedCardTone::Info => OpenBotStageIcon::Sparkles,
    };

    let pid = post_id.to_string();
    let badge_clean = badge_label.trim().to_string();
    let subtitle_clean = subtitle.trim().to_string();
    let ml = meta_left
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let mr = meta_right
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let has_footer = ml.is_some() || mr.is_some();

    div()
        .id(SharedString::from(format!(
            "editorial-att-status-{post_idx}-{card_idx}"
        )))
        .w_full()
        .min_w(px(0.0))
        .rounded(px(12.0))
        .bg(rgb(bg))
        .border_1()
        .border_color(rgb(border))
        .hover(move |s| s.bg(rgb(hover_bg)).border_color(rgb(hover_border)))
        .overflow_hidden()
        .cursor_pointer()
        .flex()
        .flex_col()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                trigger_attachment_click(
                    this,
                    pid.clone(),
                    action_url.clone(),
                    fallback_action,
                    cx,
                );
            }),
        )
        .child(div().w_full().h(px(2.0)).bg(rgb(strip_hex)))
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .px(px(if docked { 12.0 } else { 14.0 }))
                .py(px(if docked { 10.0 } else { 12.0 }))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .when(!badge_clean.is_empty(), |col| {
                    col.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .px(px(8.0))
                                    .py(px(2.5))
                                    .rounded_full()
                                    .bg(rgb(pill_bg_hex))
                                    .flex()
                                    .items_center()
                                    .gap(px(4.5))
                                    .child(openbot_stage_icon(
                                        badge_icon,
                                        11.0,
                                        rgb(pill_fg_hex),
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(pill_fg_hex))
                                            .child(badge_clean),
                                    ),
                            )
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::ChevronRight,
                                13.0,
                                ob.text_dim(),
                            )),
                    )
                })
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .whitespace_normal()
                        .text_size(px(if docked { 13.5 } else { 14.0 }))
                        .line_height(px(19.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .line_clamp(2)
                        .child(title.to_string()),
                )
                .when(!subtitle_clean.is_empty(), |col| {
                    col.child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .whitespace_normal()
                            .text_size(px(12.0))
                            .line_height(px(17.5))
                            .text_color(ob.text_muted())
                            .line_clamp(3)
                            .child(subtitle_clean),
                    )
                })
                .when(has_footer, |col| {
                    col.child(
                        div()
                            .pt(px(4.0))
                            .border_t_1()
                            .border_color(ob.border())
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(px(11.0))
                                    .text_color(ob.text_dim())
                                    .child(ml.unwrap_or_default()),
                            )
                            .when_some(mr, |row, right_txt| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_muted())
                                        .child(right_txt),
                                )
                            }),
                    )
                }),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_checklist_attachment_card(
    post_id: &str,
    post_idx: usize,
    card_idx: usize,
    title: &str,
    items: &[FeedChecklistItem],
    action_url: Option<String>,
    fallback_action: EditorialActionKind,
    docked: bool,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let is_dark = pal.mode.is_dark();
    let (bg, hover_bg, border, hover_border) = card_surface_colors(is_dark);
    let strip_hex = if is_dark { 0x818CF8 } else { 0x4F46E5 };
    let pill_bg = if is_dark { 0x262B4A } else { 0xE8EBFF };
    let pill_fg = if is_dark { 0xA5B4FC } else { 0x4338CA };

    let total = items.len();
    let done_count = items.iter().filter(|it| it.done).count();
    let counter_label = format!("{done_count}/{total}");

    let mut rows = div().w_full().min_w(px(0.0)).flex().flex_col().gap(px(5.5));
    for item in items.iter().take(6) {
        let row_color = if item.done {
            ob.text_dim()
        } else {
            ob.text_secondary()
        };
        let bullet: AnyElement = if item.done {
            openbot_stage_icon(OpenBotStageIcon::CircleCheck, 13.5, ob.success())
                .into_any_element()
        } else {
            div()
                .w(px(12.5))
                .h(px(12.5))
                .rounded_full()
                .border_1()
                .border_color(ob.text_dim())
                .flex_shrink_0()
                .into_any_element()
        };
        rows = rows.child(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .items_start()
                .gap(px(8.0))
                .child(div().pt(px(2.0)).flex_shrink_0().child(bullet))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .whitespace_normal()
                        .text_size(px(12.5))
                        .line_height(px(18.0))
                        .text_color(row_color)
                        .child(item.label.clone()),
                ),
        );
    }

    let pid = post_id.to_string();
    let heading = if title.trim().is_empty() {
        tr_str(lang, "行动清单", "Action checklist").to_string()
    } else {
        title.trim().to_string()
    };

    div()
        .id(SharedString::from(format!(
            "editorial-att-checklist-{post_idx}-{card_idx}"
        )))
        .w_full()
        .min_w(px(0.0))
        .rounded(px(12.0))
        .bg(rgb(bg))
        .border_1()
        .border_color(rgb(border))
        .hover(move |s| s.bg(rgb(hover_bg)).border_color(rgb(hover_border)))
        .overflow_hidden()
        .cursor_pointer()
        .flex()
        .flex_col()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                trigger_attachment_click(
                    this,
                    pid.clone(),
                    action_url.clone(),
                    fallback_action,
                    cx,
                );
            }),
        )
        .child(div().w_full().h(px(2.0)).bg(rgb(strip_hex)))
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .px(px(if docked { 12.0 } else { 14.0 }))
                .py(px(if docked { 10.0 } else { 12.0 }))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(heading),
                        )
                        .child(
                            div()
                                .px(px(7.5))
                                .py(px(1.5))
                                .rounded_full()
                                .bg(rgb(pill_bg))
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(pill_fg))
                                .child(counter_label),
                        ),
                )
                .child(rows),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn computes_calendar_parts_from_timestamp_and_honors_overrides() {
        // 2026-12-08T18:42:00Z
        let ts = chrono::DateTime::parse_from_rfc3339("2026-12-08T18:42:00Z")
            .unwrap()
            .timestamp_millis();
        let auto = compute_deadline_calendar_parts(ts, None, None, None, None);
        assert_eq!(auto.month_label, "Dec");
        assert!(!auto.day_number.is_empty());
        assert!(!auto.weekday_label.is_empty());

        let overridden = compute_deadline_calendar_parts(
            ts,
            Some("Dec"),
            Some("8"),
            Some("Tue"),
            Some("18:42"),
        );
        assert_eq!(overridden.month_label, "Dec");
        assert_eq!(overridden.day_number, "8");
        assert_eq!(overridden.weekday_label, "Tue");
        assert_eq!(overridden.time_label.as_deref(), Some("18:42"));
    }

    #[std::prelude::v1::test]
    fn formats_muse_countdown_tiers_for_today_tomorrow_soon_and_expired() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-07T10:00:00Z")
            .unwrap()
            .timestamp_millis();

        let (exp_lbl, exp_tier) =
            format_deadline_countdown(now - 60_000, now, FeedCardTone::Critical, true);
        assert_eq!(exp_lbl, "已过期");
        assert_eq!(exp_tier, DeadlineUrgency::Expired);

        let (tmr_lbl, tmr_tier) =
            format_deadline_countdown(now + 24 * 3_600_000, now, FeedCardTone::Critical, true);
        assert_eq!(tmr_lbl, "明天");
        assert_eq!(tmr_tier, DeadlineUrgency::Critical);

        let (three_lbl, three_tier) =
            format_deadline_countdown(now + 3 * 24 * 3_600_000, now, FeedCardTone::Soon, true);
        assert_eq!(three_lbl, "3天后");
        assert_eq!(three_tier, DeadlineUrgency::Soon);

        let (three_en, _) =
            format_deadline_countdown(now + 3 * 24 * 3_600_000, now, FeedCardTone::Soon, false);
        assert_eq!(three_en, "In 3d");
    }

    #[std::prelude::v1::test]
    fn handles_extreme_timestamps_without_overflow() {
        let now = 1_765_000_000_000_i64;
        let (min_lbl, min_tier) =
            format_deadline_countdown(i64::MIN, now, FeedCardTone::Critical, true);
        assert_eq!(min_lbl, "已过期");
        assert_eq!(min_tier, DeadlineUrgency::Expired);

        let (max_lbl, max_tier) =
            format_deadline_countdown(i64::MAX, i64::MIN, FeedCardTone::Info, false);
        assert!(!max_lbl.is_empty());
        assert_ne!(max_tier, DeadlineUrgency::Expired);

        let parts = compute_deadline_calendar_parts(i64::MAX, None, None, None, None);
        assert_eq!(parts.month_label, "Due");
        assert_eq!(parts.day_number, "!");
    }
}
