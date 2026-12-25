//! Two-level Bot Activity UI:
//! 1. **Topic Summary List** (date-grouped summarized cards with status prefix + filter bar),
//! 2. **Topic Detail Timeline** (back/reply/more header + topic summary + vertical connected `进度` flow).

use chrono::{Datelike, Local, Timelike, Utc};
use fabushi_ui_specs::contracts::activity::{
    ActivityFilterKind, ActivityStatusTone, ActivityTopicIconKind, classify_activity_status_tone,
    classify_activity_topic_icon, classify_activity_topic_status, format_activity_day_bucket_ymd,
    format_activity_step_timestamp_parts, format_activity_topic_clipboard_text,
    truncate_activity_preview,
};
use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::i18n::tr_str;
use crate::theme::assets::{IconName, tg_icon_rgba};
use crate::theme::openbot_palette::OpenBotPalette;
use crate::theme::palette::TdesktopThemePalette;
use crate::views::ContextInspector;
use crate::views::drawer::inspector_tabs::{
    BotFusionActivityTopic, BotFusionStepItem, InspectorAction, OpenBotInspectorAction,
};
use crate::views::stage::openbot_stage_chrome::{OpenBotStageIcon, openbot_stage_icon};

const DEFAULT_VISIBLE_TOPICS: usize = 6;

fn rgba_alpha(c: Rgba, alpha: f32) -> Rgba {
    Rgba {
        r: c.r,
        g: c.g,
        b: c.b,
        a: alpha,
    }
}

fn local_ymd_hm(ts_ms: i64) -> Option<((i32, u32, u32), u32, u32)> {
    if ts_ms <= 0 {
        return None;
    }
    let dt = chrono::DateTime::<Utc>::from_timestamp_millis(ts_ms)?.with_timezone(&Local);
    Some(((dt.year(), dt.month(), dt.day()), dt.hour(), dt.minute()))
}

pub fn format_topic_day_bucket(
    ts_ms: i64,
    now_local: chrono::DateTime<Local>,
    is_zh: bool,
) -> String {
    let Some((ymd, _, _)) = local_ymd_hm(ts_ms) else {
        return if is_zh { "近期" } else { "Recent" }.to_string();
    };
    let today_date = now_local.date_naive();
    let today_ymd = (today_date.year(), today_date.month(), today_date.day());
    let yest_ymd = today_date
        .pred_opt()
        .map(|d| (d.year(), d.month(), d.day()));
    format_activity_day_bucket_ymd(ymd, today_ymd, yest_ymd, is_zh)
}

pub fn status_tone_color(tone: ActivityStatusTone, ob: &OpenBotPalette) -> Rgba {
    match tone {
        ActivityStatusTone::NeedsInput => ob.warning(),
        ActivityStatusTone::Active => rgb(0x0A84FF).into(),
        ActivityStatusTone::Failed => ob.danger(),
        ActivityStatusTone::Completed => ob.text_muted(),
    }
}

/// Renders the rounded-square topic thumbnail icon (matching the reference Activity list & detail).
pub fn render_activity_topic_icon(
    topic: &BotFusionActivityTopic,
    size_px: f32,
    is_dark: bool,
    ob: &OpenBotPalette,
    panel_bg: Rgba,
) -> AnyElement {
    let icon_kind = classify_activity_topic_icon(
        &topic.kind,
        &topic.title,
        &topic.summary,
        topic.source_ref.as_deref(),
    );
    let tone = classify_activity_status_tone(&topic.status);
    let (stage_icon, accent_rgb) = match icon_kind {
        ActivityTopicIconKind::Browser => (OpenBotStageIcon::Globe, 0x38BDF8u32),
        ActivityTopicIconKind::Computer => (OpenBotStageIcon::Laptop, 0x34D399u32),
        ActivityTopicIconKind::Terminal => (OpenBotStageIcon::Terminal, 0xA78BFAu32),
        ActivityTopicIconKind::Workflow => (OpenBotStageIcon::Workflow, 0x818CF8u32),
        ActivityTopicIconKind::Routine => (OpenBotStageIcon::CalendarClock, 0xF59E0Bu32),
        ActivityTopicIconKind::Memory => (OpenBotStageIcon::Brain, 0xC084FCu32),
        ActivityTopicIconKind::Skill => (OpenBotStageIcon::Puzzle, 0x2DD4BFu32),
        ActivityTopicIconKind::Checkpoint => (OpenBotStageIcon::ShieldCheck, 0xF59E0Bu32),
        ActivityTopicIconKind::Document => (OpenBotStageIcon::FileText, 0x60A5FAu32),
        ActivityTopicIconKind::General => (OpenBotStageIcon::Sparkles, 0x94A3B8u32),
    };
    let accent: Rgba = rgb(accent_rgb).into();
    let tile_bg: Rgba = if is_dark {
        rgba_alpha(accent, 0.14)
    } else {
        rgba_alpha(accent, 0.11)
    };
    let tile_border: Rgba = if is_dark {
        Rgba {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 0.08,
        }
    } else {
        Rgba {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.06,
        }
    };
    let icon_fg: Rgba = if is_dark {
        accent
    } else {
        // Slightly richer contrast on light surfaces
        Rgba {
            r: accent.r * 0.78,
            g: accent.g * 0.78,
            b: accent.b * 0.78,
            a: 1.0,
        }
    };
    let dot_color = match tone {
        ActivityStatusTone::NeedsInput => Some(ob.warning()),
        ActivityStatusTone::Active => Some(Rgba::from(rgb(0x0A84FF))),
        ActivityStatusTone::Failed => Some(ob.danger()),
        ActivityStatusTone::Completed => None,
    };

    div()
        .relative()
        .w(px(size_px))
        .h(px(size_px))
        .rounded(px(10.0))
        .bg(tile_bg)
        .border_1()
        .border_color(tile_border)
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(openbot_stage_icon(stage_icon, size_px * 0.46, icon_fg))
        .when_some(dot_color, |tile, dot| {
            tile.child(
                div()
                    .absolute()
                    .right(px(-2.0))
                    .bottom(px(-2.0))
                    .w(px(9.0))
                    .h(px(9.0))
                    .rounded_full()
                    .bg(dot)
                    .border_2()
                    .border_color(panel_bg),
            )
        })
        .into_any_element()
}

/// Renders a crisp 3-bar descending filter icon (`≡`) matching the reference Activity header.
pub fn render_filter_bars_icon(color: Rgba) -> AnyElement {
    div()
        .w(px(14.0))
        .h(px(12.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(2.5))
        .child(div().w(px(13.0)).h(px(1.5)).rounded_full().bg(color))
        .child(div().w(px(9.0)).h(px(1.5)).rounded_full().bg(color))
        .child(div().w(px(5.0)).h(px(1.5)).rounded_full().bg(color))
        .into_any_element()
}

/// Renders the inline `status · summary` 2-line preview with semantic status highlighting.
pub fn render_topic_status_summary_line(
    topic: &BotFusionActivityTopic,
    is_zh: bool,
    ob: &OpenBotPalette,
    font_size: f32,
) -> AnyElement {
    let multi_step_active = topic.steps.len() >= 2;
    let (tone, status_label) = classify_activity_topic_status(&topic.status, is_zh, multi_step_active);
    let status_color = status_tone_color(tone, ob);
    let preview_budget = if is_zh { 52 } else { 96 };
    let clean_summary = truncate_activity_preview(&topic.summary, preview_budget);
    let full_text = if clean_summary.is_empty() {
        let step_cnt = topic.steps.len();
        if step_cnt > 0 {
            if is_zh {
                format!("{status_label} · 共 {step_cnt} 个执行步骤")
            } else {
                format!("{status_label} · {step_cnt} steps")
            }
        } else {
            status_label.to_string()
        }
    } else {
        format!("{status_label} · {clean_summary}")
    };

    let status_end = status_label.len();
    let highlights = vec![(
        0..status_end,
        HighlightStyle {
            color: Some(status_color.into()),
            font_weight: if tone == ActivityStatusTone::NeedsInput || tone == ActivityStatusTone::Failed {
                Some(FontWeight::MEDIUM)
            } else {
                None
            },
            ..Default::default()
        },
    )];

    div()
        .w_full()
        .min_w(px(0.0))
        .text_size(px(font_size))
        .line_height(px(font_size + 4.5))
        .text_color(ob.text_muted())
        .child(StyledText::new(full_text).with_highlights(highlights))
        .into_any_element()
}

/// Renders the summarized two-level Activity Topic list section inside Bot Profile Tab 0.
pub fn render_bot_activity_topics_section(
    inspector: &ContextInspector,
    ob: &OpenBotPalette,
    is_dark: bool,
    dot_surface: Rgba,
    dot_surface_hover: Rgba,
    dot_pill_active: Rgba,
    dot_border: Rgba,
    dot_panel_bg: Rgba,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let is_zh = lang.starts_with("zh");
    let collapsed = inspector.is_section_collapsed("muse-bot-activity");
    let topics = &inspector.bot_fusion.activity_topics;
    let active_filter = inspector.activity_filter;
    let filter_open = inspector.activity_filter_menu_open;
    let filter_active = active_filter != ActivityFilterKind::All;

    let filtered: Vec<&BotFusionActivityTopic> = topics
        .iter()
        .filter(|t| active_filter.matches_status(&t.status))
        .collect();

    let header = div()
        .w_full()
        .px(px(4.0))
        .py(px(4.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .child(
            div()
                .id("muse-sec-activity-hdr")
                .flex_1()
                .min_w(px(0.0))
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(6.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_section("muse-bot-activity");
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(tr_str(lang, "活动", "Activity")),
                )
                .when(filter_active, |row| {
                    row.child(
                        div()
                            .px(px(6.0))
                            .py(px(1.5))
                            .rounded_full()
                            .bg(dot_pill_active)
                            .border_1()
                            .border_color(dot_border)
                            .text_size(px(10.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_secondary())
                            .child(active_filter.label(is_zh)),
                    )
                })
                .child(openbot_stage_icon(
                    if collapsed {
                        OpenBotStageIcon::ChevronRight
                    } else {
                        OpenBotStageIcon::ChevronDown
                    },
                    12.5,
                    ob.text_muted(),
                )),
        )
        .when(!collapsed && !topics.is_empty(), |row| {
            let filter_btn_bg = if filter_open || filter_active {
                dot_pill_active
            } else {
                Rgba::default()
            };
            let filter_icon_fg = if filter_open || filter_active {
                ob.text_primary()
            } else {
                ob.text_muted()
            };
            row.child(
                div()
                    .id("bot-activity-filter-toggle")
                    .cursor_pointer()
                    .w(px(26.0))
                    .h(px(26.0))
                    .rounded(px(7.0))
                    .bg(filter_btn_bg)
                    .hover(move |s| s.bg(dot_surface_hover))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.activity_filter_menu_open = !this.activity_filter_menu_open;
                            cx.notify();
                        }),
                    )
                    .child(render_filter_bars_icon(filter_icon_fg)),
            )
        });

    let mut sec = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(header);

    if collapsed {
        return sec.into_any_element();
    }

    if filter_open && !topics.is_empty() {
        let mut pills = div()
            .id("bot-activity-filter-pills")
            .w_full()
            .px(px(2.0))
            .pb(px(4.0))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(4.0));
        for kind in ActivityFilterKind::ALL_VARIANTS {
            let count = topics
                .iter()
                .filter(|t| kind.matches_status(&t.status))
                .count();
            if kind != ActivityFilterKind::All && count == 0 && kind != active_filter {
                continue;
            }
            let selected = active_filter == kind;
            let pill_label = if kind == ActivityFilterKind::All {
                kind.label(is_zh).to_string()
            } else {
                format!("{} {count}", kind.label(is_zh))
            };
            pills = pills.child(
                div()
                    .id(SharedString::from(format!("bot-activity-filter-{kind:?}")))
                    .cursor_pointer()
                    .px(px(8.5))
                    .py(px(3.0))
                    .rounded_full()
                    .bg(if selected {
                        dot_pill_active
                    } else {
                        dot_surface
                    })
                    .border_1()
                    .border_color(dot_border)
                    .hover(move |s| s.bg(dot_surface_hover))
                    .text_size(px(11.0))
                    .font_weight(if selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if selected {
                        ob.text_primary()
                    } else {
                        ob.text_secondary()
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.activity_filter = kind;
                            this.activity_show_all_topics = false;
                            cx.notify();
                        }),
                    )
                    .child(pill_label),
            );
        }
        sec = sec.child(pills);
    }

    if topics.is_empty() {
        sec = sec.child(
            div()
                .id("muse-recent-steps-empty")
                .w_full()
                .px(px(12.0))
                .py(px(10.0))
                .rounded(px(12.0))
                .bg(dot_surface)
                .border_1()
                .border_color(dot_border)
                .text_size(px(12.0))
                .text_color(ob.text_muted())
                .child(tr_str(
                    lang,
                    "暂无活动主题，对话执行任务或运行自动化后将自动总结在此",
                    "No activity topics yet. Tasks and scheduled runs will be summarized here.",
                )),
        );
        return sec.into_any_element();
    }

    if filtered.is_empty() {
        sec = sec.child(
            div()
                .id("bot-activity-filter-empty")
                .w_full()
                .px(px(12.0))
                .py(px(10.0))
                .rounded(px(12.0))
                .bg(dot_surface)
                .border_1()
                .border_color(dot_border)
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(ob.text_muted())
                        .child(tr_str(
                            lang,
                            "当前筛选条件下暂无活动",
                            "No activities match this filter.",
                        )),
                )
                .child(
                    div()
                        .id("bot-activity-filter-reset")
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded_full()
                        .bg(dot_pill_active)
                        .text_size(px(11.0))
                        .text_color(ob.text_primary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.activity_filter = ActivityFilterKind::All;
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "查看全部", "Show all")),
                ),
        );
        return sec.into_any_element();
    }

    let now_local = Local::now();
    let max_visible = if inspector.activity_show_all_topics {
        filtered.len()
    } else {
        DEFAULT_VISIBLE_TOPICS.min(filtered.len())
    };
    let mut last_bucket: Option<String> = None;

    for (idx, topic) in filtered.iter().take(max_visible).enumerate() {
        let day_bucket = format_topic_day_bucket(topic.updated_at_ms, now_local, is_zh);
        if last_bucket.as_deref() != Some(day_bucket.as_str()) {
            sec = sec.child(
                div()
                    .id(SharedString::from(format!("muse-recent-day-{idx}")))
                    .w_full()
                    .px(px(8.0))
                    .pt(px(if idx == 0 { 2.0 } else { 8.0 }))
                    .pb(px(2.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ob.text_muted())
                    .child(day_bucket.clone()),
            );
            last_bucket = Some(day_bucket);
        }

        let topic_id_click = topic.topic_id.clone();
        sec = sec.child(
            div()
                .id(SharedString::from(format!("bot-activity-topic-{idx}")))
                .w_full()
                .min_w(px(0.0))
                .px(px(8.0))
                .py(px(8.5))
                .rounded(px(12.0))
                .cursor_pointer()
                .hover(move |s| s.bg(dot_surface_hover))
                .flex()
                .items_start()
                .gap(px(11.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.open_activity_topic_detail(topic_id_click.clone());
                        cx.notify();
                    }),
                )
                .child(render_activity_topic_icon(
                    topic,
                    38.0,
                    is_dark,
                    ob,
                    dot_panel_bg,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.5))
                        .child(
                            div()
                                .w_full()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .child(
                                    div()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(topic.title.clone()),
                                )
                                .when(topic.is_scheduled, |row| {
                                    row.child(div().flex_shrink_0().child(openbot_stage_icon(
                                        OpenBotStageIcon::CalendarClock,
                                        11.5,
                                        ob.text_muted(),
                                    )))
                                }),
                        )
                        .child(render_topic_status_summary_line(topic, is_zh, ob, 11.5)),
                ),
        );
    }

    if filtered.len() > DEFAULT_VISIBLE_TOPICS {
        let remaining = filtered.len().saturating_sub(DEFAULT_VISIBLE_TOPICS);
        let toggle_label = if inspector.activity_show_all_topics {
            tr_str(lang, "收起较早活动", "Show fewer").to_string()
        } else if is_zh {
            format!("查看全部活动（还有 {remaining} 项）")
        } else {
            format!("Show all activities ({remaining} more)")
        };
        sec = sec.child(
            div()
                .id("bot-activity-toggle-all")
                .cursor_pointer()
                .w_full()
                .py(px(6.0))
                .rounded(px(8.0))
                .hover(move |s| s.bg(dot_surface_hover))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ob.text_secondary())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.activity_show_all_topics = !this.activity_show_all_topics;
                        cx.notify();
                    }),
                )
                .child(toggle_label),
        );
    }

    sec.into_any_element()
}

/// Renders the custom minimalist header bar for `OpenBotSettingsSubpage::ActivityDetail`
/// matching Image 2: circular `<` back button on the left, `↩` reply + `•••` menu on the right.
pub fn render_bot_activity_detail_header(
    inspector: &ContextInspector,
    pal: TdesktopThemePalette,
    _lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let is_dark = pal.mode.is_dark();
    let is_floating = inspector.floating_card_mode;
    let btn_bg: Rgba = if is_dark {
        Rgba {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 0.08,
        }
    } else {
        Rgba {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.05,
        }
    };
    let btn_hover: Rgba = if is_dark {
        Rgba {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 0.14,
        }
    } else {
        Rgba {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.09,
        }
    };

    let selected_topic = find_selected_activity_topic(inspector);
    let reply_payload = selected_topic.map(|t| (t.title.clone(), t.summary.clone()));
    let menu_open = inspector.activity_detail_menu_open;

    div()
        .id("bot-activity-detail-header")
        .h(px(48.0))
        .flex_shrink_0()
        .px(px(14.0))
        .flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .id("inspector-breadcrumb-root")
                .cursor_pointer()
                .w(px(30.0))
                .h(px(30.0))
                .rounded_full()
                .bg(btn_bg)
                .hover(move |s| s.bg(btn_hover))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.navigate_back_subpage();
                        cx.notify();
                    }),
                )
                .child(tg_icon_rgba(IconName::BackArrow, 14.0, ob.text_primary())),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .when_some(reply_payload, |row, (title, summary)| {
                    row.child(
                        div()
                            .id("bot-activity-detail-reply-btn")
                            .cursor_pointer()
                            .w(px(30.0))
                            .h(px(30.0))
                            .rounded_full()
                            .hover(move |s| s.bg(btn_hover))
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.activity_detail_menu_open = false;
                                    this.pending_openbot_action =
                                        Some(OpenBotInspectorAction::FollowUpActivityTopic {
                                            title: title.clone(),
                                            summary: summary.clone(),
                                        });
                                    cx.notify();
                                }),
                            )
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::Reply,
                                15.0,
                                ob.text_secondary(),
                            )),
                    )
                })
                .when(selected_topic.is_some(), |row| {
                    row.child(
                        div()
                            .id("bot-activity-detail-more-btn")
                            .cursor_pointer()
                            .w(px(30.0))
                            .h(px(30.0))
                            .rounded_full()
                            .bg(if menu_open { btn_bg } else { Rgba::default() })
                            .hover(move |s| s.bg(btn_hover))
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.activity_detail_menu_open =
                                        !this.activity_detail_menu_open;
                                    cx.notify();
                                }),
                            )
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::MoreHorizontal,
                                15.0,
                                if menu_open {
                                    ob.text_primary()
                                } else {
                                    ob.text_secondary()
                                },
                            )),
                    )
                })
                .when(is_floating, |row| {
                    row.child(
                        div()
                            .id("floating-profile-subpage-close-btn")
                            .cursor_pointer()
                            .w(px(30.0))
                            .h(px(30.0))
                            .rounded_full()
                            .hover(move |s| s.bg(btn_hover))
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.activity_detail_menu_open = false;
                                    this.pending_openbot_action =
                                        Some(OpenBotInspectorAction::CloseFloatingProfileCard);
                                    cx.notify();
                                }),
                            )
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::Close,
                                14.0,
                                ob.text_muted(),
                            )),
                    )
                }),
        )
        .into_any_element()
}

/// Renders the chronological step timeline list (reusable across Bot Profile detail & Companion Activity).
pub fn render_activity_chronological_timeline(
    steps: &[BotFusionStepItem],
    is_dark: bool,
    is_zh: bool,
    ob: &OpenBotPalette,
    id_prefix: &'static str,
) -> AnyElement {
    let rail_color: Rgba = if is_dark {
        Rgba {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 0.14,
        }
    } else {
        Rgba {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.12,
        }
    };
    let done_circle_bg: Rgba = if is_dark {
        rgb(0xEAEAEF).into()
    } else {
        rgb(0x1C1C1E).into()
    };
    let done_check_fg: Rgba = if is_dark {
        rgb(0x1C1C1E).into()
    } else {
        rgb(0xFFFFFF).into()
    };
    let active_ring_color: Rgba = if is_dark {
        rgb(0xC7C7CC).into()
    } else {
        rgb(0x636366).into()
    };

    let mut list = div().w_full().flex().flex_col();
    let total = steps.len();
    let mut prev_ymd: Option<(i32, u32, u32)> = None;

    for (idx, step) in steps.iter().enumerate() {
        let is_last = idx + 1 >= total;
        let tone = classify_activity_status_tone(&step.status);
        let time_label = local_ymd_hm(step.created_at_ms).map(|(ymd, hour, minute)| {
            let formatted = format_activity_step_timestamp_parts(ymd, hour, minute, prev_ymd, is_zh);
            prev_ymd = Some(ymd);
            formatted
        });

        let node: AnyElement = match tone {
            ActivityStatusTone::Completed => div()
                .mt(px(2.0))
                .w(px(16.0))
                .h(px(16.0))
                .rounded_full()
                .bg(done_circle_bg)
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(openbot_stage_icon(
                    OpenBotStageIcon::Check,
                    10.0,
                    done_check_fg,
                ))
                .into_any_element(),
            ActivityStatusTone::Active => div()
                .mt(px(2.0))
                .w(px(16.0))
                .h(px(16.0))
                .rounded_full()
                .border_2()
                .border_color(active_ring_color)
                .flex_shrink_0()
                .into_any_element(),
            ActivityStatusTone::NeedsInput => div()
                .mt(px(2.0))
                .w(px(16.0))
                .h(px(16.0))
                .rounded_full()
                .bg(ob.warning())
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(openbot_stage_icon(
                    OpenBotStageIcon::Pause,
                    9.0,
                    rgb(0x1C1C1E).into(),
                ))
                .into_any_element(),
            ActivityStatusTone::Failed => div()
                .mt(px(2.0))
                .w(px(16.0))
                .h(px(16.0))
                .rounded_full()
                .bg(ob.danger())
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(openbot_stage_icon(
                    OpenBotStageIcon::Close,
                    9.5,
                    rgb(0xFFFFFF).into(),
                ))
                .into_any_element(),
        };

        let detail_color = match tone {
            ActivityStatusTone::Failed => rgba_alpha(ob.danger(), 0.92),
            ActivityStatusTone::NeedsInput => ob.warning(),
            _ => ob.text_muted(),
        };

        list = list.child(
            div()
                .id(SharedString::from(format!("{id_prefix}-step-{idx}")))
                .w_full()
                .min_w(px(0.0))
                .flex()
                .gap(px(11.0))
                .child(
                    div()
                        .w(px(18.0))
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .items_center()
                        .child(node)
                        .when(!is_last, |rail| {
                            rail.child(
                                div()
                                    .flex_1()
                                    .w(px(1.5))
                                    .min_h(px(14.0))
                                    .my(px(4.0))
                                    .bg(rail_color),
                            )
                        }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .pb(px(if is_last { 4.0 } else { 15.0 }))
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .child(
                            div()
                                .w_full()
                                .min_w(px(0.0))
                                .text_size(px(13.0))
                                .line_height(px(18.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(step.label.clone()),
                        )
                        .when(!step.detail.trim().is_empty(), |col| {
                            col.child(
                                div()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .text_size(px(12.0))
                                    .line_height(px(17.5))
                                    .text_color(detail_color)
                                    .child(step.detail.clone()),
                            )
                        })
                        .when_some(time_label, |col, ts_str| {
                            col.child(
                                div()
                                    .pt(px(1.0))
                                    .text_size(px(11.0))
                                    .text_color(ob.text_dim())
                                    .child(ts_str),
                            )
                        }),
                ),
        );
    }

    list.into_any_element()
}

fn find_selected_activity_topic(inspector: &ContextInspector) -> Option<&BotFusionActivityTopic> {
    let target_id = inspector.selected_activity_topic_id.as_deref()?;
    inspector
        .bot_fusion
        .activity_topics
        .iter()
        .find(|t| t.topic_id == target_id)
}

/// Renders the full Activity Detail drill-down view (`OpenBotSettingsSubpage::ActivityDetail`)
/// modeled on Image 2: topic icon + title + summary paragraph + `进度` vertical step flow.
pub fn render_bot_activity_detail_subpage(
    inspector: &ContextInspector,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let is_dark = pal.mode.is_dark();
    let is_zh = lang.starts_with("zh");
    let panel_bg: Rgba = if is_dark {
        rgb(0x1C1C1E).into()
    } else {
        rgb(0xFFFFFF).into()
    };
    let surface_bg: Rgba = if is_dark {
        rgb(0x26262A).into()
    } else {
        rgb(0xF4F4F6).into()
    };
    let surface_hover: Rgba = if is_dark {
        rgb(0x303036).into()
    } else {
        rgb(0xEAEAEF).into()
    };
    let hairline: Rgba = if is_dark {
        Rgba {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 0.09,
        }
    } else {
        Rgba {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.08,
        }
    };

    let Some(topic) = find_selected_activity_topic(inspector) else {
        return div()
            .w_full()
            .py(px(24.0))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(10.0))
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(ob.text_muted())
                    .child(tr_str(
                        lang,
                        "该活动记录已被移除或已归档",
                        "This activity record is no longer available.",
                    )),
            )
            .child(
                div()
                    .id("bot-activity-missing-back")
                    .cursor_pointer()
                    .px(px(12.0))
                    .py(px(5.0))
                    .rounded_full()
                    .bg(surface_bg)
                    .hover(move |s| s.bg(surface_hover))
                    .text_size(px(12.0))
                    .text_color(ob.text_primary())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.navigate_back_subpage();
                            cx.notify();
                        }),
                    )
                    .child(tr_str(lang, "返回活动列表", "Back to Activity")),
            )
            .into_any_element();
    };

    let (tone, status_label) =
        classify_activity_topic_status(&topic.status, is_zh, topic.steps.len() >= 2);
    let status_fg = status_tone_color(tone, &ob);

    // Pre-build clipboard payload for the `•••` menu
    let mut clip_steps: Vec<(String, String, String, String)> = Vec::with_capacity(topic.steps.len());
    let mut clip_prev_ymd: Option<(i32, u32, u32)> = None;
    for st in &topic.steps {
        let ts_s = local_ymd_hm(st.created_at_ms)
            .map(|(ymd, h, m)| {
                let s = format_activity_step_timestamp_parts(ymd, h, m, clip_prev_ymd, is_zh);
                clip_prev_ymd = Some(ymd);
                s
            })
            .unwrap_or_default();
        clip_steps.push((
            st.status.clone(),
            st.label.clone(),
            st.detail.clone(),
            ts_s,
        ));
    }
    let clipboard_text = format_activity_topic_clipboard_text(
        &topic.title,
        status_label,
        &topic.summary,
        &clip_steps,
        is_zh,
    );
    let follow_title = topic.title.clone();
    let follow_summary = topic.summary.clone();
    let delete_topic_id = topic.topic_id.clone();
    let delete_event_ids: Vec<String> = topic
        .steps
        .iter()
        .map(|s| s.event_id.clone())
        .filter(|id| !id.trim().is_empty())
        .collect();

    // Synthesize a single step fallback if an explicit topic has zero recorded child steps yet.
    let fallback_steps: Vec<BotFusionStepItem>;
    let timeline_steps: &[BotFusionStepItem] = if topic.steps.is_empty() {
        fallback_steps = vec![BotFusionStepItem {
            event_id: String::new(),
            label: if is_zh {
                "任务已发起".to_string()
            } else {
                "Task initiated".to_string()
            },
            status: topic.status.clone(),
            detail: topic.summary.clone(),
            kind: topic.kind.clone(),
            created_at_ms: topic.created_at_ms,
        }];
        &fallback_steps
    } else {
        &topic.steps
    };

    let mut root = div()
        .id("bot-activity-detail-body")
        .relative()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(12.0));

    // Inline dropdown menu for the header `•••` button
    if inspector.activity_detail_menu_open {
        let menu_bg: Rgba = if is_dark {
            rgb(0x28282C).into()
        } else {
            rgb(0xFFFFFF).into()
        };
        let danger_hover = rgba_alpha(ob.danger(), 0.12);
        root = root.child(
            div()
                .id("bot-activity-detail-more-menu")
                .w_full()
                .p(px(4.0))
                .rounded(px(11.0))
                .bg(menu_bg)
                .border_1()
                .border_color(hairline)
                .shadow_sm()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .id("bot-activity-menu-copy")
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .hover(move |s| s.bg(surface_hover))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .text_size(px(12.0))
                        .text_color(ob.text_primary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.activity_detail_menu_open = false;
                                this.pending_action =
                                    Some(InspectorAction::CopyText(clipboard_text.clone()));
                                let msg = tr_str(&this.language_id, "已复制活动流程", "Copied timeline")
                                    .to_string();
                                this.show_copied_feedback(msg, cx);
                                cx.notify();
                            }),
                        )
                        .child(openbot_stage_icon(
                            OpenBotStageIcon::Copy,
                            13.0,
                            ob.text_secondary(),
                        ))
                        .child(tr_str(lang, "复制摘要与流程", "Copy summary & timeline")),
                )
                .child(
                    div()
                        .id("bot-activity-menu-followup")
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .hover(move |s| s.bg(surface_hover))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .text_size(px(12.0))
                        .text_color(ob.text_primary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.activity_detail_menu_open = false;
                                this.pending_openbot_action =
                                    Some(OpenBotInspectorAction::FollowUpActivityTopic {
                                        title: follow_title.clone(),
                                        summary: follow_summary.clone(),
                                    });
                                cx.notify();
                            }),
                        )
                        .child(openbot_stage_icon(
                            OpenBotStageIcon::Reply,
                            13.0,
                            ob.text_secondary(),
                        ))
                        .child(tr_str(lang, "在对话中继续跟进", "Follow up in chat")),
                )
                .child(
                    div()
                        .id("bot-activity-menu-delete")
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .hover(move |s| s.bg(danger_hover))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .text_size(px(12.0))
                        .text_color(ob.danger())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.activity_detail_menu_open = false;
                                this.pending_openbot_action =
                                    Some(OpenBotInspectorAction::DeleteActivityTopic {
                                        topic_id: delete_topic_id.clone(),
                                        event_ids: delete_event_ids.clone(),
                                    });
                                this.navigate_back_subpage();
                                cx.notify();
                            }),
                        )
                        .child(openbot_stage_icon(
                            OpenBotStageIcon::Trash,
                            13.0,
                            ob.danger(),
                        ))
                        .child(tr_str(lang, "删除此活动记录", "Delete activity")),
                ),
        );
    }

    // Topic Hero Row (Rounded Square Icon + Bold Multi-line Title)
    root = root.child(
        div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .items_center()
            .gap(px(12.0))
            .child(render_activity_topic_icon(topic, 42.0, is_dark, &ob, panel_bg))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(15.0))
                    .line_height(px(21.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.text_primary())
                    .child(topic.title.clone()),
            ),
    );

    // Topic Summary Paragraph (matching Image 2 directly below the title)
    if !topic.summary.trim().is_empty() {
        root = root.child(
            div()
                .w_full()
                .min_w(px(0.0))
                .text_size(px(12.5))
                .line_height(px(19.0))
                .text_color(ob.text_secondary())
                .child(topic.summary.clone()),
        );
    }

    // Compact metadata pill strip (status + optional scheduled badge + step count)
    root = root.child(
        div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .px(px(8.0))
                    .py(px(2.5))
                    .rounded_full()
                    .bg(if tone == ActivityStatusTone::Completed {
                        surface_bg
                    } else {
                        rgba_alpha(status_fg, 0.14)
                    })
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(status_fg)
                    .child(status_label),
            )
            .when(topic.is_scheduled, |row| {
                row.child(
                    div()
                        .px(px(8.0))
                        .py(px(2.5))
                        .rounded_full()
                        .bg(surface_bg)
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(px(11.0))
                        .text_color(ob.text_muted())
                        .child(openbot_stage_icon(
                            OpenBotStageIcon::CalendarClock,
                            11.0,
                            ob.text_muted(),
                        ))
                        .child(tr_str(lang, "定时任务", "Scheduled")),
                )
            })
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(ob.text_dim())
                    .child(if is_zh {
                        format!("共 {} 步", timeline_steps.len())
                    } else {
                        format!("{} steps", timeline_steps.len())
                    }),
            ),
    );

    // Divider & `进度` Section Header
    root = root
        .child(div().w_full().h(px(1.0)).bg(hairline))
        .child(
            div()
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ob.text_primary())
                .child(tr_str(lang, "进度", "Progress")),
        )
        .child(render_activity_chronological_timeline(
            timeline_steps,
            is_dark,
            is_zh,
            &ob,
            "bot-activity-detail",
        ));

    root.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::drawer::inspector_tabs::OpenBotSettingsSubpage;
    use chrono::TimeZone;

    #[std::prelude::v1::test]
    fn inspector_activity_topic_drilldown_and_back_navigation() {
        let mut insp = ContextInspector::new();
        assert_eq!(insp.openbot_subpage, None);
        assert_eq!(insp.selected_activity_topic_id, None);
        assert_eq!(insp.activity_filter, ActivityFilterKind::All);

        insp.activity_filter_menu_open = true;
        insp.open_activity_topic_detail("turn:42:7".to_string());
        assert_eq!(
            insp.openbot_subpage,
            Some(OpenBotSettingsSubpage::ActivityDetail)
        );
        assert_eq!(
            insp.selected_activity_topic_id.as_deref(),
            Some("turn:42:7")
        );
        assert!(!insp.activity_filter_menu_open);

        insp.activity_detail_menu_open = true;
        assert!(insp.navigate_back_subpage());
        assert_eq!(insp.openbot_subpage, None);
        assert_eq!(insp.selected_activity_topic_id, None);
        assert!(!insp.activity_detail_menu_open);
    }

    #[std::prelude::v1::test]
    fn topic_day_bucket_formats_today_yesterday_and_earlier() {
        let now_local = Local
            .with_ymd_and_hms(2026, 12, 12, 20, 0, 0)
            .single()
            .expect("valid now");
        let today = Local
            .with_ymd_and_hms(2026, 12, 12, 9, 15, 0)
            .single()
            .unwrap();
        let yest = Local
            .with_ymd_and_hms(2026, 12, 11, 22, 0, 0)
            .single()
            .unwrap();
        let earlier = Local
            .with_ymd_and_hms(2026, 11, 30, 8, 0, 0)
            .single()
            .unwrap();

        assert_eq!(format_topic_day_bucket(today.timestamp_millis(), now_local, true), "今天");
        assert_eq!(format_topic_day_bucket(today.timestamp_millis(), now_local, false), "Today");
        assert_eq!(format_topic_day_bucket(yest.timestamp_millis(), now_local, true), "昨天");
        assert_eq!(format_topic_day_bucket(yest.timestamp_millis(), now_local, false), "Yesterday");
        assert_eq!(format_topic_day_bucket(earlier.timestamp_millis(), now_local, true), "11月30日");
        assert_eq!(format_topic_day_bucket(earlier.timestamp_millis(), now_local, false), "Nov 30");
    }
}
