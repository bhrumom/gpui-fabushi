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
use crate::views::computer_workbench::{decode_data_url_image, render_ime_text_preview};
use crate::views::drawer::inspector_panels::{
    apple_switch_pill, muse_collapsible_header, muse_icon_row,
};
use crate::views::drawer::inspector_tabs::{
    BotCompanionTab, BotConfigFocusField, InspectorAction, InspectorAiModelCatalog,
    InspectorSubpage, OpenBotConfirmGuard, OpenBotInspectorAction, OpenBotInspectorTextField,
    OpenBotSettingsSubpage,
};
use crate::views::stage::openbot_stage_chrome::{
    OpenBotStageIcon, activity_str_to_openbot_mood, normalize_fabushi_plush_spec,
    openbot_stage_icon,
};
use crate::views::ContextInspector;
use fabushi_ui_specs::contracts::avatar::{
    AVATAR_COLOR_CHOICES, AvatarColorChoice, AvatarMood, AvatarStyle, BloubExpression, BloubShape,
    avatar_seed_for_face,
};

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
    let title = inspector.active_fabushi_bot.as_ref().map(|b| b.display_name.clone()).unwrap_or_else(|| "Fabushi Bot".to_string());
    let _ = cx;
    div().id("bot-profile-main").p(px(14.0)).flex().flex_col().gap(px(8.0))
        .child(div().text_size(px(15.0)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(pal.text_primary)).child(title))
        .child(div().text_size(px(12.0)).text_color(rgb(pal.text_secondary)).child(format_bot_effective_model_label(inspector, lang)))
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
    let _ = (inspector, lang, cx);
    div().id(("bot-synced-browser-card", id_suffix.len())).p(px(12.0)).rounded(px(10.0)).bg(rgb(pal.card_bg)).border_1().border_color(rgb(pal.border_fg)).into_any_element()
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
    let _ = (inspector, lang, cx);
    div().id("bot-avatar-editor-popover").p(px(12.0)).rounded(px(12.0)).bg(rgb(pal.modal_bg)).border_1().border_color(rgb(pal.border_fg)).into_any_element()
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
    let _ = (inspector, cx);
    div().id("bot-agent-computer-tab").p(px(12.0)).text_size(px(13.0)).text_color(rgb(pal.text_secondary)).child(tr_str(lang, "智能体与计算节点", "Agent & Computer")).into_any_element()
}

const QUICK_BOT_SKILLS: [(&str, &str, &str, &str); 4] = [
    ("code-review", "代码审查", "Code Review", "自动审查 PR 变更与安全隐患"),
    ("web-research", "深度检索", "Web Research", "多来源交叉验证并输出结构化摘要"),
    ("daily-digest", "每日简报", "Daily Digest", "汇总当天重点议题与行动项"),
    ("release-notes", "发布说明", "Release Notes", "整理变更日志并生成发布摘要"),
];


/// Tab 4 (`InspectorTab::Settings` on a bot): clean notification, auto-delete, and safety actions.
pub fn render_bot_settings_tab(
    inspector: &ContextInspector,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let _ = (inspector, cx);
    div().id("bot-settings-tab").p(px(12.0)).text_size(px(13.0)).text_color(rgb(pal.text_secondary)).child(tr_str(lang, "助手设置", "Bot Settings")).into_any_element()
}


pub fn render_bot_computers_subpage(
    inspector: &ContextInspector,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let _ = (inspector, cx);
    div().id("bot-computers-subpage").p(px(12.0)).text_size(px(13.0)).text_color(rgb(pal.text_secondary)).child(tr_str(lang, "绑定的计算设备", "Assigned Computers")).into_any_element()
}


pub fn render_bot_config_editor(
    inspector: &ContextInspector,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let _ = (inspector, cx);
    div().id("bot-config-editor").p(px(12.0)).text_size(px(13.0)).text_color(rgb(pal.text_secondary)).child(tr_str(lang, "助手配置", "Bot Configuration")).into_any_element()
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
    let fg = if danger { ob.danger() } else { ob.text_primary() };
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
        .child(div().w(px(16.0)).h(px(16.0)).rounded_full().bg(rgb(0xFFFFFF)))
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
                .text_color(if danger { ob.danger() } else { ob.text_primary() })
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
    let clean_username = inspector
        .profile
        .username
        .trim()
        .trim_start_matches('@');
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
    let permission_level = match inspector.bot_access_level.trim().to_ascii_lowercase().as_str() {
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
        pencil_edit_visible: inspector.profile.is_viewer_owner && inspector.active_fabushi_bot.is_some(),
        avatar_popover_open: inspector.avatar_editor_open,
        avatar_editor_width_px: crate::components::bloub_avatar::EDITOR_MAX_WIDTH_PX,
        avatar_shapes_count: fabushi_ui_specs::contracts::avatar::SUPPORTED_AVATAR_SILHOUETTES.len(),
        avatar_eyes_count: fabushi_ui_specs::contracts::avatar::AVATAR_EXPRESSIONS.len(),
        avatar_editor_cols: crate::components::bloub_avatar::EDITOR_COLOR_COLS,
        avatar_editor_rows: crate::components::bloub_avatar::EDITOR_COLOR_ROWS,
        avatar_editor_total_cells: crate::components::bloub_avatar::EDITOR_COLOR_TOTAL_CELLS,
        online: inspector.profile.is_bot
            && (inspector.active_fabushi_bot.is_some()
                || inspector.profile.status.trim().eq_ignore_ascii_case("online")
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
        creations_counts: BotCreationsCounts { books, music, games },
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
    let _ = (inspector, cx);
    div().id("openbot-bot-settings-root").p(px(14.0)).flex().flex_col().gap(px(8.0))
        .child(div().text_size(px(14.0)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(pal.text_primary)).child(tr_str(lang, "Fabushi 助手设置", "Fabushi Bot Settings")))
        .into_any_element()
}

/// Renders all drill-down subpages inside the embedded OpenBot `AgentSettingsPanel` (`UI-F16`).
pub fn render_openbot_bot_subpage(
    inspector: &ContextInspector,
    subpage: OpenBotSettingsSubpage,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let _ = (inspector, subpage, cx);
    div().id("openbot-bot-subpage").p(px(14.0)).text_size(px(13.0)).text_color(rgb(pal.text_secondary)).child(tr_str(lang, "助手详情", "Bot Details")).into_any_element()
}
