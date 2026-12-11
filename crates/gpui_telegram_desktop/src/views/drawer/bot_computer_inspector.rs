use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::miniapp_contracts::{FabushiBotSummaryDto, PatchFabushiBotRequest};
use gpui_telegram_proto::{
    BotComputerProfileDto, CodingAgentBotConfig, CodingPermissionMode, ComputerNodeDto,
    ComputerNodeKind, ComputerRunPolicy,
};

use crate::components::bloub_avatar::{AgentAvatarProps, render_agent_avatar};
use crate::components::grok_bot_avatar::trigger_grok_avatar_bounce;
use crate::i18n::tr_str;
use crate::theme::assets::{IconName, tg_icon, tg_icon_rgba};
use crate::theme::openbot_palette::{OpenBotPalette, parse_css_color_to_rgba};
use crate::theme::palette::TdesktopThemePalette;
use crate::views::ContextInspector;
use crate::views::app_shell::fabushi_local_harness::current_local_cua_capability_summary;
use crate::views::computer_workbench::{decode_data_url_image, render_ime_text_preview};
use crate::views::drawer::inspector_panels::{
    apple_switch_pill, muse_collapsible_header, muse_icon_row,
};
use crate::views::drawer::inspector_tabs::{
    BotCompanionTab, BotConfigFocusField, BotFusionStepItem, InspectorAction,
    InspectorAiModelCatalog, InspectorSubpage, OpenBotConfirmGuard, OpenBotInspectorAction,
    OpenBotInspectorTextField, OpenBotSettingsSubpage,
};
use crate::views::stage::openbot_stage_chrome::{
    OpenBotStageIcon, activity_str_to_openbot_mood, openbot_stage_icon,
};
use fabushi_ui_specs::contracts::avatar::{
    AVATAR_COLOR_CHOICES, AvatarColorChoice, AvatarMood, AvatarStyle, BloubExpression, BloubShape,
    avatar_seed_for_face,
};

fn cua_ax_pill_label(os: &str) -> &'static str {
    match os.to_ascii_lowercase().as_str() {
        "macos" | "darwin" => "AX",
        "windows" => "UIA",
        "linux" => "AT-SPI",
        _ => "AX/UIA/AT-SPI",
    }
}

fn rgba_with_alpha(c: Rgba, alpha: f32) -> Rgba {
    Rgba {
        r: c.r,
        g: c.g,
        b: c.b,
        a: alpha,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RoutineStatusTone {
    Muted,
    Danger,
    Warning,
    Running,
}

fn format_routine_last_run_status(raw: &str, lang: &str) -> Option<(String, RoutineStatusTone)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "completed" | "done" | "ok" | "succeeded" | "success" => Some((
            tr_str(lang, "已完成", "Completed").to_string(),
            RoutineStatusTone::Muted,
        )),
        "failed" | "error" | "unavailable" | "rejected" | "timeout" | "timed_out" => Some((
            tr_str(lang, "失败", "Failed").to_string(),
            RoutineStatusTone::Danger,
        )),
        "paused" | "paused_for_approval" | "paused_for_takeover" | "approval" => Some((
            tr_str(lang, "待审批", "Paused").to_string(),
            RoutineStatusTone::Warning,
        )),
        "running" | "queued" | "in_progress" => Some((
            tr_str(lang, "运行中", "Running").to_string(),
            RoutineStatusTone::Running,
        )),
        "skipped" | "cancelled" | "canceled" => Some((
            tr_str(lang, "已跳过", "Skipped").to_string(),
            RoutineStatusTone::Muted,
        )),
        _ => {
            let tone = if lower.contains("fail")
                || lower.contains("err")
                || lower.contains("reject")
                || lower.contains("unavail")
            {
                RoutineStatusTone::Danger
            } else if lower.contains("pause") || lower.contains("approv") {
                RoutineStatusTone::Warning
            } else if lower.contains("run") || lower.contains("queue") {
                RoutineStatusTone::Running
            } else {
                RoutineStatusTone::Muted
            };
            Some((trimmed.to_string(), tone))
        }
    }
}

fn render_routine_schedule_subtitle(
    schedule_label: &str,
    last_run_status: Option<&str>,
    ob: &OpenBotPalette,
    lang: &str,
    font_size: f32,
) -> AnyElement {
    let status_opt = last_run_status.and_then(|s| format_routine_last_run_status(s, lang));
    div()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .items_center()
        .gap(px(4.0))
        .text_size(px(font_size))
        .child(
            div()
                .min_w(px(0.0))
                .truncate()
                .text_color(ob.text_muted())
                .child(schedule_label.to_string()),
        )
        .when_some(status_opt, |row, (status_label, tone)| {
            let status_color = match tone {
                RoutineStatusTone::Danger => ob.danger(),
                RoutineStatusTone::Warning => ob.warning(),
                RoutineStatusTone::Running => rgb(0x0A84FF),
                RoutineStatusTone::Muted => ob.text_muted(),
            };
            row.child(div().flex_shrink_0().text_color(ob.text_dim()).child("·"))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(status_color)
                        .child(status_label),
                )
        })
        .into_any_element()
}

fn format_activity_day_bucket(
    created_at_ms: i64,
    now_local: chrono::DateTime<chrono::Local>,
    lang: &str,
) -> String {
    if created_at_ms <= 0 {
        return tr_str(lang, "近期", "Recent").to_string();
    }
    let Some(dt_utc) = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(created_at_ms)
    else {
        return tr_str(lang, "近期", "Recent").to_string();
    };
    let dt_local = dt_utc.with_timezone(&chrono::Local);
    let dt_date = dt_local.date_naive();
    let today = now_local.date_naive();
    if dt_date == today {
        tr_str(lang, "今天", "Today").to_string()
    } else if today.pred_opt() == Some(dt_date) {
        tr_str(lang, "昨天", "Yesterday").to_string()
    } else {
        dt_local.format("%m-%d").to_string()
    }
}

fn format_activity_local_hhmm(created_at_ms: i64) -> Option<String> {
    if created_at_ms <= 0 {
        return None;
    }
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(created_at_ms)
        .map(|dt| dt.with_timezone(&chrono::Local).format("%H:%M").to_string())
}

fn activity_icon_for_kind(
    kind_lower: &str,
    label_lower: &str,
    fallback: OpenBotStageIcon,
) -> OpenBotStageIcon {
    match kind_lower {
        "tool" => {
            if label_lower.contains("browser")
                || label_lower.contains("web")
                || label_lower.contains("http")
                || label_lower.contains("fetch")
                || label_lower.contains("url")
                || label_lower.contains("search")
                || label_lower.contains("navigate")
                || label_lower.contains("page")
                || label_lower.contains("chrome")
            {
                OpenBotStageIcon::Globe
            } else if label_lower.contains("bash")
                || label_lower.contains("shell")
                || label_lower.contains("exec")
                || label_lower.contains("terminal")
                || label_lower.contains("cmd")
                || label_lower.contains("command")
                || label_lower.contains("script")
                || label_lower.contains("git")
                || label_lower.contains("code")
            {
                OpenBotStageIcon::Terminal
            } else {
                OpenBotStageIcon::Sparkles
            }
        }
        "workflow" => OpenBotStageIcon::Workflow,
        "routine" => OpenBotStageIcon::CalendarClock,
        "memory" => OpenBotStageIcon::Brain,
        "skill" => OpenBotStageIcon::Puzzle,
        "checkpoint" => OpenBotStageIcon::ShieldCheck,
        "chat" => OpenBotStageIcon::MessageCircle,
        _ => fallback,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct ActivityStepVisual {
    icon: OpenBotStageIcon,
    icon_fg: Rgba,
    chip_bg: Rgba,
    detail_fg: Rgba,
}

fn classify_activity_step_visual(
    step: &BotFusionStepItem,
    ob: &OpenBotPalette,
    dot_chip_bg: Rgba,
) -> ActivityStepVisual {
    let status = step.status.trim().to_ascii_lowercase();
    let kind = step.kind.trim().to_ascii_lowercase();
    let label_lower = step.label.trim().to_ascii_lowercase();

    if matches!(
        status.as_str(),
        "failed" | "error" | "unavailable" | "rejected" | "timeout" | "timed_out"
    ) || status.contains("fail")
        || status.contains("error")
        || status.contains("unavailable")
        || status.contains("reject")
    {
        let danger = ob.danger();
        return ActivityStepVisual {
            icon: OpenBotStageIcon::TriangleAlert,
            icon_fg: danger,
            chip_bg: rgba_with_alpha(danger, 0.14),
            detail_fg: rgba_with_alpha(danger, 0.90),
        };
    }

    if matches!(
        status.as_str(),
        "paused" | "paused_for_approval" | "paused_for_takeover" | "approval"
    ) || status.contains("paused")
        || status.contains("approval")
        || status.contains("takeover")
    {
        let warning = ob.warning();
        let icon = if status.contains("approval") || kind == "checkpoint" {
            OpenBotStageIcon::ShieldCheck
        } else {
            OpenBotStageIcon::Pause
        };
        return ActivityStepVisual {
            icon,
            icon_fg: warning,
            chip_bg: rgba_with_alpha(warning, 0.14),
            detail_fg: warning,
        };
    }

    if matches!(
        status.as_str(),
        "running" | "queued" | "in_progress" | "pending"
    ) || status.contains("running")
        || status.contains("queued")
    {
        let running_blue = rgb(0x0A84FF);
        return ActivityStepVisual {
            icon: activity_icon_for_kind(&kind, &label_lower, OpenBotStageIcon::Sparkles),
            icon_fg: running_blue,
            chip_bg: rgba_with_alpha(running_blue, 0.14),
            detail_fg: ob.text_muted(),
        };
    }

    let icon = activity_icon_for_kind(&kind, &label_lower, OpenBotStageIcon::Check);
    let (icon_fg, chip_bg) = if icon == OpenBotStageIcon::Check {
        let ok = ob.success();
        (ok, rgba_with_alpha(ok, 0.12))
    } else {
        (ob.text_secondary(), dot_chip_bg)
    };
    ActivityStepVisual {
        icon,
        icon_fg,
        chip_bg,
        detail_fg: ob.text_muted(),
    }
}

fn render_local_cua_status_card_tdesktop(pal: TdesktopThemePalette, lang: &str) -> AnyElement {
    let summary = current_local_cua_capability_summary();
    let is_zh = lang.starts_with("zh");
    let ax_label = cua_ax_pill_label(&summary.os);
    let pill = |label: &'static str, supported: bool| {
        div()
            .px(px(6.0))
            .py(px(2.0))
            .rounded(px(999.0))
            .bg(if supported {
                TdesktopThemePalette::rgba_with_alpha(pal.success, 0.14)
            } else {
                rgb(pal.input_bg).into()
            })
            .border_1()
            .border_color(if supported {
                TdesktopThemePalette::rgba_with_alpha(pal.success, 0.42)
            } else {
                pal.separator_rgba()
            })
            .flex()
            .items_center()
            .gap(px(4.0))
            .child(div().w(px(5.0)).h(px(5.0)).rounded_full().bg(rgb(
                if supported {
                    pal.success
                } else {
                    pal.text_secondary
                },
            )))
            .child(
                div()
                    .text_size(px(10.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(if supported {
                        pal.text_primary
                    } else {
                        pal.text_secondary
                    }))
                    .child(label),
            )
    };

    let explain = if is_zh {
        "Fabushi 后台非侵入控制：AI 直接在后台操作目标窗口，不抢占焦点、不移动光标；如少数应用需短暂前台提权，完成后自动还原原窗口与光标。"
    } else {
        "Fabushi background control: AI operates windows in the background without stealing focus or moving your cursor, and automatically restores focus if brief foreground escalation is needed."
    };

    div()
        .w_full()
        .p(px(11.0))
        .rounded(px(12.0))
        .bg(pal.card_surface_rgba())
        .border_1()
        .border_color(pal.separator_rgba())
        .flex()
        .flex_col()
        .gap(px(7.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(pal.text_primary))
                        .child(tr_str(lang, "后台电脑控制引擎", "Background CUA Engine")),
                )
                .child(
                    div()
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(999.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14))
                        .border_1()
                        .border_color(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.42))
                        .text_size(px(10.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(pal.accent))
                        .child(summary.active_backend.clone()),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(5.0))
                .child(pill(
                    if is_zh { "后台输入" } else { "BG Input" },
                    summary.background_input_supported,
                ))
                .child(pill(
                    if is_zh {
                        "单窗截图"
                    } else {
                        "Window Capture"
                    },
                    summary.window_capture_supported,
                ))
                .child(pill(
                    if is_zh {
                        "焦点还原"
                    } else {
                        "Focus Auto-Restore"
                    },
                    summary.focus_auto_restore_supported,
                ))
                .child(pill(ax_label, summary.a11y_supported)),
        )
        .child(
            div()
                .text_size(px(10.5))
                .line_height(px(15.0))
                .text_color(rgb(pal.text_secondary))
                .child(explain),
        )
        .when_some(summary.limitation, |col, limit| {
            col.child(
                div()
                    .text_size(px(10.0))
                    .text_color(rgb(pal.text_secondary))
                    .child(if is_zh {
                        format!("当前系统提示：{limit}")
                    } else {
                        format!("Host note: {limit}")
                    }),
            )
        })
        .into_any_element()
}

fn render_local_cua_status_compact_ob(ob: &OpenBotPalette, lang: &str) -> AnyElement {
    let summary = current_local_cua_capability_summary();
    let is_zh = lang.starts_with("zh");
    let ax_label = cua_ax_pill_label(&summary.os);
    let pill = |label: &'static str, supported: bool| {
        div()
            .px(px(6.0))
            .py(px(1.5))
            .rounded(px(999.0))
            .bg(ob.bg_control())
            .border_1()
            .border_color(ob.border_hairline())
            .flex()
            .items_center()
            .gap(px(3.5))
            .child(div().w(px(5.0)).h(px(5.0)).rounded_full().bg(if supported {
                ob.success()
            } else {
                ob.text_muted()
            }))
            .child(
                div()
                    .text_size(px(9.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if supported {
                        ob.text_primary()
                    } else {
                        ob.text_muted()
                    })
                    .child(label),
            )
    };

    div()
        .w_full()
        .min_w(px(0.0))
        .p(px(8.0))
        .rounded(px(9.0))
        .bg(ob.bg_surface())
        .border_1()
        .border_color(ob.border_hairline())
        .flex()
        .flex_col()
        .gap(px(5.0))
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
                        .child(summary.active_backend.clone()),
                )
                .child(
                    div()
                        .text_size(px(9.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if summary.background_input_supported {
                            ob.success()
                        } else {
                            ob.text_muted()
                        })
                        .child(if summary.background_input_supported {
                            tr_str(lang, "后台控制就绪", "BG Ready")
                        } else {
                            tr_str(lang, "焦点保护模式", "Focus Guard")
                        }),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(4.0))
                .child(pill(
                    if is_zh { "后台输入" } else { "BG Input" },
                    summary.background_input_supported,
                ))
                .child(pill(
                    if is_zh {
                        "单窗截图"
                    } else {
                        "Window Capture"
                    },
                    summary.window_capture_supported,
                ))
                .child(pill(
                    if is_zh {
                        "焦点还原"
                    } else {
                        "Focus Auto-Restore"
                    },
                    summary.focus_auto_restore_supported,
                ))
                .child(pill(ax_label, summary.a11y_supported)),
        )
        .into_any_element()
}

fn node_endpoint(node: &ComputerNodeDto) -> &str {
    node.host
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(&node.ip_address)
}

pub fn resolve_bot_computer_binding<'a>(
    computers: &'a [ComputerNodeDto],
    profile: Option<&BotComputerProfileDto>,
) -> (Option<&'a ComputerNodeDto>, Option<&'a ComputerNodeDto>) {
    let explicit = profile
        .and_then(|p| p.bound_node_id.as_deref())
        .and_then(|id| computers.iter().find(|c| c.node_id == id));
    let effective = explicit
        .or_else(|| computers.iter().find(|c| c.is_current_device))
        .or_else(|| computers.first());
    (explicit, effective)
}

fn computer_tier_badge(
    explicit: Option<&ComputerNodeDto>,
    effective: Option<&ComputerNodeDto>,
    lang: &str,
) -> (String, bool) {
    match explicit.or(effective) {
        Some(node) if !node.tier_badge.is_empty() => (node.tier_badge.clone(), true),
        Some(node) if node.kind == ComputerNodeKind::CloudServer => {
            (tr_str(lang, "云电脑", "Cloud").to_string(), true)
        }
        Some(node) if node.kind == ComputerNodeKind::LocalDevice => {
            (tr_str(lang, "本地", "Local").to_string(), true)
        }
        _ => (tr_str(lang, "免费", "Free").to_string(), false),
    }
}

fn format_policy_label(policy: ComputerRunPolicy, lang: &str) -> &'static str {
    if lang.starts_with("zh") {
        policy.label_zh()
    } else {
        policy.label_en()
    }
}

/// Formats the effective model summary displayed in the Bot Profile panel,
/// staying consistent with live Settings AI provider state.
pub fn format_bot_effective_model_label(inspector: &ContextInspector, lang: &str) -> String {
    if let Some(override_model) = inspector.effective_bot_preferred_model() {
        if inspector.ai_models.synced
            && !inspector
                .ai_models
                .is_model_consistent_with_settings(&override_model)
        {
            if lang.starts_with("zh") {
                return format!("{override_model} (与设置不一致)");
            }
            return format!("{override_model} (differs from Settings)");
        }
        return override_model;
    }

    if !inspector.ai_models.needs_provider_selection && !inspector.ai_models.active_model.is_empty()
    {
        if lang.starts_with("zh") {
            format!("跟随设置 · {}", inspector.ai_models.active_model)
        } else {
            format!("Settings · {}", inspector.ai_models.active_model)
        }
    } else if inspector.ai_models.synced && inspector.ai_models.needs_provider_selection {
        tr_str(lang, "未配置模型", "No Model Configured").to_string()
    } else {
        tr_str(lang, "跟随设置默认", "Follow Settings").to_string()
    }
}

/// Formats a monthly active users count with thousands separators (e.g. `12,345`).
pub fn format_mau_count(mau: i64) -> String {
    let n = mau.max(0) as u64;
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

/// Formats the Telegram bot subtitle (`"{mau} 名每月活跃用户"` or `"机器人"`).
pub fn format_bot_mau_subtitle(mau: i64, lang: &str) -> String {
    if mau > 0 {
        let formatted = format_mau_count(mau);
        if lang.starts_with("zh") {
            format!("{formatted} 名每月活跃用户")
        } else {
            format!("{formatted} monthly users")
        }
    } else {
        tr_str(lang, "机器人", "bot").to_string()
    }
}

/// Renders the Muse-inspired Bot Profile overview (`InspectorTab::Profile`):
/// collapsible 基本信息, 快捷指令, and 常用操作 sections (hero & 4-icon segmented bar live in `ContextInspector`).
pub fn render_bot_profile_main(
    inspector: &ContextInspector,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let model = &inspector.profile;
    let bot_id = model.bot_id;
    let is_owner_fabushi = model.is_viewer_owner && inspector.active_fabushi_bot.is_some();

    let clean_username = model.username.trim().trim_start_matches('@').to_string();
    let display_username = if clean_username.is_empty() {
        String::new()
    } else {
        format!("@{clean_username}")
    };

    let has_main_app = model.bot_has_main_app || model.miniapp_url.is_some();
    let launch_uri = model.miniapp_url.clone().or_else(|| {
        (model.bot_has_main_app && !clean_username.is_empty())
            .then(|| format!("gpui-miniapp://{clean_username}/app"))
    });
    let copied_prefix = tr_str(lang, "已复制", "Copied").to_string();

    let info_collapsed = inspector.is_section_collapsed("bot-sec-info");
    let cmds_collapsed = inspector.is_section_collapsed("bot-sec-cmds");
    let actions_collapsed = inspector.is_section_collapsed("bot-sec-actions");

    let mut info_sec =
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(muse_collapsible_header(
                "bot-sec-info-hdr",
                "bot-sec-info",
                tr_str(lang, "基本信息", "Overview"),
                info_collapsed,
                pal,
                cx,
            ));
    if !info_collapsed {
        if !display_username.is_empty() {
            let cp = display_username.clone();
            let cp_fb = display_username.clone();
            info_sec = info_sec.child(muse_icon_row(
                "bot-copy-username",
                IconName::BotRobot,
                pal.accent,
                display_username,
                Some(tr_str(lang, "账号 · 点击复制", "Handle · Click to copy").into()),
                None,
                Some(tg_icon(IconName::Copy, 12.5, pal.text_secondary).into_any_element()),
                pal,
                move |this, cx| {
                    this.show_copied_feedback(format!("{copied_prefix}: {cp_fb}"), cx);
                    this.pending_action = Some(InspectorAction::CopyText(cp.clone()));
                },
                cx,
            ));
        }
        if !model.bio.trim().is_empty() {
            info_sec = info_sec.child(muse_icon_row(
                "bot-info-bio-row",
                IconName::FolderAll,
                pal.text_secondary,
                tr_str(lang, "简介", "About"),
                Some(model.bio.trim().to_string()),
                None,
                None,
                pal,
                |_, _| {},
                cx,
            ));
        }
        if is_owner_fabushi {
            info_sec = info_sec.child(muse_icon_row(
                "bot-action-new-session",
                IconName::ComposePen,
                pal.accent,
                tr_str(lang, "开启新对话 (/new)", "New Session (/new)"),
                Some(tr_str(lang, "重置当前智能体上下文", "Reset conversation context").into()),
                None,
                Some(tg_icon(IconName::ChevronRight, 12.0, pal.text_secondary).into_any_element()),
                pal,
                |this, _| {
                    this.pending_action = Some(InspectorAction::RunBotCommand("/new".to_string()));
                },
                cx,
            ));
        }
        if has_main_app {
            let url = launch_uri.clone().unwrap_or_default();
            let app_title = model
                .miniapp_title
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| tr_str(lang, "打开小程序", "Open Mini App").to_string());
            info_sec = info_sec
                .child(muse_icon_row(
                    "inspector-launch-miniapp-btn",
                    IconName::FolderBots,
                    pal.accent,
                    app_title,
                    Some(tr_str(lang, "启动嵌入式交互应用", "Launch embedded app").into()),
                    Some(pal.accent),
                    Some(tg_icon(IconName::ChevronRight, 12.0, pal.accent).into_any_element()),
                    pal,
                    move |this, _| {
                        this.pending_action = Some(InspectorAction::LaunchMiniApp(url.clone()));
                    },
                    cx,
                ))
                .child(
                    div()
                        .id("inspector-miniapp-tos-link")
                        .cursor_pointer()
                        .px(px(6.0))
                        .py(px(2.0))
                        .text_size(px(11.0))
                        .text_color(rgb(pal.text_secondary))
                        .hover(|s| s.text_color(rgb(pal.accent)).underline())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.pending_action = Some(InspectorAction::OpenMiniAppTos);
                                cx.notify();
                            }),
                        )
                        .child(tr_str(
                            lang,
                            "查看小程序服务条款",
                            "Mini App Terms of Service",
                        )),
                );
        }
    }

    let cmds_sec = (!model.bot_commands.is_empty()).then(|| {
        let mut sec = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(muse_collapsible_header(
                "bot-sec-cmds-hdr",
                "bot-sec-cmds",
                tr_str(lang, "快捷指令", "Quick Commands"),
                cmds_collapsed,
                pal,
                cx,
            ));
        if !cmds_collapsed {
            for (idx, (cmd, desc)) in model.bot_commands.iter().enumerate() {
                let slash = if cmd.starts_with('/') {
                    cmd.clone()
                } else {
                    format!("/{cmd}")
                };
                let run_cmd = slash.clone();
                let sub = (!desc.trim().is_empty()).then(|| desc.trim().to_string());
                sec = sec.child(muse_icon_row(
                    SharedString::from(format!("bot-cmd-row-{idx}")),
                    IconName::TerminalMcp,
                    pal.text_secondary,
                    slash,
                    sub,
                    None,
                    None,
                    pal,
                    move |this, _| {
                        this.pending_action = Some(InspectorAction::RunBotCommand(run_cmd.clone()));
                    },
                    cx,
                ));
            }
        }
        sec
    });

    let mut actions_sec =
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(muse_collapsible_header(
                "bot-sec-actions-hdr",
                "bot-sec-actions",
                tr_str(lang, "常用操作", "Actions"),
                actions_collapsed,
                pal,
                cx,
            ));
    if !actions_collapsed {
        let notif_on = model.is_notifications_enabled;
        actions_sec = actions_sec.child(muse_icon_row(
            "bot-action-mute",
            if notif_on {
                IconName::Speaker
            } else {
                IconName::Mute
            },
            if notif_on {
                pal.accent
            } else {
                pal.text_secondary
            },
            tr_str(lang, "消息通知", "Notifications"),
            Some(
                if notif_on {
                    tr_str(lang, "已开启消息提醒", "Alerts enabled")
                } else {
                    tr_str(lang, "已静音通知", "Muted")
                }
                .to_string(),
            ),
            None,
            Some(apple_switch_pill(notif_on, pal).into_any_element()),
            pal,
            |this, _| {
                this.profile.is_notifications_enabled = !this.profile.is_notifications_enabled;
                this.pending_action = Some(InspectorAction::ToggleNotifications(
                    this.profile.is_notifications_enabled,
                ));
            },
            cx,
        ));
        if model.bot_can_join_groups || is_owner_fabushi {
            let target_bot_id = inspector
                .active_fabushi_bot
                .as_ref()
                .map(|b| b.bot_user_id.max(0) as u64)
                .filter(|&id| id > 0)
                .unwrap_or(bot_id);
            actions_sec = actions_sec.child(muse_icon_row(
                "bot-profile-add-to-group",
                IconName::GroupUsers,
                pal.accent,
                tr_str(lang, "添加到群聊", "Add to Group"),
                Some(
                    tr_str(
                        lang,
                        "拉入群聊并添加其他成员或 Bot",
                        "Start a group with this bot",
                    )
                    .into(),
                ),
                None,
                Some(tg_icon(IconName::ChevronRight, 12.0, pal.text_secondary).into_any_element()),
                pal,
                move |this, _| {
                    this.pending_action = Some(InspectorAction::OpenAddBotToGroup(target_bot_id));
                },
                cx,
            ));
        }
    }

    div()
        .flex()
        .flex_col()
        .gap(px(14.0))
        .when_some(copied_feedback_banner(inspector, pal), |col, banner| {
            col.child(banner)
        })
        .child(info_sec)
        .when_some(cmds_sec, |col, sec| col.child(sec))
        .child(actions_sec)
        .into_any_element()
}

/// Renders the synchronized Built-in Browser status & live preview card.
/// No longer mounted inside Bot Profile (`bot资料页`) per user UX specification.
#[allow(dead_code)]
pub fn render_bot_profile_synced_browser_card(
    inspector: &ContextInspector,
    pal: TdesktopThemePalette,
    lang: &str,
    id_suffix: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let is_zh = lang.starts_with("zh");
    let br = &inspector.synced_browser;
    let tab_count = br.tabs.len();
    let active_sid = br.active_session_id.clone();
    let display_title = if !br.active_title.trim().is_empty() {
        br.active_title.trim().to_string()
    } else if !br.active_url.trim().is_empty() {
        br.active_url.trim().to_string()
    } else if is_zh {
        "未打开网页 · 与内置浏览器实时同步".to_string()
    } else {
        "No page open · Synced with built-in browser".to_string()
    };
    let display_url = if !br.active_url.trim().is_empty() {
        br.active_url.trim().to_string()
    } else if is_zh {
        "点击下方「打开预览」可同步查看与操控".to_string()
    } else {
        "Click Open Preview to view & control live".to_string()
    };
    let badge_text = if br.needs_takeover {
        if is_zh {
            "须采取行动".to_string()
        } else {
            "Action needed".to_string()
        }
    } else if !br.status_label.trim().is_empty() {
        br.status_label.trim().to_string()
    } else if tab_count > 0 {
        if is_zh {
            format!("已同步 · {tab_count} 页")
        } else {
            format!("Synced · {tab_count} tab(s)")
        }
    } else if is_zh {
        "已同步".to_string()
    } else {
        "Synced".to_string()
    };
    let badge_fg = if br.needs_takeover {
        ob.warning()
    } else {
        ob.success()
    };
    let sid_for_thumb = active_sid.clone();
    let sid_for_preview = active_sid.clone();
    let sid_for_full = active_sid;
    let preview_img = br.preview_image.clone();

    div()
        .id(SharedString::from(format!(
            "bot-profile-synced-browser-{id_suffix}"
        )))
        .w_full()
        .p(px(12.0))
        .rounded(px(12.0))
        .bg(ob.bg_surface())
        .border_1()
        .border_color(if br.needs_takeover {
            ob.warning()
        } else {
            ob.border_hairline()
        })
        .flex()
        .flex_col()
        .gap(px(9.0))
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
                        .min_w(px(0.0))
                        .child(
                            div()
                                .w(px(26.0))
                                .h(px(26.0))
                                .rounded_full()
                                .bg(rgb(0xEA580C))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(tg_icon(IconName::CommunityGlobe, 13.5, 0xFFFFFF)),
                        )
                        .child(
                            div()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .truncate()
                                        .child(tr_str(lang, "浏览器", "Browser")),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(ob.text_muted())
                                        .truncate()
                                        .child(tr_str(
                                            lang,
                                            "与内置浏览器实时同步",
                                            "Synced with built-in browser",
                                        )),
                                ),
                        ),
                )
                .child(
                    div()
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded_full()
                        .bg(ob.bg_control())
                        .border_1()
                        .border_color(ob.border_hairline())
                        .text_size(px(10.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(badge_fg)
                        .flex_shrink_0()
                        .child(badge_text),
                ),
        )
        .child(
            div()
                .id(SharedString::from(format!(
                    "bot-profile-browser-thumb-{id_suffix}"
                )))
                .w_full()
                .h(px(136.0))
                .rounded(px(9.0))
                .overflow_hidden()
                .bg(rgb(0x111827))
                .border_1()
                .border_color(ob.border_hairline())
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.pending_openbot_action =
                            Some(OpenBotInspectorAction::OpenBrowserPreview {
                                session_id: sid_for_thumb.clone(),
                            });
                        cx.notify();
                    }),
                )
                .when_some(preview_img.clone(), |el, img_arc| {
                    el.child(img(img_arc).size_full().object_fit(ObjectFit::Contain))
                })
                .when(preview_img.is_none(), |el| {
                    el.child(
                        div()
                            .px(px(12.0))
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(4.0))
                            .child(tg_icon(IconName::CommunityGlobe, 20.0, 0x94A3B8))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xE2E8F0))
                                    .truncate()
                                    .child(display_title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(rgb(0x94A3B8))
                                    .truncate()
                                    .child(display_url.clone()),
                            ),
                    )
                }),
        )
        .when(preview_img.is_some(), |el| {
            el.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_primary())
                            .truncate()
                            .child(display_title),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(ob.text_muted())
                            .truncate()
                            .child(display_url),
                    ),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "bot-profile-open-browser-preview-{id_suffix}"
                        )))
                        .flex_1()
                        .h(px(32.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.accent))
                        .hover(|s| s.opacity(0.9))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xFFFFFF))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.pending_openbot_action =
                                    Some(OpenBotInspectorAction::OpenBrowserPreview {
                                        session_id: sid_for_preview.clone(),
                                    });
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "打开预览", "Open Preview")),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "bot-profile-open-builtin-browser-{id_suffix}"
                        )))
                        .px(px(12.0))
                        .h(px(32.0))
                        .rounded(px(8.0))
                        .bg(ob.bg_control())
                        .border_1()
                        .border_color(ob.border_hairline())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_primary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.pending_openbot_action =
                                    Some(OpenBotInspectorAction::OpenBuiltInBrowser {
                                        session_id: sid_for_full.clone(),
                                    });
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "内置浏览器", "Full Browser")),
                ),
        )
        .into_any_element()
}

/// Interactive OpenBot `284px` Avatar Editor popover toggled from the hero avatar's pencil badge:
/// Photo upload/remove, Plush/Flat style tabs + Reset + Shuffle, 5-column grid of all 13
/// `BloubShape` silhouettes, 4-column grid of 16 `BloubExpression` eyes, and 9×2 grid of 18 colors.
pub fn render_bot_avatar_editor_popover(
    inspector: &ContextInspector,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let Some(fab) = inspector.active_fabushi_bot.clone() else {
        return div().into_any_element();
    };
    let ob = pal.openbot_palette();
    let is_dark = pal.mode.is_dark();
    let target_bot_id = fab.bot_user_id.max(0) as u64;
    let parsed =
        crate::components::avatar::parse_fabushi_avatar_spec(&fab.avatar_shape, &fab.avatar_color);
    let seed_base = if fab.agent_id.trim().is_empty() {
        format!("bot-{target_bot_id}")
    } else {
        fab.agent_id.clone()
    };
    let cur_hue = parsed.hue;
    let cur_color_hex = parsed.color_hex;
    let cur_shape = parsed.shape.unwrap_or_else(|| {
        fabushi_ui_specs::contracts::avatar::bloub_avatar_profile(
            &seed_base,
            cur_hue,
            cur_color_hex.as_deref(),
        )
        .shape
    });
    let cur_expr = parsed.expression.unwrap_or(inspector.bot_avatar_expression);
    let is_flat = parsed.style_flat;
    let cur_style = if is_flat {
        AvatarStyle::Flat
    } else {
        AvatarStyle::Plush
    };
    let auto_preview_color =
        fabushi_ui_specs::contracts::avatar::bloub_avatar_profile(&seed_base, None, None).color;

    let make_preview = |shape: BloubShape, expr: BloubExpression, sz: f32| {
        let seed = avatar_seed_for_face(&seed_base, shape, expr, cur_style)
            .unwrap_or_else(|_| format!("plush:{}", shape.as_str()));
        let mut props = AgentAvatarProps::new(seed)
            .with_size(sz)
            .with_mood(AvatarMood::Idle);
        props.shape_override = Some(shape);
        props.expression_override = Some(expr);
        props.hue = cur_hue;
        props.color = cur_color_hex
            .clone()
            .or_else(|| cur_hue.is_none().then(|| auto_preview_color.clone()));
        props.dark_scheme = is_dark;
        render_agent_avatar(&props, None, 0.0)
    };

    let has_custom_photo = inspector.bot_avatar_custom_photo.is_some();
    let upload_photo_preview = inspector.bot_avatar_custom_photo.clone();
    let photo_section = div()
        .w_full()
        .px(px(10.0))
        .py(px(10.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_secondary())
                        .child(tr_str(lang, "头像图片", "IMAGE")),
                )
                .when(has_custom_photo, |row| {
                    row.child(
                        div()
                            .id("bot-avatar-remove-photo")
                            .cursor_pointer()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(5.0))
                            .hover(|s| s.bg(ob.hover()))
                            .text_size(px(11.0))
                            .text_color(ob.danger())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.bot_avatar_custom_photo = None;
                                    this.profile.avatar_path = None;
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "移除", "Remove")),
                    )
                }),
        )
        .child(
            div()
                .id("bot-avatar-upload-photo")
                .cursor_pointer()
                .w_full()
                .min_h(px(58.0))
                .px(px(10.0))
                .py(px(8.0))
                .rounded(px(9.0))
                .bg(ob.bg_control())
                .border_1()
                .border_color(ob.border_strong_hairline())
                .hover(|s| s.bg(ob.bg_control_hover()))
                .flex()
                .items_center()
                .gap(px(10.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.pending_action = Some(InspectorAction::OpenEditPeer);
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .w(px(38.0))
                        .h(px(38.0))
                        .rounded_full()
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(if let Some(path) = upload_photo_preview {
                            img(path)
                                .w(px(38.0))
                                .h(px(38.0))
                                .object_fit(ObjectFit::Cover)
                                .into_any_element()
                        } else {
                            crate::components::avatar::render_canonical_bot_avatar(
                                &seed_base,
                                Some(&fab.avatar_shape),
                                Some(&fab.avatar_color),
                                38.0,
                                AvatarMood::Idle,
                                None,
                                is_dark,
                            )
                            .into_any_element()
                        }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_primary())
                                .child(if has_custom_photo {
                                    tr_str(lang, "替换头像图片", "Replace image")
                                } else {
                                    tr_str(lang, "上传自定义图片", "Upload image")
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(ob.text_muted())
                                .child("PNG / JPEG / WebP · 1:1"),
                        ),
                ),
        );

    let agent_reset = seed_base.clone();
    let agent_shuffle = seed_base.clone();
    let shape_header = div()
        .w_full()
        .px(px(10.0))
        .pt(px(8.0))
        .pb(px(4.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(2.0))
                .p(px(2.0))
                .rounded(px(7.0))
                .bg(ob.bg_canvas())
                .border_1()
                .border_color(ob.border_hairline())
                .child(
                    div()
                        .id("bot-avatar-style-plush")
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(5.0))
                        .bg(if !is_flat {
                            ob.bg_control_active()
                        } else {
                            Rgba::default()
                        })
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if !is_flat {
                            ob.text_primary()
                        } else {
                            ob.text_muted()
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.bot_avatar_style_flat = false;
                                let default_spec = match this.bot_avatar_category_tab {
                                    1 => "sutra:shakya",
                                    2 => "headcase:astro",
                                    _ => "prism:bell",
                                };
                                this.pending_action = Some(InspectorAction::PatchFabushiBot {
                                    bot_id: target_bot_id,
                                    req: PatchFabushiBotRequest {
                                        avatar_shape: Some(default_spec.to_string()),
                                        ..Default::default()
                                    },
                                });
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "彩虹3D", "Prism")),
                )
                .child(
                    div()
                        .id("bot-avatar-style-flat")
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(5.0))
                        .bg(if is_flat {
                            ob.bg_control_active()
                        } else {
                            Rgba::default()
                        })
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if is_flat {
                            ob.text_primary()
                        } else {
                            ob.text_muted()
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.bot_avatar_style_flat = true;
                                let shape_spec =
                                    crate::components::avatar::format_fabushi_avatar_shape_spec(
                                        true, cur_shape, cur_expr,
                                    );
                                this.pending_action = Some(InspectorAction::PatchFabushiBot {
                                    bot_id: target_bot_id,
                                    req: PatchFabushiBotRequest {
                                        avatar_shape: Some(shape_spec),
                                        ..Default::default()
                                    },
                                });
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "扁平", "Flat")),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(4.0))
                .child(
                    div()
                        .id("bot-avatar-reset-btn")
                        .cursor_pointer()
                        .px(px(7.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .bg(ob.bg_control())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .text_size(px(11.0))
                        .text_color(ob.text_secondary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                trigger_grok_avatar_bounce(&agent_reset);
                                crate::components::bloub_avatar::trigger_live_avatar_power(
                                    &format!("inspector-hero:{target_bot_id}"),
                                );
                                this.bot_avatar_style_flat = false;
                                this.bot_avatar_category_tab = 0;
                                this.bot_avatar_expression = BloubExpression::Neutre;
                                this.bot_avatar_custom_photo = None;
                                this.pending_action = Some(InspectorAction::PatchFabushiBot {
                                    bot_id: target_bot_id,
                                    req: PatchFabushiBotRequest {
                                        avatar_shape: Some("prism:bell".to_string()),
                                        avatar_color: Some("prism_rainbow".to_string()),
                                        ..Default::default()
                                    },
                                });
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "重置", "Reset")),
                )
                .child(
                    div()
                        .id("bot-avatar-shuffle-btn")
                        .cursor_pointer()
                        .px(px(7.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .bg(ob.bg_control())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .text_size(px(11.0))
                        .text_color(ob.text_secondary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                trigger_grok_avatar_bounce(&agent_shuffle);
                                crate::components::bloub_avatar::trigger_live_avatar_power(
                                    &format!("inspector-hero:{target_bot_id}"),
                                );
                                let tick = std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .map(|d| d.subsec_nanos() as usize)
                                    .unwrap_or(1);
                                let (shape_spec, color_val) = if !this.bot_avatar_style_flat {
                                    use fabushi_ui_specs::avatar::{PrismColorId, PrismShapeId};
                                    let next_ps = PrismShapeId::ALL[tick % PrismShapeId::ALL.len()];
                                    let next_pc =
                                        PrismColorId::ALL[(tick / 13) % PrismColorId::ALL.len()];
                                    this.bot_avatar_category_tab = 0;
                                    (next_ps.wire_id().to_string(), next_pc.as_str().to_string())
                                } else {
                                    let next_choice = AVATAR_COLOR_CHOICES
                                        [(tick / 13) % AVATAR_COLOR_CHOICES.len()];
                                    let cv = match next_choice {
                                        AvatarColorChoice::Hue { hue, .. } => {
                                            hue.swatch().to_string()
                                        }
                                        AvatarColorChoice::Preset { color, .. } => {
                                            color.to_string()
                                        }
                                    };
                                    let next_shape = BloubShape::ALL[tick % BloubShape::ALL.len()];
                                    let next_expr = BloubExpression::ALL
                                        [(tick / 7) % BloubExpression::ALL.len()];
                                    this.bot_avatar_expression = next_expr;
                                    (
                                        crate::components::avatar::format_fabushi_avatar_shape_spec(
                                            true, next_shape, next_expr,
                                        ),
                                        cv,
                                    )
                                };
                                this.pending_action = Some(InspectorAction::PatchFabushiBot {
                                    bot_id: target_bot_id,
                                    req: PatchFabushiBotRequest {
                                        avatar_shape: Some(shape_spec),
                                        avatar_color: Some(color_val),
                                        ..Default::default()
                                    },
                                });
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "随机", "Shuffle")),
                ),
        );

    // 4-column grid: 16 Fabushi Prism 3D objects (Tab 0), 12 Sutra (Tab 1), 18 Crew (Tab 2), or 13 flat shapes
    let mut shape_grid = div()
        .w_full()
        .px(px(10.0))
        .pb(px(10.0))
        .flex()
        .flex_col()
        .gap(px(4.0));
    let active_prism_color = fabushi_ui_specs::avatar::PrismColorId::from_color_spec(
        &fab.avatar_color,
    );
    if !is_flat {
        use fabushi_ui_specs::avatar::PrismShapeId;
        let active_cat_tab = match inspector.bot_avatar_category_tab {
            1 => 1u8,
            2 => 2u8,
            _ => 0u8,
        };
        let active_prism = parsed.prism_shape.or_else(|| {
            let l = fab.avatar_shape.trim().to_ascii_lowercase();
            let is_hc = l.starts_with("sutra:")
                || l.starts_with("headcase:")
                || l.starts_with("core:")
                || l.starts_with("plush:");
            if is_hc {
                None
            } else {
                Some(
                    parsed
                        .shape
                        .map(PrismShapeId::from_bloub_shape)
                        .unwrap_or_else(|| PrismShapeId::from_seed(&seed_base)),
                )
            }
        });
        let active_hc = parsed
            .head_case
            .or_else(|| fabushi_ui_specs::avatar::head_cases::HeadCaseId::parse(&fab.avatar_shape));
        let cat_bar = div()
            .w_full()
            .p(px(2.0))
            .rounded(px(7.0))
            .bg(ob.bg_canvas())
            .border_1()
            .border_color(ob.border_hairline())
            .flex()
            .items_center()
            .gap(px(2.5))
            .child(
                div()
                    .id("bot-avatar-cat-prism")
                    .flex_1()
                    .cursor_pointer()
                    .py(px(3.5))
                    .rounded(px(5.0))
                    .bg(if active_cat_tab == 0 {
                        ob.bg_control_active()
                    } else {
                        Rgba::default()
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(10.0))
                    .font_weight(if active_cat_tab == 0 {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if active_cat_tab == 0 {
                        ob.text_primary()
                    } else {
                        ob.text_muted()
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.bot_avatar_category_tab = 0;
                            cx.notify();
                        }),
                    )
                    .child(tr_str(lang, "彩虹 · 16", "Prism")),
            )
            .child(
                div()
                    .id("bot-avatar-cat-sutra")
                    .flex_1()
                    .cursor_pointer()
                    .py(px(3.5))
                    .rounded(px(5.0))
                    .bg(if active_cat_tab == 1 {
                        ob.bg_control_active()
                    } else {
                        Rgba::default()
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(10.0))
                    .font_weight(if active_cat_tab == 1 {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if active_cat_tab == 1 {
                        ob.text_primary()
                    } else {
                        ob.text_muted()
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.bot_avatar_category_tab = 1;
                            cx.notify();
                        }),
                    )
                    .child(tr_str(lang, "佛经 · 12", "Sutra")),
            )
            .child(
                div()
                    .id("bot-avatar-cat-crew")
                    .flex_1()
                    .cursor_pointer()
                    .py(px(3.5))
                    .rounded(px(5.0))
                    .bg(if active_cat_tab == 2 {
                        ob.bg_control_active()
                    } else {
                        Rgba::default()
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(10.0))
                    .font_weight(if active_cat_tab == 2 {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if active_cat_tab == 2 {
                        ob.text_primary()
                    } else {
                        ob.text_muted()
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.bot_avatar_category_tab = 2;
                            cx.notify();
                        }),
                    )
                    .child(tr_str(lang, "山海 · 18", "Crew")),
            );
        shape_grid = shape_grid.child(cat_bar);

        let presets_slice: &[(&str, &str)] = match active_cat_tab {
            0 => &crate::components::avatar::FABUSHI_PRISM_AVATAR_PRESETS,
            1 => &crate::components::avatar::FABUSHI_SUTRA_AVATAR_PRESETS,
            _ => &crate::components::avatar::FABUSHI_CREW_AVATAR_PRESETS,
        };
        let current_lower = fab.avatar_shape.trim().to_ascii_lowercase();
        for (row_idx, chunk) in presets_slice.chunks(4).enumerate() {
            let mut row = div().w_full().flex().items_center().gap(px(4.0));
            for (col_idx, &(spec, label)) in chunk.iter().enumerate() {
                let idx = row_idx * 4 + col_idx;
                let selected = if active_cat_tab == 0 {
                    let tile_ps = PrismShapeId::parse(spec);
                    current_lower == spec || (tile_ps.is_some() && tile_ps == active_prism)
                } else {
                    let tile_hc = fabushi_ui_specs::avatar::head_cases::HeadCaseId::parse(spec);
                    current_lower == spec || (tile_hc.is_some() && tile_hc == active_hc)
                };
                let (zh_name, en_name) = match label.split_once('·') {
                    Some((zh, en)) => (zh.trim(), en.trim()),
                    None => (label.trim(), ""),
                };
                let agent_bounce = seed_base.clone();
                let shape_spec = spec.to_string();
                let preview = if active_cat_tab == 0 {
                    let ps = PrismShapeId::parse(spec).unwrap_or(PrismShapeId::Bell);
                    let pc = active_prism_color.unwrap_or_else(|| ps.default_color());
                    crate::components::avatar::render_prism_bot_avatar_interactive(
                        format!("insp-prism-{idx}-{}-{}", ps.as_str(), pc.as_str()),
                        None,
                        &seed_base,
                        ps,
                        pc,
                        30.0,
                        AvatarMood::Idle,
                        None,
                        false,
                        crate::components::bloub_avatar::AvatarMotionMode::Idle,
                        false,
                        None,
                        is_dark,
                    )
                } else {
                    crate::components::avatar::render_canonical_bot_avatar(
                        &format!("insp-hc-{active_cat_tab}-{idx}-{spec}"),
                        Some(spec),
                        cur_color_hex.as_deref(),
                        30.0,
                        AvatarMood::Idle,
                        None,
                        is_dark,
                    )
                };
                row = row.child(
                    div()
                        .id(SharedString::from(format!(
                            "fabushi-insp-plush-{active_cat_tab}-{idx}"
                        )))
                        .flex_1()
                        .min_w(px(0.0))
                        .py(px(4.0))
                        .px(px(2.0))
                        .cursor_pointer()
                        .rounded(px(8.0))
                        .bg(if selected {
                            ob.bg_control_active()
                        } else {
                            ob.bg_control()
                        })
                        .border_1()
                        .border_color(if selected {
                            ob.text_muted()
                        } else {
                            ob.border_hairline()
                        })
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(2.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                trigger_grok_avatar_bounce(&agent_bounce);
                                crate::components::bloub_avatar::trigger_live_avatar_power(
                                    &format!("inspector-hero:{target_bot_id}"),
                                );
                                this.bot_avatar_style_flat = false;
                                this.pending_action = Some(InspectorAction::PatchFabushiBot {
                                    bot_id: target_bot_id,
                                    req: PatchFabushiBotRequest {
                                        avatar_shape: Some(shape_spec.clone()),
                                        ..Default::default()
                                    },
                                });
                                cx.notify();
                            }),
                        )
                        .child(preview)
                        .child(
                            div()
                                .text_size(px(9.5))
                                .line_height(px(11.0))
                                .font_weight(if selected {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(if selected {
                                    ob.text_primary()
                                } else {
                                    ob.text_secondary()
                                })
                                .whitespace_nowrap()
                                .truncate()
                                .child(zh_name),
                        )
                        .when(!en_name.is_empty(), |tile| {
                            tile.child(
                                div()
                                    .text_size(px(8.0))
                                    .line_height(px(9.5))
                                    .text_color(ob.text_muted())
                                    .whitespace_nowrap()
                                    .truncate()
                                    .child(en_name),
                            )
                        }),
                );
            }
            for _ in chunk.len()..4 {
                row = row.child(div().flex_1().min_w(px(0.0)));
            }
            shape_grid = shape_grid.child(row);
        }
    } else {
        for (row_idx, chunk) in BloubShape::ALL.chunks(5).enumerate() {
            let mut row = div().w_full().flex().items_center().gap(px(4.0));
            for (col_idx, &shape) in chunk.iter().enumerate() {
                let idx = row_idx * 5 + col_idx;
                let selected = cur_shape == shape;
                let agent_bounce = seed_base.clone();
                row = row.child(
                    div()
                        .id(SharedString::from(format!("fabushi-insp-plush-{idx}")))
                        .flex_1()
                        .h(px(44.0))
                        .cursor_pointer()
                        .rounded(px(8.0))
                        .bg(if selected {
                            ob.bg_control_active()
                        } else {
                            ob.bg_control()
                        })
                        .border_1()
                        .border_color(if selected {
                            ob.text_muted()
                        } else {
                            ob.border_hairline()
                        })
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                trigger_grok_avatar_bounce(&agent_bounce);
                                let shape_spec =
                                    crate::components::avatar::format_fabushi_avatar_shape_spec(
                                        this.bot_avatar_style_flat,
                                        shape,
                                        cur_expr,
                                    );
                                this.pending_action = Some(InspectorAction::PatchFabushiBot {
                                    bot_id: target_bot_id,
                                    req: PatchFabushiBotRequest {
                                        avatar_shape: Some(shape_spec),
                                        ..Default::default()
                                    },
                                });
                                cx.notify();
                            }),
                        )
                        .child(make_preview(shape, cur_expr, 30.0)),
                );
            }
            for _ in chunk.len()..5 {
                row = row.child(div().flex_1().h(px(44.0)));
            }
            shape_grid = shape_grid.child(row);
        }
    }

    // 4-column grid of all 16 BloubExpression eyes/expressions
    let mut eyes_grid = div()
        .w_full()
        .px(px(10.0))
        .pb(px(10.0))
        .flex()
        .flex_col()
        .gap(px(4.0));
    for (row_idx, chunk) in BloubExpression::ALL.chunks(4).enumerate() {
        let mut row = div().w_full().flex().items_center().gap(px(4.0));
        for (col_idx, &expr) in chunk.iter().enumerate() {
            let idx = row_idx * 4 + col_idx;
            let selected = cur_expr == expr;
            row = row.child(
                div()
                    .id(SharedString::from(format!("fabushi-insp-eyes-{idx}")))
                    .flex_1()
                    .h(px(42.0))
                    .cursor_pointer()
                    .rounded(px(8.0))
                    .bg(if selected {
                        ob.bg_control_active()
                    } else {
                        ob.bg_control()
                    })
                    .border_1()
                    .border_color(if selected {
                        ob.text_muted()
                    } else {
                        ob.border_hairline()
                    })
                    .hover(|s| s.bg(ob.bg_control_hover()))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.bot_avatar_expression = expr;
                            let shape_spec =
                                crate::components::avatar::format_fabushi_avatar_shape_spec(
                                    this.bot_avatar_style_flat,
                                    cur_shape,
                                    expr,
                                );
                            this.pending_action = Some(InspectorAction::PatchFabushiBot {
                                bot_id: target_bot_id,
                                req: PatchFabushiBotRequest {
                                    avatar_shape: Some(shape_spec),
                                    ..Default::default()
                                },
                            });
                            cx.notify();
                        }),
                    )
                    .child(make_preview(cur_shape, expr, 32.0)),
            );
        }
        eyes_grid = eyes_grid.child(row);
    }

    // Color Swatch Grid: in Prism/3D mode show Auto 'A' + 8 Vivid Rainbows + 8 Hyper Jewels; in Flat mode show 18 OpenBot colors.
    let auto_selected = if !is_flat {
        fab.avatar_color.trim().is_empty()
    } else {
        cur_hue.is_none() && cur_color_hex.is_none()
    };
    let mut color_cells: Vec<AnyElement> = Vec::with_capacity(18);
    color_cells.push(
        div()
            .id("fabushi-insp-color-auto")
            .flex_1()
            .h(px(30.0))
            .cursor_pointer()
            .rounded(px(6.0))
            .bg(if auto_selected {
                ob.bg_control_active()
            } else {
                Rgba::default()
            })
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.pending_action = Some(InspectorAction::PatchFabushiBot {
                        bot_id: target_bot_id,
                        req: PatchFabushiBotRequest {
                            avatar_color: Some(String::new()),
                            ..Default::default()
                        },
                    });
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w(px(18.0))
                    .h(px(18.0))
                    .rounded_full()
                    .border_1()
                    .border_color(if auto_selected {
                        ob.text_primary()
                    } else {
                        ob.text_muted()
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(9.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.text_secondary())
                    .child("A"),
            )
            .into_any_element(),
    );
    if !is_flat {
        for (idx, &col) in fabushi_ui_specs::avatar::PrismColorId::ALL.iter().enumerate() {
            let is_selected = !auto_selected && active_prism_color == Some(col);
            let swatch_img =
                crate::components::bloub_avatar::cached_prism_swatch_render_image(col);
            let patch_val = col.as_str().to_string();
            color_cells.push(
                div()
                    .id(SharedString::from(format!("fabushi-insp-prism-color-{idx}")))
                    .flex_1()
                    .h(px(30.0))
                    .cursor_pointer()
                    .rounded(px(6.0))
                    .bg(if is_selected {
                        ob.bg_control_active()
                    } else {
                        Rgba::default()
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.pending_action = Some(InspectorAction::PatchFabushiBot {
                                bot_id: target_bot_id,
                                req: PatchFabushiBotRequest {
                                    avatar_color: Some(patch_val.clone()),
                                    ..Default::default()
                                },
                            });
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .w(px(20.0))
                            .h(px(20.0))
                            .rounded_full()
                            .overflow_hidden()
                            .border_1()
                            .border_color(if is_selected {
                                ob.text_primary()
                            } else {
                                ob.border_strong_hairline()
                            })
                            .child(
                                img(swatch_img)
                                    .w(px(18.0))
                                    .h(px(18.0))
                                    .rounded_full()
                                    .object_fit(ObjectFit::Cover),
                            ),
                    )
                    .into_any_element(),
            );
        }
    } else {
        for (idx, choice) in AVATAR_COLOR_CHOICES.iter().copied().enumerate() {
            let swatch_hex = match choice {
                AvatarColorChoice::Hue { swatch, .. } => swatch,
                AvatarColorChoice::Preset { swatch, .. } => swatch,
            };
            let is_selected = fabushi_ui_specs::contracts::avatar::is_avatar_color_choice(
                choice,
                cur_hue,
                cur_color_hex.as_deref(),
            );
            let swatch_rgba = parse_css_color_to_rgba(swatch_hex).unwrap_or_else(|| rgb(0x4699FE));
            let patch_val = swatch_hex.to_string();
            color_cells.push(
                div()
                    .id(SharedString::from(format!("fabushi-insp-color-{idx}")))
                    .flex_1()
                    .h(px(30.0))
                    .cursor_pointer()
                    .rounded(px(6.0))
                    .bg(if is_selected {
                        ob.bg_control_active()
                    } else {
                        Rgba::default()
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.pending_action = Some(InspectorAction::PatchFabushiBot {
                                bot_id: target_bot_id,
                                req: PatchFabushiBotRequest {
                                    avatar_color: Some(patch_val.clone()),
                                    ..Default::default()
                                },
                            });
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .w(px(18.0))
                            .h(px(18.0))
                            .rounded_full()
                            .bg(swatch_rgba)
                            .border_1()
                            .border_color(if is_selected {
                                ob.text_primary()
                            } else {
                                ob.border_strong_hairline()
                            }),
                    )
                    .into_any_element(),
            );
        }
    }

    let mut color_row_1 = div().w_full().flex().items_center().gap(px(2.0));
    let mut color_row_2 = div().w_full().flex().items_center().gap(px(2.0));
    for (i, cell) in color_cells.into_iter().enumerate() {
        if i < 9 {
            color_row_1 = color_row_1.child(cell);
        } else {
            color_row_2 = color_row_2.child(cell);
        }
    }

    div()
        .id("bot-avatar-editor-popover")
        .mt(px(11.0))
        .w_full()
        .max_w(px(284.0))
        .rounded(px(12.0))
        .bg(ob.bg_surface())
        .border_1()
        .border_color(ob.border_strong_hairline())
        .shadow_md()
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(
            div()
                .h(px(36.0))
                .px(px(10.0))
                .border_b_1()
                .border_color(ob.border_hairline())
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(tr_str(lang, "自定义形象", "Customize Avatar")),
                )
                .child(
                    div()
                        .id("bot-avatar-editor-done")
                        .cursor_pointer()
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(5.0))
                        .hover(|s| s.bg(ob.hover()))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_secondary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.avatar_editor_open = false;
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "完成", "Done")),
                ),
        )
        .child(photo_section)
        .child(div().w_full().h(px(1.0)).bg(ob.border_hairline()))
        .child(shape_header)
        .child(shape_grid)
        .child(div().w_full().h(px(1.0)).bg(ob.border_hairline()))
        .child(
            div()
                .px(px(10.0))
                .pt(px(8.0))
                .pb(px(4.0))
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ob.text_secondary())
                .child(tr_str(lang, "表情", "EYES")),
        )
        .child(eyes_grid)
        .child(div().w_full().h(px(1.0)).bg(ob.border_hairline()))
        .child(
            div()
                .px(px(10.0))
                .pt(px(8.0))
                .pb(px(4.0))
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ob.text_secondary())
                .child(tr_str(lang, "颜色", "COLOR")),
        )
        .child(
            div()
                .w_full()
                .px(px(10.0))
                .pb(px(10.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(color_row_1)
                .child(color_row_2),
        )
        .into_any_element()
}

fn copied_feedback_banner(
    inspector: &ContextInspector,
    pal: TdesktopThemePalette,
) -> Option<AnyElement> {
    inspector.copied_feedback.as_ref().map(|hint| {
        div()
            .w_full()
            .px(px(10.0))
            .py(px(6.0))
            .rounded(px(9.0))
            .bg(TdesktopThemePalette::rgba_with_alpha(pal.success, 0.12))
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(pal.success))
            .child(hint.clone())
            .into_any_element()
    })
}

/// Tab 2 (`InspectorTab::Members` on a bot): clean collapsible Agent Config, Coding Agent, and Computers sections.
pub fn render_bot_agent_and_computer_tab(
    inspector: &ContextInspector,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let model = &inspector.profile;
    let bot_id = model.bot_id;
    let is_owner_fabushi = model.is_viewer_owner && inspector.active_fabushi_bot.is_some();

    if !is_owner_fabushi {
        let caps_collapsed = inspector.is_section_collapsed("bot-sec-caps");
        let has_help_cmd = model
            .bot_commands
            .iter()
            .any(|(c, _)| c.trim_start_matches('/').eq_ignore_ascii_case("help"));
        let has_settings_row = model.bot_has_settings
            || model
                .bot_commands
                .iter()
                .any(|(c, _)| c.trim_start_matches('/').eq_ignore_ascii_case("settings"));

        let mut sec = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(muse_collapsible_header(
                "bot-sec-caps-hdr",
                "bot-sec-caps",
                tr_str(lang, "机器人能力", "Bot Capabilities"),
                caps_collapsed,
                pal,
                cx,
            ));
        if !caps_collapsed {
            if has_help_cmd {
                sec = sec.child(muse_icon_row(
                    "bot-profile-help",
                    IconName::FolderBots,
                    pal.accent,
                    tr_str(lang, "机器人帮助 (/help)", "Bot Help (/help)"),
                    None,
                    None,
                    Some(
                        tg_icon(IconName::ChevronRight, 12.0, pal.text_secondary)
                            .into_any_element(),
                    ),
                    pal,
                    |this, _| {
                        this.pending_action =
                            Some(InspectorAction::RunBotCommand("/help".to_string()));
                    },
                    cx,
                ));
            }
            if has_settings_row {
                sec = sec.child(muse_icon_row(
                    "bot-profile-settings",
                    IconName::SettingsGear,
                    pal.accent,
                    tr_str(lang, "机器人设置 (/settings)", "Bot Settings"),
                    None,
                    None,
                    Some(
                        tg_icon(IconName::ChevronRight, 12.0, pal.text_secondary)
                            .into_any_element(),
                    ),
                    pal,
                    move |this, _| {
                        this.pending_action = Some(InspectorAction::OpenBotSettings(bot_id));
                    },
                    cx,
                ));
            }
            if !has_help_cmd && !has_settings_row {
                sec = sec.child(
                    div()
                        .px(px(8.0))
                        .py(px(12.0))
                        .text_size(px(12.0))
                        .text_color(rgb(pal.text_secondary))
                        .child(tr_str(
                            lang,
                            "第三方机器人 · 使用聊天输入框发送消息即可交互",
                            "External bot · Send a message below to interact",
                        )),
                );
            }
        }
        return sec.into_any_element();
    }

    let profile_dto = inspector.bot_computer_profile.as_ref();
    let (explicit_node, effective_node) =
        resolve_bot_computer_binding(&inspector.computers, profile_dto);
    let (tier_label, _has_bound_style) = computer_tier_badge(explicit_node, effective_node, lang);

    let bound_name = explicit_node
        .map(|n| n.display_name.clone())
        .or_else(|| {
            effective_node.map(|n| {
                format!(
                    "{} ({})",
                    n.display_name,
                    tr_str(lang, "当前设备", "Current")
                )
            })
        })
        .unwrap_or_else(|| tr_str(lang, "未绑定", "Unbound").to_string());
    let model_name = format_bot_effective_model_label(inspector, lang);
    let approval_mode = profile_dto
        .map(|p| p.approval_mode)
        .unwrap_or(ComputerRunPolicy::AskEveryTime);

    let effective_node_id = effective_node.map(|n| n.node_id.clone());
    let preview_title = if lang.starts_with("zh") {
        format!(
            "{}的电脑",
            if model.name.is_empty() {
                "Agent"
            } else {
                model.name.as_str()
            }
        )
    } else {
        format!(
            "{}'s Computer",
            if model.name.is_empty() {
                "Agent"
            } else {
                model.name.as_str()
            }
        )
    };

    let agent_collapsed = inspector.is_section_collapsed("bot-sec-agent");
    let comp_collapsed = inspector.is_section_collapsed("bot-sec-computer");
    let in_attach = model.in_attach_menu;

    let mut out = div().w_full().flex().flex_col().gap(px(14.0));

    if let Some(fab) = inspector.active_fabushi_bot.clone() {
        let target_bot_id = fab.bot_user_id.max(0) as u64;
        let mut agent_sec =
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(muse_collapsible_header(
                    "bot-sec-agent-hdr",
                    "bot-sec-agent",
                    tr_str(lang, "智能体配置", "Agent Configuration"),
                    agent_collapsed,
                    pal,
                    cx,
                ));
        if !agent_collapsed {
            let mut thinking_row = div().flex().flex_wrap().gap(px(5.0));
            for (idx, &lvl) in ["off", "low", "medium", "high"].iter().enumerate() {
                let selected = fab.thinking_level.eq_ignore_ascii_case(lvl);
                let lvl_owned = lvl.to_string();
                thinking_row = thinking_row.child(
                    div()
                        .id(SharedString::from(format!("fabushi-insp-thinking-{idx}")))
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(999.0))
                        .bg(if selected {
                            TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.16)
                        } else {
                            rgb(pal.input_bg).into()
                        })
                        .border_1()
                        .border_color(if selected {
                            rgb(pal.accent).into()
                        } else {
                            pal.separator_rgba()
                        })
                        .text_size(px(11.0))
                        .font_weight(if selected {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(rgb(if selected {
                            pal.accent
                        } else {
                            pal.text_primary
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.pending_action = Some(InspectorAction::PatchFabushiBot {
                                    bot_id: target_bot_id,
                                    req: PatchFabushiBotRequest {
                                        thinking_level: Some(lvl_owned.clone()),
                                        coding_agent: None,
                                        ..Default::default()
                                    },
                                });
                                cx.notify();
                            }),
                        )
                        .child(lvl),
                );
            }

            let mut approval_row = div().flex().flex_wrap().gap(px(5.0));
            for (idx, &mode) in ["prompt", "autonomous", "strict"].iter().enumerate() {
                let selected = fab.approval_mode.eq_ignore_ascii_case(mode);
                let mode_owned = mode.to_string();
                approval_row = approval_row.child(
                    div()
                        .id(SharedString::from(format!("fabushi-insp-approval-{idx}")))
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(999.0))
                        .bg(if selected {
                            TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.16)
                        } else {
                            rgb(pal.input_bg).into()
                        })
                        .border_1()
                        .border_color(if selected {
                            rgb(pal.accent).into()
                        } else {
                            pal.separator_rgba()
                        })
                        .text_size(px(11.0))
                        .font_weight(if selected {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(rgb(if selected {
                            pal.accent
                        } else {
                            pal.text_primary
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.pending_action = Some(InspectorAction::PatchFabushiBot {
                                    bot_id: target_bot_id,
                                    req: PatchFabushiBotRequest {
                                        approval_mode: Some(mode_owned.clone()),
                                        coding_agent: None,
                                        ..Default::default()
                                    },
                                });
                                cx.notify();
                            }),
                        )
                        .child(mode),
                );
            }

            agent_sec = agent_sec
                .child(muse_icon_row(
                    "bot-agent-status-row",
                    IconName::BotRobot,
                    pal.accent,
                    tr_str(lang, "运行状态", "Runtime"),
                    Some(format!(
                        "isolated · Memory {} · Skills {} · {}",
                        fab.memory_entries_count, fab.skills_count, fab.execution_state
                    )),
                    None,
                    None,
                    pal,
                    |_, _| {},
                    cx,
                ))
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(6.0))
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(pal.text_secondary))
                                .child(tr_str(lang, "思考深度", "Thinking Level")),
                        )
                        .child(thinking_row),
                )
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(6.0))
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(pal.text_secondary))
                                .child(tr_str(lang, "工具审批策略", "Approval Policy")),
                        )
                        .child(approval_row),
                )
                .child(muse_icon_row(
                    "bot-open-config-editor",
                    IconName::SettingsGear,
                    pal.accent,
                    tr_str(lang, "编辑 AI Bot 人设与模型", "Edit Persona & Model"),
                    Some(format!(
                        "{model_name} · {}",
                        format_policy_label(approval_mode, lang)
                    )),
                    None,
                    Some(
                        tg_icon(IconName::ChevronRight, 12.0, pal.text_secondary)
                            .into_any_element(),
                    ),
                    pal,
                    |this, cx| {
                        this.open_bot_config_editor(cx);
                    },
                    cx,
                ));

            if bot_id > 0 {
                agent_sec = agent_sec.child(muse_icon_row(
                    "inspector-toggle-attach-btn",
                    IconName::Paperclip,
                    if in_attach {
                        pal.success
                    } else {
                        pal.text_secondary
                    },
                    tr_str(lang, "附件菜单快捷入口", "Attach Menu Shortcut"),
                    Some(
                        if in_attach {
                            tr_str(lang, "已添加到输入栏 + 菜单", "Shown in + menu")
                        } else {
                            tr_str(lang, "添加后可从 + 菜单直接呼出", "Pin to + menu")
                        }
                        .to_string(),
                    ),
                    None,
                    Some(apple_switch_pill(in_attach, pal).into_any_element()),
                    pal,
                    move |this, _| {
                        this.pending_action = Some(InspectorAction::ToggleAttachMenuBot(bot_id));
                    },
                    cx,
                ));
            }
        }
        out = out.child(agent_sec);

        if let Some(coding_cfg) = fab.coding_agent.clone() {
            out = out.child(render_coding_agent_inspector_card(
                &fab,
                &coding_cfg,
                inspector,
                pal,
                lang,
                cx,
            ));
        }

        out = out.child(render_bot_fusion_inspector_sections(
            inspector, pal, lang, cx,
        ));
    }

    let mut comp_sec =
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(muse_collapsible_header(
                "bot-sec-computer-hdr",
                "bot-sec-computer",
                tr_str(lang, "关联电脑", "Bound Computer"),
                comp_collapsed,
                pal,
                cx,
            ));
    if !comp_collapsed {
        let mini_preview_card = render_miniature_desktop_card(
            effective_node,
            &preview_title,
            pal,
            lang,
            cx.listener(move |this, _, _, cx| {
                if let Some(ref id) = effective_node_id {
                    this.pending_action = Some(InspectorAction::OpenRemoteWorkbench {
                        node_id: id.clone(),
                    });
                } else {
                    this.subpage = InspectorSubpage::ComputersList;
                    this.pending_action = Some(InspectorAction::OpenBotComputersSubpage);
                }
                cx.notify();
            }),
        );
        comp_sec = comp_sec
            .child(muse_icon_row(
                "bot-open-computers-list-row",
                IconName::ComputerDesktop,
                pal.accent,
                bound_name,
                Some(format!(
                    "{tier_label} · {}",
                    tr_str(lang, "查看与切换电脑", "Manage computers")
                )),
                None,
                Some(tg_icon(IconName::ChevronRight, 12.0, pal.text_secondary).into_any_element()),
                pal,
                |this, _| {
                    this.subpage = InspectorSubpage::ComputersList;
                    this.pending_action = Some(InspectorAction::OpenBotComputersSubpage);
                },
                cx,
            ))
            .child(mini_preview_card);
    }

    out.child(comp_sec).into_any_element()
}

const QUICK_BOT_SKILLS: [(&str, &str, &str, &str); 4] = [
    (
        "code-review",
        "代码审查",
        "Code Review",
        "自动审查 PR 变更与安全隐患",
    ),
    (
        "web-research",
        "深度检索",
        "Web Research",
        "多来源交叉验证并输出结构化摘要",
    ),
    (
        "daily-digest",
        "每日简报",
        "Daily Digest",
        "汇总当天重点议题与行动项",
    ),
    (
        "release-notes",
        "发布说明",
        "Release Notes",
        "整理变更日志并生成发布摘要",
    ),
];

/// Native OpenBot + Orca capabilities fused directly inside the Bot Inspector (`记忆 / 技能 / 定时任务 / 工作流`).
fn render_bot_fusion_inspector_sections(
    inspector: &ContextInspector,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let is_zh = lang.starts_with("zh");
    let snap = &inspector.bot_fusion;
    let mem_collapsed = inspector.is_section_collapsed("bot-sec-memory");
    let skills_collapsed = inspector.is_section_collapsed("bot-sec-skills");
    let routines_collapsed = inspector.is_section_collapsed("bot-sec-routines");
    let wf_collapsed = inspector.is_section_collapsed("bot-sec-workflows");

    let (mem_text, mem_preedit) = if let Some(ref ctrl) = inspector.memory_input {
        ctrl.read(cx)
            .text_and_preedit(inspector.memory_draft.clone())
    } else {
        (inspector.memory_draft.clone(), None)
    };
    let mem_focused = inspector.bot_config_focus == BotConfigFocusField::MemoryDraft;

    // 1. Memory section
    let mem_title = format!(
        "{} ({})",
        tr_str(lang, "记忆与知识", "Memory & Knowledge"),
        snap.memories.len()
    );
    let mut mem_sec = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(muse_collapsible_header(
            "bot-sec-memory-hdr",
            "bot-sec-memory",
            &mem_title,
            mem_collapsed,
            pal,
            cx,
        ));
    if !mem_collapsed {
        let input_row = div()
            .px(px(4.0))
            .flex()
            .items_center()
            .gap(px(5.0))
            .child(
                div()
                    .id("bot-fusion-memory-input")
                    .flex_1()
                    .min_w(px(0.0))
                    .min_h(px(28.0))
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(8.0))
                    .bg(rgb(pal.input_bg))
                    .border_1()
                    .border_color(if mem_focused {
                        rgb(pal.accent).into()
                    } else {
                        pal.separator_rgba()
                    })
                    .cursor_text()
                    .flex()
                    .items_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.ensure_bot_inputs(cx);
                            this.bot_config_focus = BotConfigFocusField::MemoryDraft;
                            cx.notify();
                        }),
                    )
                    .child(render_ime_text_preview(
                        &mem_text,
                        mem_preedit.as_deref(),
                        tr_str(
                            lang,
                            "输入一条记忆，回车记住…",
                            "Add a memory, press Enter…",
                        ),
                        mem_focused,
                        false,
                        pal.text_primary,
                        pal,
                    )),
            )
            .child(
                div()
                    .id("bot-fusion-memory-add-btn")
                    .cursor_pointer()
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(8.0))
                    .bg(rgb(pal.accent))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xFFFFFF))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            if this.submit_memory_draft() {
                                cx.notify();
                            }
                        }),
                    )
                    .child(tr_str(lang, "+ 记住", "+ Save")),
            );

        mem_sec = mem_sec.child(input_row);

        if snap.memories.is_empty() {
            mem_sec = mem_sec.child(
                div()
                    .px(px(8.0))
                    .py(px(6.0))
                    .text_size(px(11.0))
                    .text_color(rgb(pal.text_secondary))
                    .child(tr_str(
                        lang,
                        "暂无专属记忆 · 输入偏好或上下文让该 Bot 长期记住",
                        "No memories yet · Add preferences or facts for this bot",
                    )),
            );
        } else {
            for (idx, mem) in snap.memories.iter().take(6).enumerate() {
                let mem_id = mem.id.clone();
                mem_sec = mem_sec.child(
                    div()
                        .id(SharedString::from(format!("bot-fusion-mem-row-{idx}")))
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.input_bg))
                        .border_1()
                        .border_color(pal.separator_rgba())
                        .flex()
                        .items_start()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .text_size(px(11.5))
                                .text_color(rgb(pal.text_primary))
                                .child(mem.content.clone()),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("bot-fusion-mem-del-{idx}")))
                                .cursor_pointer()
                                .px(px(4.0))
                                .rounded(px(4.0))
                                .text_size(px(11.0))
                                .text_color(rgb(pal.text_secondary))
                                .hover(|s| s.text_color(rgb(pal.danger)))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.pending_action =
                                            Some(InspectorAction::DeleteBotMemory(mem_id.clone()));
                                        cx.notify();
                                    }),
                                )
                                .child("×"),
                        ),
                );
            }
            mem_sec = mem_sec.child(
                div()
                    .px(px(4.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .id("bot-fusion-memory-tidy-btn")
                            .cursor_pointer()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(999.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.12))
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(pal.accent))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.pending_action = Some(InspectorAction::TidyBotMemories);
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "去重整理记忆", "Tidy Memories")),
                    )
                    .child(
                        div()
                            .id("bot-fusion-memory-open-panel")
                            .cursor_pointer()
                            .text_size(px(10.5))
                            .text_color(rgb(pal.accent))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.pending_action = Some(InspectorAction::OpenBotCompanion(
                                        BotCompanionTab::Knowledge,
                                    ));
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "在工作台展开 →", "Open in Panel →")),
                    ),
            );
        }
    }

    // 2. Skills & MCP section
    let skills_title = format!(
        "{} ({})",
        tr_str(lang, "技能与 MCP", "Skills & MCP"),
        snap.skills.len()
    );
    let mut skills_sec =
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(muse_collapsible_header(
                "bot-sec-skills-hdr",
                "bot-sec-skills",
                &skills_title,
                skills_collapsed,
                pal,
                cx,
            ));
    if !skills_collapsed {
        for (idx, sk) in snap.skills.iter().take(6).enumerate() {
            let sid = sk.skill_id.clone();
            let next_enabled = !sk.enabled;
            skills_sec = skills_sec.child(
                div()
                    .id(SharedString::from(format!("bot-fusion-skill-row-{idx}")))
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(rgb(pal.input_bg))
                    .border_1()
                    .border_color(pal.separator_rgba())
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
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .truncate()
                                    .child(format!("${}", sk.slug)),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(rgb(pal.text_secondary))
                                    .truncate()
                                    .child(sk.name.clone()),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("bot-fusion-skill-toggle-{idx}")))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.pending_action = Some(InspectorAction::ToggleBotSkill {
                                        skill_id: sid.clone(),
                                        enabled: next_enabled,
                                    });
                                    cx.notify();
                                }),
                            )
                            .child(apple_switch_pill(sk.enabled, pal)),
                    ),
            );
        }

        let mut quick_chips = div().px(px(4.0)).flex().flex_wrap().gap(px(5.0));
        let mut has_uninstalled = false;
        for (idx, &(slug, zh, en, desc)) in QUICK_BOT_SKILLS.iter().enumerate() {
            if snap
                .skills
                .iter()
                .any(|s| s.slug.eq_ignore_ascii_case(slug))
            {
                continue;
            }
            has_uninstalled = true;
            let s_slug = slug.to_string();
            let s_name = if is_zh { zh } else { en }.to_string();
            let s_desc = desc.to_string();
            quick_chips = quick_chips.child(
                div()
                    .id(SharedString::from(format!("bot-fusion-skill-quick-{idx}")))
                    .cursor_pointer()
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(999.0))
                    .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.10))
                    .border_1()
                    .border_color(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.25))
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(pal.accent))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.pending_action = Some(InspectorAction::InstallBotSkill {
                                slug: s_slug.clone(),
                                name: s_name.clone(),
                                description: s_desc.clone(),
                            });
                            cx.notify();
                        }),
                    )
                    .child(format!("+ {}", if is_zh { zh } else { en })),
            );
        }
        if has_uninstalled {
            skills_sec = skills_sec.child(quick_chips);
        }
        if !snap.mcp_servers.is_empty() {
            skills_sec = skills_sec.child(
                div()
                    .px(px(8.0))
                    .text_size(px(10.5))
                    .text_color(rgb(pal.text_secondary))
                    .child(format!(
                        "MCP: {} {}",
                        snap.mcp_servers.len(),
                        tr_str(lang, "个已接入服务", "connected servers")
                    )),
            );
        }
    }

    // 3. Routines section
    let routines_title = format!(
        "{} ({})",
        tr_str(lang, "定时任务", "Routines"),
        snap.routines.len()
    );
    let mut routines_sec =
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(muse_collapsible_header(
                "bot-sec-routines-hdr",
                "bot-sec-routines",
                &routines_title,
                routines_collapsed,
                pal,
                cx,
            ));
    if !routines_collapsed {
        for (idx, rt) in snap.routines.iter().take(5).enumerate() {
            let rid_toggle = rt.id.clone();
            let rid_run = rt.id.clone();
            let next_active = !rt.active;
            routines_sec = routines_sec.child(
                div()
                    .id(SharedString::from(format!("bot-fusion-routine-row-{idx}")))
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(rgb(pal.input_bg))
                    .border_1()
                    .border_color(pal.separator_rgba())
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
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .truncate()
                                    .child(rt.name.clone()),
                            )
                            .child({
                                let status_opt = rt
                                    .last_run_status
                                    .as_deref()
                                    .and_then(|s| format_routine_last_run_status(s, lang));
                                div()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .text_size(px(10.5))
                                    .child(
                                        div()
                                            .min_w(px(0.0))
                                            .truncate()
                                            .text_color(rgb(pal.text_secondary))
                                            .child(rt.schedule_label.clone()),
                                    )
                                    .when_some(status_opt, |row, (status_label, tone)| {
                                        let status_color = match tone {
                                            RoutineStatusTone::Danger => rgb(pal.danger),
                                            RoutineStatusTone::Warning => rgb(0xFF9F0A),
                                            RoutineStatusTone::Running => rgb(0x0A84FF),
                                            RoutineStatusTone::Muted => rgb(pal.text_secondary),
                                        };
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .text_color(rgb(pal.text_secondary))
                                                .child("·"),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .text_color(status_color)
                                                .child(status_label),
                                        )
                                    })
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .id(SharedString::from(format!("bot-fusion-routine-run-{idx}")))
                                    .cursor_pointer()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(6.0))
                                    .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14))
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.accent))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.pending_action =
                                                Some(InspectorAction::RunBotRoutineNow {
                                                    routine_id: rid_run.clone(),
                                                });
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "运行", "Run")),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("bot-fusion-routine-tgl-{idx}")))
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.pending_action =
                                                Some(InspectorAction::ToggleBotRoutine {
                                                    routine_id: rid_toggle.clone(),
                                                    active: next_active,
                                                });
                                            cx.notify();
                                        }),
                                    )
                                    .child(apple_switch_pill(rt.active, pal)),
                            ),
                    ),
            );
        }

        routines_sec = routines_sec.child(
            div()
                .px(px(4.0))
                .flex()
                .flex_wrap()
                .gap(px(5.0))
                .child(
                    div()
                        .id("bot-fusion-routine-preset-daily")
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(999.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.10))
                        .border_1()
                        .border_color(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.25))
                        .text_size(px(10.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(pal.accent))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.pending_action = Some(InspectorAction::CreatePresetRoutine {
                                    preset: "daily".to_string(),
                                });
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "+ 每日早报 09:00", "+ Daily 09:00")),
                )
                .child(
                    div()
                        .id("bot-fusion-routine-preset-hourly")
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(999.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.10))
                        .border_1()
                        .border_color(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.25))
                        .text_size(px(10.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(pal.accent))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.pending_action = Some(InspectorAction::CreatePresetRoutine {
                                    preset: "hourly".to_string(),
                                });
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "+ 每小时巡检", "+ Hourly Check")),
                ),
        );
    }

    // 4. Workflows section
    let wf_title = format!(
        "{} ({})",
        tr_str(lang, "工作流与画布", "Workflows & Canvas"),
        snap.workflows.len()
    );
    let mut wf_sec = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(muse_collapsible_header(
            "bot-sec-workflows-hdr",
            "bot-sec-workflows",
            &wf_title,
            wf_collapsed,
            pal,
            cx,
        ));
    if !wf_collapsed {
        for (idx, wf) in snap.workflows.iter().take(4).enumerate() {
            let wid = wf.id.clone();
            let status_txt = wf
                .last_run_status
                .clone()
                .unwrap_or_else(|| format!("{} steps", wf.step_count));
            wf_sec = wf_sec.child(
                div()
                    .id(SharedString::from(format!("bot-fusion-wf-row-{idx}")))
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(rgb(pal.input_bg))
                    .border_1()
                    .border_color(pal.separator_rgba())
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
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .truncate()
                                    .child(wf.title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(rgb(pal.text_secondary))
                                    .truncate()
                                    .child(status_txt),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("bot-fusion-wf-run-{idx}")))
                            .cursor_pointer()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .bg(rgb(pal.accent))
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xFFFFFF))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.pending_action = Some(InspectorAction::RunBotWorkflow {
                                        workflow_id: wid.clone(),
                                    });
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "▶ 运行", "▶ Run")),
                    ),
            );
        }

        wf_sec = wf_sec.child(
            div()
                .px(px(4.0))
                .flex()
                .flex_wrap()
                .gap(px(6.0))
                .child(
                    div()
                        .id("bot-fusion-wf-create-starter")
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(999.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.12))
                        .border_1()
                        .border_color(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.28))
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(pal.accent))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.pending_action = Some(InspectorAction::CreateStarterWorkflow);
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "+ 新建审批工作流", "+ New Approval Flow")),
                )
                .child(
                    div()
                        .id("bot-fusion-wf-open-companion")
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(999.0))
                        .bg(rgb(pal.input_bg))
                        .border_1()
                        .border_color(pal.separator_rgba())
                        .text_size(px(10.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(pal.text_primary))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.pending_action = Some(InspectorAction::OpenBotCompanion(
                                    BotCompanionTab::Workflow,
                                ));
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "打开伴生工作台", "Open Workbench")),
                ),
        );
    }

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(mem_sec)
        .child(skills_sec)
        .child(routines_sec)
        .child(wf_sec)
        .into_any_element()
}

/// Tab 4 (`InspectorTab::Settings` on a bot): clean notification, auto-delete, and safety actions.
pub fn render_bot_settings_tab(
    inspector: &ContextInspector,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let model = &inspector.profile;
    let bot_id = model.bot_id;
    let is_blocked = model.is_blocked || inspector.is_contact_blocked;
    let notif_on = model.is_notifications_enabled;

    let settings_collapsed = inspector.is_section_collapsed("bot-sec-settings");
    let safety_collapsed = inspector.is_section_collapsed("bot-sec-safety");

    let mut settings_sec =
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(muse_collapsible_header(
                "bot-sec-settings-hdr",
                "bot-sec-settings",
                tr_str(lang, "通知与消息", "Notifications & Messages"),
                settings_collapsed,
                pal,
                cx,
            ));
    if !settings_collapsed {
        settings_sec = settings_sec
            .child(muse_icon_row(
                "bot-settings-mute-row",
                if notif_on {
                    IconName::Speaker
                } else {
                    IconName::Mute
                },
                if notif_on {
                    pal.accent
                } else {
                    pal.text_secondary
                },
                tr_str(lang, "消息通知", "Notifications"),
                None,
                None,
                Some(apple_switch_pill(notif_on, pal).into_any_element()),
                pal,
                |this, _| {
                    this.profile.is_notifications_enabled = !this.profile.is_notifications_enabled;
                    this.pending_action = Some(InspectorAction::ToggleNotifications(
                        this.profile.is_notifications_enabled,
                    ));
                },
                cx,
            ))
            .child(muse_icon_row(
                "bot-settings-ttl-row",
                IconName::ClockSending,
                pal.accent,
                tr_str(lang, "自动删除消息", "Auto-Delete Messages"),
                Some(inspector.settings.auto_delete_period.clone()),
                None,
                Some(tg_icon(IconName::ChevronRight, 12.0, pal.text_secondary).into_any_element()),
                pal,
                |this, _| {
                    let next = match this.settings.auto_delete_period.as_str() {
                        "Off" => "24 Hours",
                        "24 Hours" => "7 Days",
                        "7 Days" => "30 Days",
                        _ => "Off",
                    };
                    this.set_auto_delete_period(next);
                    this.pending_action = Some(InspectorAction::ChangeAutoDelete(next.to_string()));
                },
                cx,
            ));
    }

    let mut safety_sec =
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(muse_collapsible_header(
                "bot-sec-safety-hdr",
                "bot-sec-safety",
                tr_str(lang, "安全与管理", "Safety"),
                safety_collapsed,
                pal,
                cx,
            ));
    if !safety_collapsed {
        safety_sec = safety_sec
            .child(muse_icon_row(
                "bot-profile-report",
                IconName::DeleteTrash,
                pal.danger,
                tr_str(lang, "举报此机器人", "Report Bot"),
                None,
                Some(pal.danger),
                None,
                pal,
                move |this, _| {
                    this.pending_action = Some(InspectorAction::ReportBot(bot_id));
                },
                cx,
            ))
            .child(muse_icon_row(
                "bot-profile-block-toggle",
                IconName::Close,
                pal.danger,
                if is_blocked {
                    tr_str(lang, "取消屏蔽并重启机器人", "Restart & Unblock Bot")
                } else {
                    tr_str(lang, "停用并屏蔽机器人", "Stop & Block Bot")
                },
                None,
                Some(pal.danger),
                None,
                pal,
                move |this, _| {
                    let next = !(this.profile.is_blocked || this.is_contact_blocked);
                    this.profile.is_blocked = next;
                    this.is_contact_blocked = next;
                    this.pending_action = Some(InspectorAction::ToggleBlockBot(bot_id));
                },
                cx,
            ));
    }

    div()
        .flex()
        .flex_col()
        .gap(px(14.0))
        .child(settings_sec)
        .child(safety_sec)
        .into_any_element()
}

fn render_miniature_desktop_card(
    node: Option<&ComputerNodeDto>,
    title: &str,
    pal: TdesktopThemePalette,
    lang: &str,
    on_click: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let live_img = node
        .and_then(|n| n.latest_frame_data_url.as_deref())
        .and_then(decode_data_url_image);
    let node_online = node.is_some_and(|n| n.online);
    let label_text = node
        .map(|n| format!("{} · {}", n.display_name, node_endpoint(n)))
        .unwrap_or_else(|| {
            tr_str(lang, "点击手动打开工作台", "Click to open computer").to_string()
        });

    let is_dark = pal.mode.is_dark();
    let frame_bg = if is_dark { pal.input_bg } else { 0xEFF3F8 };
    let bar_bg = if is_dark { pal.card_bg } else { 0xFFFFFF };
    let bar_sep = if is_dark { 0x38383A } else { 0xE2E8F0 };
    let title_col = if is_dark { pal.text_primary } else { 0x475569 };
    let doc_col = if is_dark {
        pal.text_secondary
    } else {
        0x64748B
    };

    div()
        .id("bot-miniature-desktop-card")
        .cursor_pointer()
        .w_full()
        .h(px(158.0))
        .rounded(px(12.0))
        .overflow_hidden()
        .bg(rgb(frame_bg))
        .border_1()
        .border_color(pal.separator_rgba())
        .hover(|s| s.border_color(rgb(pal.accent)))
        .flex()
        .flex_col()
        .justify_between()
        .on_mouse_down(MouseButton::Left, on_click)
        .child(
            div()
                .px(px(10.0))
                .py(px(6.0))
                .bg(rgb(bar_bg))
                .border_b_1()
                .border_color(rgb(bar_sep))
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(rgb(0xFF5F56)))
                        .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(rgb(0xFFBD2E)))
                        .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(rgb(0x27C93F))),
                )
                .child(
                    div()
                        .text_size(px(10.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(title_col))
                        .truncate()
                        .child(title.to_string()),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .child(
                            div()
                                .w(px(6.0))
                                .h(px(6.0))
                                .rounded_full()
                                .bg(rgb(if node_online { 0x16A34A } else { 0x94A3B8 })),
                        )
                        .child(div().text_size(px(9.5)).text_color(rgb(doc_col)).child(
                            if node_online {
                                tr_str(lang, "在线", "Online")
                            } else {
                                tr_str(lang, "待机", "Ready")
                            },
                        )),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_h(px(0.0))
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .p(px(8.0))
                .child(if let Some(arc_img) = live_img {
                    img(arc_img)
                        .size_full()
                        .object_fit(ObjectFit::Cover)
                        .rounded(px(6.0))
                        .into_any_element()
                } else {
                    div()
                        .w_full()
                        .h_full()
                        .rounded(px(8.0))
                        .bg(rgb(bar_bg))
                        .border_1()
                        .border_color(rgb(bar_sep))
                        .p(px(8.0))
                        .flex()
                        .flex_col()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(tg_icon(IconName::TerminalMcp, 13.0, pal.accent))
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(if is_dark {
                                            pal.text_primary
                                        } else {
                                            0x1E293B
                                        }))
                                        .truncate()
                                        .child(label_text),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .w(px(120.0))
                                        .h(px(5.0))
                                        .rounded(px(3.0))
                                        .bg(rgb(bar_sep)),
                                )
                                .child(
                                    div()
                                        .w(px(86.0))
                                        .h(px(5.0))
                                        .rounded(px(3.0))
                                        .bg(rgb(bar_sep)),
                                ),
                        )
                        .into_any_element()
                }),
        )
        .child(
            div().w_full().pb(px(6.0)).flex().justify_center().child(
                div()
                    .px(px(12.0))
                    .py(px(4.0))
                    .rounded_full()
                    .bg(TdesktopThemePalette::rgba_with_alpha(bar_bg, 0.90))
                    .border_1()
                    .border_color(rgb(bar_sep))
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(tg_icon(IconName::ComputerDesktop, 13.0, pal.accent))
                    .child(tg_icon(IconName::FolderAll, 13.0, 0x3B82F6))
                    .child(tg_icon(IconName::TerminalMcp, 13.0, title_col))
                    .child(tg_icon(IconName::FileDoc, 13.0, doc_col))
                    .child(tg_icon(IconName::SettingsGear, 13.0, title_col)),
            ),
        )
        .into_any_element()
}

pub fn render_bot_computers_subpage(
    inspector: &ContextInspector,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let bot_id = inspector.profile.bot_id;
    let bound_id = inspector
        .bot_computer_profile
        .as_ref()
        .and_then(|p| p.bound_node_id.as_deref());

    let locals: Vec<&ComputerNodeDto> = inspector
        .computers
        .iter()
        .filter(|c| c.kind == ComputerNodeKind::LocalDevice)
        .collect();
    let clouds: Vec<&ComputerNodeDto> = inspector
        .computers
        .iter()
        .filter(|c| c.kind == ComputerNodeKind::CloudServer)
        .collect();

    let mut local_section = div().flex().flex_col().gap(px(8.0)).child(
        div()
            .text_size(px(12.5))
            .font_weight(FontWeight::BOLD)
            .text_color(rgb(pal.text_primary))
            .child(tr_str(lang, "本地电脑", "Local Computers")),
    );
    if locals.is_empty() {
        local_section = local_section.child(
            div()
                .p(px(12.0))
                .rounded(px(12.0))
                .bg(pal.card_surface_rgba())
                .border_1()
                .border_color(pal.separator_rgba())
                .text_size(px(12.0))
                .text_color(rgb(pal.text_secondary))
                .child(tr_str(
                    lang,
                    "暂未检测到已登录账号的本地电脑",
                    "No local computers registered on this account yet.",
                )),
        );
    } else {
        for (idx, node) in locals.into_iter().enumerate() {
            let is_bound = bound_id == Some(node.node_id.as_str());
            local_section = local_section.child(render_computer_item_card(
                node, is_bound, bot_id, idx, true, pal, lang, cx,
            ));
        }
    }

    let mut cloud_section = div().flex().flex_col().gap(px(8.0)).child(
        div()
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(pal.text_primary))
                    .child(tr_str(lang, "云电脑", "Cloud Computers")),
            )
            .child(
                div()
                    .id("bot-create-cloud-btn")
                    .cursor_pointer()
                    .px(px(9.0))
                    .py(px(4.0))
                    .rounded(px(999.0))
                    .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14))
                    .hover(|s| s.bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.25)))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(pal.accent))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.pending_action =
                                Some(InspectorAction::OpenCreateCloudComputerModal {
                                    bind_bot_id: (bot_id > 0).then_some(bot_id),
                                });
                            cx.notify();
                        }),
                    )
                    .child(tr_str(lang, "+ 创建", "+ Create")),
            ),
    );

    if clouds.is_empty() {
        cloud_section = cloud_section.child(
            div()
                .w_full()
                .p(px(18.0))
                .rounded(px(12.0))
                .bg(pal.card_surface_rgba())
                .border_1()
                .border_color(pal.separator_rgba())
                .flex()
                .flex_col()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .w(px(40.0))
                        .h(px(40.0))
                        .rounded(px(12.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.12))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(tg_icon(IconName::ComputerDesktop, 20.0, pal.accent)),
                )
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.text_primary))
                        .text_center()
                        .child(tr_str(
                            lang,
                            "每个 Agent 都拥有自己的电脑",
                            "Every Agent gets its own computer",
                        )),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(rgb(pal.text_secondary))
                        .text_center()
                        .child(tr_str(
                            lang,
                            "只有在你的 Agent 需要保持 24/7 运行时，才添加一台常驻云电脑。",
                            "Add an always-on cloud computer only when your Agent needs 24/7 execution.",
                        )),
                ),
        );
    } else {
        for (idx, node) in clouds.into_iter().enumerate() {
            let is_bound = bound_id == Some(node.node_id.as_str());
            cloud_section = cloud_section.child(render_computer_item_card(
                node, is_bound, bot_id, idx, false, pal, lang, cx,
            ));
        }
    }

    div()
        .flex()
        .flex_col()
        .gap(px(14.0))
        .child(render_local_cua_status_card_tdesktop(pal, lang))
        .child(local_section)
        .child(cloud_section)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_computer_item_card(
    node: &ComputerNodeDto,
    is_bound: bool,
    bot_id: u64,
    idx: usize,
    is_local: bool,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let node_id_bind = node.node_id.clone();
    let node_id_open = node.node_id.clone();
    let node_id_detail = node.node_id.clone();
    let badge_text = if is_local {
        if node.is_current_device {
            tr_str(lang, "当前设备", "Current Device").to_string()
        } else if node.online {
            tr_str(lang, "在线 · 同账号登录设备", "Online · Same Account").to_string()
        } else {
            tr_str(lang, "离线", "Offline").to_string()
        }
    } else if node.online {
        tr_str(lang, "在线", "Online").to_string()
    } else {
        tr_str(lang, "离线", "Offline").to_string()
    };

    let endpoint = node_endpoint(node);
    let subtitle = if is_local {
        endpoint.to_string()
    } else {
        format!("{}:{}", endpoint, node.ssh_port.unwrap_or(22))
    };

    div()
        .w_full()
        .p(px(12.0))
        .rounded(px(12.0))
        .bg(pal.card_surface_rgba())
        .border_1()
        .border_color(if is_bound {
            rgb(pal.accent).into()
        } else {
            pal.separator_rgba()
        })
        .flex()
        .flex_col()
        .gap(px(10.0))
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
                        .min_w(px(0.0))
                        .flex_1()
                        .child(
                            div()
                                .w(px(32.0))
                                .h(px(32.0))
                                .rounded(px(9.0))
                                .bg(rgb(pal.input_bg))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(tg_icon(IconName::ComputerDesktop, 16.0, pal.accent)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .min_w(px(0.0))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(pal.text_primary))
                                        .truncate()
                                        .child(node.display_name.clone()),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(5.0))
                                        .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(rgb(
                                            if node.online {
                                                pal.success
                                            } else {
                                                pal.text_secondary
                                            },
                                        )))
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(rgb(pal.text_secondary))
                                                .truncate()
                                                .child(format!("{subtitle} · {badge_text}")),
                                        ),
                                ),
                        ),
                )
                .child(
                    div()
                        .id((
                            if is_local {
                                "local-detail"
                            } else {
                                "cloud-detail"
                            },
                            idx,
                        ))
                        .cursor_pointer()
                        .w(px(26.0))
                        .h(px(26.0))
                        .rounded_full()
                        .hover(|s| s.bg(rgb(pal.dialogs_hover_bg)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.pending_action =
                                    Some(InspectorAction::OpenComputerDetailInSettings {
                                        node_id: node_id_detail.clone(),
                                    });
                                cx.notify();
                            }),
                        )
                        .child(tg_icon(IconName::ChevronRight, 13.0, pal.icon_fg)),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .id((if is_local { "local-bind" } else { "cloud-bind" }, idx))
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(7.0))
                        .bg(if is_bound {
                            TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.16)
                        } else {
                            rgb(pal.input_bg).into()
                        })
                        .border_1()
                        .border_color(rgb(if is_bound { pal.accent } else { pal.border_fg }))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(if is_bound {
                            pal.accent
                        } else {
                            pal.text_primary
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let target = if is_bound {
                                    None
                                } else {
                                    Some(node_id_bind.clone())
                                };
                                this.pending_action = Some(InspectorAction::BindBotToComputer {
                                    bot_id,
                                    node_id: target,
                                });
                                cx.notify();
                            }),
                        )
                        .child(if is_bound {
                            tr_str(lang, "已设为默认", "Default")
                        } else if is_local {
                            tr_str(lang, "设为默认", "Set Default")
                        } else {
                            tr_str(lang, "绑定此 Bot", "Bind Bot")
                        }),
                )
                .child(
                    div()
                        .id((
                            if is_local {
                                "local-control"
                            } else {
                                "cloud-control"
                            },
                            idx,
                        ))
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(7.0))
                        .bg(rgb(pal.input_bg))
                        .border_1()
                        .border_color(rgb(pal.border_fg))
                        .hover(|s| s.bg(rgb(pal.dialogs_hover_bg)))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(pal.text_primary))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.pending_action = Some(InspectorAction::OpenRemoteWorkbench {
                                    node_id: node_id_open.clone(),
                                });
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "远程操控", "Remote Control")),
                ),
        )
        .into_any_element()
}

pub fn render_bot_config_editor(
    inspector: &ContextInspector,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let bot_id = inspector.profile.bot_id;
    let bound_id = inspector
        .bot_computer_profile
        .as_ref()
        .and_then(|p| p.bound_node_id.as_deref());

    let (persona_text, persona_preedit) = inspector
        .persona_input
        .as_ref()
        .map(|c| {
            c.read(cx)
                .text_and_preedit(inspector.bot_draft_persona.clone())
        })
        .unwrap_or_else(|| (inspector.bot_draft_persona.clone(), None));
    let (model_text, model_preedit) = inspector
        .model_input
        .as_ref()
        .map(|c| {
            c.read(cx)
                .text_and_preedit(inspector.bot_draft_model.clone())
        })
        .unwrap_or_else(|| (inspector.bot_draft_model.clone(), None));

    let ai_models = &inspector.ai_models;
    let model_presets = ai_models.selectable_models();
    let draft_model_trimmed = inspector.bot_draft_model.trim().to_string();
    let follows_settings = draft_model_trimmed.is_empty();
    let model_mismatch = !follows_settings
        && ai_models.synced
        && !ai_models.is_model_consistent_with_settings(&draft_model_trimmed);
    let model_placeholder =
        if !ai_models.needs_provider_selection && !ai_models.active_model.is_empty() {
            if lang.starts_with("zh") {
                format!("留空跟随设置 ({})", ai_models.active_model)
            } else {
                format!("Blank to follow Settings ({})", ai_models.active_model)
            }
        } else {
            tr_str(
                lang,
                "留空跟随设置默认模型",
                "Blank to follow Settings default",
            )
            .to_string()
        };
    let settings_model_status = if let Some(summary) = ai_models.active_summary() {
        if lang.starts_with("zh") {
            format!("设置当前：{summary}")
        } else {
            format!("Settings active: {summary}")
        }
    } else if ai_models.synced && ai_models.needs_provider_selection {
        tr_str(
            lang,
            "设置中尚未配置可用模型，请先前往模型设置",
            "No model configured in Settings — open Model Settings",
        )
        .to_string()
    } else {
        tr_str(
            lang,
            "正在同步设置中的模型列表…",
            "Syncing available models from Settings…",
        )
        .to_string()
    };
    let follow_chip_label =
        if !ai_models.needs_provider_selection && !ai_models.active_model.is_empty() {
            if lang.starts_with("zh") {
                format!("跟随设置 ({})", ai_models.active_model)
            } else {
                format!("Follow Settings ({})", ai_models.active_model)
            }
        } else {
            tr_str(lang, "跟随设置", "Follow Settings").to_string()
        };
    let policy_choices = [
        ComputerRunPolicy::AskEveryTime,
        ComputerRunPolicy::AllowReadOnly,
        ComputerRunPolicy::AlwaysAllowAuthorized,
        ComputerRunPolicy::Disabled,
    ];

    let mut target_chips = div().flex().flex_wrap().gap(px(6.0)).child(
        div()
            .id("bot-cfg-bind-none")
            .cursor_pointer()
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(999.0))
            .bg(if bound_id.is_none() {
                TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.16)
            } else {
                rgb(pal.input_bg).into()
            })
            .border_1()
            .border_color(rgb(if bound_id.is_none() {
                pal.accent
            } else {
                pal.border_fg
            }))
            .text_size(px(11.0))
            .text_color(rgb(if bound_id.is_none() {
                pal.accent
            } else {
                pal.text_primary
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.pending_action = Some(InspectorAction::BindBotToComputer {
                        bot_id,
                        node_id: None,
                    });
                    cx.notify();
                }),
            )
            .child(tr_str(lang, "跟随当前设备", "Follow Current")),
    );
    for (idx, node) in inspector.computers.iter().enumerate() {
        let selected = bound_id == Some(node.node_id.as_str());
        let nid = node.node_id.clone();
        target_chips = target_chips.child(
            div()
                .id(("bot-cfg-bind-node", idx))
                .cursor_pointer()
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(999.0))
                .bg(if selected {
                    TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.16)
                } else {
                    rgb(pal.input_bg).into()
                })
                .border_1()
                .border_color(rgb(if selected { pal.accent } else { pal.border_fg }))
                .text_size(px(11.0))
                .text_color(rgb(if selected {
                    pal.accent
                } else {
                    pal.text_primary
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.pending_action = Some(InspectorAction::BindBotToComputer {
                            bot_id,
                            node_id: Some(nid.clone()),
                        });
                        cx.notify();
                    }),
                )
                .child(node.display_name.clone()),
        );
    }

    div()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(
            div()
                .p(px(12.0))
                .rounded(px(12.0))
                .bg(pal.card_surface_rgba())
                .border_1()
                .border_color(pal.separator_rgba())
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.text_primary))
                        .child(tr_str(lang, "绑定默认运行电脑", "Bound Computer")),
                )
                .child(target_chips),
        )
        .child(
            div()
                .p(px(12.0))
                .rounded(px(12.0))
                .bg(pal.card_surface_rgba())
                .border_1()
                .border_color(pal.separator_rgba())
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.text_primary))
                        .child(tr_str(lang, "系统角色提示词", "System Persona Prompt")),
                )
                .child(
                    div()
                        .id("bot-persona-input-box")
                        .cursor_text()
                        .min_h(px(74.0))
                        .p(px(8.0))
                        .rounded(px(10.0))
                        .bg(rgb(pal.input_bg))
                        .border_1()
                        .border_color(
                            if inspector.bot_config_focus == BotConfigFocusField::Persona {
                                rgb(pal.accent).into()
                            } else {
                                pal.separator_rgba()
                            },
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.ensure_bot_inputs(cx);
                                this.bot_config_focus = BotConfigFocusField::Persona;
                                cx.notify();
                            }),
                        )
                        .child(render_ime_text_preview(
                            &persona_text,
                            persona_preedit.as_deref(),
                            tr_str(
                                lang,
                                "描述此 Bot 的专长、语气与安全边界...",
                                "Describe persona, skills, and safety rules...",
                            ),
                            inspector.bot_config_focus == BotConfigFocusField::Persona,
                            false,
                            pal.text_primary,
                            pal,
                        )),
                ),
        )
        .child(
            div()
                .p(px(12.0))
                .rounded(px(12.0))
                .bg(pal.card_surface_rgba())
                .border_1()
                .border_color(pal.separator_rgba())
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
                                .text_size(px(12.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(pal.text_primary))
                                .child(tr_str(lang, "首选模型", "Preferred Model")),
                        )
                        .child(
                            div()
                                .id("bot-open-model-settings-btn")
                                .cursor_pointer()
                                .px(px(7.0))
                                .py(px(2.5))
                                .rounded(px(6.0))
                                .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.12))
                                .hover(|s| {
                                    s.bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.22))
                                })
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(pal.accent))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.bot_config_focus = BotConfigFocusField::None;
                                        this.pending_action =
                                            Some(InspectorAction::OpenAiProvidersSettings);
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "模型设置", "Model Settings")),
                        ),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(if ai_models.synced && ai_models.needs_provider_selection {
                            pal.danger
                        } else {
                            pal.text_secondary
                        }))
                        .child(settings_model_status),
                )
                .child(
                    div()
                        .id("bot-model-input-box")
                        .cursor_text()
                        .min_h(px(34.0))
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(10.0))
                        .bg(rgb(pal.input_bg))
                        .border_1()
                        .border_color(
                            if inspector.bot_config_focus == BotConfigFocusField::Model {
                                rgb(pal.accent).into()
                            } else if model_mismatch {
                                rgb(pal.danger).into()
                            } else {
                                pal.separator_rgba()
                            },
                        )
                        .flex()
                        .items_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.ensure_bot_inputs(cx);
                                this.bot_config_focus = BotConfigFocusField::Model;
                                cx.notify();
                            }),
                        )
                        .child(render_ime_text_preview(
                            &model_text,
                            model_preedit.as_deref(),
                            &model_placeholder,
                            inspector.bot_config_focus == BotConfigFocusField::Model,
                            false,
                            pal.text_primary,
                            pal,
                        )),
                )
                .when(model_mismatch, |col| {
                    let mismatch_text = if lang.starts_with("zh") {
                        format!(
                            "当前模型「{draft_model_trimmed}」与设置中的可用模型不一致，建议点击下方「跟随设置」或选择设置中的模型"
                        )
                    } else {
                        format!(
                            "\"{draft_model_trimmed}\" is not in your active Settings models — follow Settings or pick an available model below"
                        )
                    };
                    col.child(
                        div()
                            .id("bot-model-mismatch-banner")
                            .px(px(8.0))
                            .py(px(5.0))
                            .rounded(px(7.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.12))
                            .border_1()
                            .border_color(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.45))
                            .text_size(px(10.5))
                            .text_color(rgb(pal.danger))
                            .child(mismatch_text),
                    )
                })
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(5.0))
                        .child(
                            div()
                                .id("bot-model-follow-settings")
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(3.5))
                                .rounded(px(999.0))
                                .bg(if follows_settings {
                                    TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.16)
                                } else {
                                    rgb(pal.input_bg).into()
                                })
                                .border_1()
                                .border_color(if follows_settings {
                                    rgb(pal.accent).into()
                                } else {
                                    pal.separator_rgba()
                                })
                                .hover(|s| s.bg(rgb(pal.dialogs_hover_bg)))
                                .text_size(px(10.5))
                                .font_weight(if follows_settings {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(rgb(if follows_settings {
                                    pal.accent
                                } else {
                                    pal.text_primary
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        if let Some(ref ctrl) = this.model_input {
                                            ctrl.update(cx, |c, _| c.clear_preedit());
                                        }
                                        this.bot_draft_model.clear();
                                        cx.notify();
                                    }),
                                )
                                .child(follow_chip_label),
                        )
                        .children(model_presets.into_iter().enumerate().map(|(i, preset)| {
                            let selected = !follows_settings
                                && draft_model_trimmed.eq_ignore_ascii_case(&preset);
                            let preset_click = preset.clone();
                            div()
                                .id(("bot-model-preset", i))
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(3.5))
                                .rounded(px(999.0))
                                .bg(if selected {
                                    TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.16)
                                } else {
                                    rgb(pal.input_bg).into()
                                })
                                .border_1()
                                .border_color(if selected {
                                    rgb(pal.accent).into()
                                } else {
                                    pal.separator_rgba()
                                })
                                .hover(|s| s.bg(rgb(pal.dialogs_hover_bg)))
                                .text_size(px(10.5))
                                .font_weight(if selected {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(rgb(if selected {
                                    pal.accent
                                } else {
                                    pal.text_secondary
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        if let Some(ref ctrl) = this.model_input {
                                            ctrl.update(cx, |c, _| c.clear_preedit());
                                        }
                                        this.bot_draft_model = preset_click.clone();
                                        cx.notify();
                                    }),
                                )
                                .child(preset)
                        })),
                ),
        )
        .child(
            div()
                .p(px(12.0))
                .rounded(px(12.0))
                .bg(pal.card_surface_rgba())
                .border_1()
                .border_color(pal.separator_rgba())
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.text_primary))
                        .child(tr_str(lang, "默认执行审批策略", "Execution Approval Policy")),
                )
                .child(
                    div().flex().flex_wrap().gap(px(6.0)).children(
                        policy_choices.into_iter().enumerate().map(|(idx, pol)| {
                            let active = inspector.bot_draft_approval_mode == pol;
                            div()
                                .id(("bot-cfg-policy", idx))
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(5.0))
                                .rounded(px(8.0))
                                .bg(if active {
                                    TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.16)
                                } else {
                                    rgb(pal.input_bg).into()
                                })
                                .border_1()
                                .border_color(if active {
                                    rgb(pal.accent).into()
                                } else {
                                    pal.separator_rgba()
                                })
                                .text_size(px(11.0))
                                .font_weight(if active {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(rgb(if active {
                                    pal.accent
                                } else {
                                    pal.text_primary
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.bot_draft_approval_mode = pol;
                                        cx.notify();
                                    }),
                                )
                                .child(format_policy_label(pol, lang))
                        }),
                    ),
                ),
        )
        .child(
            div()
                .p(px(12.0))
                .rounded(px(12.0))
                .bg(pal.card_surface_rgba())
                .border_1()
                .border_color(pal.separator_rgba())
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(bot_toggle_row(
                    "bot-toggle-cross-device",
                    tr_str(lang, "允许跨设备协同控制", "Allow Cross-Device Control"),
                    inspector.bot_draft_allow_cross_device,
                    pal,
                    cx.listener(|this, _, _, cx| {
                        this.bot_draft_allow_cross_device = !this.bot_draft_allow_cross_device;
                        cx.notify();
                    }),
                ))
                .child(bot_toggle_row(
                    "bot-toggle-cloud-self-cfg",
                    tr_str(lang, "允许 Bot 自主配置云电脑", "Allow Cloud Self-Configuration"),
                    inspector.bot_draft_allow_cloud_self_config,
                    pal,
                    cx.listener(|this, _, _, cx| {
                        this.bot_draft_allow_cloud_self_config =
                            !this.bot_draft_allow_cloud_self_config;
                        cx.notify();
                    }),
                )),
        )
        .child(
            div()
                .id("bot-save-config-btn")
                .cursor_pointer()
                .w_full()
                .h(px(36.0))
                .rounded(px(9.0))
                .bg(rgb(pal.accent))
                .hover(|s| s.bg(rgb(pal.accent_hover)))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.5))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(pal.active_button_fg))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.bot_config_focus = BotConfigFocusField::None;
                        let cleaned_model = {
                            let trimmed = this.bot_draft_model.trim();
                            if InspectorAiModelCatalog::is_placeholder_model(trimmed) {
                                String::new()
                            } else {
                                trimmed.to_string()
                            }
                        };
                        this.bot_draft_model = cleaned_model.clone();
                        this.pending_action = Some(InspectorAction::SaveBotComputerConfig {
                            bot_id,
                            persona_prompt: this.bot_draft_persona.clone(),
                            preferred_model: cleaned_model,
                            approval_mode: this.bot_draft_approval_mode,
                            allow_cross_device_control: this.bot_draft_allow_cross_device,
                            allow_cloud_self_config: this.bot_draft_allow_cloud_self_config,
                        });
                        cx.notify();
                    }),
                )
                .child(tr_str(lang, "保存 AI Bot 配置", "Save AI Bot Config")),
        )
        .into_any_element()
}

fn config_summary_row(label: &str, value: &str, pal: TdesktopThemePalette) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .text_size(px(11.5))
                .text_color(rgb(pal.text_secondary))
                .child(label.to_string()),
        )
        .child(
            div()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(pal.text_primary))
                .truncate()
                .child(value.to_string()),
        )
}

fn bot_toggle_row(
    id: &'static str,
    label: &str,
    enabled: bool,
    pal: TdesktopThemePalette,
    on_click: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .cursor_pointer()
        .py(px(4.0))
        .flex()
        .items_center()
        .justify_between()
        .on_mouse_down(MouseButton::Left, on_click)
        .child(
            div()
                .text_size(px(12.0))
                .text_color(rgb(pal.text_primary))
                .child(label.to_string()),
        )
        .child(apple_switch_pill(enabled, pal))
}

fn render_coding_agent_inspector_card(
    _fab: &FabushiBotSummaryDto,
    coding_cfg: &CodingAgentBotConfig,
    inspector: &ContextInspector,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let provider_label = coding_cfg.provider_kind.display_name();
    let supports_acp = coding_cfg.provider_kind.supports_acp();
    let (ws_text, ws_preedit) = inspector
        .coding_workspace_input
        .as_ref()
        .map(|c| {
            c.read(cx)
                .text_and_preedit(inspector.coding_draft_workspace.clone())
        })
        .unwrap_or_else(|| (inspector.coding_draft_workspace.clone(), None));
    let (model_text, model_preedit) = inspector
        .coding_model_input
        .as_ref()
        .map(|c| {
            c.read(cx)
                .text_and_preedit(inspector.coding_draft_model_override.clone())
        })
        .unwrap_or_else(|| (inspector.coding_draft_model_override.clone(), None));

    let perm_choices = [
        CodingPermissionMode::Ask,
        CodingPermissionMode::AutoEdit,
        CodingPermissionMode::FullAccess,
    ];
    let perm_row =
        div()
            .flex()
            .flex_wrap()
            .gap(px(5.0))
            .children(perm_choices.into_iter().enumerate().map(|(idx, mode)| {
                let selected = inspector.coding_draft_permission_mode == mode;
                let label = if lang.starts_with("zh") {
                    mode.label_zh()
                } else {
                    mode.label_en()
                };
                div()
                    .id(SharedString::from(format!("coding-insp-perm-{idx}")))
                    .cursor_pointer()
                    .px(px(7.0))
                    .py(px(3.0))
                    .rounded(px(999.0))
                    .bg(if selected {
                        TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.16)
                    } else {
                        rgb(pal.input_bg).into()
                    })
                    .border_1()
                    .border_color(rgb(if selected { pal.accent } else { pal.border_fg }))
                    .text_size(px(10.5))
                    .font_weight(if selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(rgb(if selected {
                        pal.accent
                    } else {
                        pal.text_primary
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.coding_draft_permission_mode = mode;
                            cx.notify();
                        }),
                    )
                    .child(label)
            }));

    div()
        .id("coding-agent-inspector-card")
        .w_full()
        .p(px(12.0))
        .rounded(px(12.0))
        .bg(pal.card_surface_rgba())
        .border_1()
        .border_color(pal.separator_rgba())
        .flex()
        .flex_col()
        .gap(px(10.0))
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
                        .text_color(rgb(pal.text_primary))
                        .child(tr_str(lang, "Coding Agent 配置", "Coding Agent Config")),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .child(
                            div()
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(px(999.0))
                                .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14))
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(pal.accent))
                                .child(provider_label),
                        )
                        .when(supports_acp, |row| {
                            row.child(
                                div()
                                    .px(px(5.0))
                                    .py(px(2.0))
                                    .rounded(px(999.0))
                                    .bg(rgb(pal.input_bg))
                                    .text_size(px(9.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.text_secondary))
                                    .child("ACP"),
                            )
                        }),
                ),
        )
        .when_some(coding_cfg.bound_device_id.clone(), |col, dev_id| {
            col.child(config_summary_row(
                tr_str(lang, "绑定主机", "Bound Host"),
                &dev_id,
                pal,
            ))
        })
        .child(
            div()
                .text_size(px(10.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.text_secondary))
                .child(tr_str(lang, "工作区路径", "Workspace Path")),
        )
        .child(
            div()
                .id("coding-insp-workspace-box")
                .cursor_text()
                .min_h(px(32.0))
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(10.0))
                .bg(rgb(pal.input_bg))
                .border_1()
                .border_color(
                    if inspector.bot_config_focus == BotConfigFocusField::CodingWorkspace {
                        rgb(pal.accent).into()
                    } else {
                        pal.separator_rgba()
                    },
                )
                .flex()
                .items_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.ensure_bot_inputs(cx);
                        this.bot_config_focus = BotConfigFocusField::CodingWorkspace;
                        cx.notify();
                    }),
                )
                .child(render_ime_text_preview(
                    &ws_text,
                    ws_preedit.as_deref(),
                    "/path/to/repo",
                    inspector.bot_config_focus == BotConfigFocusField::CodingWorkspace,
                    false,
                    pal.text_primary,
                    pal,
                )),
        )
        .child(bot_toggle_row(
            "coding-insp-worktree-toggle",
            tr_str(lang, "Git Worktree 隔离", "Git Worktree Isolation"),
            inspector.coding_draft_use_worktree,
            pal,
            cx.listener(|this, _, _, cx| {
                this.coding_draft_use_worktree = !this.coding_draft_use_worktree;
                cx.notify();
            }),
        ))
        .child(
            div()
                .text_size(px(10.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.text_secondary))
                .child(tr_str(lang, "权限模式", "Permission Mode")),
        )
        .child(perm_row)
        .child(bot_toggle_row(
            "coding-insp-group-toggle",
            tr_str(lang, "允许群成员触发", "Allow Group Members"),
            inspector.coding_draft_allow_group_members,
            pal,
            cx.listener(|this, _, _, cx| {
                this.coding_draft_allow_group_members = !this.coding_draft_allow_group_members;
                cx.notify();
            }),
        ))
        .child(
            div()
                .text_size(px(10.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.text_secondary))
                .child(tr_str(
                    lang,
                    "模型覆盖（可选）",
                    "Model Override (optional)",
                )),
        )
        .child(
            div()
                .id("coding-insp-model-box")
                .cursor_text()
                .min_h(px(32.0))
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(10.0))
                .bg(rgb(pal.input_bg))
                .border_1()
                .border_color(
                    if inspector.bot_config_focus == BotConfigFocusField::CodingModel {
                        rgb(pal.accent).into()
                    } else {
                        pal.separator_rgba()
                    },
                )
                .flex()
                .items_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.ensure_bot_inputs(cx);
                        this.bot_config_focus = BotConfigFocusField::CodingModel;
                        cx.notify();
                    }),
                )
                .child(render_ime_text_preview(
                    &model_text,
                    model_preedit.as_deref(),
                    tr_str(lang, "默认模型", "Provider default"),
                    inspector.bot_config_focus == BotConfigFocusField::CodingModel,
                    false,
                    pal.text_primary,
                    pal,
                )),
        )
        .child(
            div()
                .id("coding-insp-save-btn")
                .cursor_pointer()
                .w_full()
                .h(px(34.0))
                .rounded(px(9.0))
                .bg(rgb(pal.accent))
                .hover(|s| s.bg(rgb(pal.accent_hover)))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.0))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(pal.active_button_fg))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.save_coding_agent_config_action();
                        cx.notify();
                    }),
                )
                .child(tr_str(
                    lang,
                    "保存 Coding Agent 配置",
                    "Save Coding Agent Config",
                )),
        )
        .into_any_element()
}

// ---------------------------------------------------------------------------
// M4 UI-F16: OpenBot `AgentSettingsPanel` (Bot Profile inside `打开 助手设置`)
// ---------------------------------------------------------------------------

pub(crate) fn ob_inset_group(
    title: &str,
    ob: &OpenBotPalette,
    rows: Vec<AnyElement>,
) -> AnyElement {
    let border = ob.border_hairline();
    let last_idx = rows.len().saturating_sub(1);
    let mut card = div()
        .w_full()
        .rounded(px(BOT_SETTINGS_INSET_CARD_RADIUS_PX))
        .bg(ob.bg_surface())
        .border_1()
        .border_color(border)
        .overflow_hidden()
        .flex()
        .flex_col();
    for (idx, row) in rows.into_iter().enumerate() {
        card = card.child(row);
        if idx < last_idx {
            card = card.child(div().w_full().h(px(1.0)).bg(border));
        }
    }
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .when(!title.is_empty(), |col| {
            col.child(
                div()
                    .ml(px(4.0))
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ob.text_muted())
                    .child(title.to_string()),
            )
        })
        .child(card)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn ob_inset_row(
    id: impl Into<ElementId>,
    icon: IconName,
    label: impl Into<String>,
    trailing_value: Option<String>,
    show_chevron: bool,
    danger: bool,
    ob: &OpenBotPalette,
    on_click: impl Fn(&mut ContextInspector, &mut Context<ContextInspector>) + 'static,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let hover = ob.hover();
    let fg = if danger {
        ob.danger()
    } else {
        ob.text_primary()
    };
    let icon_fg = if danger { ob.danger() } else { ob.text_muted() };
    let muted = ob.text_muted();
    div()
        .id(id)
        .w_full()
        .min_h(px(BOT_SETTINGS_INSET_ROW_HEIGHT_PX))
        .px(px(12.0))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                on_click(this, cx);
                cx.notify();
            }),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .gap(px(9.0))
                .child(tg_icon_rgba(icon, 14.0, icon_fg))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .truncate()
                        .child(label.into()),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .when_some(trailing_value, |r, val| {
                    r.child(
                        div()
                            .max_w(px(140.0))
                            .truncate()
                            .text_size(px(12.5))
                            .text_color(muted)
                            .child(val),
                    )
                })
                .when(show_chevron, |r| {
                    r.child(tg_icon_rgba(IconName::ChevronRight, 13.0, muted))
                }),
        )
        .into_any_element()
}

pub(crate) fn ob_switch_pill(enabled: bool, ob: &OpenBotPalette) -> Div {
    let track = if enabled {
        ob.success()
    } else {
        ob.bg_control_active()
    };
    div()
        .w(px(36.0))
        .h(px(20.0))
        .p(px(2.0))
        .rounded_full()
        .bg(track)
        .border_1()
        .border_color(if enabled {
            track
        } else {
            ob.border_strong_hairline()
        })
        .flex()
        .items_center()
        .when(enabled, |el| el.justify_end())
        .when(!enabled, |el| el.justify_start())
        .child(
            div()
                .w(px(16.0))
                .h(px(16.0))
                .rounded_full()
                .bg(rgb(0xFFFFFF)),
        )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn ob_text_input_box(
    id: impl Into<ElementId>,
    label: &str,
    value: &str,
    preedit: Option<&str>,
    placeholder: &str,
    focused: bool,
    min_h_px: f32,
    disabled: bool,
    field: OpenBotInspectorTextField,
    pal: TdesktopThemePalette,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let border_col = if focused {
        ob.accent()
    } else {
        ob.border_strong_hairline()
    };
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .when(!label.is_empty(), |col| {
            col.child(
                div()
                    .ml(px(8.0))
                    .text_size(px(13.0))
                    .text_color(ob.text_secondary())
                    .child(label.to_string()),
            )
        })
        .child(
            div()
                .id(id)
                .w_full()
                .min_h(px(min_h_px))
                .px(px(11.0))
                .py(px(8.0))
                .rounded(px(8.0))
                .bg(ob.bg_surface())
                .border_1()
                .border_color(border_col)
                .when(!disabled, |el| {
                    el.cursor_text().on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.focus_openbot_text_field(field, cx);
                        }),
                    )
                })
                .when(disabled, |el| el.opacity(0.55))
                .child(render_ime_text_preview(
                    value,
                    if focused { preedit } else { None },
                    placeholder,
                    focused && !disabled,
                    min_h_px > 50.0,
                    pal.text_primary,
                    pal,
                )),
        )
        .into_any_element()
}

pub(crate) fn ob_confirm_guard_card(
    id_prefix: &'static str,
    title: &str,
    description: &str,
    confirm_label: &str,
    danger: bool,
    ob: &OpenBotPalette,
    lang: &str,
    on_confirm: impl Fn(&mut ContextInspector, &mut Context<ContextInspector>) + 'static,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let pal = TdesktopThemePalette::build_openbot(
        if ob.scheme.is_dark() {
            crate::theme::TdesktopThemeMode::Night
        } else {
            crate::theme::TdesktopThemeMode::Day
        },
        0x0A84FF,
        14,
        16,
    );
    let dlg_state = crate::views::boxes::modal_theme::ConfirmDialogState::open_dialog(danger);
    let dlg_layout =
        crate::views::boxes::modal_theme::compute_confirm_dialog_layout(&dlg_state, &pal);
    let cancel_focused = dlg_layout.initial_focus == "cancel";
    let btn_bg = if danger { ob.danger() } else { ob.accent() };
    div()
        .id(SharedString::from(format!("{id_prefix}-guard")))
        .w_full()
        .max_w(px(dlg_layout.max_width_px))
        .p(px(12.0))
        .rounded(px(8.0))
        .bg(ob.bg_surface())
        .border_1()
        .border_color(if danger { ob.danger() } else { ob.warning() })
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if danger {
                    ob.danger()
                } else {
                    ob.text_primary()
                })
                .child(title.to_string()),
        )
        .child(
            div()
                .text_size(px(12.0))
                .text_color(ob.text_muted())
                .child(description.to_string()),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .child(
                    div()
                        .id(SharedString::from(format!("{id_prefix}-cancel")))
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .bg(ob.bg_control_hover())
                        .when(cancel_focused, |btn| {
                            btn.border_1().border_color(ob.text_primary())
                        })
                        .text_size(px(12.0))
                        .text_color(ob.text_secondary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.pending_confirm_guard = None;
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "取消", "Cancel")),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("{id_prefix}-confirm")))
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .bg(btn_bg)
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xFFFFFF))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.pending_confirm_guard = None;
                                on_confirm(this, cx);
                                cx.notify();
                            }),
                        )
                        .child(confirm_label.to_string()),
                ),
        )
        .into_any_element()
}

pub const BOT_SETTINGS_HERO_AVATAR_PX: f32 = 62.0;
pub const BOT_SETTINGS_SUBPAGE_HEADER_PX: f32 = 39.0;
pub const BOT_SETTINGS_INSET_CARD_RADIUS_PX: f32 = 8.0;
pub const BOT_SETTINGS_INSET_ROW_HEIGHT_PX: f32 = 40.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotCreationsCounts {
    pub books: usize,
    pub music: usize,
    pub games: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OpenBotBotSettingsLayout {
    pub mounted: bool,
    pub host: &'static str,
    pub hero_avatar_px: f32,
    pub pencil_edit_visible: bool,
    pub avatar_popover_open: bool,
    pub avatar_editor_width_px: f32,
    pub avatar_shapes_count: usize,
    pub avatar_eyes_count: usize,
    pub avatar_editor_cols: usize,
    pub avatar_editor_rows: usize,
    pub avatar_editor_total_cells: usize,
    pub online: bool,
    pub name: String,
    pub bio: String,
    pub display_handle: String,
    pub handle_copied: bool,
    pub autosave_debounce_ms: u64,
    pub inset_card_bg_hex: String,
    pub inset_card_radius_px: f32,
    pub inset_row_height_px: f32,
    pub profile_fields: [&'static str; 4],
    pub creations_counts: BotCreationsCounts,
    pub groups_present: [&'static str; 5],
    pub active_subpage: Option<&'static str>,
    pub subpage_header_px: f32,
    pub subpages: [&'static str; 6],
    pub permission_level: String,
    pub permission_modes: [&'static str; 3],
    pub destructive_confirm_dialogs: [&'static str; 3],
    pub backup_models_count: usize,
    pub backup_models_limit: usize,
    pub folders_count: usize,
    pub folders_limit: usize,
    pub delete_history_disabled: bool,
    pub context_inspector_live_reachable: bool,
}

pub fn compute_openbot_bot_settings_layout(
    inspector: &ContextInspector,
    pal: &TdesktopThemePalette,
) -> OpenBotBotSettingsLayout {
    let ob = pal.openbot_palette();
    let clean_username = inspector.profile.username.trim().trim_start_matches('@');
    let display_handle = if clean_username.is_empty() {
        String::new()
    } else {
        format!("@{clean_username}")
    };
    let name = if !inspector.bot_draft_name.trim().is_empty() {
        inspector.bot_draft_name.clone()
    } else {
        inspector.profile.name.clone()
    };
    let bio = if !inspector.bot_draft_description.trim().is_empty() {
        inspector.bot_draft_description.clone()
    } else {
        inspector.profile.bio.clone()
    };
    let books = inspector
        .published_creations
        .iter()
        .filter(|c| c.kind_code == "book")
        .count();
    let music = inspector
        .published_creations
        .iter()
        .filter(|c| c.kind_code == "music")
        .count();
    let games = inspector
        .published_creations
        .iter()
        .filter(|c| c.kind_code == "game")
        .count();
    let permission_level = match inspector
        .bot_access_level
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "full" | "autonomous" => "full".to_string(),
        "workspace" | "strict" => "workspace".to_string(),
        _ => "ask".to_string(),
    };
    let route = inspector.resolve_context_inspector_render_route();
    let context_inspector_live_reachable = matches!(
        route,
        crate::views::context_inspector::ContextInspectorRenderRoute::OpenBotBotSettingsRoot
            | crate::views::context_inspector::ContextInspectorRenderRoute::OpenBotBotSubpage(_)
            | crate::views::context_inspector::ContextInspectorRenderRoute::OpenBotSharedMediaSubpage
    );
    let inset_bg_rgb = crate::views::content_hub::apple_primitives::rgba_to_rgb24(ob.bg_surface());

    OpenBotBotSettingsLayout {
        mounted: inspector.is_open
            && (inspector.embedded_in_side_panel || inspector.floating_card_mode)
            && inspector.profile.is_bot,
        host: if inspector.floating_card_mode {
            "floating_profile_card"
        } else if inspector.embedded_in_side_panel {
            "side_panel_assistant_settings"
        } else {
            "classic_drawer"
        },
        hero_avatar_px: if inspector.floating_card_mode {
            if inspector.floating_card_compact {
                crate::views::app_shell::shell_bot_fusion::PROFILE_COMPACT_AVATAR_PX
            } else {
                crate::views::app_shell::shell_bot_fusion::PROFILE_HERO_AVATAR_PX
            }
        } else {
            BOT_SETTINGS_HERO_AVATAR_PX
        },
        pencil_edit_visible: inspector.profile.is_viewer_owner
            && inspector.active_fabushi_bot.is_some(),
        avatar_popover_open: inspector.avatar_editor_open,
        avatar_editor_width_px: crate::components::bloub_avatar::EDITOR_MAX_WIDTH_PX,
        avatar_shapes_count: fabushi_ui_specs::contracts::avatar::SUPPORTED_AVATAR_SILHOUETTES
            .len(),
        avatar_eyes_count: fabushi_ui_specs::contracts::avatar::AVATAR_EXPRESSIONS.len(),
        avatar_editor_cols: crate::components::bloub_avatar::EDITOR_COLOR_COLS,
        avatar_editor_rows: crate::components::bloub_avatar::EDITOR_COLOR_ROWS,
        avatar_editor_total_cells: crate::components::bloub_avatar::EDITOR_COLOR_TOTAL_CELLS,
        online: inspector.profile.is_bot
            && (inspector.active_fabushi_bot.is_some()
                || inspector
                    .profile
                    .status
                    .trim()
                    .eq_ignore_ascii_case("online")
                || inspector.profile.status.trim() == "在线"
                || inspector.profile.status.trim().is_empty()),
        name,
        bio,
        display_handle,
        handle_copied: inspector.copied_feedback.is_some(),
        autosave_debounce_ms: inspector.bot_autosave.debounce_ms,
        inset_card_bg_hex: crate::views::content_hub::apple_primitives::rgb24_to_hex(inset_bg_rgb),
        inset_card_radius_px: BOT_SETTINGS_INSET_CARD_RADIUS_PX,
        inset_row_height_px: BOT_SETTINGS_INSET_ROW_HEIGHT_PX,
        profile_fields: [
            "creations_books_music_games",
            "add_to_group",
            "shared_media",
            "notify_me",
        ],
        creations_counts: BotCreationsCounts {
            books,
            music,
            games,
        },
        groups_present: ["profile", "brain", "knows", "does", "rules"],
        active_subpage: inspector.openbot_subpage.map(|s| s.slug()),
        subpage_header_px: BOT_SETTINGS_SUBPAGE_HEADER_PX,
        subpages: [
            "permissions",
            "instructions",
            "skills",
            "memory",
            "routines",
            "workflows",
        ],
        permission_level,
        permission_modes: ["workspace", "ask", "full"],
        destructive_confirm_dialogs: ["new_chat", "delete_history", "delete_agent"],
        backup_models_count: inspector.bot_backup_models.len(),
        backup_models_limit: fabushi_ui_specs::contracts::agents::AGENT_BACKUP_MODEL_LIMIT,
        folders_count: inspector.bot_additional_folders.len()
            + inspector.bot_excluded_folders.len(),
        folders_limit: fabushi_ui_specs::contracts::agents::AGENT_FOLDER_LIMIT,
        delete_history_disabled: inspector.is_bot_busy(),
        context_inspector_live_reachable,
    }
}

/// Renders the redesigned Assistant Profile panel:
/// - **Layout & 3-tab categorization** modeled on Muse (centered hero avatar -> 3 icon tabs:
///   Activity/Routines, Permissions/Rules, Identity/Persona & Memory cards),
/// - **Content & logic** faithfully aligned with `nightly-labs/openbot` `AgentSettingsPanel`
///   (Routines, Workflows, Usage, Apps, Permissions with widening confirmation guard, Computer Use,
///   Local Scripts, Model & Backup Models, Folders, Notifications, Advanced, Instructions,
///   Memories, Skills, Data Tables, Shared Media),
/// - **Visual aesthetic** modeled on Dot (clean monochrome surfaces, subtle hairline borders,
///   refined pill controls, hover-only avatar pencil edit badge that pops up the Bot Avatar & Name
///   edit modal, and zero embedded browser card).
/// Returns the specific localized category name displayed in the hover tooltip above each Bot Profile tab button (`image_4.png`).
pub fn bot_profile_category_tab_label(tab_idx: u8, lang: &str) -> &'static str {
    match tab_idx {
        0 => tr_str(lang, "动态", "Activity"),
        1 => tr_str(lang, "权限与设置", "Permissions"),
        _ => tr_str(lang, "身份与记忆", "Identity"),
    }
}

pub fn render_openbot_bot_settings_root(
    inspector: &ContextInspector,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let layout = compute_openbot_bot_settings_layout(inspector, &pal);
    let ob = pal.openbot_palette();
    let is_dark = pal.mode.is_dark();
    let is_zh = lang.starts_with("zh");
    let model = &inspector.profile;
    let bot_id = model.bot_id;
    let is_owner_fabushi = layout.pencil_edit_visible;
    let snap = &inspector.bot_fusion;
    let is_floating = inspector.floating_card_mode;
    let is_compact = is_floating && inspector.floating_card_compact;
    let scroll_y = (-f32::from(inspector.bot_profile_scroll_handle.offset().y)).max(0.0);
    let is_scrolled = scroll_y > 10.0;

    let clean_username = model.username.trim().trim_start_matches('@').to_string();
    let display_handle = layout.display_handle.clone();
    let display_name = if !layout.name.trim().is_empty() {
        layout.name.clone()
    } else if !display_handle.is_empty() {
        display_handle.clone()
    } else {
        tr_str(lang, "AI 助手", "AI Assistant").to_string()
    };
    let display_title = inspector.bot_draft_title.trim().to_string();
    let display_bio = layout.bio.trim().to_string();
    let hero_px = if is_compact {
        if is_scrolled {
            crate::views::app_shell::shell_bot_fusion::PROFILE_COMPACT_SCROLLED_AVATAR_PX
        } else {
            crate::views::app_shell::shell_bot_fusion::PROFILE_COMPACT_AVATAR_PX
        }
    } else {
        layout.hero_avatar_px
    };

    // Dot visual surface palette tuned for crisp dark & light contrast
    let dot_surface: Rgba = if is_dark {
        rgb(0x252528).into()
    } else {
        rgb(0xF4F4F6).into()
    };
    let dot_surface_hover: Rgba = if is_dark {
        rgb(0x2E2E32).into()
    } else {
        rgb(0xEAEAEF).into()
    };
    let dot_pill_active: Rgba = if is_dark {
        rgb(0x36363B).into()
    } else {
        rgb(0xFFFFFF).into()
    };
    let dot_border: Rgba = if is_dark {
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
            a: 0.07,
        }
    };
    let dot_chip_bg: Rgba = if is_dark {
        Rgba {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 0.07,
        }
    } else {
        Rgba {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.05,
        }
    };
    let dot_panel_bg: Rgba = if is_dark {
        rgb(0x1C1C1E).into()
    } else {
        rgb(0xFFFFFF).into()
    };

    // Centered hero avatar (76px in edge-docked profile card, 62px in side-panel settings)
    let hero_avatar: AnyElement = if let Some(ref custom) = inspector
        .bot_avatar_custom_photo
        .as_ref()
        .or(model.avatar_path.as_ref())
    {
        div()
            .w(px(hero_px))
            .h(px(hero_px))
            .rounded_full()
            .overflow_hidden()
            .border_1()
            .border_color(dot_border)
            .child(
                img((*custom).clone())
                    .w(px(hero_px))
                    .h(px(hero_px))
                    .object_fit(ObjectFit::Cover),
            )
            .into_any_element()
    } else if let Some(ref fab) = inspector.active_fabushi_bot {
        let parsed = crate::components::avatar::parse_fabushi_avatar_spec(
            &fab.avatar_shape,
            &fab.avatar_color,
        );
        let (mood, activity) = activity_str_to_openbot_mood(&fab.execution_state);
        let seed_base = if fab.agent_id.trim().is_empty() {
            if model.name.trim().is_empty() {
                format!("bot-{}", fab.bot_user_id)
            } else {
                model.name.clone()
            }
        } else {
            fab.agent_id.clone()
        };
        let lower_raw = fab.avatar_shape.trim().to_ascii_lowercase();
        let is_explicit_hc = lower_raw.starts_with("sutra:")
            || lower_raw.starts_with("headcase:")
            || lower_raw.starts_with("core:")
            || lower_raw.starts_with("plush:");
        if !parsed.style_flat && let Some(prism_shape) = parsed.prism_shape {
            let prism_color = parsed.prism_color.unwrap_or_else(|| {
                fabushi_ui_specs::avatar::PrismColorId::resolve(None, prism_shape, &seed_base)
            });
            crate::components::avatar::render_prism_bot_avatar_interactive(
                format!("inspector-hero:{}", fab.bot_user_id),
                None,
                &seed_base,
                prism_shape,
                prism_color,
                hero_px,
                mood,
                activity,
                false,
                crate::components::bloub_avatar::AvatarMotionMode::Hover,
                true,
                None,
                is_dark,
            )
            .into_any_element()
        } else if !parsed.style_flat && is_explicit_hc && let Some(head_case) = parsed.head_case {
            crate::components::avatar::render_head_case_bot_avatar_interactive(
                format!("inspector-hero:{}", fab.bot_user_id),
                None,
                &seed_base,
                head_case,
                hero_px,
                mood,
                activity,
                false,
                crate::components::bloub_avatar::AvatarMotionMode::Hover,
                true,
                None,
                is_dark,
            )
            .into_any_element()
        } else if parsed.style_flat {
            let effective_seed = if fabushi_ui_specs::contracts::avatar::avatar_style_for_seed(&seed_base)
                == fabushi_ui_specs::contracts::avatar::AvatarStyle::Flat
            {
                seed_base.clone()
            } else {
                format!("{seed_base}:flat:0")
            };
            let auto_hex = if parsed.color_hex.is_none() && parsed.hue.is_none() {
                Some(
                    fabushi_ui_specs::contracts::avatar::bloub_avatar_profile(
                        &seed_base, None, None,
                    )
                    .color,
                )
            } else {
                None
            };
            crate::components::avatar::render_plush_bot_avatar_interactive_with_expression(
                format!("inspector-hero:{}", fab.bot_user_id),
                None,
                &effective_seed,
                parsed.shape,
                None,
                parsed.expression,
                parsed.hue,
                parsed.color_hex.as_deref().or(auto_hex.as_deref()),
                hero_px,
                mood,
                activity,
                false,
                crate::components::bloub_avatar::AvatarMotionMode::Hover,
                true,
                None,
                is_dark,
            )
            .into_any_element()
        } else {
            let default_shape = parsed
                .shape
                .map(fabushi_ui_specs::avatar::PrismShapeId::from_bloub_shape)
                .unwrap_or_else(|| fabushi_ui_specs::avatar::PrismShapeId::from_seed(&seed_base));
            let default_color = parsed.prism_color.unwrap_or_else(|| {
                fabushi_ui_specs::avatar::PrismColorId::resolve(None, default_shape, &seed_base)
            });
            crate::components::avatar::render_prism_bot_avatar_interactive(
                format!("inspector-hero:{}", fab.bot_user_id),
                None,
                &seed_base,
                default_shape,
                default_color,
                hero_px,
                mood,
                activity,
                false,
                crate::components::bloub_avatar::AvatarMotionMode::Hover,
                true,
                None,
                is_dark,
            )
            .into_any_element()
        }
    } else {
        let seed = if !clean_username.is_empty() {
            clean_username.as_str()
        } else {
            model.name.as_str()
        };
        let default_shape = fabushi_ui_specs::avatar::PrismShapeId::from_seed(seed);
        let default_color =
            fabushi_ui_specs::avatar::PrismColorId::resolve(None, default_shape, seed);
        crate::components::avatar::render_prism_bot_avatar_interactive(
            format!("inspector-hero:{seed}"),
            None,
            seed,
            default_shape,
            default_color,
            hero_px,
            AvatarMood::Idle,
            None,
            false,
            crate::components::bloub_avatar::AvatarMotionMode::Hover,
            true,
            None,
            is_dark,
        )
        .into_any_element()
    };

    let target_bot_id = inspector
        .active_fabushi_bot
        .as_ref()
        .map(|b| b.bot_user_id.max(0) as u64)
        .filter(|&id| id > 0)
        .unwrap_or(bot_id);
    let notif_on = model.is_notifications_enabled;
    let call_target_name = display_name.clone();

    let status_text = if inspector.bot_is_busy {
        tr_str(lang, "正在思考", "Thinking")
    } else if layout.online {
        tr_str(lang, "已连接", "Connected")
    } else {
        tr_str(lang, "离线", "Offline")
    };
    let status_color = if inspector.bot_is_busy {
        Rgba::from(rgb(0x0A84FF))
    } else if layout.online {
        Rgba::from(rgb(0x30D158))
    } else {
        ob.text_muted()
    };

    // Dot-style hover-only edit pencil badge on the hero avatar (`image_4.png`)
    let show_hover_pencil = is_owner_fabushi && inspector.hero_avatar_hovered;
    let pencil_bg: Rgba = if is_dark {
        rgb(0x2C2C30).into()
    } else {
        rgb(0xFFFFFF).into()
    };
    let pencil_hover: Rgba = if is_dark {
        rgb(0x3A3A40).into()
    } else {
        rgb(0xF0F0F3).into()
    };

    let pencil_sz = if is_compact { 16.0 } else { 24.0 };
    let pencil_icon_sz = if is_compact { 9.0 } else { 11.5 };
    let hero_avatar_slot = div()
        .id("inspector-hero-avatar-wrap")
        .relative()
        .flex_shrink_0()
        .w(px(hero_px))
        .h(px(hero_px))
        .when(is_owner_fabushi, |el| el.cursor_pointer())
        .when(inspector.floating_hero_avatar_hidden, |el| el.opacity(0.0))
        .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
            if this.hero_avatar_hovered != *hovered {
                this.hero_avatar_hovered = *hovered;
                cx.notify();
            }
        }))
        .when(is_owner_fabushi, |el| {
            el.on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.open_bot_identity_avatar_editor(cx);
                }),
            )
        })
        .child(hero_avatar)
        .when(show_hover_pencil, |wrap| {
            wrap.child(
                div()
                    .id("inspector-hero-edit-btn")
                    .cursor_pointer()
                    .absolute()
                    .right(px(-2.0))
                    .bottom(px(-2.0))
                    .w(px(pencil_sz))
                    .h(px(pencil_sz))
                    .rounded_full()
                    .bg(pencil_bg)
                    .border_2()
                    .border_color(dot_panel_bg)
                    .shadow_sm()
                    .hover(move |s| s.bg(pencil_hover))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_bot_identity_avatar_editor(cx);
                        }),
                    )
                    .child(openbot_stage_icon(
                        OpenBotStageIcon::Edit,
                        pencil_icon_sz,
                        ob.text_primary(),
                    )),
            )
        });

    // Dot-style compact dual action pills right below hero status (`呼叫` + `通知` / `入群`)
    let dot_action_pill =
        |id: &'static str,
         icon: OpenBotStageIcon,
         label: &'static str,
         active: bool,
         on_tap: Box<dyn Fn(&mut ContextInspector, &mut Context<ContextInspector>)>| {
            let bg_norm = if active { dot_pill_active } else { dot_surface };
            let fg = if active {
                ob.text_primary()
            } else {
                ob.text_secondary()
            };
            div()
                .id(id)
                .flex_1()
                .min_w(px(0.0))
                .h(px(34.0))
                .px(px(8.0))
                .rounded(px(10.0))
                .bg(bg_norm)
                .border_1()
                .border_color(dot_border)
                .hover(move |s| s.bg(dot_surface_hover))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(5.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        on_tap(this, cx);
                        cx.notify();
                    }),
                )
                .child(openbot_stage_icon(icon, 13.5, fg))
                .child(
                    div()
                        .truncate()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .child(label),
                )
        };

    let quick_actions_row = div()
        .id("bot-profile-quick-actions")
        .w_full()
        .min_w(px(0.0))
        .pt(px(if is_compact { 2.0 } else { 4.0 }))
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(dot_action_pill(
            "bot-profile-quick-call",
            OpenBotStageIcon::Phone,
            tr_str(lang, "呼叫", "Call"),
            false,
            Box::new(move |this, _| {
                this.pending_action =
                    Some(InspectorAction::StartVoiceCall(call_target_name.clone()));
            }),
        ))
        .child(dot_action_pill(
            "bot-action-mute",
            OpenBotStageIcon::Bell,
            if notif_on {
                tr_str(lang, "通知已开", "Alerts On")
            } else {
                tr_str(lang, "已静音", "Muted")
            },
            notif_on,
            Box::new(|this, _| {
                this.profile.is_notifications_enabled = !this.profile.is_notifications_enabled;
                this.pending_action = Some(InspectorAction::ToggleNotifications(
                    this.profile.is_notifications_enabled,
                ));
            }),
        ));

    let status_and_handle_row = div()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .items_center()
        .when(!is_compact, |el| el.justify_center())
        .gap(px(6.0))
        .child(
            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .gap(px(5.0))
                .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(status_color))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_secondary())
                        .child(status_text),
                ),
        )
        .when(!display_handle.is_empty(), |row| {
            let handle_copy = display_handle.clone();
            row.child(
                div()
                    .text_size(px(11.0))
                    .text_color(ob.text_dim())
                    .flex_shrink_0()
                    .child("·"),
            )
            .child(
                div()
                    .id("bot-copy-username")
                    .cursor_pointer()
                    .max_w(px(150.0))
                    .px(px(6.5))
                    .py(px(1.5))
                    .rounded_full()
                    .bg(dot_chip_bg)
                    .hover(move |s| s.bg(dot_surface_hover))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(11.0))
                    .text_color(ob.text_muted())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if let Some(msg) = this.trigger_copy_bot_handle() {
                                this.show_copied_feedback(msg, cx);
                            }
                            cx.notify();
                        }),
                    )
                    .child(div().truncate().child(handle_copy))
                    .child(div().flex_shrink_0().child(openbot_stage_icon(
                        OpenBotStageIcon::Copy,
                        10.0,
                        ob.text_muted(),
                    ))),
            )
        });

    let (hero_block_opt, compact_header_opt) = if is_compact {
        let compact_hdr = div()
            .id("bot-profile-compact-header")
            .w_full()
            .min_w(px(0.0))
            .flex_shrink_0()
            .px(px(12.0))
            .py(px(if is_scrolled { 8.0 } else { 10.0 }))
            .when(is_scrolled, |el| el.border_b_1().border_color(dot_border))
            .flex()
            .items_center()
            .gap(px(10.0))
            .child(hero_avatar_slot)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .w_full()
                            .truncate()
                            .text_size(px(if is_scrolled { 14.0 } else { 15.0 }))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .child(display_name.clone()),
                    )
                    .when(!is_scrolled, |col| col.child(status_and_handle_row)),
            )
            .when(is_floating, |row| {
                row.child(div().w(px(28.0)).flex_shrink_0())
            });
        (None, Some(compact_hdr))
    } else {
        let hero_blk = div()
            .id("bot-profile-hero-block")
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(5.0))
            .child(hero_avatar_slot)
            .child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .pt(px(2.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(1.5))
                    .child(
                        div()
                            .w_full()
                            .truncate()
                            .text_size(px(17.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .text_center()
                            .child(display_name.clone()),
                    )
                    .when(!display_title.is_empty(), |col| {
                        col.child(
                            div()
                                .w_full()
                                .truncate()
                                .text_size(px(11.5))
                                .text_color(ob.text_muted())
                                .text_center()
                                .child(display_title.clone()),
                        )
                    }),
            )
            .child(status_and_handle_row);
        (Some(hero_blk), None)
    };

    // Muse 3-tab icon pill segmented bar (`image_4.png`) styled in Dot aesthetic with hover name tooltips
    let active_card_tab = inspector.bot_profile_card_tab.min(2);
    let hovered_card_tab = inspector.hovered_bot_profile_tab;
    let tooltip_below = is_compact && scroll_y >= 24.0;
    let tooltip_bg: Rgba = if is_dark {
        rgb(0x2C2C30).into()
    } else {
        rgb(0x1C1C1E).into()
    };
    let tooltip_border: Rgba = Rgba {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 0.12,
    };
    let muse_tabs: [(u8, OpenBotStageIcon, &str); 3] = [
        (
            0,
            OpenBotStageIcon::ListTasks,
            bot_profile_category_tab_label(0, lang),
        ),
        (
            1,
            OpenBotStageIcon::ShieldCheck,
            bot_profile_category_tab_label(1, lang),
        ),
        (
            2,
            OpenBotStageIcon::Fingerprint,
            bot_profile_category_tab_label(2, lang),
        ),
    ];
    let segmented_bar = div()
        .id("bot-profile-segmented-tabs")
        .w_full()
        .min_w(px(0.0))
        .h(px(34.0))
        .p(px(3.0))
        .rounded_full()
        .bg(dot_surface)
        .border_1()
        .border_color(dot_border)
        .flex()
        .items_center()
        .gap(px(3.0))
        .children(muse_tabs.into_iter().map(|(tab_idx, icon, label)| {
            let selected = active_card_tab == tab_idx;
            let is_hovered = hovered_card_tab == Some(tab_idx);
            let hover_bg = if selected {
                dot_pill_active
            } else {
                dot_surface_hover
            };
            div()
                .id(("bot-profile-tab", tab_idx as usize))
                .relative()
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .rounded_full()
                .cursor_pointer()
                .bg(if selected {
                    dot_pill_active
                } else {
                    Rgba::default()
                })
                .when(selected && !is_dark, |el| el.shadow_xs())
                .hover(move |s| s.bg(hover_bg))
                .flex()
                .items_center()
                .justify_center()
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    if *hovered {
                        if this.hovered_bot_profile_tab != Some(tab_idx) {
                            this.hovered_bot_profile_tab = Some(tab_idx);
                            cx.notify();
                        }
                    } else if this.hovered_bot_profile_tab == Some(tab_idx) {
                        this.hovered_bot_profile_tab = None;
                        cx.notify();
                    }
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if this.bot_profile_card_tab != tab_idx {
                            this.bot_profile_card_tab = tab_idx;
                            this.bot_profile_scroll_handle
                                .set_offset(point(px(0.0), px(0.0)));
                        }
                        cx.notify();
                    }),
                )
                .child(openbot_stage_icon(
                    icon,
                    15.0,
                    if selected {
                        ob.text_primary()
                    } else {
                        ob.text_muted()
                    },
                ))
                .when(is_hovered, |btn| {
                    // Never wrap inspector tooltips in `deferred(...)`: `ContextInspector` may be
                    // mounted inside floating overlays, and GPUI 0.2.2 unconditionally panics
                    // ("cannot call defer_draw during deferred drawing") on nested `deferred()`.
                    // Both normal and compact layouts order `segmented_bar` after its neighbors so
                    // this absolutely-positioned tooltip always paints on top without `deferred()`.
                    let tip_anchor = div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .when(!tooltip_below, |a| a.bottom(px(36.0)))
                        .when(tooltip_below, |a| a.top(px(36.0)))
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "bot-profile-tab-tooltip-{tab_idx}"
                                )))
                                .px(px(9.0))
                                .py(px(3.5))
                                .rounded(px(7.0))
                                .bg(tooltip_bg)
                                .border_1()
                                .border_color(tooltip_border)
                                .shadow(pal.popover_shadows())
                                .whitespace_nowrap()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xFFFFFF))
                                .child(label),
                        );
                    btn.child(tip_anchor)
                })
        }));

    // Helper: Dot-styled clean row inside a Muse-categorized section
    let dot_row = |cx: &mut Context<ContextInspector>,
                   id: SharedString,
                   icon: OpenBotStageIcon,
                   title: String,
                   subtitle: Option<String>,
                   trailing_value: Option<String>,
                   show_chevron: bool,
                   on_click: Box<dyn Fn(&mut ContextInspector, &mut Context<ContextInspector>)>|
     -> AnyElement {
        div()
            .id(id)
            .w_full()
            .min_w(px(0.0))
            .min_h(px(40.0))
            .px(px(9.0))
            .py(px(6.5))
            .rounded(px(10.0))
            .cursor_pointer()
            .hover(move |s| s.bg(dot_surface_hover))
            .flex()
            .items_center()
            .gap(px(9.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    on_click(this, cx);
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w(px(28.0))
                    .h(px(28.0))
                    .rounded_full()
                    .bg(dot_chip_bg)
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(openbot_stage_icon(icon, 14.0, ob.text_secondary())),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(1.5))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_primary())
                            .truncate()
                            .child(title),
                    )
                    .when_some(subtitle, |col, sub| {
                        col.child(
                            div()
                                .text_size(px(11.0))
                                .text_color(ob.text_muted())
                                .truncate()
                                .child(sub),
                        )
                    }),
            )
            .when_some(trailing_value, |row, val| {
                row.child(
                    div()
                        .max_w(px(108.0))
                        .truncate()
                        .text_size(px(11.0))
                        .text_color(ob.text_muted())
                        .flex_shrink_0()
                        .child(val),
                )
            })
            .when(show_chevron, |row| {
                row.child(div().flex_shrink_0().child(openbot_stage_icon(
                    OpenBotStageIcon::ChevronRight,
                    12.5,
                    ob.text_dim(),
                )))
            })
            .into_any_element()
    };

    let section_header = |cx: &mut Context<ContextInspector>,
                          id: &'static str,
                          key: &'static str,
                          title: String,
                          collapsed: bool| {
        div()
            .id(id)
            .w_full()
            .px(px(4.0))
            .py(px(4.0))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_between()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.toggle_section(key);
                    cx.notify();
                }),
            )
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.text_secondary())
                    .child(title),
            )
            .child(openbot_stage_icon(
                if collapsed {
                    OpenBotStageIcon::ChevronRight
                } else {
                    OpenBotStageIcon::ChevronDown
                },
                13.0,
                ob.text_muted(),
            ))
    };

    let tab_content: AnyElement = match active_card_tab {
        // =========================================================================
        // TAB 0 (Muse Tab 1: ListTasks) — OpenBot "Does" + Routines + Activity + Devices
        // =========================================================================
        0 => {
            let routines_collapsed = inspector.is_section_collapsed("muse-bot-routines");
            let activity_collapsed = inspector.is_section_collapsed("muse-bot-activity");
            let devices_collapsed = inspector.is_section_collapsed("muse-bot-devices");

            let routines_title = if is_zh {
                format!("{} 项自动化任务", snap.routines.len())
            } else if snap.routines.len() == 1 {
                "1 Scheduled Routine".to_string()
            } else {
                format!("{} Scheduled Routines", snap.routines.len())
            };

            let mut routines_sec =
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(section_header(
                        cx,
                        "muse-sec-routines-hdr",
                        "muse-bot-routines",
                        routines_title,
                        routines_collapsed,
                    ));
            if !routines_collapsed {
                if snap.routines.is_empty() {
                    routines_sec = routines_sec.child(
                        div()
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
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_size(px(12.0))
                                    .text_color(ob.text_muted())
                                    .child(tr_str(
                                        lang,
                                        "暂无自动化任务，可按日程定时运行",
                                        "No routines yet. Automate recurring tasks.",
                                    )),
                            )
                            .child(
                                div()
                                    .id("muse-routine-quick-add")
                                    .cursor_pointer()
                                    .px(px(9.0))
                                    .py(px(4.0))
                                    .rounded_full()
                                    .bg(dot_pill_active)
                                    .border_1()
                                    .border_color(dot_border)
                                    .hover(move |s| s.bg(dot_surface_hover))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_primary())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            let _ = this
                                                .open_bot_subpage(OpenBotSettingsSubpage::Routines);
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "新建", "New")),
                            ),
                    );
                } else {
                    for (idx, r) in snap.routines.iter().take(3).enumerate() {
                        let rid_run = r.id.clone();
                        routines_sec = routines_sec.child(
                            div()
                                .id(SharedString::from(format!("muse-inline-routine-{idx}")))
                                .w_full()
                                .px(px(10.0))
                                .py(px(8.0))
                                .rounded(px(10.0))
                                .hover(move |s| s.bg(dot_surface_hover))
                                .flex()
                                .items_center()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .w(px(30.0))
                                        .h(px(30.0))
                                        .rounded_full()
                                        .bg(dot_chip_bg)
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(openbot_stage_icon(
                                            OpenBotStageIcon::CalendarClock,
                                            14.0,
                                            if r.active {
                                                ob.text_primary()
                                            } else {
                                                ob.text_muted()
                                            },
                                        )),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .flex_col()
                                        .gap(px(1.5))
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(ob.text_primary())
                                                .truncate()
                                                .child(r.name.clone()),
                                        )
                                        .child(render_routine_schedule_subtitle(
                                            &r.schedule_label,
                                            r.last_run_status.as_deref(),
                                            &ob,
                                            lang,
                                            11.0,
                                        )),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "muse-inline-routine-run-{idx}"
                                        )))
                                        .cursor_pointer()
                                        .px(px(8.0))
                                        .py(px(3.0))
                                        .rounded_full()
                                        .bg(dot_surface)
                                        .border_1()
                                        .border_color(dot_border)
                                        .hover(move |s| s.bg(dot_pill_active))
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_primary())
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.pending_action =
                                                    Some(InspectorAction::RunBotRoutineNow {
                                                        routine_id: rid_run.clone(),
                                                    });
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "运行", "Run")),
                                ),
                        );
                    }
                    routines_sec = routines_sec.child(
                        div()
                            .id("openbot-bot-routines-row")
                            .cursor_pointer()
                            .w_full()
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .hover(move |s| s.bg(dot_surface_hover))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_secondary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    let _ = this.open_bot_subpage(OpenBotSettingsSubpage::Routines);
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "查看所有自动化任务", "View all routines")),
                    );
                }
            }

            // Recent activity & Workflows (Muse "今天" / Dot "近期活动")
            let mut activity_sec =
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(section_header(
                        cx,
                        "muse-sec-activity-hdr",
                        "muse-bot-activity",
                        tr_str(lang, "近期活动与工作流", "Recent Activity & Workflows").to_string(),
                        activity_collapsed,
                    ));
            if !activity_collapsed {
                if snap.recent_steps.is_empty() {
                    activity_sec = activity_sec.child(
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
                                "暂无近期活动，对话调用工具或运行自动化任务后将实时记录在此",
                                "No recent activity yet. Tool calls and scheduled runs will appear here.",
                            )),
                    );
                } else {
                    let now_local = chrono::Local::now();
                    let mut last_day_bucket: Option<String> = None;
                    for (idx, step) in snap.recent_steps.iter().take(6).enumerate() {
                        let day_bucket =
                            format_activity_day_bucket(step.created_at_ms, now_local, lang);
                        if last_day_bucket.as_deref() != Some(day_bucket.as_str()) {
                            activity_sec = activity_sec.child(
                                div()
                                    .id(SharedString::from(format!("muse-recent-day-{idx}")))
                                    .w_full()
                                    .px(px(10.0))
                                    .pt(px(if idx == 0 { 2.0 } else { 6.0 }))
                                    .pb(px(1.0))
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_muted())
                                    .child(day_bucket.clone()),
                            );
                            last_day_bucket = Some(day_bucket);
                        }
                        let visual = classify_activity_step_visual(step, &ob, dot_chip_bg);
                        let time_label = format_activity_local_hhmm(step.created_at_ms);
                        activity_sec = activity_sec.child(
                            div()
                                .id(SharedString::from(format!("muse-recent-step-{idx}")))
                                .w_full()
                                .px(px(10.0))
                                .py(px(7.0))
                                .rounded(px(10.0))
                                .hover(move |s| s.bg(dot_surface_hover))
                                .flex()
                                .items_start()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .mt(px(1.0))
                                        .w(px(28.0))
                                        .h(px(28.0))
                                        .rounded_full()
                                        .bg(visual.chip_bg)
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(openbot_stage_icon(
                                            visual.icon,
                                            13.0,
                                            visual.icon_fg,
                                        )),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .flex_col()
                                        .gap(px(1.5))
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(ob.text_primary())
                                                .truncate()
                                                .child(step.label.clone()),
                                        )
                                        .when(!step.detail.trim().is_empty(), |c| {
                                            c.child(
                                                div()
                                                    .text_size(px(11.0))
                                                    .text_color(visual.detail_fg)
                                                    .truncate()
                                                    .child(step.detail.clone()),
                                            )
                                        })
                                        .when_some(time_label, |c, hhmm| {
                                            c.child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(ob.text_muted())
                                                    .child(hhmm),
                                            )
                                        }),
                                ),
                        );
                    }
                }
                activity_sec = activity_sec.child(dot_row(
                    cx,
                    "openbot-bot-workflows-row".into(),
                    OpenBotStageIcon::Workflow,
                    tr_str(lang, "工作流", "Workflows").to_string(),
                    Some(if snap.workflows.is_empty() {
                        tr_str(lang, "创建多步骤审批流", "Build multi-step flows").to_string()
                    } else if is_zh {
                        format!("{} 个工作流", snap.workflows.len())
                    } else {
                        format!("{} workflows", snap.workflows.len())
                    }),
                    Some(format!("{}", snap.workflows.len())),
                    true,
                    Box::new(|this, _| {
                        let _ = this.open_bot_subpage(OpenBotSettingsSubpage::Workflows);
                    }),
                ));
            }

            // Devices, Usage, Apps & Actions (Dot "设备" + OpenBot "Does")
            let (explicit_comp, eff_comp) = resolve_bot_computer_binding(
                &inspector.computers,
                inspector.bot_computer_profile.as_ref(),
            );
            let (comp_badge, _) = computer_tier_badge(explicit_comp, eff_comp, lang);
            let creations_count = inspector.published_creations.len();

            let mut devices_sec =
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(section_header(
                        cx,
                        "muse-sec-devices-hdr",
                        "muse-bot-devices",
                        tr_str(lang, "设备与行为", "Devices & Actions").to_string(),
                        devices_collapsed,
                    ));
            if !devices_collapsed {
                let mut action_card = div()
                    .w_full()
                    .p(px(4.0))
                    .rounded(px(12.0))
                    .bg(dot_surface)
                    .border_1()
                    .border_color(dot_border)
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .child(dot_row(
                        cx,
                        "bot-open-computers-list-row".into(),
                        OpenBotStageIcon::Laptop,
                        tr_str(lang, "电脑控制", "Computer Control").to_string(),
                        Some(comp_badge),
                        None,
                        true,
                        Box::new(|this, _| {
                            this.subpage = InspectorSubpage::ComputersList;
                            this.pending_action = Some(InspectorAction::OpenBotComputersSubpage);
                        }),
                    ))
                    .child(dot_row(
                        cx,
                        "openbot-bot-usage-row".into(),
                        OpenBotStageIcon::Gauge,
                        tr_str(lang, "用量", "Usage").to_string(),
                        None,
                        Some(if snap.usage.total_tokens >= 1_000_000 {
                            format!("{:.1}M tok", snap.usage.total_tokens as f64 / 1_000_000.0)
                        } else if snap.usage.total_tokens >= 1_000 {
                            format!("{:.1}K tok", snap.usage.total_tokens as f64 / 1_000.0)
                        } else if snap.usage.total_tokens > 0 {
                            format!("{} tok", snap.usage.total_tokens)
                        } else if snap.usage.total_messages > 0 {
                            if is_zh {
                                format!("{} 条消息", snap.usage.total_messages)
                            } else {
                                format!("{} msgs", snap.usage.total_messages)
                            }
                        } else {
                            tr_str(lang, "0 tok", "0 tok").to_string()
                        }),
                        true,
                        Box::new(|this, _| {
                            let _ = this.open_bot_subpage(OpenBotSettingsSubpage::Usage);
                        }),
                    ))
                    .child(dot_row(
                        cx,
                        "openbot-bot-apps-row".into(),
                        OpenBotStageIcon::Blocks,
                        tr_str(lang, "应用与连接器", "Apps & Connectors").to_string(),
                        None,
                        Some(if snap.mcp_servers.is_empty() {
                            tr_str(lang, "所有助手", "All agents").to_string()
                        } else {
                            format!("{}", snap.mcp_servers.len())
                        }),
                        true,
                        Box::new(|this, _| {
                            this.pending_action = Some(InspectorAction::OpenMarketplaceApps);
                        }),
                    ))
                    .child(dot_row(
                        cx,
                        "bot-profile-add-to-group".into(),
                        OpenBotStageIcon::UsersRound,
                        tr_str(lang, "添加到群聊", "Add to Group").to_string(),
                        None,
                        None,
                        true,
                        Box::new(move |this, _| {
                            this.pending_action =
                                Some(InspectorAction::OpenAddBotToGroup(target_bot_id));
                        }),
                    ));

                if model.bot_has_main_app || model.miniapp_url.is_some() {
                    let launch_uri = model.miniapp_url.clone().unwrap_or_else(|| {
                        if !clean_username.is_empty() {
                            format!("gpui-miniapp://{clean_username}/app")
                        } else {
                            String::new()
                        }
                    });
                    let app_title = model
                        .miniapp_title
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| tr_str(lang, "打开小程序", "Open Mini App").to_string());
                    action_card = action_card.child(dot_row(
                        cx,
                        "inspector-launch-miniapp-btn".into(),
                        OpenBotStageIcon::Sparkles,
                        app_title,
                        None,
                        None,
                        true,
                        Box::new(move |this, _| {
                            this.pending_action =
                                Some(InspectorAction::LaunchMiniApp(launch_uri.clone()));
                        }),
                    ));
                }
                if creations_count > 0 {
                    action_card = action_card.child(dot_row(
                        cx,
                        "openbot-bot-creations-row".into(),
                        OpenBotStageIcon::BookMarked,
                        tr_str(lang, "作品集", "Creations").to_string(),
                        None,
                        Some(format!("{creations_count}")),
                        true,
                        Box::new(|this, _| {
                            this.openbot_subpage = Some(OpenBotSettingsSubpage::Creations);
                        }),
                    ));
                }
                if !model.bot_commands.is_empty() {
                    let first_cmd = model.bot_commands[0].0.clone();
                    let slash = if first_cmd.starts_with('/') {
                        first_cmd
                    } else {
                        format!("/{first_cmd}")
                    };
                    action_card = action_card.child(dot_row(
                        cx,
                        "openbot-bot-quick-cmds-row".into(),
                        OpenBotStageIcon::Terminal,
                        tr_str(lang, "快捷指令", "Quick Commands").to_string(),
                        None,
                        Some(format!("{} ({})", slash, model.bot_commands.len())),
                        true,
                        Box::new(move |this, _| {
                            this.pending_action =
                                Some(InspectorAction::RunBotCommand(slash.clone()));
                        }),
                    ));
                }
                devices_sec = devices_sec.child(action_card);
            }

            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(14.0))
                .child(routines_sec)
                .child(activity_sec)
                .child(devices_sec)
                .into_any_element()
        }

        // =========================================================================
        // TAB 1 (Muse Tab 2: ShieldCheck) — OpenBot "Rules" + Permissions + Brain + Advanced
        // =========================================================================
        1 => {
            let cur_perm = layout.permission_level.as_str();
            let show_widen_guard =
                inspector.pending_confirm_guard == Some(OpenBotConfirmGuard::WidenPermissionsFull);
            let perm_note = match cur_perm {
                "workspace" => tr_str(
                    lang,
                    "“仅工作区”只限制写入该助手的工作区与共享文件夹，读取与网络仍可用。",
                    "Workspace only limits writes to this agent's workspace and shared folders.",
                ),
                "full" => tr_str(
                    lang,
                    "完全访问：助手可在工作区及电脑上直接执行操作，除非主动提问否则不再询问。",
                    "Full access: runs commands and tools without asking first.",
                ),
                _ => tr_str(
                    lang,
                    "先询问：在调用工具、修改外部文件或执行命令前，会先征求你的批准。",
                    "Ask first: requests your approval before sensitive tools or writes.",
                ),
            };
            let pending_perm = inspector
                .bot_pending_access_level
                .as_deref()
                .unwrap_or("full");
            let confirm_title = if pending_perm == "ask" {
                tr_str(
                    lang,
                    "允许该助手在工作区外工作？",
                    "Allow access outside workspace?",
                )
            } else {
                tr_str(
                    lang,
                    "授予该助手完全访问权限？",
                    "Give this agent full access?",
                )
            };

            let mut perm_seg = div()
                .w_full()
                .min_w(px(0.0))
                .p(px(3.0))
                .rounded(px(10.0))
                .bg(if is_dark {
                    rgb(0x18181A)
                } else {
                    rgb(0xE9E9EE)
                })
                .flex()
                .items_center()
                .gap(px(2.0));
            for (code, zh, en) in [
                ("workspace", "仅工作区", "Workspace"),
                ("ask", "先询问", "Ask first"),
                ("full", "完全访问", "Full"),
            ] {
                let sel = cur_perm == code;
                let code_owned = code.to_string();
                perm_seg = perm_seg.child(
                    div()
                        .id(SharedString::from(format!("muse-inline-perm-{code}")))
                        .cursor_pointer()
                        .flex_1()
                        .min_w(px(0.0))
                        .h(px(30.0))
                        .rounded(px(8.0))
                        .bg(if sel {
                            dot_pill_active
                        } else {
                            Rgba::default()
                        })
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(11.5))
                        .font_weight(if sel {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if sel {
                            ob.text_primary()
                        } else {
                            ob.text_muted()
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.request_bot_access_level_change(&code_owned);
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, zh, en)),
                );
            }

            let cua = inspector.bot_computer_use;
            let auto_scripts = inspector.bot_allow_automation;
            let perm_card = div()
                .w_full()
                .min_w(px(0.0))
                .p(px(11.0))
                .rounded(px(12.0))
                .bg(dot_surface)
                .border_1()
                .border_color(dot_border)
                .flex()
                .flex_col()
                .gap(px(9.0))
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(tr_str(lang, "访问权限", "Access Permissions")),
                        )
                        .child(
                            div()
                                .id("openbot-bot-permissions-row")
                                .cursor_pointer()
                                .text_size(px(11.5))
                                .text_color(ob.text_muted())
                                .hover(|s| s.text_color(ob.text_primary()))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        let _ = this.open_bot_subpage(
                                            OpenBotSettingsSubpage::Permissions,
                                        );
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "详情 ›", "Details ›")),
                        ),
                )
                .child(perm_seg)
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .text_size(px(11.5))
                        .line_height(px(16.0))
                        .text_color(ob.text_muted())
                        .child(perm_note),
                )
                .when(show_widen_guard, |col| {
                    col.child(ob_confirm_guard_card(
                        "openbot-perm-widen-inline",
                        confirm_title,
                        tr_str(
                            lang,
                            "提高权限级别允许助手执行更广泛的系统或工作区操作，请确认信任此助手。",
                            "Widening permissions allows broader commands and file writes. Confirm you trust this assistant.",
                        ),
                        tr_str(lang, "确认授予权限", "Allow"),
                        true,
                        &ob,
                        lang,
                        |this, _| {
                            this.confirm_pending_access_level_change();
                        },
                        cx,
                    ))
                })
                .child(div().w_full().h(px(1.0)).bg(dot_border))
                .child(
                    div()
                        .id("muse-perm-cua-toggle")
                        .cursor_pointer()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.bot_computer_use = !this.bot_computer_use;
                                this.pending_openbot_action =
                                    Some(OpenBotInspectorAction::SetBotPermissions {
                                        access: this.bot_access_level.clone(),
                                        computer_use: this.bot_computer_use,
                                        allow_automation: this.bot_allow_automation,
                                    });
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(1.5))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_primary())
                                        .child("Computer Use"),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(ob.text_muted())
                                        .child(tr_str(
                                            lang,
                                            "Fabushi 后台操作目标窗口，不抢占焦点、不移动光标（短暂前台提权后自动还原）",
                                            "Fabushi operates windows in the background without stealing focus or cursor (auto-restores after brief foreground escalation)",
                                        )),
                                ),
                        )
                        .child(ob_switch_pill(cua, &ob)),
                )
                .when(cua, |col| {
                    col.child(render_local_cua_status_compact_ob(&ob, lang))
                })
                .child(
                    div()
                        .id("muse-perm-scripts-toggle")
                        .cursor_pointer()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.bot_allow_automation = !this.bot_allow_automation;
                                this.pending_openbot_action =
                                    Some(OpenBotInspectorAction::SetBotPermissions {
                                        access: this.bot_access_level.clone(),
                                        computer_use: this.bot_computer_use,
                                        allow_automation: this.bot_allow_automation,
                                    });
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(1.5))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_primary())
                                        .child(tr_str(lang, "本地脚本", "Local Scripts")),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(ob.text_muted())
                                        .child(tr_str(
                                            lang,
                                            "允许自动化脚本触发任务与审批",
                                            "Let local scripts trigger routines & approvals",
                                        )),
                                ),
                        )
                        .child(ob_switch_pill(auto_scripts, &ob)),
                )
                .child(
                    div()
                        .id("muse-perm-auto-moments-toggle")
                        .cursor_pointer()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.bot_allow_autonomous_moments =
                                    !this.bot_allow_autonomous_moments;
                                this.pending_openbot_action = Some(
                                    OpenBotInspectorAction::SetBotAllowAutonomousMoments(
                                        this.bot_allow_autonomous_moments,
                                    ),
                                );
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(1.5))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_primary())
                                        .child(tr_str(
                                            lang,
                                            "允许自主发动态",
                                            "Allow Auto Insights",
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(ob.text_muted())
                                        .child(tr_str(
                                            lang,
                                            "仅在产出符合你兴趣的高价值洞察时静默分享到 Fabushi 动态",
                                            "Share rare, high-value insights aligned with your interests to Fabushi Moments",
                                        )),
                                ),
                        )
                        .child(ob_switch_pill(inspector.bot_allow_autonomous_moments, &ob)),
                );

            // OpenBot Core / Brain + Folders + Advanced
            let active_model = format_bot_effective_model_label(inspector, lang);
            let can_edit_model = is_owner_fabushi
                || inspector.active_fabushi_bot.is_some()
                || inspector.bot_computer_profile.is_some();
            let backup_summary = if !inspector.bot_backup_models_auto {
                tr_str(lang, "已关闭", "Off").to_string()
            } else if inspector.bot_backup_models.is_empty() {
                tr_str(lang, "默认自动", "Auto").to_string()
            } else {
                let mode = tr_str(lang, "自动", "Auto");
                format!("{mode} · {}/8", inspector.bot_backup_models.len())
            };

            let rules_card = div()
                .w_full()
                .min_w(px(0.0))
                .p(px(4.0))
                .rounded(px(12.0))
                .bg(dot_surface)
                .border_1()
                .border_color(dot_border)
                .flex()
                .flex_col()
                .gap(px(1.0))
                .child(dot_row(
                    cx,
                    "openbot-bot-model-row".into(),
                    OpenBotStageIcon::Cpu,
                    tr_str(lang, "助手模型", "Agent Model").to_string(),
                    None,
                    Some(active_model),
                    can_edit_model,
                    Box::new(move |this, cx| {
                        if can_edit_model {
                            this.open_bot_config_editor(cx);
                        }
                    }),
                ))
                .child(dot_row(
                    cx,
                    "openbot-bot-backup-models-row".into(),
                    OpenBotStageIcon::ArrowLeftRight,
                    tr_str(lang, "备用模型", "Backup Models").to_string(),
                    None,
                    Some(backup_summary),
                    true,
                    Box::new(|this, _| {
                        let _ = this.open_bot_subpage(OpenBotSettingsSubpage::BackupModels);
                    }),
                ))
                .child(dot_row(
                    cx,
                    "openbot-bot-folders-row".into(),
                    OpenBotStageIcon::Folder,
                    tr_str(lang, "文件夹", "Folders").to_string(),
                    None,
                    Some(format!(
                        "+{} / -{}",
                        inspector.bot_additional_folders.len(),
                        inspector.bot_excluded_folders.len()
                    )),
                    true,
                    Box::new(|this, _| {
                        let _ = this.open_bot_subpage(OpenBotSettingsSubpage::Folders);
                    }),
                ))
                .child(dot_row(
                    cx,
                    "openbot-bot-advanced-row".into(),
                    OpenBotStageIcon::Sliders,
                    tr_str(lang, "高级与会话清理", "Advanced & Session").to_string(),
                    Some(if inspector.bot_busy_mode == "queue" {
                        tr_str(
                            lang,
                            "忙碌时：排队 · 新对话 / 清理历史",
                            "Busy: Queue · New chat / Clear",
                        )
                        .to_string()
                    } else {
                        tr_str(
                            lang,
                            "忙碌时：引导 · 新对话 / 清理历史",
                            "Busy: Steer · New chat / Clear",
                        )
                        .to_string()
                    }),
                    None,
                    true,
                    Box::new(|this, _| {
                        let _ = this.open_bot_subpage(OpenBotSettingsSubpage::Advanced);
                    }),
                ));

            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(perm_card)
                .child(rules_card)
                .into_any_element()
        }

        // =========================================================================
        // TAB 2 (Muse Tab 3: Fingerprint) — Muse Identity + Persona/Memory Cards + OpenBot "Knows"
        // =========================================================================
        _ => {
            let soul_card_date = if snap.soul_card_date.trim().is_empty() {
                fabushi_harness::format_muse_card_date(None)
            } else {
                snap.soul_card_date.clone()
            };
            let memory_card_date = if snap.memory_card_date.trim().is_empty() {
                fabushi_harness::format_muse_card_date(None)
            } else {
                snap.memory_card_date.clone()
            };
            let soul_tab_active = snap.soul_tab_active;
            let memory_tab_active = snap.memory_tab_active;

            let media_total = inspector.shared_media.media_items.len()
                + inspector.shared_media.files.len()
                + inspector.shared_media.links.len();

            // Muse-style top identity summary + full-width "✎ 编辑" pill button
            let identity_header = div()
                .w_full()
                .p(px(12.0))
                .rounded(px(14.0))
                .bg(dot_surface)
                .border_1()
                .border_color(dot_border)
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(display_name.clone()),
                        )
                        .when(!display_bio.is_empty(), |col| {
                            col.child(
                                div()
                                    .text_size(px(12.0))
                                    .line_height(px(17.0))
                                    .text_color(ob.text_secondary())
                                    .child(display_bio.clone()),
                            )
                        }),
                )
                .when(is_owner_fabushi, |col| {
                    col.child(
                        div()
                            .id("bot-profile-quick-edit")
                            .cursor_pointer()
                            .w_full()
                            .h(px(34.0))
                            .rounded_full()
                            .bg(dot_pill_active)
                            .border_1()
                            .border_color(dot_border)
                            .hover(move |s| s.bg(dot_surface_hover))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap(px(6.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.open_bot_identity_avatar_editor(cx);
                                }),
                            )
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::Edit,
                                13.0,
                                ob.text_primary(),
                            ))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_primary())
                                    .child(tr_str(lang, "编辑", "Edit")),
                            ),
                    )
                });

            // Muse 2-Column Rich Feature Cards: 人设 -> SOUL.md (Crimson) & 记忆 -> MEMORY.md (Sapphire)
            let persona_grad = if is_dark {
                linear_gradient(
                    142.0,
                    linear_color_stop(rgb(0xB82743), 0.0),
                    linear_color_stop(rgb(0x5E1424), 1.0),
                )
            } else {
                linear_gradient(
                    142.0,
                    linear_color_stop(rgb(0xD93855), 0.0),
                    linear_color_stop(rgb(0xA11F38), 1.0),
                )
            };
            let memory_grad = if is_dark {
                linear_gradient(
                    142.0,
                    linear_color_stop(rgb(0x2F56D6), 0.0),
                    linear_color_stop(rgb(0x182A78), 1.0),
                )
            } else {
                linear_gradient(
                    142.0,
                    linear_color_stop(rgb(0x3B67E8), 0.0),
                    linear_color_stop(rgb(0x2141A8), 1.0),
                )
            };
            let card_white_soft = Rgba {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 0.78,
            };
            let card_white_border = Rgba {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 0.16,
            };
            let card_white_active_border = Rgba {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 0.56,
            };

            let feature_cards_row = div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .items_start()
                .gap(px(9.0))
                .child(
                    div()
                        .id("openbot-bot-instructions-row")
                        .cursor_pointer()
                        .flex_1()
                        .min_w(px(0.0))
                        .h(px(110.0))
                        .p(px(12.0))
                        .rounded(px(16.0))
                        .bg(persona_grad)
                        .border_1()
                        .border_color(if soul_tab_active {
                            card_white_active_border
                        } else {
                            card_white_border
                        })
                        .hover(|s| s.opacity(0.93))
                        .flex()
                        .flex_col()
                        .justify_between()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                let bid = this
                                    .active_fabushi_bot
                                    .as_ref()
                                    .map(|b| b.bot_user_id)
                                    .filter(|&id| id > 0)
                                    .or_else(|| {
                                        (this.profile.bot_id > 0)
                                            .then_some(this.profile.bot_id as i64)
                                    })
                                    .unwrap_or(0);
                                this.pending_openbot_action =
                                    Some(OpenBotInspectorAction::OpenBotMarkdownDoc {
                                        bot_user_id: bid,
                                        doc_kind: fabushi_harness::BotMarkdownDocKind::Soul,
                                    });
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(2.5))
                                .child(
                                    div()
                                        .w_full()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_size(px(14.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(0xFFFFFF))
                                        .child(tr_str(lang, "人设", "Persona")),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_size(px(11.0))
                                        .text_color(card_white_soft)
                                        .child(tr_str(lang, "请谨慎访问", "Access with care")),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(card_white_soft)
                                        .child(soul_card_date),
                                )
                                .child(openbot_stage_icon(
                                    OpenBotStageIcon::HeartFilled,
                                    13.5,
                                    card_white_soft,
                                )),
                        ),
                )
                .child(
                    div()
                        .id("openbot-bot-memories-row")
                        .cursor_pointer()
                        .flex_1()
                        .min_w(px(0.0))
                        .h(px(110.0))
                        .p(px(12.0))
                        .rounded(px(16.0))
                        .bg(memory_grad)
                        .border_1()
                        .border_color(if memory_tab_active {
                            card_white_active_border
                        } else {
                            card_white_border
                        })
                        .hover(|s| s.opacity(0.93))
                        .flex()
                        .flex_col()
                        .justify_between()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                let bid = this
                                    .active_fabushi_bot
                                    .as_ref()
                                    .map(|b| b.bot_user_id)
                                    .filter(|&id| id > 0)
                                    .or_else(|| {
                                        (this.profile.bot_id > 0)
                                            .then_some(this.profile.bot_id as i64)
                                    })
                                    .unwrap_or(0);
                                this.pending_openbot_action =
                                    Some(OpenBotInspectorAction::OpenBotMarkdownDoc {
                                        bot_user_id: bid,
                                        doc_kind: fabushi_harness::BotMarkdownDocKind::Memory,
                                    });
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(2.5))
                                .child(
                                    div()
                                        .w_full()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_size(px(14.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(0xFFFFFF))
                                        .child(tr_str(lang, "记忆", "Memory")),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_size(px(11.0))
                                        .text_color(card_white_soft)
                                        .child(tr_str(lang, "请谨慎访问", "Access with care")),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(card_white_soft)
                                        .child(memory_card_date),
                                )
                                .child(openbot_stage_icon(
                                    OpenBotStageIcon::HeartFilled,
                                    13.5,
                                    card_white_soft,
                                )),
                        ),
                );

            // Remaining OpenBot "Knows" rows: Skills & MCP, Files & Shared Media
            let knows_card = div()
                .w_full()
                .min_w(px(0.0))
                .p(px(4.0))
                .rounded(px(12.0))
                .bg(dot_surface)
                .border_1()
                .border_color(dot_border)
                .flex()
                .flex_col()
                .gap(px(1.0))
                .child(dot_row(
                    cx,
                    "openbot-bot-skills-row".into(),
                    OpenBotStageIcon::Puzzle,
                    tr_str(lang, "技能与 MCP", "Skills & MCP").to_string(),
                    None,
                    Some(if is_zh {
                        format!("已分配 {} 个", snap.skills.len())
                    } else {
                        format!("{} assigned", snap.skills.len())
                    }),
                    true,
                    Box::new(|this, _| {
                        let _ = this.open_bot_subpage(OpenBotSettingsSubpage::Skills);
                    }),
                ))
                .child(dot_row(
                    cx,
                    "openbot-bot-shared-media-row".into(),
                    OpenBotStageIcon::Folder,
                    tr_str(lang, "文件与共享媒体", "Files & Media").to_string(),
                    None,
                    Some(format!("{media_total}")),
                    true,
                    Box::new(|this, _| {
                        this.openbot_subpage = Some(OpenBotSettingsSubpage::SharedMedia);
                    }),
                ));

            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(identity_header)
                .child(feature_cards_row)
                .child(knows_card)
                .into_any_element()
        }
    };

    let busy_banner = inspector.bot_busy_toast_message.clone().or_else(|| {
        layout.delete_history_disabled.then(|| {
            tr_str(
                lang,
                "助手正在执行任务，危险清理操作已暂时锁定",
                "Agent is currently busy; destructive history actions are disabled.",
            )
            .to_string()
        })
    });
    let busy_banner_el = busy_banner.map(|msg| {
        div()
            .id("openbot-bot-busy-banner")
            .w_full()
            .min_w(px(0.0))
            .px(px(10.0))
            .py(px(7.0))
            .rounded(px(10.0))
            .bg(dot_surface)
            .border_1()
            .border_color(ob.warning())
            .text_size(px(11.5))
            .text_color(ob.warning())
            .child(msg)
    });
    let copied_banner_el = copied_feedback_banner(inspector, pal);

    let pad_x = if is_floating { 14.0 } else { 15.0 };
    let top_pad = if is_floating {
        crate::views::app_shell::shell_bot_fusion::PROFILE_HERO_AVATAR_TOP_OFFSET_IN_CARD
    } else {
        16.0
    };

    if is_compact {
        // Compact card mode (when window/card height shrinks below 520px):
        // Shrunk avatar header stays pinned at top; quick actions, category tabs, and all content below scroll together.
        div()
            .id("bot-profile-card-layout")
            .w_full()
            .min_w(px(0.0))
            .h_full()
            .flex_1()
            .min_h(px(0.0))
            .overflow_hidden()
            .flex()
            .flex_col()
            .when_some(compact_header_opt, |col, hdr| col.child(hdr))
            .child(
                div()
                    .id("inspector-tab-scroll")
                    .w_full()
                    .min_w(px(0.0))
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .track_scroll(&inspector.bot_profile_scroll_handle)
                    .on_scroll_wheel(cx.listener(|_, _, _, cx| {
                        cx.notify();
                    }))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id("bot-profile-scroll-inner")
                            .w_full()
                            .min_w(px(0.0))
                            .flex_shrink_0()
                            .px(px(12.0))
                            .pt(px(4.0))
                            .pb(px(16.0))
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .when_some(copied_banner_el, |c, b| c.child(b))
                            .when_some(busy_banner_el, |c, b| c.child(b))
                            .child(quick_actions_row)
                            .child(
                                // Render `tab_content` before `segmented_bar` inside a `.relative()`
                                // container so tab hover tooltips (`bottom(36px)` or `top(36px)`)
                                // paint strictly above both `quick_actions_row` and `tab_content`
                                // without requiring `deferred(...)`.
                                div()
                                    .relative()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .w_full()
                                            .min_w(px(0.0))
                                            .pt(px(44.0))
                                            .child(tab_content),
                                    )
                                    .child(
                                        div()
                                            .absolute()
                                            .top_0()
                                            .left_0()
                                            .right_0()
                                            .child(segmented_bar),
                                    ),
                            ),
                    ),
            )
            .into_any_element()
    } else {
        // Normal card mode (Dot `image_2.png` proportion: 304 x max 612px):
        // Avatar, identity, quick actions, and category buttons stay FIXED at top; only content below scrolls.
        div()
            .id("bot-profile-card-layout")
            .w_full()
            .min_w(px(0.0))
            .h_full()
            .flex_1()
            .min_h(px(0.0))
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("bot-profile-fixed-header")
                    .w_full()
                    .min_w(px(0.0))
                    .flex_shrink_0()
                    .px(px(pad_x))
                    .pt(px(top_pad))
                    .pb(px(10.0))
                    .when(is_scrolled, |el| el.border_b_1().border_color(dot_border))
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .when_some(copied_banner_el, |c, b| c.child(b))
                    .when_some(busy_banner_el, |c, b| c.child(b))
                    .when_some(hero_block_opt, |c, h| c.child(h))
                    .child(quick_actions_row)
                    .child(segmented_bar),
            )
            .child(
                div()
                    .id("inspector-tab-scroll")
                    .w_full()
                    .min_w(px(0.0))
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .track_scroll(&inspector.bot_profile_scroll_handle)
                    .on_scroll_wheel(cx.listener(|_, _, _, cx| {
                        cx.notify();
                    }))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id("bot-profile-scroll-inner")
                            .w_full()
                            .min_w(px(0.0))
                            .flex_shrink_0()
                            .px(px(pad_x))
                            .pt(px(6.0))
                            .pb(px(18.0))
                            .flex()
                            .flex_col()
                            .child(tab_content),
                    ),
            )
            .into_any_element()
    }
}

/// Renders all drill-down subpages inside the embedded OpenBot `AgentSettingsPanel` (`UI-F16`).
pub fn render_openbot_bot_subpage(
    inspector: &ContextInspector,
    subpage: OpenBotSettingsSubpage,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let snap = &inspector.bot_fusion;
    let preedit = inspector.openbot_input_preedit(cx);
    let target_bot_id = inspector
        .active_fabushi_bot
        .as_ref()
        .map(|b| b.bot_user_id.max(0) as u64)
        .filter(|&id| id > 0)
        .unwrap_or(inspector.profile.bot_id);
    let is_owner_fabushi =
        inspector.profile.is_viewer_owner && inspector.active_fabushi_bot.is_some();

    match subpage {
        OpenBotSettingsSubpage::Creations => {
            let mut col = div().w_full().flex().flex_col().gap(px(12.0));
            if inspector.published_creations.is_empty() {
                col = col.child(
                    div()
                        .w_full()
                        .p(px(14.0))
                        .rounded(px(8.0))
                        .bg(ob.bg_surface())
                        .border_1()
                        .border_color(ob.border_hairline())
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(ob.text_secondary())
                                .child(tr_str(
                                    lang,
                                    "该助手尚未发布图书、音乐或游戏作品。",
                                    "This assistant has not published any Books, Music, or Games yet.",
                                )),
                        )
                        .child(
                            div()
                                .id("openbot-creations-open-hub")
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .bg(ob.bg_control_hover())
                                .text_size(px(12.0))
                                .text_color(ob.text_primary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.pending_openbot_action =
                                            Some(OpenBotInspectorAction::OpenContentHubCreations);
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "前往我的创作中心", "Open My Creations")),
                        ),
                );
            } else {
                let rows = inspector
                    .published_creations
                    .iter()
                    .enumerate()
                    .map(|(idx, item)| {
                        ob_inset_row(
                            SharedString::from(format!("openbot-bot-creation-{idx}")),
                            IconName::FolderAll,
                            item.title.clone(),
                            Some(format!("{} · {}", item.kind_label, item.status_label)),
                            true,
                            false,
                            &ob,
                            move |this, _| {
                                let _ = this.open_published_creation_at(idx);
                            },
                            cx,
                        )
                    })
                    .collect();
                col = col.child(ob_inset_group(
                    tr_str(lang, "已发布 / 云端作品", "Published Creations"),
                    &ob,
                    rows,
                ));
            }
            col.into_any_element()
        }
        OpenBotSettingsSubpage::BackupModels => {
            let auto = inspector.bot_backup_models_auto;
            let mut list_rows: Vec<AnyElement> = Vec::new();
            for (idx, m) in inspector.bot_backup_models.iter().enumerate() {
                list_rows.push(
                    div()
                        .id(SharedString::from(format!("openbot-backup-model-{idx}")))
                        .w_full()
                        .min_h(px(40.0))
                        .px(px(12.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(ob.text_primary())
                                .child(format!("{}. {m}", idx + 1)),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "openbot-backup-model-del-{idx}"
                                )))
                                .cursor_pointer()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .hover(|s| s.bg(ob.hover()))
                                .text_size(px(12.0))
                                .text_color(ob.danger())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        if idx < this.bot_backup_models.len() {
                                            this.bot_backup_models.remove(idx);
                                            this.pending_openbot_action =
                                                Some(OpenBotInspectorAction::SetBotBackupModels {
                                                    auto_failover: this.bot_backup_models_auto,
                                                    models: this.bot_backup_models.clone(),
                                                });
                                            cx.notify();
                                        }
                                    }),
                                )
                                .child("×"),
                        )
                        .into_any_element(),
                );
            }
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(14.0))
                .child(ob_inset_group(
                    tr_str(lang, "自动故障转移", "Failover"),
                    &ob,
                    vec![
                        div()
                            .id("openbot-backup-auto-toggle")
                            .w_full()
                            .min_h(px(40.0))
                            .px(px(12.0))
                            .cursor_pointer()
                            .hover(|s| s.bg(ob.hover()))
                            .flex()
                            .items_center()
                            .justify_between()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.bot_backup_models_auto = !this.bot_backup_models_auto;
                                    this.pending_openbot_action =
                                        Some(OpenBotInspectorAction::SetBotBackupModels {
                                            auto_failover: this.bot_backup_models_auto,
                                            models: this.bot_backup_models.clone(),
                                        });
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .text_color(ob.text_primary())
                                    .child(tr_str(
                                        lang,
                                        "限流时自动切换备用模型",
                                        "Automatic Failover",
                                    )),
                            )
                            .child(ob_switch_pill(auto, &ob))
                            .into_any_element(),
                    ],
                ))
                .when(!list_rows.is_empty(), |col| {
                    col.child(ob_inset_group(
                        &format!(
                            "{} ({}/8)",
                            tr_str(lang, "备用模型顺序", "Failover Order"),
                            inspector.bot_backup_models.len()
                        ),
                        &ob,
                        list_rows,
                    ))
                })
                .child(ob_text_input_box(
                    "openbot-backup-model-input",
                    tr_str(
                        lang,
                        "添加备用模型（最多 8 个）",
                        "Add backup model (max 8)",
                    ),
                    &inspector.bot_backup_model_draft,
                    preedit.as_deref(),
                    if !inspector.ai_models.active_model.trim().is_empty() {
                        inspector.ai_models.active_model.as_str()
                    } else {
                        tr_str(lang, "输入设置中的模型 ID", "Enter model ID from Settings")
                    },
                    inspector.openbot_text_focus
                        == Some(OpenBotInspectorTextField::BotBackupModelDraft),
                    38.0,
                    inspector.bot_backup_models.len() >= 8,
                    OpenBotInspectorTextField::BotBackupModelDraft,
                    pal,
                    cx,
                ))
                .child(
                    div().flex().justify_end().child(
                        div()
                            .id("openbot-backup-model-add-btn")
                            .cursor_pointer()
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .bg(ob.bg_control_hover())
                            .border_1()
                            .border_color(ob.border_strong_hairline())
                            .text_size(px(12.5))
                            .text_color(ob.text_primary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.add_bot_backup_model_from_draft();
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "+ 添加备用模型", "+ Add Backup")),
                    ),
                )
                .into_any_element()
        }
        OpenBotSettingsSubpage::Instructions => {
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(ob_text_input_box(
                    "openbot-bot-instructions-box",
                    tr_str(
                        lang,
                        "系统指令 (AGENTS.md)",
                        "System Instructions (AGENTS.md)",
                    ),
                    &inspector.bot_draft_persona,
                    preedit.as_deref(),
                    tr_str(
                        lang,
                        "定义助手的行为规范、语气和工作流…",
                        "Define persona, rules, and workflows…",
                    ),
                    inspector.openbot_text_focus
                        == Some(OpenBotInspectorTextField::BotInstructions),
                    160.0,
                    !(is_owner_fabushi
                        || inspector.active_fabushi_bot.is_some()
                        || inspector.bot_computer_profile.is_some()),
                    OpenBotInspectorTextField::BotInstructions,
                    pal,
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(div().text_size(px(11.5)).text_color(ob.text_muted()).child(
                            format!("{} / 32,000", inspector.bot_draft_persona.chars().count()),
                        ))
                        .child(
                            div()
                                .id("openbot-bot-instructions-save")
                                .cursor_pointer()
                                .px(px(12.0))
                                .py(px(6.0))
                                .rounded(px(7.0))
                                .bg(ob.bg_control_hover())
                                .border_1()
                                .border_color(ob.border_strong_hairline())
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_primary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.openbot_text_focus = None;
                                        this.profile.bot_persona_prompt =
                                            this.bot_draft_persona.clone();
                                        this.pending_action =
                                            Some(InspectorAction::SaveBotComputerConfig {
                                                bot_id: target_bot_id,
                                                persona_prompt: this.bot_draft_persona.clone(),
                                                preferred_model: this.bot_draft_model.clone(),
                                                approval_mode: this.bot_draft_approval_mode,
                                                allow_cross_device_control: this
                                                    .bot_draft_allow_cross_device,
                                                allow_cloud_self_config: this
                                                    .bot_draft_allow_cloud_self_config,
                                            });
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "保存指令", "Save Instructions")),
                        ),
                )
                .into_any_element()
        }
        OpenBotSettingsSubpage::Memories => {
            let mem_preedit = inspector
                .memory_input
                .as_ref()
                .and_then(|c| c.read(cx).ime_preedit.clone());
            let focused = inspector.bot_config_focus == BotConfigFocusField::MemoryDraft;
            let mut rows: Vec<AnyElement> = Vec::new();
            for (idx, m) in snap.memories.iter().enumerate() {
                let mid = m.id.clone();
                rows.push(
                    div()
                        .id(SharedString::from(format!("bot-fusion-mem-row-{idx}")))
                        .w_full()
                        .px(px(12.0))
                        .py(px(9.0))
                        .flex()
                        .items_start()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .text_size(px(12.5))
                                .text_color(ob.text_primary())
                                .child(m.content.clone()),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("bot-fusion-mem-del-{idx}")))
                                .cursor_pointer()
                                .px(px(5.0))
                                .text_size(px(12.0))
                                .text_color(ob.text_muted())
                                .hover(|s| s.text_color(ob.danger()))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.pending_action =
                                            Some(InspectorAction::DeleteBotMemory(mid.clone()));
                                        cx.notify();
                                    }),
                                )
                                .child("×"),
                        )
                        .into_any_element(),
                );
            }
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .id("bot-fusion-memory-input")
                        .cursor_text()
                        .w_full()
                        .min_h(px(38.0))
                        .px(px(11.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .bg(ob.bg_surface())
                        .border_1()
                        .border_color(if focused {
                            ob.accent()
                        } else {
                            ob.border_strong_hairline()
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.ensure_bot_inputs(cx);
                                this.openbot_text_focus = None;
                                this.bot_config_focus = BotConfigFocusField::MemoryDraft;
                                cx.notify();
                            }),
                        )
                        .child(render_ime_text_preview(
                            &inspector.memory_draft,
                            mem_preedit.as_deref(),
                            tr_str(
                                lang,
                                "输入长期记忆（回车保存）…",
                                "Add long-term memory (Enter)…",
                            ),
                            focused,
                            false,
                            pal.text_primary,
                            pal,
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("bot-fusion-memory-tidy-btn")
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded(px(6.0))
                                .bg(ob.bg_surface())
                                .border_1()
                                .border_color(ob.border_hairline())
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .text_size(px(12.0))
                                .text_color(ob.text_secondary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.pending_action =
                                            Some(InspectorAction::TidyBotMemories);
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "整理去重 (Tidy)", "Tidy Memories")),
                        )
                        .child(
                            div()
                                .id("bot-fusion-memory-add-btn")
                                .cursor_pointer()
                                .px(px(12.0))
                                .py(px(5.0))
                                .rounded(px(6.0))
                                .bg(ob.bg_control_hover())
                                .border_1()
                                .border_color(ob.border_strong_hairline())
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_primary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.submit_memory_draft();
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "+ 添加记忆", "+ Save")),
                        ),
                )
                .when(!rows.is_empty(), |col| {
                    col.child(ob_inset_group(
                        &format!(
                            "{} ({})",
                            tr_str(lang, "已保存记忆", "Saved Memories"),
                            snap.memories.len()
                        ),
                        &ob,
                        rows,
                    ))
                })
                .into_any_element()
        }
        OpenBotSettingsSubpage::Skills => {
            let mut skill_rows: Vec<AnyElement> = snap
                .skills
                .iter()
                .enumerate()
                .map(|(idx, sk)| {
                    let sid = sk.skill_id.clone();
                    let next_en = !sk.enabled;
                    div()
                        .id(SharedString::from(format!("bot-fusion-skill-toggle-{idx}")))
                        .cursor_pointer()
                        .w_full()
                        .min_h(px(40.0))
                        .px(px(12.0))
                        .hover(|s| s.bg(ob.hover()))
                        .flex()
                        .items_center()
                        .justify_between()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.pending_action = Some(InspectorAction::ToggleBotSkill {
                                    skill_id: sid.clone(),
                                    enabled: next_en,
                                });
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .text_size(px(13.0))
                                .text_color(ob.text_primary())
                                .truncate()
                                .child(format!("${} · {}", sk.slug, sk.name)),
                        )
                        .child(ob_switch_pill(sk.enabled, &ob))
                        .into_any_element()
                })
                .collect();
            if skill_rows.is_empty() {
                skill_rows.push(
                    div()
                        .px(px(12.0))
                        .py(px(10.0))
                        .text_size(px(12.5))
                        .text_color(ob.text_muted())
                        .child(tr_str(
                            lang,
                            "尚未安装技能，点击下方快速安装。",
                            "No skills installed yet.",
                        ))
                        .into_any_element(),
                );
            }
            let quick_presets = [
                ("code-review", "代码审查", "Code Review"),
                ("web-research", "深度检索", "Web Research"),
                ("daily-digest", "每日简报", "Daily Digest"),
                ("release-notes", "发布说明", "Release Notes"),
            ];
            let mut quick_row = div().flex().flex_wrap().gap(px(6.0));
            for (idx, (slug, zh, en)) in quick_presets.into_iter().enumerate() {
                let s_owned = slug.to_string();
                let n_owned = tr_str(lang, zh, en).to_string();
                let d_owned = format!("Quick skill {slug}");
                quick_row = quick_row.child(
                    div()
                        .id(SharedString::from(format!("bot-fusion-skill-quick-{idx}")))
                        .cursor_pointer()
                        .px(px(9.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .bg(ob.bg_surface())
                        .border_1()
                        .border_color(ob.border_hairline())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .text_size(px(12.0))
                        .text_color(ob.text_primary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.pending_action = Some(InspectorAction::InstallBotSkill {
                                    slug: s_owned.clone(),
                                    name: n_owned.clone(),
                                    description: d_owned.clone(),
                                });
                                cx.notify();
                            }),
                        )
                        .child(format!("+ {}", tr_str(lang, zh, en))),
                );
            }
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(14.0))
                .child(ob_inset_group(
                    tr_str(lang, "已分配技能", "Installed Skills"),
                    &ob,
                    skill_rows,
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .ml(px(4.0))
                                .text_size(px(12.5))
                                .text_color(ob.text_muted())
                                .child(tr_str(lang, "快速安装技能", "Quick Install")),
                        )
                        .child(quick_row),
                )
                .child({
                    let hover_bg = ob.bg_control_hover();
                    let mut mcp_card = div()
                        .px(px(12.0))
                        .py(px(10.0))
                        .rounded(px(10.0))
                        .bg(ob.bg_surface())
                        .border_1()
                        .border_color(ob.border_hairline())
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
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_primary())
                                        .child(format!(
                                            "{}: {}",
                                            tr_str(
                                                lang,
                                                "已连接连接器 / MCP 服务",
                                                "Connected Apps & MCP"
                                            ),
                                            snap.mcp_servers.len()
                                        )),
                                )
                                .child(
                                    div()
                                        .id("bot-inspector-open-marketplace-apps")
                                        .cursor_pointer()
                                        .px(px(8.0))
                                        .py(px(3.0))
                                        .rounded(px(6.0))
                                        .bg(ob.bg_control())
                                        .hover(move |s| s.bg(hover_bg))
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_primary())
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.pending_action =
                                                    Some(InspectorAction::OpenMarketplaceApps);
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "去市场添加 →", "Marketplace →")),
                                ),
                        );
                    if !snap.mcp_servers.is_empty() {
                        mcp_card = mcp_card.child(div().flex().flex_wrap().gap(px(6.0)).children(
                            snap.mcp_servers.iter().map(|srv| {
                                div()
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(999.0))
                                    .bg(ob.bg_canvas())
                                    .border_1()
                                    .border_color(ob.border_hairline())
                                    .text_size(px(11.0))
                                    .text_color(ob.text_secondary())
                                    .child(srv.name.clone())
                            }),
                        ));
                    }
                    mcp_card
                })
                .into_any_element()
        }
        OpenBotSettingsSubpage::DataTables => {
            let rows: Vec<AnyElement> = if inspector.bot_data_tables.is_empty() {
                vec![
                    div()
                        .px(px(12.0))
                        .py(px(12.0))
                        .text_size(px(12.5))
                        .text_color(ob.text_muted())
                        .child(tr_str(
                            lang,
                            "暂无数据表。助手在执行结构化任务时会自动创建共享数据表。",
                            "No data tables yet.",
                        ))
                        .into_any_element(),
                ]
            } else {
                inspector
                    .bot_data_tables
                    .iter()
                    .enumerate()
                    .map(|(idx, (name, count))| {
                        ob_inset_row(
                            SharedString::from(format!("openbot-bot-table-{idx}")),
                            IconName::FileDoc,
                            name.clone(),
                            Some(format!("{count} rows")),
                            false,
                            false,
                            &ob,
                            |_, _| {},
                            cx,
                        )
                    })
                    .collect()
            };
            ob_inset_group(tr_str(lang, "共享数据表", "Data Tables"), &ob, rows)
        }
        OpenBotSettingsSubpage::Routines => {
            let mut rows: Vec<AnyElement> = snap
                .routines
                .iter()
                .enumerate()
                .map(|(idx, r)| {
                    let rid_run = r.id.clone();
                    let rid_tgl = r.id.clone();
                    let rid_del = r.id.clone();
                    let next_active = !r.active;
                    let del_hover_bg = rgba_with_alpha(ob.danger(), 0.14);
                    div()
                        .id(SharedString::from(format!("openbot-bot-routine-row-{idx}")))
                        .w_full()
                        .px(px(12.0))
                        .py(px(9.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(ob.text_primary())
                                        .truncate()
                                        .child(r.name.clone()),
                                )
                                .child(render_routine_schedule_subtitle(
                                    &r.schedule_label,
                                    r.last_run_status.as_deref(),
                                    &ob,
                                    lang,
                                    11.5,
                                )),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "bot-fusion-routine-run-{idx}"
                                        )))
                                        .cursor_pointer()
                                        .px(px(8.0))
                                        .py(px(3.0))
                                        .rounded(px(6.0))
                                        .bg(ob.bg_control_hover())
                                        .text_size(px(11.5))
                                        .text_color(ob.text_primary())
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.pending_action =
                                                    Some(InspectorAction::RunBotRoutineNow {
                                                        routine_id: rid_run.clone(),
                                                    });
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "运行", "Run")),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "bot-fusion-routine-tgl-{idx}"
                                        )))
                                        .cursor_pointer()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.pending_action =
                                                    Some(InspectorAction::ToggleBotRoutine {
                                                        routine_id: rid_tgl.clone(),
                                                        active: next_active,
                                                    });
                                                cx.notify();
                                            }),
                                        )
                                        .child(ob_switch_pill(r.active, &ob)),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "bot-fusion-routine-del-{idx}"
                                        )))
                                        .cursor_pointer()
                                        .w(px(22.0))
                                        .h(px(22.0))
                                        .rounded(px(6.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .hover(move |s| s.bg(del_hover_bg))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.pending_action = Some(
                                                    InspectorAction::DeleteBotRoutine {
                                                        routine_id: rid_del.clone(),
                                                    },
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(openbot_stage_icon(
                                            OpenBotStageIcon::Trash,
                                            12.5,
                                            ob.text_muted(),
                                        )),
                                ),
                        )
                        .into_any_element()
                })
                .collect();
            if rows.is_empty() {
                rows.push(
                    div()
                        .px(px(12.0))
                        .py(px(10.0))
                        .text_size(px(12.5))
                        .text_color(ob.text_muted())
                        .child(tr_str(
                            lang,
                            "暂无定时任务，点击下方创建。",
                            "No routines configured yet.",
                        ))
                        .into_any_element(),
                );
            }
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(ob_inset_group(
                    tr_str(lang, "自动化任务", "Routines"),
                    &ob,
                    rows,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("bot-fusion-routine-preset-daily")
                                .cursor_pointer()
                                .flex_1()
                                .py(px(7.0))
                                .rounded(px(7.0))
                                .bg(ob.bg_surface())
                                .border_1()
                                .border_color(ob.border_hairline())
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .flex()
                                .justify_center()
                                .text_size(px(12.0))
                                .text_color(ob.text_primary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.pending_action =
                                            Some(InspectorAction::CreatePresetRoutine {
                                                preset: "daily".to_string(),
                                            });
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "+ 每日任务", "+ Daily")),
                        )
                        .child(
                            div()
                                .id("bot-fusion-routine-preset-hourly")
                                .cursor_pointer()
                                .flex_1()
                                .py(px(7.0))
                                .rounded(px(7.0))
                                .bg(ob.bg_surface())
                                .border_1()
                                .border_color(ob.border_hairline())
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .flex()
                                .justify_center()
                                .text_size(px(12.0))
                                .text_color(ob.text_primary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.pending_action =
                                            Some(InspectorAction::CreatePresetRoutine {
                                                preset: "hourly".to_string(),
                                            });
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "+ 每小时任务", "+ Hourly")),
                        ),
                )
                .into_any_element()
        }
        OpenBotSettingsSubpage::Workflows => {
            let mut rows: Vec<AnyElement> = snap
                .workflows
                .iter()
                .enumerate()
                .map(|(idx, wf)| {
                    let wid = wf.id.clone();
                    div()
                        .id(SharedString::from(format!("openbot-bot-wf-{idx}")))
                        .w_full()
                        .px(px(12.0))
                        .py(px(9.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .text_size(px(13.0))
                                .text_color(ob.text_primary())
                                .truncate()
                                .child(wf.title.clone()),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("bot-fusion-wf-run-{idx}")))
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .bg(ob.bg_control_hover())
                                .text_size(px(11.5))
                                .text_color(ob.text_primary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.pending_action =
                                            Some(InspectorAction::RunBotWorkflow {
                                                workflow_id: wid.clone(),
                                            });
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "▶ 运行", "▶ Run")),
                        )
                        .into_any_element()
                })
                .collect();
            if rows.is_empty() {
                rows.push(
                    div()
                        .px(px(12.0))
                        .py(px(10.0))
                        .text_size(px(12.5))
                        .text_color(ob.text_muted())
                        .child(tr_str(lang, "暂无审批工作流。", "No workflows yet."))
                        .into_any_element(),
                );
            }
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(ob_inset_group(
                    tr_str(lang, "DAG 工作流", "Workflows"),
                    &ob,
                    rows,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("bot-fusion-wf-create-starter")
                                .cursor_pointer()
                                .flex_1()
                                .py(px(7.0))
                                .rounded(px(7.0))
                                .bg(ob.bg_control_hover())
                                .border_1()
                                .border_color(ob.border_strong_hairline())
                                .flex()
                                .justify_center()
                                .text_size(px(12.0))
                                .text_color(ob.text_primary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.pending_action =
                                            Some(InspectorAction::CreateStarterWorkflow);
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "+ 新建审批流", "+ New Flow")),
                        )
                        .child(
                            div()
                                .id("bot-fusion-wf-open-companion")
                                .cursor_pointer()
                                .flex_1()
                                .py(px(7.0))
                                .rounded(px(7.0))
                                .bg(ob.bg_surface())
                                .border_1()
                                .border_color(ob.border_hairline())
                                .flex()
                                .justify_center()
                                .text_size(px(12.0))
                                .text_color(ob.text_secondary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.pending_openbot_action =
                                            Some(OpenBotInspectorAction::OpenWorkflowsPage);
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "打开工作流画布", "Open Workflows")),
                        ),
                )
                .into_any_element()
        }
        OpenBotSettingsSubpage::Usage => {
            let cost_usd = snap.usage.total_cost_micros_usd as f64 / 1_000_000.0;
            let mem_total = snap.memories.len().max(snap.usage.local_memory_entries);
            let skills_total = snap
                .skills
                .iter()
                .filter(|s| s.enabled)
                .count()
                .max(snap.usage.local_skills_count);
            let workflows_total = snap.workflows.len().max(snap.usage.local_workflows_count);
            ob_inset_group(
                tr_str(lang, "实时用量统计", "Usage Overview"),
                &ob,
                vec![
                    ob_inset_row(
                        "openbot-usage-tokens",
                        IconName::TerminalMcp,
                        tr_str(lang, "累计 Token（输入 / 输出）", "Total Tokens (In / Out)"),
                        Some(format!(
                            "{} ({} / {})",
                            snap.usage.total_tokens,
                            snap.usage.input_tokens,
                            snap.usage.output_tokens
                        )),
                        false,
                        false,
                        &ob,
                        |_, _| {},
                        cx,
                    ),
                    ob_inset_row(
                        "openbot-usage-sessions",
                        IconName::Play,
                        tr_str(lang, "会话 / 消息数", "Sessions / Messages"),
                        Some(format!(
                            "{} / {}",
                            snap.usage.total_sessions, snap.usage.total_messages
                        )),
                        false,
                        false,
                        &ob,
                        |_, _| {},
                        cx,
                    ),
                    ob_inset_row(
                        "openbot-usage-cost",
                        IconName::Forward,
                        tr_str(lang, "估算费用", "Estimated Cost"),
                        Some(format!("${cost_usd:.4}")),
                        false,
                        false,
                        &ob,
                        |_, _| {},
                        cx,
                    ),
                    ob_inset_row(
                        "openbot-usage-memories",
                        IconName::FolderAll,
                        tr_str(lang, "记忆条目", "Stored Memories"),
                        Some(format!("{mem_total}")),
                        false,
                        false,
                        &ob,
                        |_, _| {},
                        cx,
                    ),
                    ob_inset_row(
                        "openbot-usage-skills",
                        IconName::TerminalMcp,
                        tr_str(lang, "可用技能 / 工作流", "Skills / Workflows"),
                        Some(format!("{skills_total} / {workflows_total}")),
                        false,
                        false,
                        &ob,
                        |_, _| {},
                        cx,
                    ),
                    ob_inset_row(
                        "openbot-usage-queue",
                        IconName::Forward,
                        tr_str(lang, "队列消息", "Queued Messages"),
                        Some(format!("{}", snap.queue_items.len())),
                        false,
                        false,
                        &ob,
                        |_, _| {},
                        cx,
                    ),
                ],
            )
        }
        OpenBotSettingsSubpage::Permissions => {
            let cur = inspector.bot_access_level.as_str();
            let show_widen_guard =
                inspector.pending_confirm_guard == Some(OpenBotConfirmGuard::WidenPermissionsFull);
            let mut mode_row = div().w_full().flex().items_center().gap(px(6.0));
            for (code, zh, en) in [
                ("workspace", "工作区仅限", "Workspace"),
                ("ask", "先询问", "Ask first"),
                ("full", "完全访问", "Full access"),
            ] {
                let sel = cur == code;
                let code_owned = code.to_string();
                mode_row = mode_row.child(
                    div()
                        .id(SharedString::from(format!("openbot-perm-mode-{code}")))
                        .cursor_pointer()
                        .flex_1()
                        .h(px(34.0))
                        .rounded(px(7.0))
                        .bg(if sel {
                            ob.bg_control_active()
                        } else {
                            ob.bg_surface()
                        })
                        .border_1()
                        .border_color(if sel {
                            ob.text_muted()
                        } else {
                            ob.border_hairline()
                        })
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .font_weight(if sel {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if sel {
                            ob.text_primary()
                        } else {
                            ob.text_muted()
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.request_bot_access_level_change(&code_owned);
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, zh, en)),
                );
            }
            let cua = inspector.bot_computer_use;
            let auto = inspector.bot_allow_automation;
            let pending_perm = inspector
                .bot_pending_access_level
                .as_deref()
                .unwrap_or("full");
            let confirm_title = if pending_perm == "ask" {
                tr_str(lang, "确认扩大访问权限？", "Confirm Wider Access?")
            } else {
                tr_str(lang, "确认授予完全访问权限？", "Confirm Full Access?")
            };
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(mode_row)
                .when(show_widen_guard, |col| {
                    col.child(ob_confirm_guard_card(
                        "openbot-perm-widen",
                        confirm_title,
                        tr_str(
                            lang,
                            "提高权限级别允许助手执行更广泛的系统或工作区操作，请确认信任此助手。",
                            "Widening permissions allows broader commands and file access. Confirm you trust this assistant.",
                        ),
                        tr_str(lang, "确认授予权限", "Confirm Permission Change"),
                        true,
                        &ob,
                        lang,
                        |this, _| {
                            this.confirm_pending_access_level_change();
                        },
                        cx,
                    ))
                })
                .child(ob_inset_group(
                    tr_str(lang, "系统能力开关", "Capabilities"),
                    &ob,
                    vec![
                        div()
                            .id("openbot-perm-cua-toggle")
                            .w_full()
                            .min_h(px(44.0))
                            .px(px(12.0))
                            .cursor_pointer()
                            .hover(|s| s.bg(ob.hover()))
                            .flex()
                            .items_center()
                            .justify_between()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.bot_computer_use = !this.bot_computer_use;
                                    this.pending_openbot_action =
                                        Some(OpenBotInspectorAction::SetBotPermissions {
                                            access: this.bot_access_level.clone(),
                                            computer_use: this.bot_computer_use,
                                            allow_automation: this.bot_allow_automation,
                                        });
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .py(px(6.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .text_color(ob.text_primary())
                                            .child("Computer Use"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .text_color(ob.text_muted())
                                            .child(tr_str(
                                                lang,
                                                "Fabushi 后台控制窗口，不抢占焦点与光标；短暂前台提权后自动还原",
                                                "Fabushi background window control without stealing focus or cursor; auto-restores after brief foreground actions",
                                            )),
                                    ),
                            )
                            .child(ob_switch_pill(cua, &ob))
                            .into_any_element(),
                        div()
                            .id("openbot-perm-automation-toggle")
                            .w_full()
                            .min_h(px(44.0))
                            .px(px(12.0))
                            .cursor_pointer()
                            .hover(|s| s.bg(ob.hover()))
                            .flex()
                            .items_center()
                            .justify_between()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.bot_allow_automation = !this.bot_allow_automation;
                                    this.pending_openbot_action =
                                        Some(OpenBotInspectorAction::SetBotPermissions {
                                            access: this.bot_access_level.clone(),
                                            computer_use: this.bot_computer_use,
                                            allow_automation: this.bot_allow_automation,
                                        });
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(ob.text_primary())
                                    .child(tr_str(lang, "自动化与本地脚本", "Automation & Scripts")),
                            )
                            .child(ob_switch_pill(auto, &ob))
                            .into_any_element(),
                        div()
                            .id("openbot-perm-auto-moments-toggle")
                            .w_full()
                            .min_h(px(44.0))
                            .px(px(12.0))
                            .cursor_pointer()
                            .hover(|s| s.bg(ob.hover()))
                            .flex()
                            .items_center()
                            .justify_between()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.bot_allow_autonomous_moments =
                                        !this.bot_allow_autonomous_moments;
                                    this.pending_openbot_action = Some(
                                        OpenBotInspectorAction::SetBotAllowAutonomousMoments(
                                            this.bot_allow_autonomous_moments,
                                        ),
                                    );
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .py(px(6.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .text_color(ob.text_primary())
                                            .child(tr_str(
                                                lang,
                                                "允许自主发动态",
                                                "Allow Auto Insights",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .text_color(ob.text_muted())
                                            .child(tr_str(
                                                lang,
                                                "仅分享符合你兴趣的高价值洞察，自动过滤调试杂讯",
                                                "Only share high-value user-relevant insights; blocks debugging noise",
                                            )),
                                    ),
                            )
                            .child(ob_switch_pill(inspector.bot_allow_autonomous_moments, &ob))
                            .into_any_element(),
                    ],
                ))
                .child(render_local_cua_status_compact_ob(&ob, lang))
                .into_any_element()
        }
        OpenBotSettingsSubpage::Folders => {
            let mut add_rows: Vec<AnyElement> = inspector
                .bot_additional_folders
                .iter()
                .enumerate()
                .map(|(idx, path)| {
                    div()
                        .w_full()
                        .min_h(px(36.0))
                        .px(px(12.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(ob.text_primary())
                                .truncate()
                                .child(path.clone()),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("openbot-add-folder-del-{idx}")))
                                .cursor_pointer()
                                .text_size(px(12.0))
                                .text_color(ob.danger())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        if idx < this.bot_additional_folders.len() {
                                            this.bot_additional_folders.remove(idx);
                                            this.pending_openbot_action =
                                                Some(OpenBotInspectorAction::SetBotFolders {
                                                    additional_folders: this
                                                        .bot_additional_folders
                                                        .clone(),
                                                    excluded_folders: this
                                                        .bot_excluded_folders
                                                        .clone(),
                                                });
                                            cx.notify();
                                        }
                                    }),
                                )
                                .child("×"),
                        )
                        .into_any_element()
                })
                .collect();
            if add_rows.is_empty() {
                add_rows.push(
                    div()
                        .px(px(12.0))
                        .py(px(10.0))
                        .text_size(px(12.0))
                        .text_color(ob.text_muted())
                        .child(tr_str(lang, "未添加额外文件夹", "No additional folders"))
                        .into_any_element(),
                );
            }
            let mut excl_rows: Vec<AnyElement> = inspector
                .bot_excluded_folders
                .iter()
                .enumerate()
                .map(|(idx, path)| {
                    div()
                        .w_full()
                        .min_h(px(36.0))
                        .px(px(12.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(ob.text_primary())
                                .truncate()
                                .child(path.clone()),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("openbot-excl-folder-del-{idx}")))
                                .cursor_pointer()
                                .text_size(px(12.0))
                                .text_color(ob.danger())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        if idx < this.bot_excluded_folders.len() {
                                            this.bot_excluded_folders.remove(idx);
                                            this.pending_openbot_action =
                                                Some(OpenBotInspectorAction::SetBotFolders {
                                                    additional_folders: this
                                                        .bot_additional_folders
                                                        .clone(),
                                                    excluded_folders: this
                                                        .bot_excluded_folders
                                                        .clone(),
                                                });
                                            cx.notify();
                                        }
                                    }),
                                )
                                .child("×"),
                        )
                        .into_any_element()
                })
                .collect();
            if excl_rows.is_empty() {
                excl_rows.push(
                    div()
                        .px(px(12.0))
                        .py(px(10.0))
                        .text_size(px(12.0))
                        .text_color(ob.text_muted())
                        .child(tr_str(lang, "未配置排除目录", "No excluded folders"))
                        .into_any_element(),
                );
            }
            let is_excl = inspector.bot_folder_draft_excluded;
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(ob_inset_group(
                    tr_str(lang, "允许访问的文件夹", "Additional Folders"),
                    &ob,
                    add_rows,
                ))
                .child(ob_inset_group(
                    tr_str(lang, "排除文件夹", "Excluded Folders"),
                    &ob,
                    excl_rows,
                ))
                .child(ob_text_input_box(
                    "openbot-bot-folder-input",
                    tr_str(lang, "添加目录路径", "Add folder path"),
                    &inspector.bot_folder_draft,
                    preedit.as_deref(),
                    "/workspace/docs",
                    inspector.openbot_text_focus == Some(OpenBotInspectorTextField::BotFolderDraft),
                    38.0,
                    false,
                    OpenBotInspectorTextField::BotFolderDraft,
                    pal,
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("openbot-bot-folder-mode-tgl")
                                .cursor_pointer()
                                .px(px(9.0))
                                .py(px(5.0))
                                .rounded(px(6.0))
                                .bg(ob.bg_surface())
                                .border_1()
                                .border_color(ob.border_hairline())
                                .text_size(px(12.0))
                                .text_color(ob.text_secondary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.bot_folder_draft_excluded =
                                            !this.bot_folder_draft_excluded;
                                        cx.notify();
                                    }),
                                )
                                .child(if is_excl {
                                    tr_str(lang, "添加到: 排除", "Target: Excluded")
                                } else {
                                    tr_str(lang, "添加到: 允许", "Target: Additional")
                                }),
                        )
                        .child(
                            div()
                                .id("openbot-bot-folder-add-btn")
                                .cursor_pointer()
                                .px(px(12.0))
                                .py(px(5.0))
                                .rounded(px(6.0))
                                .bg(ob.bg_control_hover())
                                .border_1()
                                .border_color(ob.border_strong_hairline())
                                .text_size(px(12.0))
                                .text_color(ob.text_primary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.add_bot_folder_from_draft();
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "+ 添加", "+ Add")),
                        ),
                )
                .into_any_element()
        }
        OpenBotSettingsSubpage::Advanced => {
            let layout = compute_openbot_bot_settings_layout(inspector, &pal);
            let steer_sel = inspector.bot_busy_mode != "queue";
            let ttl_val = inspector.settings.auto_delete_period.clone();
            let guard = inspector.pending_confirm_guard.clone();
            let bot_name = inspector.profile.name.clone();
            let busy_toast = inspector.bot_busy_toast_message.clone();
            let delete_disabled = layout.delete_history_disabled;
            let delete_history_row = div()
                .w_full()
                .when(delete_disabled, |el| el.opacity(0.45))
                .child(ob_inset_row(
                    "openbot-bot-delete-history",
                    IconName::DeleteTrash,
                    tr_str(lang, "删除历史记录", "Delete History"),
                    delete_disabled.then(|| tr_str(lang, "忙碌中", "Busy").to_string()),
                    false,
                    true,
                    &ob,
                    |this, _| {
                        this.try_delete_bot_history_from_settings();
                    },
                    cx,
                ))
                .into_any_element();
            let mut danger_rows = vec![
                ob_inset_row(
                    "bot-action-new-session",
                    IconName::ComposePen,
                    tr_str(lang, "开启新对话 (/new)", "Start New Session (/new)"),
                    None,
                    false,
                    false,
                    &ob,
                    |this, _| {
                        this.try_start_new_chat_from_settings();
                    },
                    cx,
                ),
                delete_history_row,
            ];
            if is_owner_fabushi {
                danger_rows.push(ob_inset_row(
                    "openbot-bot-delete-agent",
                    IconName::DeleteTrash,
                    tr_str(lang, "删除助手", "Delete Assistant"),
                    None,
                    false,
                    true,
                    &ob,
                    |this, _| {
                        this.pending_confirm_guard = Some(OpenBotConfirmGuard::BotDeleteAgent);
                    },
                    cx,
                ));
            } else {
                danger_rows.push(ob_inset_row(
                    "bot-profile-report",
                    IconName::Close,
                    tr_str(lang, "举报助手", "Report Bot"),
                    None,
                    false,
                    true,
                    &ob,
                    move |this, _| {
                        this.pending_action = Some(InspectorAction::ReportBot(target_bot_id));
                    },
                    cx,
                ));
                danger_rows.push(ob_inset_row(
                    "bot-profile-block-toggle",
                    IconName::Close,
                    if inspector.is_contact_blocked {
                        tr_str(lang, "取消拉黑", "Unblock Bot")
                    } else {
                        tr_str(lang, "拉黑助手", "Block Bot")
                    },
                    None,
                    false,
                    true,
                    &ob,
                    move |this, _| {
                        this.pending_action = Some(InspectorAction::ToggleBlockBot(target_bot_id));
                    },
                    cx,
                ));
            }

            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(14.0))
                .when_some(busy_toast, |col, msg| {
                    col.child(
                        div()
                            .id("openbot-bot-advanced-busy-toast")
                            .w_full()
                            .px(px(12.0))
                            .py(px(8.0))
                            .rounded(px(8.0))
                            .bg(ob.bg_surface())
                            .border_1()
                            .border_color(ob.warning())
                            .text_size(px(12.0))
                            .text_color(ob.warning())
                            .child(msg),
                    )
                })
                .child(ob_inset_group(
                    tr_str(lang, "忙碌时新消息策略", "Busy Message Mode"),
                    &ob,
                    vec![
                        div()
                            .w_full()
                            .p(px(8.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("openbot-busy-steer")
                                    .cursor_pointer()
                                    .flex_1()
                                    .h(px(32.0))
                                    .rounded(px(6.0))
                                    .bg(if steer_sel {
                                        ob.bg_control_active()
                                    } else {
                                        ob.bg_canvas()
                                    })
                                    .border_1()
                                    .border_color(if steer_sel {
                                        ob.text_muted()
                                    } else {
                                        ob.border_hairline()
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(12.5))
                                    .text_color(if steer_sel {
                                        ob.text_primary()
                                    } else {
                                        ob.text_muted()
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.bot_busy_mode = "steer".to_string();
                                            this.pending_openbot_action =
                                                Some(OpenBotInspectorAction::SetBotBusyMode(
                                                    "steer".to_string(),
                                                ));
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "立即转向 (Steer)", "Steer")),
                            )
                            .child(
                                div()
                                    .id("openbot-busy-queue")
                                    .cursor_pointer()
                                    .flex_1()
                                    .h(px(32.0))
                                    .rounded(px(6.0))
                                    .bg(if !steer_sel {
                                        ob.bg_control_active()
                                    } else {
                                        ob.bg_canvas()
                                    })
                                    .border_1()
                                    .border_color(if !steer_sel {
                                        ob.text_muted()
                                    } else {
                                        ob.border_hairline()
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(12.5))
                                    .text_color(if !steer_sel {
                                        ob.text_primary()
                                    } else {
                                        ob.text_muted()
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.bot_busy_mode = "queue".to_string();
                                            this.pending_openbot_action =
                                                Some(OpenBotInspectorAction::SetBotBusyMode(
                                                    "queue".to_string(),
                                                ));
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "排队等待 (Queue)", "Queue")),
                            )
                            .into_any_element(),
                        ob_inset_row(
                            "bot-settings-ttl-row",
                            IconName::SettingsGear,
                            tr_str(lang, "自动清理消息", "Auto-Delete TTL"),
                            Some(ttl_val),
                            true,
                            false,
                            &ob,
                            |this, _| {
                                let next = match this.settings.auto_delete_period.as_str() {
                                    "Off" => "24 Hours",
                                    "24 Hours" => "7 Days",
                                    "7 Days" => "30 Days",
                                    _ => "Off",
                                };
                                this.set_auto_delete_period(next);
                                this.pending_action =
                                    Some(InspectorAction::ChangeAutoDelete(next.to_string()));
                            },
                            cx,
                        ),
                    ],
                ))
                .when(
                    inspector.profile.is_viewer_owner && target_bot_id > 0,
                    |col| {
                        col.child(ob_inset_group(
                            tr_str(lang, "机器人开发者管理", "BotFather Developer Controls"),
                            &ob,
                            vec![ob_inset_row(
                                "bot-settings-botfather-console-row",
                                IconName::SettingsGear,
                                tr_str(
                                    lang,
                                    "打开 BotFather 开发者控制台",
                                    "Open BotFather Developer Console",
                                ),
                                Some(
                                    tr_str(
                                        lang,
                                        "令牌 / 隐私 / 多语言 / 预览 / 转让",
                                        "Token / Privacy / Locale / Previews / Transfer",
                                    )
                                    .to_string(),
                                ),
                                true,
                                false,
                                &ob,
                                move |this, _| {
                                    this.pending_action = Some(
                                        InspectorAction::OpenBotDeveloperConsole(target_bot_id),
                                    );
                                },
                                cx,
                            )],
                        ))
                    },
                )
                .child(ob_inset_group(
                    tr_str(lang, "会话与危险操作", "Danger Zone"),
                    &ob,
                    danger_rows,
                ))
                .when_some(guard, |col, g| {
                    let is_danger = inspector
                        .active_confirm_dialog_state()
                        .map(|s| s.destructive)
                        .unwrap_or_else(|| g.is_destructive());
                    match g {
                        OpenBotConfirmGuard::BotNewSession => col.child(ob_confirm_guard_card(
                            "openbot-guard-bot-new",
                            tr_str(lang, "确认开启新对话？", "Start New Session?"),
                            tr_str(
                                lang,
                                "将向助手发送 /new 重置当前上下文窗口。",
                                "Sends /new to reset the current context window.",
                            ),
                            tr_str(lang, "确认开启", "Start New"),
                            is_danger,
                            &ob,
                            lang,
                            |this, _| {
                                this.pending_action =
                                    Some(InspectorAction::RunBotCommand("/new".to_string()));
                            },
                            cx,
                        )),
                        OpenBotConfirmGuard::BotDeleteHistory => col.child(ob_confirm_guard_card(
                            "openbot-guard-bot-delhist",
                            tr_str(lang, "确认删除历史记录？", "Delete Chat History?"),
                            tr_str(
                                lang,
                                "此操作会清空当前与该助手的全部消息历史，无法撤销。",
                                "Clears all messages in this conversation permanently.",
                            ),
                            tr_str(lang, "确认删除历史", "Delete History"),
                            is_danger,
                            &ob,
                            lang,
                            |this, _| {
                                this.pending_openbot_action =
                                    Some(OpenBotInspectorAction::DeleteChatHistory);
                            },
                            cx,
                        )),
                        OpenBotConfirmGuard::BotDeleteAgent => col.child(ob_confirm_guard_card(
                            "openbot-guard-bot-delete",
                            tr_str(lang, "确认删除该助手？", "Delete Assistant?"),
                            tr_str(
                                lang,
                                "删除后将移除该助手对话及其本地工作区状态，无法撤销。",
                                "Removes this assistant and its local workspace state permanently.",
                            ),
                            tr_str(lang, "确认删除助手", "Delete Assistant"),
                            is_danger,
                            &ob,
                            lang,
                            move |this, _| {
                                this.pending_openbot_action =
                                    Some(OpenBotInspectorAction::DeleteBot {
                                        bot_id: target_bot_id,
                                        bot_name: bot_name.clone(),
                                    });
                            },
                            cx,
                        )),
                        _ => col,
                    }
                })
                .into_any_element()
        }
        _ => render_openbot_bot_settings_root(inspector, pal, lang, cx),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[std::prelude::v1::test]
    fn activity_day_bucket_and_local_hhmm_formatting() {
        let now_local = chrono::Local
            .with_ymd_and_hms(2026, 12, 9, 16, 30, 0)
            .single()
            .expect("valid local datetime");

        let today_dt = chrono::Local
            .with_ymd_and_hms(2026, 12, 9, 7, 30, 0)
            .single()
            .unwrap();
        let yest_dt = chrono::Local
            .with_ymd_and_hms(2026, 12, 8, 22, 15, 0)
            .single()
            .unwrap();
        let earlier_dt = chrono::Local
            .with_ymd_and_hms(2026, 11, 25, 9, 5, 0)
            .single()
            .unwrap();

        assert_eq!(
            format_activity_day_bucket(today_dt.timestamp_millis(), now_local, "zh-CN"),
            "今天"
        );
        assert_eq!(
            format_activity_day_bucket(today_dt.timestamp_millis(), now_local, "en"),
            "Today"
        );
        assert_eq!(
            format_activity_day_bucket(yest_dt.timestamp_millis(), now_local, "zh-CN"),
            "昨天"
        );
        assert_eq!(
            format_activity_day_bucket(yest_dt.timestamp_millis(), now_local, "en"),
            "Yesterday"
        );
        assert_eq!(
            format_activity_day_bucket(earlier_dt.timestamp_millis(), now_local, "zh-CN"),
            "11-25"
        );
        assert_eq!(format_activity_day_bucket(0, now_local, "zh-CN"), "近期");
        assert_eq!(format_activity_day_bucket(-1, now_local, "en"), "Recent");

        assert_eq!(
            format_activity_local_hhmm(today_dt.timestamp_millis()).as_deref(),
            Some("07:30")
        );
        assert_eq!(format_activity_local_hhmm(0), None);
    }

    #[std::prelude::v1::test]
    fn activity_step_visual_is_truthful_for_statuses_and_kinds() {
        let ob = OpenBotPalette::dark();
        let chip_bg = Rgba {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 0.07,
        };

        let make_step = |label: &str, status: &str, kind: &str| BotFusionStepItem {
            label: label.to_string(),
            status: status.to_string(),
            detail: "detail".to_string(),
            kind: kind.to_string(),
            created_at_ms: 1_700_000_000_000,
        };

        for bad_status in ["failed", "error", "unavailable", "rejected"] {
            let v = classify_activity_step_visual(
                &make_step("Run routine", bad_status, "routine"),
                &ob,
                chip_bg,
            );
            assert_eq!(v.icon, OpenBotStageIcon::TriangleAlert);
            assert_eq!(v.icon_fg, ob.danger());
            assert_ne!(v.icon, OpenBotStageIcon::Check);
        }

        let paused_approval = classify_activity_step_visual(
            &make_step("Approve deploy", "paused_for_approval", "workflow"),
            &ob,
            chip_bg,
        );
        assert_eq!(paused_approval.icon, OpenBotStageIcon::ShieldCheck);
        assert_eq!(paused_approval.icon_fg, ob.warning());

        let paused_takeover = classify_activity_step_visual(
            &make_step("Browser captcha", "paused_for_takeover", "tool"),
            &ob,
            chip_bg,
        );
        assert_eq!(paused_takeover.icon, OpenBotStageIcon::Pause);
        assert_eq!(paused_takeover.icon_fg, ob.warning());

        let running = classify_activity_step_visual(
            &make_step("bash_exec", "running", "tool"),
            &ob,
            chip_bg,
        );
        assert_eq!(running.icon, OpenBotStageIcon::Terminal);
        assert_eq!(running.icon_fg, rgb(0x0A84FF));

        assert_eq!(
            classify_activity_step_visual(
                &make_step("browser_navigate", "completed", "tool"),
                &ob,
                chip_bg,
            )
            .icon,
            OpenBotStageIcon::Globe
        );
        assert_eq!(
            classify_activity_step_visual(
                &make_step("run_command", "completed", "tool"),
                &ob,
                chip_bg,
            )
            .icon,
            OpenBotStageIcon::Terminal
        );
        assert_eq!(
            classify_activity_step_visual(
                &make_step("read_file", "completed", "tool"),
                &ob,
                chip_bg,
            )
            .icon,
            OpenBotStageIcon::Sparkles
        );
        assert_eq!(
            classify_activity_step_visual(
                &make_step("Daily brief", "completed", "routine"),
                &ob,
                chip_bg,
            )
            .icon,
            OpenBotStageIcon::CalendarClock
        );
        assert_eq!(
            classify_activity_step_visual(
                &make_step("Deploy pipeline", "completed", "workflow"),
                &ob,
                chip_bg,
            )
            .icon,
            OpenBotStageIcon::Workflow
        );
        assert_eq!(
            classify_activity_step_visual(
                &make_step("Remember preference", "completed", "memory"),
                &ob,
                chip_bg,
            )
            .icon,
            OpenBotStageIcon::Brain
        );
        assert_eq!(
            classify_activity_step_visual(
                &make_step("Install skill", "completed", "skill"),
                &ob,
                chip_bg,
            )
            .icon,
            OpenBotStageIcon::Puzzle
        );
        let fallback = classify_activity_step_visual(
            &make_step("Legacy event", "done", ""),
            &ob,
            chip_bg,
        );
        assert_eq!(fallback.icon, OpenBotStageIcon::Check);
        assert_eq!(fallback.icon_fg, ob.success());
    }

    #[std::prelude::v1::test]
    fn routine_last_run_status_formatting_and_tones() {
        assert_eq!(
            format_routine_last_run_status("completed", "zh-CN"),
            Some(("已完成".to_string(), RoutineStatusTone::Muted))
        );
        assert_eq!(
            format_routine_last_run_status("failed", "zh-CN"),
            Some(("失败".to_string(), RoutineStatusTone::Danger))
        );
        assert_eq!(
            format_routine_last_run_status("failed", "en"),
            Some(("Failed".to_string(), RoutineStatusTone::Danger))
        );
        assert_eq!(
            format_routine_last_run_status("paused_for_approval", "en"),
            Some(("Paused".to_string(), RoutineStatusTone::Warning))
        );
        assert_eq!(
            format_routine_last_run_status("running", "zh-CN"),
            Some(("运行中".to_string(), RoutineStatusTone::Running))
        );
        assert_eq!(format_routine_last_run_status("   ", "zh-CN"), None);
    }
}

