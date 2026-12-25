//! GPUI Master-Detail Renderer for the unified Fabushi Automations Studio (`automations_studio`).
//!
//! Surpasses node-graph canvas sprawl with an ultra-high-information-density Master-Detail layout:
//! - Left Master Pane: search, filter pills (`全部` / `0-Token 脚本/插件` / `AI 智能任务` / `待接管`),
//!   automation cards with mode/schedule/last-run/token telemetry, `+ 新建自动化`, and `📦 导入插件 (.zip)`.
//! - Right Detail & Run Timeline Pane: header controls, Schedule & Delivery card, mode-aware execution
//!   body (AI prompt + permissions vs Vertical Linear Step Cards with PEP 723 / Vault secret chips /
//!   exit code legend), and full-text Run History Timeline with inline human takeover & AI self-heal actions.

use std::rc::Rc;

use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::i18n::tr_str;
use crate::theme::openbot_palette::{OpenBotColorScheme, OpenBotPalette};

use super::automations_studio::{
    AutomationDeliveryMode, AutomationEntry, AutomationFilterTab, AutomationInputTarget,
    AutomationRunBadge, AutomationRunTimelineItem, AutomationSchedulePreset,
    AutomationStudioAction, AutomationsStudioState,
};
use super::workflow_canvas::pal_rgba;

#[derive(Clone, Copy)]
struct StudioColors {
    bg_frame: Rgba,
    bg_sidebar: Rgba,
    bg_card: Rgba,
    bg_input: Rgba,
    bg_hover: Rgba,
    border: Rgba,
    border_strong: Rgba,
    text_pri: Rgba,
    text_sec: Rgba,
    text_mut: Rgba,
    accent: Rgba,
    accent_soft: Rgba,
    teal: Rgba,
    teal_soft: Rgba,
    indigo: Rgba,
    indigo_soft: Rgba,
    green: Rgba,
    green_soft: Rgba,
    amber: Rgba,
    amber_soft: Rgba,
    danger: Rgba,
    danger_soft: Rgba,
    slate_soft: Rgba,
    on_accent: Rgba,
}

impl StudioColors {
    fn from_palette(palette: &OpenBotPalette) -> Self {
        let is_dark = palette.scheme == OpenBotColorScheme::Dark;
        let bg_frame = pal_rgba(
            palette,
            "--openbot-bg-frame",
            if is_dark { 0x0f1115 } else { 0xf4f5f7 },
        );
        let bg_sidebar = pal_rgba(
            palette,
            "--openbot-bg-surface",
            if is_dark { 0x15181e } else { 0xffffff },
        );
        let bg_card = pal_rgba(
            palette,
            "--openbot-bg-surface-raised",
            if is_dark { 0x1b1f27 } else { 0xffffff },
        );
        let bg_input = if is_dark {
            rgba_hex(0x11141a, 1.0)
        } else {
            rgba_hex(0xf2f4f7, 1.0)
        };
        let bg_hover = pal_rgba(
            palette,
            "--openbot-bg-control-hover",
            if is_dark { 0x242934 } else { 0xeaecef },
        );
        let border = if is_dark {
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
                a: 0.09,
            }
        };
        let border_strong = pal_rgba(
            palette,
            "--openbot-border-strong",
            if is_dark { 0x323846 } else { 0xd0d5dd },
        );
        let text_pri = pal_rgba(
            palette,
            "--openbot-text-primary",
            if is_dark { 0xf8fafc } else { 0x111827 },
        );
        let text_sec = if is_dark {
            rgba_hex(0xb8c0cc, 1.0)
        } else {
            rgba_hex(0x4b5563, 1.0)
        };
        let text_mut = pal_rgba(
            palette,
            "--openbot-text-muted",
            if is_dark { 0x7e8796 } else { 0x6b7280 },
        );
        let accent = pal_rgba(palette, "--openbot-accent", 0x2563eb);
        let teal = rgba_hex(if is_dark { 0x2dd4bf } else { 0x0d9488 }, 1.0);
        let indigo = rgba_hex(if is_dark { 0xa78bfa } else { 0x6d28d9 }, 1.0);
        let green = pal_rgba(palette, "--openbot-success", 0x22c55e);
        let amber = pal_rgba(palette, "--openbot-warning", 0xf59e0b);
        let danger = pal_rgba(palette, "--openbot-danger", 0xef4444);

        Self {
            bg_frame,
            bg_sidebar,
            bg_card,
            bg_input,
            bg_hover,
            border,
            border_strong,
            text_pri,
            text_sec,
            text_mut,
            accent,
            accent_soft: with_alpha(accent, if is_dark { 0.18 } else { 0.12 }),
            teal,
            teal_soft: with_alpha(teal, if is_dark { 0.17 } else { 0.12 }),
            indigo,
            indigo_soft: with_alpha(indigo, if is_dark { 0.18 } else { 0.12 }),
            green,
            green_soft: with_alpha(green, if is_dark { 0.16 } else { 0.12 }),
            amber,
            amber_soft: with_alpha(amber, if is_dark { 0.18 } else { 0.13 }),
            danger,
            danger_soft: with_alpha(danger, if is_dark { 0.16 } else { 0.11 }),
            slate_soft: with_alpha(text_mut, if is_dark { 0.18 } else { 0.13 }),
            on_accent: rgba_hex(0xffffff, 1.0),
        }
    }

    fn badge_palette(&self, badge: AutomationRunBadge) -> (Rgba, Rgba) {
        match badge {
            AutomationRunBadge::Completed => (self.green, self.green_soft),
            AutomationRunBadge::Skipped => (self.teal, self.teal_soft),
            AutomationRunBadge::PausedTakeover | AutomationRunBadge::PausedApproval => {
                (self.amber, self.amber_soft)
            }
            AutomationRunBadge::Running => (self.accent, self.accent_soft),
            AutomationRunBadge::Failed => (self.danger, self.danger_soft),
            AutomationRunBadge::NeverRun => (self.text_mut, self.slate_soft),
        }
    }
}

fn rgba_hex(hex: u32, alpha: f32) -> Rgba {
    Rgba {
        r: ((hex >> 16) & 0xff) as f32 / 255.0,
        g: ((hex >> 8) & 0xff) as f32 / 255.0,
        b: (hex & 0xff) as f32 / 255.0,
        a: alpha,
    }
}

fn with_alpha(c: Rgba, alpha: f32) -> Rgba {
    Rgba { a: alpha, ..c }
}

fn format_timestamp_short(ms: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms)
        .map(|dt| dt.format("%Y-%m-%d %H:%M:%S UTC").to_string())
        .unwrap_or_else(|| format!("{ms}ms"))
}

fn pill_badge(label: impl Into<String>, fg: Rgba, bg: Rgba) -> Div {
    div()
        .px(px(7.0))
        .py(px(2.0))
        .rounded(px(999.0))
        .bg(bg)
        .text_size(px(10.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(fg)
        .child(label.into())
}

fn render_editable_field<V: 'static>(
    id: impl Into<ElementId>,
    label: &str,
    value: &str,
    placeholder: &str,
    target: AutomationInputTarget,
    active: &AutomationInputTarget,
    min_h: f32,
    is_mono: bool,
    c: StudioColors,
    on_action: &Rc<dyn Fn(&mut V, AutomationStudioAction, &mut Context<V>)>,
    cx: &mut Context<V>,
) -> Div {
    let focused = *active == target;
    let display = if value.is_empty() {
        if focused {
            "|".to_string()
        } else {
            placeholder.to_string()
        }
    } else if focused {
        format!("{value}|")
    } else {
        value.to_string()
    };
    let text_col = if value.is_empty() && !focused {
        c.text_mut
    } else {
        c.text_pri
    };
    let act = Rc::clone(on_action);
    div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .flex_1()
        .min_w(px(120.0))
        .when(!label.is_empty(), |el| {
            el.child(
                div()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c.text_sec)
                    .child(label.to_string()),
            )
        })
        .child(
            div()
                .id(id)
                .w_full()
                .min_h(px(min_h))
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(8.0))
                .bg(c.bg_input)
                .border_1()
                .border_color(if focused { c.accent } else { c.border_strong })
                .cursor_text()
                .text_size(px(if is_mono { 11.5 } else { 12.5 }))
                .text_color(text_col)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        act(
                            this,
                            AutomationStudioAction::FocusInput(target.clone()),
                            cx,
                        );
                    }),
                )
                .child(display),
        )
}

/// Renders the primary unified Fabushi Master-Detail Automations Studio view.
pub fn render_automations_studio<V: 'static>(
    state: &AutomationsStudioState,
    palette: &OpenBotPalette,
    lang: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, AutomationStudioAction, &mut Context<V>) + 'static,
) -> Div {
    let on_action: Rc<dyn Fn(&mut V, AutomationStudioAction, &mut Context<V>)> = Rc::new(on_action);
    let c = StudioColors::from_palette(palette);

    let left_pane = render_master_pane(state, c, lang, &on_action, cx);
    let right_pane = render_detail_pane(state, c, lang, &on_action, cx);

    div()
        .flex_1()
        .size_full()
        .min_h(px(0.0))
        .bg(c.bg_frame)
        .flex()
        .flex_row()
        .overflow_hidden()
        .child(left_pane)
        .child(right_pane)
}

fn render_master_pane<V: 'static>(
    state: &AutomationsStudioState,
    c: StudioColors,
    lang: &str,
    on_action: &Rc<dyn Fn(&mut V, AutomationStudioAction, &mut Context<V>)>,
    cx: &mut Context<V>,
) -> Stateful<Div> {
    let is_zh = lang.starts_with("zh");
    let total_count = state.items.len();
    let active_count = state.items.iter().filter(|i| i.enabled).count();
    let takeover_count = state.count_needs_takeover();
    let filtered = state.filtered_items();

    let act_new = Rc::clone(on_action);
    let act_import = Rc::clone(on_action);
    let act_refresh = Rc::clone(on_action);

    let header = div()
        .px(px(14.0))
        .pt(px(14.0))
        .pb(px(10.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .border_b_1()
        .border_color(c.border)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(15.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(c.text_pri)
                                .child(tr_str(lang, "自动化", "Automations")),
                        )
                        .child(pill_badge(
                            format!("{active_count}/{total_count}"),
                            c.text_sec,
                            c.slate_soft,
                        )),
                )
                .child(
                    div()
                        .id("auto-refresh-btn")
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .bg(c.bg_input)
                        .border_1()
                        .border_color(c.border)
                        .cursor_pointer()
                        .hover(move |s| s.bg(c.bg_hover))
                        .text_size(px(11.0))
                        .text_color(c.text_sec)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_refresh(this, AutomationStudioAction::Refresh, cx);
                            }),
                        )
                        .child(tr_str(lang, "刷新", "Refresh")),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .id("auto-create-btn")
                        .flex_1()
                        .px(px(10.0))
                        .py(px(6.5))
                        .rounded(px(8.0))
                        .bg(c.accent)
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c.on_accent)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_new(
                                    this,
                                    AutomationStudioAction::OpenCreateModal {
                                        zero_token_script: false,
                                    },
                                    cx,
                                );
                            }),
                        )
                        .child(tr_str(lang, "+ 新建自动化", "+ New Automation")),
                )
                .child(
                    div()
                        .id("auto-import-plugin-btn")
                        .px(px(9.0))
                        .py(px(6.5))
                        .rounded(px(8.0))
                        .bg(c.bg_input)
                        .border_1()
                        .border_color(c.border_strong)
                        .cursor_pointer()
                        .hover(move |s| s.bg(c.bg_hover))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(c.text_pri)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_import(this, AutomationStudioAction::ImportPluginArchive, cx);
                            }),
                        )
                        .child(tr_str(lang, "📦 导入插件 (.zip)", "📦 Import .zip")),
                ),
        )
        .child(render_editable_field(
            "auto-search-input",
            "",
            &state.search_query,
            tr_str(lang, "搜索自动化、脚本或插件…", "Search automations or plugins…"),
            AutomationInputTarget::Search,
            &state.active_input,
            30.0,
            false,
            c,
            on_action,
            cx,
        ))
        .child({
            let mut pills = div().flex().items_center().flex_wrap().gap(px(5.0));
            for tab in AutomationFilterTab::ALL {
                let selected = state.filter == tab;
                let act_tab = Rc::clone(on_action);
                let label = if tab == AutomationFilterTab::NeedsTakeover && takeover_count > 0 {
                    format!("{} ({takeover_count})", tab.label(lang))
                } else {
                    tab.label(lang).to_string()
                };
                let (fg, bg) = if selected {
                    if tab == AutomationFilterTab::NeedsTakeover {
                        (c.on_accent, c.amber)
                    } else if tab == AutomationFilterTab::ZeroToken {
                        (c.on_accent, c.teal)
                    } else {
                        (c.on_accent, c.accent)
                    }
                } else if tab == AutomationFilterTab::NeedsTakeover && takeover_count > 0 {
                    (c.amber, c.amber_soft)
                } else {
                    (c.text_sec, c.bg_input)
                };
                pills = pills.child(
                    div()
                        .id(SharedString::from(format!("auto-filter-{tab:?}")))
                        .px(px(8.0))
                        .py(px(3.5))
                        .rounded(px(999.0))
                        .bg(bg)
                        .cursor_pointer()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(fg)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_tab(this, AutomationStudioAction::SetFilter(tab), cx);
                            }),
                        )
                        .child(label),
                );
            }
            pills
        });

    let mut list_body = div()
        .id("auto-master-list-scroll")
        .flex_1()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .p(px(10.0))
        .flex()
        .flex_col()
        .gap(px(8.0));

    if filtered.is_empty() {
        list_body = list_body.child(
            div()
                .px(px(12.0))
                .py(px(22.0))
                .rounded(px(10.0))
                .bg(c.bg_input)
                .text_size(px(12.0))
                .text_color(c.text_mut)
                .child(if state.items.is_empty() {
                    tr_str(
                        lang,
                        "还没有自动化任务。点击上方「+ 新建自动化」或「📦 导入插件 (.zip)」开始。",
                        "No automations yet. Click \"+ New Automation\" or \"📦 Import .zip\" above.",
                    )
                } else {
                    tr_str(
                        lang,
                        "当前筛选条件下没有匹配的自动化。",
                        "No automations match the current filter.",
                    )
                }),
        );
    } else {
        for item in filtered {
            let is_selected = state.selected_id.as_deref() == Some(item.workflow_id.as_str())
                && !state.create_draft.open;
            let wf_id_sel = item.workflow_id.clone();
            let wf_id_tog = item.workflow_id.clone();
            let cur_enabled = item.enabled;
            let act_sel = Rc::clone(on_action);
            let act_tog = Rc::clone(on_action);

            let (mode_label, mode_fg, mode_bg) = if item.source_plugin_app_id.is_some() {
                (
                    tr_str(lang, "🧩 插件自动化", "🧩 Plugin Automation"),
                    c.indigo,
                    c.indigo_soft,
                )
            } else if item.is_zero_token {
                (tr_str(lang, "⚡ 0-Token", "⚡ 0-Token"), c.teal, c.teal_soft)
            } else if item.mode == fabushi_harness::workflows::WorkflowExecutionMode::HybridWorkflow
            {
                (
                    tr_str(lang, "⚡ 混合任务", "⚡ Hybrid"),
                    c.amber,
                    c.amber_soft,
                )
            } else {
                (
                    tr_str(lang, "🤖 AI 智能任务", "🤖 AI Task"),
                    c.accent,
                    c.accent_soft,
                )
            };

            let (status_fg, status_bg) = c.badge_palette(item.last_badge);
            let token_text = match item.last_tokens {
                Some(0) => "0 Token".to_string(),
                Some(n) => format!("{n} Token"),
                None if item.is_zero_token => "0 Token".to_string(),
                None => tr_str(lang, "按需 Token", "AI Tokens").to_string(),
            };
            let dur_text = item
                .last_duration_ms
                .map(|ms| format!("{ms}ms"))
                .unwrap_or_default();

            let card = div()
                .id(SharedString::from(format!("auto-card-{}", item.workflow_id)))
                .w_full()
                .px(px(11.0))
                .py(px(10.0))
                .rounded(px(10.0))
                .bg(if is_selected { c.bg_card } else { c.bg_input })
                .border_1()
                .border_color(if is_selected {
                    c.accent
                } else if item.has_pending_takeover {
                    c.amber
                } else {
                    c.border
                })
                .cursor_pointer()
                .hover(move |s| s.bg(c.bg_hover))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        act_sel(
                            this,
                            AutomationStudioAction::SelectAutomation(wf_id_sel.clone()),
                            cx,
                        );
                    }),
                )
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
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c.text_pri)
                                .child(item.name.clone()),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "auto-card-toggle-{}",
                                    item.workflow_id
                                )))
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(px(999.0))
                                .bg(if cur_enabled {
                                    c.green_soft
                                } else {
                                    c.slate_soft
                                })
                                .cursor_pointer()
                                .text_size(px(10.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if cur_enabled { c.green } else { c.text_mut })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        act_tog(
                                            this,
                                            AutomationStudioAction::ToggleEnabled {
                                                workflow_id: wf_id_tog.clone(),
                                                enabled: !cur_enabled,
                                            },
                                            cx,
                                        );
                                    }),
                                )
                                .child(if cur_enabled {
                                    tr_str(lang, "● 启用", "● On")
                                } else {
                                    tr_str(lang, "○ 暂停", "○ Off")
                                }),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(px(5.0))
                        .child(pill_badge(mode_label, mode_fg, mode_bg))
                        .child(pill_badge(item.last_badge.label(lang), status_fg, status_bg)),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(c.text_sec)
                        .child(item.schedule_human.clone()),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if item.is_zero_token {
                                    c.teal
                                } else {
                                    c.text_mut
                                })
                                .child(if dur_text.is_empty() {
                                    token_text
                                } else {
                                    format!("{token_text} · {dur_text}")
                                }),
                        )
                        .when(
                            state.running_workflow_id.as_deref()
                                == Some(item.workflow_id.as_str()),
                            |el| {
                                el.child(pill_badge(
                                    if is_zh { "执行中…" } else { "Running…" },
                                    c.accent,
                                    c.accent_soft,
                                ))
                            },
                        ),
                );

            list_body = list_body.child(card);
        }
    }

    div()
        .id("auto-master-pane")
        .w(px(320.0))
        .h_full()
        .flex_shrink_0()
        .bg(c.bg_sidebar)
        .border_r_1()
        .border_color(c.border)
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(header)
        .child(list_body)
}

fn render_detail_pane<V: 'static>(
    state: &AutomationsStudioState,
    c: StudioColors,
    lang: &str,
    on_action: &Rc<dyn Fn(&mut V, AutomationStudioAction, &mut Context<V>)>,
    cx: &mut Context<V>,
) -> Stateful<Div> {
    let mut scroll = div()
        .id("auto-detail-pane-scroll")
        .flex_1()
        .h_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_y_scroll()
        .p(px(20.0))
        .flex()
        .flex_col()
        .gap(px(14.0));

    if let Some((ref msg, is_err)) = state.status_banner {
        let act_dismiss = Rc::clone(on_action);
        scroll = scroll.child(
            div()
                .w_full()
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(9.0))
                .bg(if is_err { c.danger_soft } else { c.green_soft })
                .border_1()
                .border_color(if is_err { c.danger } else { c.green })
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(if is_err { c.danger } else { c.green })
                        .child(msg.clone()),
                )
                .child(
                    div()
                        .id("auto-banner-dismiss")
                        .cursor_pointer()
                        .px(px(6.0))
                        .text_size(px(11.0))
                        .text_color(c.text_sec)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_dismiss(this, AutomationStudioAction::DismissBanner, cx);
                            }),
                        )
                        .child("✕"),
                ),
        );
    }

    if state.create_draft.open {
        scroll = scroll.child(render_create_panel(state, c, lang, on_action, cx));
        return scroll;
    }

    let Some(item) = state.selected_item() else {
        scroll = scroll.child(render_empty_onboarding(c, lang, on_action, cx));
        return scroll;
    };

    scroll = scroll
        .child(render_detail_header_card(state, item, c, lang, on_action, cx))
        .child(render_schedule_delivery_card(state, item, c, lang, on_action, cx))
        .child(render_execution_body_card(state, item, c, lang, on_action, cx))
        .child(render_run_timeline_card(state, item, c, lang, on_action, cx));

    scroll
}

fn render_empty_onboarding<V: 'static>(
    c: StudioColors,
    lang: &str,
    on_action: &Rc<dyn Fn(&mut V, AutomationStudioAction, &mut Context<V>)>,
    cx: &mut Context<V>,
) -> Div {
    let act_ai = Rc::clone(on_action);
    let act_script = Rc::clone(on_action);
    let act_import = Rc::clone(on_action);

    div()
        .w_full()
        .p(px(28.0))
        .rounded(px(14.0))
        .bg(c.bg_card)
        .border_1()
        .border_color(c.border)
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(18.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(c.text_pri)
                        .child(tr_str(
                            lang,
                            "Fabushi 统一自动化工作台",
                            "Fabushi Unified Automations Studio",
                        )),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(c.text_sec)
                        .child(tr_str(
                            lang,
                            "双视图统一工作台：在「列表与历史」中快速创建定时 AI 简报、0-Token 标准化脚本与 .zip 自动化插件，或随时切至「画布编排」连线编排多智能体与多插件流水线。",
                            "Dual-View Studio: schedule AI briefs, 0-Token standardized scripts & .zip automation plugins in List & History, or switch to Canvas anytime to orchestrate multi-Bot and multi-Plugin pipelines.",
                        )),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(12.0))
                .child(
                    div()
                        .id("auto-onboard-ai")
                        .flex_1()
                        .min_w(px(200.0))
                        .p(px(16.0))
                        .rounded(px(12.0))
                        .bg(c.accent_soft)
                        .border_1()
                        .border_color(c.accent)
                        .cursor_pointer()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_ai(
                                    this,
                                    AutomationStudioAction::OpenCreateModal {
                                        zero_token_script: false,
                                    },
                                    cx,
                                );
                            }),
                        )
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c.accent)
                                .child(tr_str(lang, "🤖 新建 AI 智能任务", "🤖 New AI Task")),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(c.text_sec)
                                .child(tr_str(
                                    lang,
                                    "如每日 08:00 晨间简报、每周总结，定时直连大模型并推送通知。",
                                    "Daily news briefs or weekly digests delivered directly on schedule.",
                                )),
                        ),
                )
                .child(
                    div()
                        .id("auto-onboard-script")
                        .flex_1()
                        .min_w(px(200.0))
                        .p(px(16.0))
                        .rounded(px(12.0))
                        .bg(c.teal_soft)
                        .border_1()
                        .border_color(c.teal)
                        .cursor_pointer()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_script(
                                    this,
                                    AutomationStudioAction::OpenCreateModal {
                                        zero_token_script: true,
                                    },
                                    cx,
                                );
                            }),
                        )
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c.teal)
                                .child(tr_str(
                                    lang,
                                    "⚡ 新建 0-Token 脚本",
                                    "⚡ New 0-Token Script",
                                )),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(c.text_sec)
                                .child(tr_str(
                                    lang,
                                    "Python PEP 723 / Shell / 浏览器 / 桌面 CUA，支持 exit 10 无变化跳过、exit 20 人工接管。",
                                    "Python PEP 723 / Shell / Browser / CUA with exit 10 no-op skip & exit 20 human takeover.",
                                )),
                        ),
                )
                .child(
                    div()
                        .id("auto-onboard-import")
                        .flex_1()
                        .min_w(px(200.0))
                        .p(px(16.0))
                        .rounded(px(12.0))
                        .bg(c.indigo_soft)
                        .border_1()
                        .border_color(c.indigo)
                        .cursor_pointer()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_import(this, AutomationStudioAction::ImportPluginArchive, cx);
                            }),
                        )
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c.indigo)
                                .child(tr_str(
                                    lang,
                                    "📦 导入 .zip 自动化插件",
                                    "📦 Import .zip Plugin",
                                )),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(c.text_sec)
                                .child(tr_str(
                                    lang,
                                    "导入标准 .zip 插件包，自动预检并注册定时脚本、WASM 逻辑与可选 UI 面板。",
                                    "Install standard .zip plugin packages with preflight scan, scheduled scripts, WASM, and optional UI.",
                                )),
                        ),
                ),
        )
}

fn render_create_panel<V: 'static>(
    state: &AutomationsStudioState,
    c: StudioColors,
    lang: &str,
    on_action: &Rc<dyn Fn(&mut V, AutomationStudioAction, &mut Context<V>)>,
    cx: &mut Context<V>,
) -> Div {
    let draft = &state.create_draft;
    let act_close = Rc::clone(on_action);
    let act_ai = Rc::clone(on_action);
    let act_script = Rc::clone(on_action);
    let act_wake = Rc::clone(on_action);
    let act_submit = Rc::clone(on_action);

    let mut starter_row = div().flex().items_center().flex_wrap().gap(px(6.0));
    for (sid, zh, en) in [
        ("morning_brief", "🌅 晨间简报 (AI)", "🌅 Morning Brief (AI)"),
        (
            "zero_token_health",
            "🩺 站点健康巡检 (0-Token)",
            "🩺 Health Watch (0-Token)",
        ),
        (
            "monthly_bill_check",
            "🧾 月度账单巡检 (0-Token)",
            "🧾 Monthly Bill Check (0-Token)",
        ),
    ] {
        let act_st = Rc::clone(on_action);
        starter_row = starter_row.child(
            div()
                .id(SharedString::from(format!("auto-starter-{sid}")))
                .px(px(9.0))
                .py(px(4.5))
                .rounded(px(7.0))
                .bg(c.bg_input)
                .border_1()
                .border_color(c.border_strong)
                .cursor_pointer()
                .hover(move |s| s.bg(c.bg_hover))
                .text_size(px(11.5))
                .text_color(c.text_pri)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        act_st(this, AutomationStudioAction::ApplyCreateStarter(sid), cx);
                    }),
                )
                .child(tr_str(lang, zh, en)),
        );
    }

    let mut preset_row = div().flex().items_center().flex_wrap().gap(px(6.0));
    for preset in AutomationSchedulePreset::ALL {
        let selected = draft.schedule_preset == preset;
        let act_p = Rc::clone(on_action);
        preset_row = preset_row.child(
            div()
                .id(SharedString::from(format!("auto-create-preset-{preset:?}")))
                .px(px(9.0))
                .py(px(4.0))
                .rounded(px(7.0))
                .bg(if selected { c.accent_soft } else { c.bg_input })
                .border_1()
                .border_color(if selected { c.accent } else { c.border })
                .cursor_pointer()
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if selected { c.accent } else { c.text_sec })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        act_p(
                            this,
                            AutomationStudioAction::SetCreateSchedulePreset(preset),
                            cx,
                        );
                    }),
                )
                .child(preset.label(lang)),
        );
    }

    let mut delivery_row = div().flex().items_center().flex_wrap().gap(px(6.0));
    for dm in [
        AutomationDeliveryMode::DesktopNotify,
        AutomationDeliveryMode::TargetChat,
        AutomationDeliveryMode::SilentRecord,
    ] {
        let selected = draft.delivery_mode == dm;
        let act_d = Rc::clone(on_action);
        delivery_row = delivery_row.child(
            div()
                .id(SharedString::from(format!("auto-create-delivery-{dm:?}")))
                .px(px(9.0))
                .py(px(4.5))
                .rounded(px(7.0))
                .bg(if selected { c.green_soft } else { c.bg_input })
                .border_1()
                .border_color(if selected { c.green } else { c.border })
                .cursor_pointer()
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if selected { c.green } else { c.text_sec })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        act_d(this, AutomationStudioAction::SetCreateDeliveryMode(dm), cx);
                    }),
                )
                .child(dm.label(lang)),
        );
    }

    div()
        .w_full()
        .p(px(18.0))
        .rounded(px(12.0))
        .bg(c.bg_card)
        .border_1()
        .border_color(c.border_strong)
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(15.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(c.text_pri)
                        .child(tr_str(lang, "新建 Fabushi 自动化", "New Fabushi Automation")),
                )
                .child(
                    div()
                        .id("auto-create-close")
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .bg(c.bg_input)
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .text_color(c.text_sec)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_close(this, AutomationStudioAction::CloseCreateModal, cx);
                            }),
                        )
                        .child(tr_str(lang, "取消", "Cancel")),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .id("auto-create-mode-ai")
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .bg(if !draft.is_zero_token_script {
                            c.accent
                        } else {
                            c.bg_input
                        })
                        .cursor_pointer()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if !draft.is_zero_token_script {
                            c.on_accent
                        } else {
                            c.text_sec
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_ai(
                                    this,
                                    AutomationStudioAction::SetCreateMode {
                                        zero_token_script: false,
                                    },
                                    cx,
                                );
                            }),
                        )
                        .child(tr_str(lang, "🤖 AI 智能任务", "🤖 AI Prompt Task")),
                )
                .child(
                    div()
                        .id("auto-create-mode-script")
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .bg(if draft.is_zero_token_script {
                            c.teal
                        } else {
                            c.bg_input
                        })
                        .cursor_pointer()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if draft.is_zero_token_script {
                            c.on_accent
                        } else {
                            c.text_sec
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_script(
                                    this,
                                    AutomationStudioAction::SetCreateMode {
                                        zero_token_script: true,
                                    },
                                    cx,
                                );
                            }),
                        )
                        .child(tr_str(
                            lang,
                            "⚡ 0-Token 脚本 (Python/Shell)",
                            "⚡ 0-Token Script (Python/Shell)",
                        )),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c.text_mut)
                        .child(tr_str(lang, "快速模板", "Quick Starters")),
                )
                .child(starter_row),
        )
        .child(render_editable_field(
            "auto-create-name",
            tr_str(lang, "名称", "Name"),
            &draft.name,
            tr_str(lang, "例如：晨间简报 / 账单巡检", "e.g. Morning Brief / Price Watch"),
            AutomationInputTarget::CreateName,
            &state.active_input,
            34.0,
            false,
            c,
            on_action,
            cx,
        ))
        .when(draft.is_zero_token_script, |el| {
            let mut interps = div().flex().items_center().gap(px(6.0));
            for interp in ["python3", "sh", "bash", "node"] {
                let sel = draft.interpreter == interp;
                let act_i = Rc::clone(on_action);
                interps = interps.child(
                    div()
                        .id(SharedString::from(format!("auto-create-interp-{interp}")))
                        .px(px(8.0))
                        .py(px(3.5))
                        .rounded(px(6.0))
                        .bg(if sel { c.teal_soft } else { c.bg_input })
                        .border_1()
                        .border_color(if sel { c.teal } else { c.border })
                        .cursor_pointer()
                        .text_size(px(11.0))
                        .text_color(if sel { c.teal } else { c.text_sec })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_i(
                                    this,
                                    AutomationStudioAction::SetCreateInterpreter(
                                        interp.to_string(),
                                    ),
                                    cx,
                                );
                            }),
                        )
                        .child(interp),
                );
            }
            el.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.text_sec)
                            .child(tr_str(lang, "解释器", "Interpreter")),
                    )
                    .child(interps),
            )
        })
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(preset_row)
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(render_editable_field(
                            "auto-create-cron",
                            tr_str(lang, "Cron 表达式 (留空=仅手动)", "Cron Expression (empty = manual)"),
                            &draft.cron_expr,
                            "0 8 * * *",
                            AutomationInputTarget::CreateCron,
                            &state.active_input,
                            32.0,
                            true,
                            c,
                            on_action,
                            cx,
                        ))
                        .child(render_editable_field(
                            "auto-create-tz",
                            tr_str(lang, "IANA 时区", "IANA Timezone"),
                            &draft.timezone,
                            "Asia/Shanghai",
                            AutomationInputTarget::CreateTimezone,
                            &state.active_input,
                            32.0,
                            true,
                            c,
                            on_action,
                            cx,
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("auto-create-wake")
                                .px(px(9.0))
                                .py(px(4.5))
                                .rounded(px(7.0))
                                .bg(if draft.wake_catch_up {
                                    c.accent_soft
                                } else {
                                    c.bg_input
                                })
                                .border_1()
                                .border_color(if draft.wake_catch_up {
                                    c.accent
                                } else {
                                    c.border
                                })
                                .cursor_pointer()
                                .text_size(px(11.0))
                                .text_color(if draft.wake_catch_up {
                                    c.accent
                                } else {
                                    c.text_sec
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        act_wake(
                                            this,
                                            AutomationStudioAction::ToggleCreateWakeCatchUp,
                                            cx,
                                        );
                                    }),
                                )
                                .child(if draft.wake_catch_up {
                                    tr_str(lang, "✓ 休眠唤醒补跑", "✓ Catch up on wake")
                                } else {
                                    tr_str(lang, "○ 休眠跳过过期触发", "○ Skip missed on wake")
                                }),
                        )
                        .child(delivery_row),
                ),
        )
        .when(draft.delivery_mode == AutomationDeliveryMode::TargetChat, |el| {
            el.child(render_editable_field(
                "auto-create-chat",
                tr_str(lang, "目标会话 ID", "Target Chat ID"),
                &draft.target_chat_id,
                tr_str(lang, "输入数字会话 ID", "Numeric chat ID"),
                AutomationInputTarget::CreateTargetChat,
                &state.active_input,
                32.0,
                true,
                c,
                on_action,
                cx,
            ))
        })
        .child(render_editable_field(
            "auto-create-content",
            if draft.is_zero_token_script {
                tr_str(
                    lang,
                    "0-Token 脚本内容 (支持 PEP 723、FABUSHI_INPUT/OUTPUT/STATE_FILE 及 0/10/20 退出码)",
                    "0-Token Script (supports PEP 723, FABUSHI_INPUT/OUTPUT/STATE_FILE & 0/10/20 exit codes)",
                )
            } else {
                tr_str(
                    lang,
                    "AI 任务指令 Prompt",
                    "AI Task Prompt",
                )
            },
            &draft.content,
            if draft.is_zero_token_script {
                tr_str(
                    lang,
                    "# /// script\n# requires-python = \">=3.11\"\n# ///\n...",
                    "# /// script\n# requires-python = \">=3.11\"\n# ///\n...",
                )
            } else {
                tr_str(
                    lang,
                    "输入清晰、自包含的任务说明…",
                    "Enter a clear, self-contained prompt…",
                )
            },
            AutomationInputTarget::CreateContent,
            &state.active_input,
            116.0,
            draft.is_zero_token_script,
            c,
            on_action,
            cx,
        ))
        .child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .child(
                    div()
                        .id("auto-create-submit")
                        .px(px(16.0))
                        .py(px(7.5))
                        .rounded(px(8.0))
                        .bg(c.accent)
                        .cursor_pointer()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c.on_accent)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_submit(this, AutomationStudioAction::SubmitCreate, cx);
                            }),
                        )
                        .child(tr_str(lang, "创建并启用", "Create & Enable")),
                ),
        )
}

fn render_detail_header_card<V: 'static>(
    state: &AutomationsStudioState,
    item: &AutomationEntry,
    c: StudioColors,
    lang: &str,
    on_action: &Rc<dyn Fn(&mut V, AutomationStudioAction, &mut Context<V>)>,
    cx: &mut Context<V>,
) -> Div {
    let wf_id = item.workflow_id.clone();
    let is_running = state.running_workflow_id.as_deref() == Some(item.workflow_id.as_str());
    let enabled = item.enabled;

    let act_tog = Rc::clone(on_action);
    let act_run = Rc::clone(on_action);
    let act_dry = Rc::clone(on_action);
    let act_canvas = Rc::clone(on_action);
    let act_distill = Rc::clone(on_action);
    let act_export = Rc::clone(on_action);
    let act_del = Rc::clone(on_action);

    let wf_tog = wf_id.clone();
    let wf_run = wf_id.clone();
    let wf_dry = wf_id.clone();
    let wf_canvas = wf_id.clone();
    let wf_distill = wf_id.clone();
    let wf_export = wf_id.clone();
    let wf_del = wf_id.clone();

    let (mode_label, mode_fg, mode_bg) = if item.source_plugin_app_id.is_some() {
        (
            tr_str(lang, "🧩 插件自动化", "🧩 Plugin Automation"),
            c.indigo,
            c.indigo_soft,
        )
    } else if item.is_zero_token {
        (tr_str(lang, "⚡ 0-Token", "⚡ 0-Token"), c.teal, c.teal_soft)
    } else {
        (
            tr_str(lang, "🤖 AI 智能任务", "🤖 AI Task"),
            c.accent,
            c.accent_soft,
        )
    };

    let mut badge_row = div()
        .flex()
        .items_center()
        .flex_wrap()
        .gap(px(6.0))
        .child(pill_badge(mode_label, mode_fg, mode_bg));

    if let Some(ref plugin_id) = item.source_plugin_app_id {
        let pname = state.plugin_display_name(plugin_id);
        badge_row = badge_row.child(pill_badge(
            format!("🔌 {pname}"),
            c.indigo,
            c.indigo_soft,
        ));
        if item.has_plugin_ui {
            let pid = plugin_id.clone();
            let act_ui = Rc::clone(on_action);
            badge_row = badge_row.child(
                div()
                    .id("auto-open-plugin-ui-btn")
                    .px(px(9.0))
                    .py(px(3.5))
                    .rounded(px(7.0))
                    .bg(c.indigo)
                    .cursor_pointer()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c.on_accent)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            act_ui(this, AutomationStudioAction::OpenPluginUi(pid.clone()), cx);
                        }),
                    )
                    .child(tr_str(lang, "打开插件界面", "Open Plugin UI")),
            );
        }
    }
    for bound_pid in &item.bound_plugin_app_ids {
        if item.source_plugin_app_id.as_deref() == Some(bound_pid.as_str()) {
            continue;
        }
        let pname = state.plugin_display_name(bound_pid);
        badge_row = badge_row.child(pill_badge(
            format!("🔌 {pname}"),
            c.indigo,
            c.indigo_soft,
        ));
    }

    let action_btn = |id: &'static str,
                      label: &str,
                      fg: Rgba,
                      bg: Rgba,
                      border_col: Rgba,
                      cb: Box<dyn Fn(&mut V, &mut Context<V>)>,
                      cx: &mut Context<V>| {
        div()
            .id(id)
            .px(px(10.0))
            .py(px(5.5))
            .rounded(px(7.5))
            .bg(bg)
            .border_1()
            .border_color(border_col)
            .cursor_pointer()
            .text_size(px(11.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(fg)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    cb(this, cx);
                }),
            )
            .child(label.to_string())
    };

    div()
        .w_full()
        .p(px(16.0))
        .rounded(px(12.0))
        .bg(c.bg_card)
        .border_1()
        .border_color(c.border)
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(
            div()
                .flex()
                .items_start()
                .justify_between()
                .flex_wrap()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(220.0))
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(render_editable_field(
                            "auto-detail-name",
                            "",
                            &state.detail_draft.name,
                            &item.name,
                            AutomationInputTarget::EditName,
                            &state.active_input,
                            32.0,
                            false,
                            c,
                            on_action,
                            cx,
                        ))
                        .child(badge_row),
                )
                .child(
                    div()
                        .id("auto-detail-enable-toggle")
                        .px(px(11.0))
                        .py(px(6.0))
                        .rounded(px(999.0))
                        .bg(if enabled { c.green_soft } else { c.slate_soft })
                        .border_1()
                        .border_color(if enabled { c.green } else { c.border_strong })
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if enabled { c.green } else { c.text_sec })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_tog(
                                    this,
                                    AutomationStudioAction::ToggleEnabled {
                                        workflow_id: wf_tog.clone(),
                                        enabled: !enabled,
                                    },
                                    cx,
                                );
                            }),
                        )
                        .child(if enabled {
                            tr_str(lang, "● 已启用", "● Enabled")
                        } else {
                            tr_str(lang, "○ 已暂停", "○ Paused")
                        }),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(7.0))
                .child(action_btn(
                    "auto-run-now-btn",
                    if is_running {
                        tr_str(lang, "⏳ 运行中…", "⏳ Running…")
                    } else {
                        tr_str(lang, "▶ 立即运行", "▶ Run Now")
                    },
                    c.on_accent,
                    c.accent,
                    c.accent,
                    Box::new(move |this, cx| {
                        act_run(this, AutomationStudioAction::RunNow(wf_run.clone()), cx);
                    }),
                    cx,
                ))
                .child(action_btn(
                    "auto-dry-run-btn",
                    tr_str(lang, "🧪 试跑 (Dry-Run)", "🧪 Dry-Run"),
                    c.text_pri,
                    c.bg_input,
                    c.border_strong,
                    Box::new(move |this, cx| {
                        act_dry(this, AutomationStudioAction::DryRun(wf_dry.clone()), cx);
                    }),
                    cx,
                ))
                .child(action_btn(
                    "auto-edit-on-canvas-btn",
                    tr_str(lang, "🗺 在画布中编排", "🗺 Edit on Canvas"),
                    c.indigo,
                    c.indigo_soft,
                    c.indigo,
                    Box::new(move |this, cx| {
                        act_canvas(
                            this,
                            AutomationStudioAction::OpenInCanvas(wf_canvas.clone()),
                            cx,
                        );
                    }),
                    cx,
                ))
                .child(action_btn(
                    "auto-distill-plugin-btn",
                    tr_str(
                        lang,
                        "⚡ 沉淀为 0-Token 插件 (.zip)",
                        "⚡ Distill to 0-Token Plugin (.zip)",
                    ),
                    c.teal,
                    c.teal_soft,
                    c.teal,
                    Box::new(move |this, cx| {
                        act_distill(
                            this,
                            AutomationStudioAction::DistillToPluginZip(wf_distill.clone()),
                            cx,
                        );
                    }),
                    cx,
                ))
                .child(action_btn(
                    "auto-export-zip-btn",
                    tr_str(lang, "📦 导出 .zip", "📦 Export .zip"),
                    c.text_pri,
                    c.bg_input,
                    c.border_strong,
                    Box::new(move |this, cx| {
                        act_export(
                            this,
                            AutomationStudioAction::ExportPluginZip(wf_export.clone()),
                            cx,
                        );
                    }),
                    cx,
                ))
                .child(action_btn(
                    "auto-delete-btn",
                    tr_str(lang, "删除", "Delete"),
                    c.danger,
                    c.danger_soft,
                    c.danger,
                    Box::new(move |this, cx| {
                        act_del(
                            this,
                            AutomationStudioAction::DeleteAutomation(wf_del.clone()),
                            cx,
                        );
                    }),
                    cx,
                )),
        )
}

fn render_schedule_delivery_card<V: 'static>(
    state: &AutomationsStudioState,
    item: &AutomationEntry,
    c: StudioColors,
    lang: &str,
    on_action: &Rc<dyn Fn(&mut V, AutomationStudioAction, &mut Context<V>)>,
    cx: &mut Context<V>,
) -> Div {
    let draft = &state.detail_draft;
    let active_preset = draft.schedule_preset.unwrap_or(item.schedule_preset);
    let act_wake = Rc::clone(on_action);
    let act_save = Rc::clone(on_action);

    let mut presets = div().flex().items_center().flex_wrap().gap(px(5.0));
    for preset in AutomationSchedulePreset::ALL {
        let sel = active_preset == preset;
        let act_p = Rc::clone(on_action);
        presets = presets.child(
            div()
                .id(SharedString::from(format!("auto-detail-preset-{preset:?}")))
                .px(px(9.0))
                .py(px(4.0))
                .rounded(px(7.0))
                .bg(if sel { c.accent_soft } else { c.bg_input })
                .border_1()
                .border_color(if sel { c.accent } else { c.border })
                .cursor_pointer()
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if sel { c.accent } else { c.text_sec })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        act_p(
                            this,
                            AutomationStudioAction::SetDetailSchedulePreset(preset),
                            cx,
                        );
                    }),
                )
                .child(preset.label(lang)),
        );
    }

    let mut delivery_pills = div().flex().items_center().flex_wrap().gap(px(5.0));
    for dm in [
        AutomationDeliveryMode::DesktopNotify,
        AutomationDeliveryMode::TargetChat,
        AutomationDeliveryMode::SilentRecord,
    ] {
        let sel = draft.delivery_mode == dm;
        let act_d = Rc::clone(on_action);
        delivery_pills = delivery_pills.child(
            div()
                .id(SharedString::from(format!("auto-detail-delivery-{dm:?}")))
                .px(px(9.0))
                .py(px(4.5))
                .rounded(px(7.0))
                .bg(if sel { c.green_soft } else { c.bg_input })
                .border_1()
                .border_color(if sel { c.green } else { c.border })
                .cursor_pointer()
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if sel { c.green } else { c.text_sec })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        act_d(this, AutomationStudioAction::SetDetailDeliveryMode(dm), cx);
                    }),
                )
                .child(dm.label(lang)),
        );
    }

    div()
        .w_full()
        .p(px(15.0))
        .rounded(px(12.0))
        .bg(c.bg_card)
        .border_1()
        .border_color(c.border)
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(c.text_pri)
                        .child(tr_str(lang, "调度与投递", "Schedule & Delivery")),
                )
                .when_some(item.next_run_label.clone(), |el, next_at| {
                    el.child(pill_badge(
                        format!("{} {next_at}", tr_str(lang, "下次:", "Next:")),
                        c.text_sec,
                        c.slate_soft,
                    ))
                }),
        )
        .child(presets)
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(8.0))
                .child(render_editable_field(
                    "auto-detail-cron",
                    tr_str(lang, "Cron 表达式", "Cron Expression"),
                    &draft.cron_expr,
                    "0 8 * * *",
                    AutomationInputTarget::EditCron,
                    &state.active_input,
                    30.0,
                    true,
                    c,
                    on_action,
                    cx,
                ))
                .child(render_editable_field(
                    "auto-detail-tz",
                    tr_str(lang, "时区 (IANA)", "Timezone (IANA)"),
                    &draft.timezone,
                    "Asia/Shanghai",
                    AutomationInputTarget::EditTimezone,
                    &state.active_input,
                    30.0,
                    true,
                    c,
                    on_action,
                    cx,
                )),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("auto-detail-wake-toggle")
                                .px(px(9.0))
                                .py(px(4.5))
                                .rounded(px(7.0))
                                .bg(if draft.wake_catch_up {
                                    c.accent_soft
                                } else {
                                    c.bg_input
                                })
                                .border_1()
                                .border_color(if draft.wake_catch_up {
                                    c.accent
                                } else {
                                    c.border
                                })
                                .cursor_pointer()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if draft.wake_catch_up {
                                    c.accent
                                } else {
                                    c.text_sec
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        act_wake(
                                            this,
                                            AutomationStudioAction::ToggleDetailWakeCatchUp,
                                            cx,
                                        );
                                    }),
                                )
                                .child(if draft.wake_catch_up {
                                    tr_str(lang, "✓ 休眠唤醒补跑", "✓ Wake Catch-Up")
                                } else {
                                    tr_str(lang, "○ 休眠跳过", "○ Skip Missed")
                                }),
                        )
                        .child(delivery_pills),
                )
                .when(draft.dirty, |el| {
                    el.child(
                        div()
                            .id("auto-detail-save-btn")
                            .px(px(12.0))
                            .py(px(5.0))
                            .rounded(px(7.0))
                            .bg(c.accent)
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.on_accent)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    act_save(this, AutomationStudioAction::SaveDetailChanges, cx);
                                }),
                            )
                            .child(tr_str(lang, "保存修改", "Save Changes")),
                    )
                }),
        )
        .when(draft.delivery_mode == AutomationDeliveryMode::TargetChat, |el| {
            el.child(render_editable_field(
                "auto-detail-chat-id",
                tr_str(lang, "目标会话 ID", "Target Chat ID"),
                &draft.target_chat_id,
                tr_str(lang, "留空则使用当前活跃会话", "Leave empty for active chat"),
                AutomationInputTarget::EditTargetChat,
                &state.active_input,
                30.0,
                true,
                c,
                on_action,
                cx,
            ))
        })
}

fn render_execution_body_card<V: 'static>(
    state: &AutomationsStudioState,
    item: &AutomationEntry,
    c: StudioColors,
    lang: &str,
    on_action: &Rc<dyn Fn(&mut V, AutomationStudioAction, &mut Context<V>)>,
    cx: &mut Context<V>,
) -> Div {
    let mut card = div()
        .w_full()
        .p(px(15.0))
        .rounded(px(12.0))
        .bg(c.bg_card)
        .border_1()
        .border_color(c.border)
        .flex()
        .flex_col()
        .gap(px(12.0));

    // AI Task Editor section (shown for AiPrompt or HybridWorkflow)
    if !item.is_zero_token {
        let act_save_ai = Rc::clone(on_action);
        let mut model_chips = div().flex().items_center().flex_wrap().gap(px(5.0));
        for (model_id, label_zh, label_en) in [
            ("", "默认模型", "Default Model"),
            ("claude-sonnet-4-5", "Claude Sonnet", "Claude Sonnet"),
            ("gpt-4o", "GPT-4o", "GPT-4o"),
            ("deepseek-chat", "DeepSeek", "DeepSeek"),
        ] {
            let sel = state.detail_draft.ai_model.trim() == model_id;
            let mid = model_id.to_string();
            let act_m = Rc::clone(on_action);
            model_chips = model_chips.child(
                div()
                    .id(SharedString::from(format!("auto-ai-model-{model_id}")))
                    .px(px(8.5))
                    .py(px(3.5))
                    .rounded(px(6.5))
                    .bg(if sel { c.accent_soft } else { c.bg_input })
                    .border_1()
                    .border_color(if sel { c.accent } else { c.border })
                    .cursor_pointer()
                    .text_size(px(11.0))
                    .text_color(if sel { c.accent } else { c.text_sec })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            act_m(
                                this,
                                AutomationStudioAction::SetDetailAiModel(mid.clone()),
                                cx,
                            );
                        }),
                    )
                    .child(tr_str(lang, label_zh, label_en)),
            );
        }

        card = card
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(c.text_pri)
                            .child(tr_str(
                                lang,
                                "AI 任务指令与权限边界",
                                "AI Task Prompt & Permissions",
                            )),
                    )
                    .when(state.detail_draft.dirty, |el| {
                        el.child(
                            div()
                                .id("auto-ai-save-btn")
                                .px(px(10.0))
                                .py(px(4.0))
                                .rounded(px(6.5))
                                .bg(c.accent)
                                .cursor_pointer()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c.on_accent)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        act_save_ai(
                                            this,
                                            AutomationStudioAction::SaveDetailChanges,
                                            cx,
                                        );
                                    }),
                                )
                                .child(tr_str(lang, "保存指令", "Save Prompt")),
                        )
                    }),
            )
            .child(render_editable_field(
                "auto-ai-prompt-editor",
                tr_str(lang, "自包含执行指令 (Prompt)", "Self-Contained Prompt"),
                &state.detail_draft.ai_prompt,
                tr_str(lang, "输入任务目标与输出要求…", "Enter task goal and output format…"),
                AutomationInputTarget::EditPrompt,
                &state.active_input,
                92.0,
                false,
                c,
                on_action,
                cx,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.text_sec)
                            .child(tr_str(lang, "模型:", "Model:")),
                    )
                    .child(model_chips),
            )
            .child(
                div()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(c.bg_input)
                    .border_1()
                    .border_color(c.border)
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap(px(6.0))
                            .child(pill_badge(
                                tr_str(lang, "技能域: Web · Browser · File · Memory", "Tools: Web · Browser · File · Memory"),
                                c.text_sec,
                                c.slate_soft,
                            ))
                            .child(pill_badge(
                                tr_str(lang, "防递归锁: 开启 (≤8 轮)", "Anti-Recursion Lock (≤8 turns)"),
                                c.teal,
                                c.teal_soft,
                            )),
                    )
                    .when_some(
                        state
                            .dry_run_permission_preview
                            .get(&item.workflow_id)
                            .cloned(),
                        |el, preview| {
                            el.child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(c.teal)
                                    .child(preview),
                            )
                        },
                    ),
            );
    }

    // Vertical Linear Step Cards (shown for 0-Token Scripts, Browser, Computer, WASM, Plugins, Hybrid)
    if item.is_zero_token
        || item.mode == fabushi_harness::workflows::WorkflowExecutionMode::HybridWorkflow
        || !item.bound_plugin_app_ids.is_empty()
    {
        let mut step_stack = div().flex().flex_col().gap(px(6.0));
        let total_steps = item.linear_steps.len();
        for (idx, step) in item.linear_steps.iter().enumerate() {
            let expanded = state.expanded_step_ids.contains(&step.step_id);
            let sid_toggle = step.step_id.clone();
            let act_exp = Rc::clone(on_action);

            let mut step_card = div()
                .w_full()
                .px(px(12.0))
                .py(px(10.0))
                .rounded(px(9.0))
                .bg(c.bg_input)
                .border_1()
                .border_color(if step.is_zero_token {
                    c.border_strong
                } else {
                    c.accent
                })
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .flex_wrap()
                                .gap(px(6.0))
                                .child(pill_badge(
                                    format!("{}. {}", idx + 1, step.kind_badge),
                                    if step.is_zero_token { c.teal } else { c.accent },
                                    if step.is_zero_token {
                                        c.teal_soft
                                    } else {
                                        c.accent_soft
                                    },
                                ))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(c.text_pri)
                                        .child(step.title.clone()),
                                ),
                        )
                        .when(step.code_preview.is_some(), |el| {
                            el.child(
                                div()
                                    .id(SharedString::from(format!(
                                        "auto-step-expand-{}",
                                        step.step_id
                                    )))
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(6.0))
                                    .bg(c.bg_card)
                                    .border_1()
                                    .border_color(c.border)
                                    .cursor_pointer()
                                    .text_size(px(10.5))
                                    .text_color(c.text_sec)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            act_exp(
                                                this,
                                                AutomationStudioAction::ToggleStepCodeExpanded(
                                                    sid_toggle.clone(),
                                                ),
                                                cx,
                                            );
                                        }),
                                    )
                                    .child(if expanded {
                                        tr_str(lang, "收起代码", "Hide Code")
                                    } else {
                                        tr_str(lang, "展开代码", "Show Code")
                                    }),
                            )
                        }),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(c.text_sec)
                        .child(step.subtitle.clone()),
                );

            // Bound plugin chips (`RunOp::PluginInvoke`, `RunOp::WasmAutomation`, or `AiStep.bound_plugin_app_ids`)
            if !step.bound_plugin_badges.is_empty() {
                let mut plug_row = div().flex().items_center().flex_wrap().gap(px(5.0));
                for badge in &step.bound_plugin_badges {
                    plug_row = plug_row.child(pill_badge(
                        format!("🔌 {badge}"),
                        c.indigo,
                        c.indigo_soft,
                    ));
                }
                step_card = step_card.child(plug_row);
            }

            // PEP 723 dependency chips
            if step.pep723_requires_python.is_some() || !step.pep723_dependencies.is_empty() {
                let mut dep_row = div().flex().items_center().flex_wrap().gap(px(5.0));
                if let Some(ref req_py) = step.pep723_requires_python {
                    dep_row = dep_row.child(pill_badge(
                        format!("PEP 723 · Python {req_py}"),
                        c.indigo,
                        c.indigo_soft,
                    ));
                }
                for dep in &step.pep723_dependencies {
                    dep_row = dep_row.child(pill_badge(dep.clone(), c.text_sec, c.slate_soft));
                }
                step_card = step_card.child(dep_row);
            }

            // Vault Secret Key Chips (strictly key names ONLY, zero plaintext)
            if !step.vault_secret_keys.is_empty() {
                let mut sec_row = div().flex().items_center().flex_wrap().gap(px(5.0));
                for key in &step.vault_secret_keys {
                    sec_row =
                        sec_row.child(pill_badge(format!("🔒 {key}"), c.amber, c.amber_soft));
                }
                step_card = step_card.child(sec_row);
            }

            // Expandable code viewer / inline script editor
            if expanded {
                if item.script_code.is_some() && step.kind_badge.starts_with("Script") {
                    let act_save_sc = Rc::clone(on_action);
                    step_card = step_card
                        .child(render_editable_field(
                            "auto-detail-script-editor",
                            tr_str(lang, "脚本源码 (可编辑)", "Script Source (Editable)"),
                            &state.detail_draft.script_code,
                            "",
                            AutomationInputTarget::EditScript,
                            &state.active_input,
                            120.0,
                            true,
                            c,
                            on_action,
                            cx,
                        ))
                        .when(state.detail_draft.dirty, |el| {
                            el.child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .child(
                                        div()
                                            .id("auto-script-save-btn")
                                            .px(px(10.0))
                                            .py(px(4.0))
                                            .rounded(px(6.5))
                                            .bg(c.teal)
                                            .cursor_pointer()
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(c.on_accent)
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    act_save_sc(
                                                        this,
                                                        AutomationStudioAction::SaveDetailChanges,
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child(tr_str(lang, "保存脚本", "Save Script")),
                                    ),
                            )
                        });
                } else if let Some(ref preview) = step.code_preview {
                    step_card = step_card.child(
                        div()
                            .w_full()
                            .p(px(10.0))
                            .rounded(px(7.0))
                            .bg(c.bg_card)
                            .border_1()
                            .border_color(c.border)
                            .text_size(px(11.0))
                            .text_color(c.text_sec)
                            .child(preview.clone()),
                    );
                }
            }

            step_stack = step_stack.child(step_card);
            if idx + 1 < total_steps {
                step_stack = step_stack.child(
                    div()
                        .pl(px(18.0))
                        .text_size(px(12.0))
                        .text_color(c.text_mut)
                        .child("↓"),
                );
            }
        }

        // Editable input parameters section (when params exist)
        let params_block = if !state.detail_draft.params.is_empty() {
            let mut p_row = div().flex().flex_wrap().gap(px(8.0));
            for (k, v) in &state.detail_draft.params {
                p_row = p_row.child(render_editable_field(
                    SharedString::from(format!("auto-param-{k}")),
                    k,
                    v,
                    "",
                    AutomationInputTarget::EditParamValue(k.clone()),
                    &state.active_input,
                    30.0,
                    true,
                    c,
                    on_action,
                    cx,
                ));
            }
            Some(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.text_sec)
                            .child(tr_str(lang, "输入参数", "Input Parameters")),
                    )
                    .child(p_row),
            )
        } else {
            None
        };

        // Standard Exit Code Legend (`0` / `10` / `20`)
        let exit_legend = div()
            .px(px(10.0))
            .py(px(7.0))
            .rounded(px(8.0))
            .bg(c.bg_input)
            .border_1()
            .border_color(c.border)
            .flex()
            .items_center()
            .flex_wrap()
            .gap(px(8.0))
            .child(
                div()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c.text_sec)
                    .child(tr_str(lang, "退出码契约:", "Exit Codes:")),
            )
            .child(pill_badge(
                tr_str(lang, "0 成功交付", "0 Success"),
                c.green,
                c.green_soft,
            ))
            .child(pill_badge(
                tr_str(lang, "10 无变化跳过", "10 No-Op Skip"),
                c.teal,
                c.teal_soft,
            ))
            .child(pill_badge(
                tr_str(lang, "20 人工接管", "20 Human Takeover"),
                c.amber,
                c.amber_soft,
            ));

        card = card
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(c.text_pri)
                            .child(tr_str(
                                lang,
                                "0-Token 执行管线 (线性步骤)",
                                "0-Token Execution Pipeline",
                            )),
                    )
                    .child(pill_badge("fabushi.automation/v1", c.teal, c.teal_soft)),
            )
            .child(step_stack)
            .when_some(params_block, |el, pb| el.child(pb))
            .child(exit_legend);
    }

    card
}

fn render_run_timeline_card<V: 'static>(
    state: &AutomationsStudioState,
    item: &AutomationEntry,
    c: StudioColors,
    lang: &str,
    on_action: &Rc<dyn Fn(&mut V, AutomationStudioAction, &mut Context<V>)>,
    cx: &mut Context<V>,
) -> Div {
    let mut section = div()
        .w_full()
        .p(px(15.0))
        .rounded(px(12.0))
        .bg(c.bg_card)
        .border_1()
        .border_color(c.border)
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(c.text_pri)
                        .child(tr_str(
                            lang,
                            "运行历史与实时追踪",
                            "Run History & Live Trace Timeline",
                        )),
                )
                .child(pill_badge(
                    format!(
                        "{} {}",
                        item.runs.len(),
                        tr_str(lang, "条记录", "runs")
                    ),
                    c.text_sec,
                    c.slate_soft,
                )),
        );

    if item.runs.is_empty() {
        section = section.child(
            div()
                .px(px(12.0))
                .py(px(14.0))
                .rounded(px(8.0))
                .bg(c.bg_input)
                .text_size(px(12.0))
                .text_color(c.text_mut)
                .child(tr_str(
                    lang,
                    "暂无运行记录。点击上方「🧪 试跑 (Dry-Run)」或「▶ 立即运行」验证输出。",
                    "No runs yet. Click \"🧪 Dry-Run\" or \"▶ Run Now\" above to verify output.",
                )),
        );
        return section;
    }

    for run in &item.runs {
        section = section.child(render_single_run_card(
            state,
            &item.workflow_id,
            run,
            c,
            lang,
            on_action,
            cx,
        ));
    }

    section
}

fn render_single_run_card<V: 'static>(
    state: &AutomationsStudioState,
    workflow_id: &str,
    run: &AutomationRunTimelineItem,
    c: StudioColors,
    lang: &str,
    on_action: &Rc<dyn Fn(&mut V, AutomationStudioAction, &mut Context<V>)>,
    cx: &mut Context<V>,
) -> Stateful<Div> {
    let (badge_fg, badge_bg) = c.badge_palette(run.badge);
    let expanded = state.expanded_run_ids.contains(&run.run_id);
    let rid_exp = run.run_id.clone();
    let act_exp = Rc::clone(on_action);

    let dur_str = run
        .duration_ms
        .map(|ms| format!("{ms}ms"))
        .unwrap_or_else(|| "…".to_string());
    let tok_str = if run.llm_tokens_used == 0 {
        "0 Token".to_string()
    } else {
        format!("{} Token", run.llm_tokens_used)
    };
    let ts_str = format_timestamp_short(run.finished_at_ms.unwrap_or(run.started_at_ms));
    let needs_takeover = matches!(
        run.badge,
        AutomationRunBadge::PausedTakeover | AutomationRunBadge::PausedApproval
    );

    let mut card = div()
        .id(SharedString::from(format!("auto-run-card-{}", run.run_id)))
        .w_full()
        .p(px(12.0))
        .rounded(px(9.0))
        .bg(c.bg_input)
        .border_1()
        .border_color(if needs_takeover {
            c.amber
        } else if run.badge == AutomationRunBadge::Failed {
            c.danger
        } else {
            c.border
        })
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(px(6.0))
                        .child(pill_badge(run.badge.label(lang), badge_fg, badge_bg))
                        .child(pill_badge(
                            if run.dry_run { "Dry-Run" } else { "Live" },
                            c.text_sec,
                            c.slate_soft,
                        ))
                        .child(pill_badge(
                            tok_str,
                            if run.llm_tokens_used == 0 {
                                c.teal
                            } else {
                                c.text_sec
                            },
                            if run.llm_tokens_used == 0 {
                                c.teal_soft
                            } else {
                                c.slate_soft
                            },
                        ))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(c.text_mut)
                                .child(format!("{dur_str} · {ts_str}")),
                        ),
                )
                .when(!run.traces.is_empty(), |el| {
                    el.child(
                        div()
                            .id(SharedString::from(format!("auto-run-exp-{}", run.run_id)))
                            .px(px(7.0))
                            .py(px(2.5))
                            .rounded(px(6.0))
                            .bg(c.bg_card)
                            .border_1()
                            .border_color(c.border)
                            .cursor_pointer()
                            .text_size(px(10.5))
                            .text_color(c.text_sec)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    act_exp(
                                        this,
                                        AutomationStudioAction::ToggleRunTraceExpanded(
                                            rid_exp.clone(),
                                        ),
                                        cx,
                                    );
                                }),
                            )
                            .child(if expanded {
                                tr_str(lang, "收起步骤追踪", "Hide Traces")
                            } else {
                                tr_str(lang, "查看步骤追踪", "Step Traces")
                            }),
                    )
                }),
        )
        // Full readable run output (NEVER truncated to 2 unreadable lines)
        .child(
            div()
                .w_full()
                .px(px(10.0))
                .py(px(8.0))
                .rounded(px(7.0))
                .bg(c.bg_card)
                .border_1()
                .border_color(c.border)
                .text_size(px(12.0))
                .text_color(c.text_pri)
                .child(run.full_output.clone()),
        );

    // Inline Human Takeover & Resume bar for PausedForTakeover / PausedForApproval
    if needs_takeover {
        let rid_ok = run.run_id.clone();
        let rid_no = run.run_id.clone();
        let wf_ok = workflow_id.to_string();
        let wf_no = workflow_id.to_string();
        let act_ok = Rc::clone(on_action);
        let act_no = Rc::clone(on_action);
        let reason = run
            .pending_takeover_reason
            .clone()
            .or_else(|| run.pending_approval_reason.clone())
            .unwrap_or_else(|| {
                tr_str(
                    lang,
                    "需要完成人工登录、验证码或审批操作后恢复执行",
                    "Complete human login, CAPTCHA, or approval, then resume",
                )
                .to_string()
            });

        card = card.child(
            div()
                .w_full()
                .px(px(10.0))
                .py(px(8.0))
                .rounded(px(8.0))
                .bg(c.amber_soft)
                .border_1()
                .border_color(c.amber)
                .flex()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c.amber)
                                .child(reason),
                        )
                        .when_some(run.pending_takeover_url.clone(), |el, url| {
                            el.child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(c.text_sec)
                                    .child(format!("URL: {url}")),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id(SharedString::from(format!("auto-takeover-ok-{}", run.run_id)))
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded(px(7.0))
                                .bg(c.amber)
                                .cursor_pointer()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c.on_accent)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        act_ok(
                                            this,
                                            AutomationStudioAction::ResumeTakeover {
                                                run_id: rid_ok.clone(),
                                                workflow_id: wf_ok.clone(),
                                                approve: true,
                                            },
                                            cx,
                                        );
                                    }),
                                )
                                .child(tr_str(lang, "✋ 人工接管并恢复", "✋ Take Over & Resume")),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("auto-takeover-no-{}", run.run_id)))
                                .px(px(8.0))
                                .py(px(5.0))
                                .rounded(px(7.0))
                                .bg(c.bg_card)
                                .border_1()
                                .border_color(c.border_strong)
                                .cursor_pointer()
                                .text_size(px(11.0))
                                .text_color(c.text_sec)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        act_no(
                                            this,
                                            AutomationStudioAction::ResumeTakeover {
                                                run_id: rid_no.clone(),
                                                workflow_id: wf_no.clone(),
                                                approve: false,
                                            },
                                            cx,
                                        );
                                    }),
                                )
                                .child(tr_str(lang, "中止", "Cancel")),
                        ),
                ),
        );
    }

    // Inline AI Self-Heal Patch Proposal Preview & Approve/Reject
    if let Some(ref proposal) = run.self_heal_proposal {
        if !state.dismissed_heal_run_ids.contains(&run.run_id) {
            let wf_heal = workflow_id.to_string();
            let rid_heal = run.run_id.clone();
            let rid_dis = run.run_id.clone();
            let act_apply = Rc::clone(on_action);
            let act_dis = Rc::clone(on_action);
            let patch_preview = serde_json::to_string_pretty(&proposal.patched_node)
                .unwrap_or_else(|_| proposal.rationale.clone());

            card = card.child(
                div()
                    .w_full()
                    .p(px(10.0))
                    .rounded(px(8.0))
                    .bg(c.indigo_soft)
                    .border_1()
                    .border_color(c.indigo)
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .flex_wrap()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(c.indigo)
                                    .child(format!(
                                        "{} ({})",
                                        tr_str(lang, "🩹 AI 自愈补丁建议", "🩹 AI Self-Heal Patch"),
                                        proposal.failed_node_id
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "auto-heal-apply-{}",
                                                run.run_id
                                            )))
                                            .px(px(9.0))
                                            .py(px(4.0))
                                            .rounded(px(6.5))
                                            .bg(c.indigo)
                                            .cursor_pointer()
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(c.on_accent)
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    act_apply(
                                                        this,
                                                        AutomationStudioAction::ApproveSelfHealPatch {
                                                            workflow_id: wf_heal.clone(),
                                                            run_id: rid_heal.clone(),
                                                        },
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child(tr_str(
                                                lang,
                                                "✓ 批准并应用补丁",
                                                "✓ Approve & Apply",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "auto-heal-dismiss-{}",
                                                run.run_id
                                            )))
                                            .px(px(8.0))
                                            .py(px(4.0))
                                            .rounded(px(6.5))
                                            .bg(c.bg_card)
                                            .cursor_pointer()
                                            .text_size(px(11.0))
                                            .text_color(c.text_sec)
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    act_dis(
                                                        this,
                                                        AutomationStudioAction::DismissSelfHealPatch {
                                                            run_id: rid_dis.clone(),
                                                        },
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child(tr_str(lang, "忽略", "Dismiss")),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(c.text_pri)
                            .child(proposal.rationale.clone()),
                    )
                    .child(
                        div()
                            .p(px(8.0))
                            .rounded(px(6.0))
                            .bg(c.bg_card)
                            .text_size(px(10.5))
                            .text_color(c.text_sec)
                            .child(patch_preview),
                    ),
            );
        }
    }

    // Expanded per-step live trace rows
    if expanded {
        let mut traces_box = div().flex().flex_col().gap(px(4.0));
        for tr in &run.traces {
            let mut meta = vec![
                tr.node_id.clone(),
                tr.node_kind.clone(),
                tr.status.clone(),
                format!("{}ms", tr.duration_ms),
            ];
            if let Some(code) = tr.exit_code {
                meta.push(format!("exit={code}"));
            }
            if tr.llm_tokens_used > 0 {
                meta.push(format!("{} Token", tr.llm_tokens_used));
            }
            let detail = tr
                .error
                .clone()
                .or_else(|| tr.stdout_preview.clone())
                .or_else(|| tr.stderr_preview.clone())
                .or_else(|| {
                    tr.output
                        .as_ref()
                        .and_then(|v| serde_json::to_string(v).ok())
                })
                .unwrap_or_default();
            traces_box = traces_box.child(
                div()
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(c.bg_card)
                    .border_1()
                    .border_color(c.border)
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.text_sec)
                            .child(meta.join(" · ")),
                    )
                    .when(!detail.trim().is_empty(), |el| {
                        el.child(
                            div()
                                .text_size(px(11.0))
                                .text_color(c.text_pri)
                                .child(detail),
                        )
                    }),
            );
        }
        card = card.child(traces_box);
    }

    card
}
